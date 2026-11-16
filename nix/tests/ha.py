import json
import shlex
import shutil
import time

nodes = {"cp1": cp1, "cp2": cp2, "cp3": cp3}
dsn = "postgres://anastro@192.168.1.1,192.168.1.2,192.168.1.3/anastro?target_session_attrs=read-write&connect_timeout=5"


def healthy(m):
    m.wait_until_succeeds(
        "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'", timeout=300
    )


def wait_cluster(m, replicas):
    m.wait_until_succeeds(
        "patronictl list -f json | jq -e '[.[] | select(.Role == \"Leader\" and .State == \"running\")] | length == 1'",
        timeout=300,
    )
    m.wait_until_succeeds(
        f"patronictl list -f json | jq -e '[.[] | select(.State == \"streaming\")] | length == {replicas}'",
        timeout=300,
    )
    # Patroni only fails over to the recorded sync standby (no acknowledged write is
    # lost, §6.1), and records it one HA loop after replication catches up.
    m.wait_until_succeeds(
        "patronictl list -f json | jq -e 'any(.[]; .Role == \"Sync Standby\" and .State == \"streaming\")'",
        timeout=300,
    )


def leader(m):
    members = json.loads(m.succeed("patronictl list -f json"))
    return next(x["Member"] for x in members if x["Role"] == "Leader")


def write(m):
    sql = "insert into core.events (type, subject, payload) values ('test', 'vm', '{}')"
    m.succeed(
        f"PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro) psql {shlex.quote(dsn)} -c {shlex.quote(sql)}"
    )


def node_ids():
    ids = {}
    for name, node in nodes.items():
        node.wait_for_file("/var/lib/anastro-node/iroh.id")
        ids[name] = node.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    return ids


def make_client(m, who):
    """Client files for one device key in /var/lib/operator/<who>: both.toml (relay + direct
    address hints) and relay.toml (relay only). Returns the device's endpoint ID."""
    ids = node_ids()
    for variant, direct in (("both", True), ("relay", False)):
        entries = []
        for i, n in enumerate(nodes, start=1):
            e = f'name = "{n}", node_id = "{ids[n]}", relay = "http://192.168.1.{i}:3340"'
            if direct:
                e += f', addrs = ["192.168.1.{i}:7444"]'
            entries.append("{ " + e + " }")
        text = (
            'current = "ha"\n[contexts.ha]\n'
            + "nodes = ["
            + ", ".join(entries)
            + "]\n"
        )
        m.succeed(f"mkdir -p /var/lib/operator/{who} && printf %s {shlex.quote(text)} > /var/lib/operator/{who}/{variant}.toml")
    return m.succeed(f"anastroctl --anastroconfig /var/lib/operator/{who}/both.toml account device id").strip()


def anastroctl(who, variant, args):
    return f"anastroctl --anastroconfig /var/lib/operator/{who}/{variant}.toml {args}"


def ctl(who, variant, node=None):
    target = f" -n {node}" if node else ""
    return anastroctl(who, variant, f"node status{target}")


def reachable(m, who, variant, node):
    status, out = m.execute(ctl(who, variant, node))
    print(out)
    return status == 0


def login(m, who, approver):
    """`anastroctl login` as <who> in the background, approved by <approver>."""
    out = f"/var/lib/operator/{who}/login.out"
    m.succeed(
        f"systemd-run --unit=login-{who} -p StandardOutput=file:{out} -p StandardError=file:{out} "
        + anastroctl(who, "relay", f"login --name {who}")
    )
    join = m.wait_until_succeeds(f"grep -o 'anastro-device:[^ ]*' {out} | head -1 | tr -d \"'\"", timeout=60).strip()
    m.succeed(anastroctl(approver, "relay", f"account device approve {shlex.quote(join)}"))
    m.wait_until_succeeds(f"grep -q 'Approved' {out}", timeout=30)


def sync_standby(m):
    members = json.loads(m.succeed("patronictl list -f json"))
    return next(x["Member"] for x in members if x["Role"] == "Sync Standby")


def block_direct_udp(m):
    m.succeed(
        "nft add table inet test_block; "
        "nft add chain inet test_block input '{ type filter hook input priority -10; }'; "
        "nft add rule inet test_block input ip saddr 192.168.1.0/24 meta l4proto udp drop"
    )


def write_operator_key(m, path):
    raw = "".join(f"\\x{OPERATOR_KEY[i:i + 2]}" for i in range(0, 64, 2))
    m.succeed(f"printf '{raw}' > {path} && chmod 600 {path}")


def show_max_connections(m, ip):
    return m.succeed(
        f"PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro) psql 'postgres://anastro@{ip}/anastro' -tAc 'show max_connections'"
    ).strip()


BACKUPS = """
[storage.backups]
provider          = "s3"
endpoint          = "http://192.168.1.4:9000"
bucket            = "anastro-backups"
prefix            = "pg/"
access_key_id     = "secret:storage/backups/access_key_id"
secret_access_key = "secret:storage/backups/secret_access_key"

[backup]
enabled = true
store   = "backups"

[backup.policy]
base_backup    = "daily 03:15"
retain_full    = 2
pitr_window    = "7d"
encryption_key = "secret:backup/encryption_key"
"""


def base_backups(m, node=None):
    target = f" -n {node}" if node else ""
    out = m.succeed(anastroctl("operator", "both", f"cluster backup status{target}"))
    print(out)
    return [line.split()[0] for line in out.splitlines() if line.startswith("base_")]


# Nodes reboot themselves to take some config changes; QEMU must let them.
for m in nodes.values():
    m.start(allow_reboot=True)
s3.start()
# The root filesystem is a tmpfs: the test's operator keeps its files on /var.
for m in [*nodes.values(), s3]:
    m.succeed("mkdir -p /var/lib/operator")

with subtest("secrets: nodes come up sealed; unseal starts them"):
    ids = node_ids()
    for m in nodes.values():
        m.wait_until_succeeds("journalctl -u anastro-machined | grep -q 'sealed: waiting'", timeout=180)
        m.fail("systemctl is-active patroni.service")
    entries = ", ".join(
        f'{{ name = "{n}", node_id = "{ids[n]}", addrs = ["192.168.1.{i}:7444"] }}'
        for i, n in enumerate(nodes, start=1)
    )
    client = f'current = "u"\n[contexts.u]\nnodes = [{entries}]\n'
    cp1.succeed(f"mkdir -p /var/lib/operator/unseal && printf %s {shlex.quote(client)} > /var/lib/operator/unseal/client.toml")
    write_operator_key(cp1, "/var/lib/operator/unseal/operator.key")
    out = cp1.succeed(
        "anastroctl --anastroconfig /var/lib/operator/unseal/client.toml --identity /etc/anastro-dev/age.key"
        " -C /etc/anastro-repo cluster unseal"
    )
    print(out)
    assert out.count("unsealed") == 3, out
    # Sealed on the node: no plaintext on disk.
    cp1.succeed("test -s /var/lib/anastro-node/secrets/postgres.anastro.cred")
    password = cp1.succeed("cat /run/anastro-secrets/postgres/anastro").strip()
    cp1.fail(f"grep -rqF {shlex.quote(password)} /var/lib/anastro-node")

with subtest("bootstrap: etcd quorum, Patroni leader + 2 streaming replicas, apid on every node"):
    for m in nodes.values():
        m.wait_until_succeeds("systemctl is-active etcd.service", timeout=180)
    wait_cluster(cp1, 2)
    for m in nodes.values():
        healthy(m)
        # systemd-boot enrolled the image's keys on the first boot; the nodes
        # set node.boot.secure_boot, so they're healthy only with it on.
        assert "Secure Boot: enabled (user)" in m.succeed("bootctl status --no-pager 2>&1")
        # The first boot made /var encrypted, its key sealed by the node's TPM.
        m.succeed("grep -q '^CRYPT-LUKS2-' /sys/dev/block/$(mountpoint -d /var)/dm/uuid")
    write(cp1)
    cp1.succeed("anastroctl -C /etc/anastro-repo cluster validate")

with subtest("etcd peers require cluster-CA identities; plaintext peers stay closed"):
    for i, m in enumerate(nodes.values(), start=1):
        tls = "--cacert /run/anastro/etcd-tls/ca.pem --cert /run/anastro/etcd-tls/peer.pem --key /run/anastro/etcd-tls/peer.key"
        m.succeed(f"curl -sf {tls} https://192.168.1.{i}:2381/version")
        m.fail(f"curl -sf --max-time 5 --cacert /run/anastro/etcd-tls/ca.pem https://192.168.1.{i}:2381/version")
        m.fail(f"curl -sf --max-time 5 http://192.168.1.{i}:2380/version")
        m.fail("test -e /run/anastro-secrets/etcd/ca_key")
        m.fail("runuser -u anastro -- cat /run/anastro/etcd-tls/peer.key")
        members = json.loads(m.succeed("curl -sf http://127.0.0.1:2379/v3/cluster/member/list -XPOST -d '{}'"))
        assert all(u.startswith("https://") for member in members["members"] for u in member["peerURLs"]), members


with subtest("etcd leaf renewal and explicit recovery preserve members and quorum"):
    before = cp1.succeed("cat /run/anastro/etcd-tls/peer.pem")
    members_before = cp1.succeed("curl -sf http://127.0.0.1:2379/v3/cluster/member/list -XPOST -d '{}' | jq -c '[.members[].ID] | sort'")
    cp1.succeed("cp -R /etc/anastro-repo /var/lib/operator/peer-tls && chmod -R u+w /var/lib/operator/peer-tls")
    pki_ctl = "anastroctl --anastroconfig /var/lib/operator/unseal/client.toml --identity /etc/anastro-dev/age.key -C /var/lib/operator/peer-tls"
    cp1.succeed(f"{pki_ctl} cluster bundle renew-etcd")
    cp1.succeed(f"{pki_ctl} cluster unseal")
    wait_cluster(cp1, 2)
    assert cp1.succeed("cat /run/anastro/etcd-tls/peer.pem") != before
    # The recovery flag deliberately permits restarting without a live etcd
    # lock. It reloads identities and never reinitializes persisted membership.
    cp1.succeed(f"{pki_ctl} cluster bundle renew-etcd")
    cp1.succeed(f"{pki_ctl} cluster unseal --recover-etcd")
    wait_cluster(cp1, 2)
    for m in nodes.values():
        healthy(m)
        m.wait_until_succeeds("curl -sf http://127.0.0.1:2379/health | jq -e '.health == \"true\"'", timeout=180)
    members_after = cp1.succeed("curl -sf http://127.0.0.1:2379/v3/cluster/member/list -XPOST -d '{}' | jq -c '[.members[].ID] | sort'")
    assert members_before == members_after


with subtest("iroh: nothing gets in until enrolled; the bootstrap device becomes admin"):
    operator = make_client(cp1, "operator")
    make_client(cp1, "stranger")
    make_client(cp1, "phone")
    assert not reachable(cp1, "operator", "both", "cp2")
    cp1.succeed(f"mkdir -p /var/lib/anastro-bootstrap && echo {operator} > /var/lib/anastro-bootstrap/admin")
    cp1.wait_until_succeeds(ctl("operator", "both"), timeout=60)
    me = cp1.succeed(anastroctl("operator", "both", "whoami"))
    assert "admin (cluster:admin)" in me, me
    listed = cp1.succeed(anastroctl("operator", "both", "node list"))
    for name, id in node_ids().items():
        assert f"{name} " in listed and id in listed, listed
    assert not reachable(cp1, "stranger", "both", "cp2")
    out = cp1.fail(anastroctl("stranger", "both", "whoami") + " 2>&1")
    assert "run `anastroctl login`" in out, out

with subtest("iroh: with direct UDP blocked, every node is reachable through its own relay"):
    for m in nodes.values():
        block_direct_udp(m)
    cp1.wait_until_succeeds(ctl("operator", "relay"), timeout=60)
    assert not reachable(cp1, "stranger", "relay", "cp2")

with subtest("iroh: a node's relay shares its fate"):
    cp3.succeed("systemctl stop anastro-relay")
    assert not reachable(cp1, "operator", "relay", "cp3")
    cp3.succeed("systemctl start anastro-relay")
    cp1.wait_until_succeeds(ctl("operator", "relay", "cp3"), timeout=60)

with subtest("devices: a new device logs in, is approved, and revocation reaches every node"):
    login(cp1, "phone", approver="operator")
    cp1.wait_until_succeeds(ctl("phone", "relay"), timeout=60)
    assert "admin (cluster:admin)" in cp1.succeed(anastroctl("phone", "relay", "whoami"))
    cp1.succeed(anastroctl("operator", "relay", "account device revoke phone"))
    for node in nodes:
        cp1.wait_until_fails(ctl("phone", "relay", node), timeout=30)
    cp1.succeed(ctl("operator", "relay"))
    for m in nodes.values():
        m.succeed("nft delete table inet test_block")

with subtest("node API: services, logs and restart work with apid down"):
    out = cp1.succeed(anastroctl("operator", "both", "node status"))
    for name in nodes:
        assert f"{name} " in out, out
    out = cp1.succeed(anastroctl("operator", "both", "node services -n cp2"))
    for service in ("apid", "postgres", "etcd", "relay"):
        assert f" {service} " in out, out
    cp2.succeed("systemctl stop anastro-apid")
    out = cp1.fail(anastroctl("operator", "both", "node services -n cp2"))
    assert "inactive/dead" in out, out
    cp1.fail(ctl("operator", "both", "cp2"))
    cp1.succeed(anastroctl("operator", "both", "node restart apid -n cp2"))
    cp1.wait_until_succeeds(anastroctl("operator", "both", "node services -n cp2"), timeout=30)
    logs = cp1.succeed(anastroctl("operator", "both", "node logs apid -n cp2 --lines 200"))
    assert "serving anastro/api/1 streams from machined" in logs, logs
    out = cp1.fail(anastroctl("stranger", "both", "node status -n cp2") + " 2>&1")
    assert "run `anastroctl login`" in out, out

def cut_off(name):
    """Drop a node's TCP to and from its peers."""
    m = nodes[name]
    m.succeed(
        "nft add table inet cut"
        " && nft add chain inet cut i '{ type filter hook input priority -10; }'"
        " && nft add chain inet cut o '{ type filter hook output priority -10; }'"
    )
    for p in (f"192.168.1.{i}" for i in (1, 2, 3) if f"cp{i}" != name):
        m.succeed(
            f"nft add rule inet cut i ip saddr {p} meta l4proto tcp drop"
            f" && nft add rule inet cut o ip daddr {p} meta l4proto tcp drop"
        )


with subtest("health: a replica cut off from the cluster isn't healthy, though its services run"):
    out = cp1.succeed(anastroctl("operator", "both", "node status"))
    assert sum(len(row.split()) > 1 and row.split()[1] == "ok" for row in out.splitlines()) == 3, out
    lead = leader(cp1)
    # Not cp1: the test's operator works from there.
    name, victim = next((n, m) for n, m in nodes.items() if n not in (lead, "cp1"))
    cut_off(name)
    # iroh is UDP, so the node API still answers.
    for _ in range(60):
        _, out = cp1.execute(anastroctl("operator", "both", f"node status -n {name}") + " 2>&1")
        print(out)
        if "degraded" in out and "etcd-member" in out:
            break
        time.sleep(3)
    else:
        raise AssertionError(f"{name} never showed its etcd member as unhealthy")
    victim.succeed("systemctl is-active --quiet etcd.service patroni.service anastro-apid.service")
    # The primary sees one more loss would stop etcd.
    cp1.wait_until_succeeds(
        anastroctl("operator", "both", f"node status -n {lead}") + f" | grep -q '^  alert EtcdQuorumAtRisk: 2 of 3 etcd members are healthy ({name} down)'",
        timeout=120,
    )
    victim.succeed("nft delete table inet cut")
    cp1.wait_until_succeeds(anastroctl("operator", "both", f"node status -n {name}") + f" | grep -q '^{name}  *ok  '", timeout=300)
    wait_cluster(cp1, 2)
    cp1.wait_until_succeeds("! " + anastroctl("operator", "both", f"node status -n {lead}") + " | grep -q EtcdQuorumAtRisk", timeout=120)

with subtest("node API: a planned switchover moves the primary without losing writes"):
    old, target = leader(cp1), sync_standby(cp1)
    # Patroni's unsafe endpoints need machined's credentials; reads don't.
    for creds in ("", "-u anastro:wrong "):
        code = cp1.succeed(
            f"curl -s -o /dev/null -w '%{{http_code}}' {creds}-X POST -d '{{\"leader\": \"{old}\"}}' http://192.168.1.2:8008/switchover"
        )
        assert code == "401", code
    cp1.succeed("curl -sf http://192.168.1.2:8008/cluster")
    status = cp1.succeed(anastroctl("operator", "both", "cluster postgres status"))
    assert old in status and "leader" in status, status
    out = cp1.succeed(anastroctl("operator", "both", f"cluster postgres switchover --to {target}"))
    assert f"switched over from {old} to {target}" in out, out
    wait_cluster(cp1, 2)
    assert leader(cp1) == target
    for m in nodes.values():
        healthy(m)
    write(cp1)

with subtest("config: a signed restart-mode change rolls through every node, leader last"):
    write_operator_key(cp1, "/var/lib/operator/operator/operator.key")
    cp1.succeed("cp -rL /etc/anastro-repo /var/lib/operator/repo && chmod -R u+w /var/lib/operator/repo")
    cp1.succeed("sed -i 's/^max_connections = 200/max_connections = 250/' /var/lib/operator/repo/anastro.toml")
    # A key the nodes don't trust gets nowhere: apply connects with it, and
    # nodes admit only their config's operator keys and enrolled endpoints.
    cp1.succeed(anastroctl("operator", "both", "--operator-key /var/lib/operator/rogue.key cluster key operator"))
    out = cp1.fail(anastroctl("operator", "both", "-C /var/lib/operator/repo --operator-key /var/lib/operator/rogue.key cluster apply") + " 2>&1")
    assert "doesn't trust this operator key" in out, out
    out = cp1.succeed(anastroctl("operator", "both", "-C /var/lib/operator/repo cluster apply --dry-run"))
    for name in nodes:
        assert f"{name}:" in out, out
    assert out.count("postgres.max_connections  restart    200 -> 250") == 3, out
    old = leader(cp1)
    out = cp1.succeed(anastroctl("operator", "both", "-C /var/lib/operator/repo cluster apply"))
    print(out)
    assert f"switched over from {old}" in out, out
    assert out.rstrip().endswith(f"restarted Postgres on {old}"), out
    wait_cluster(cp1, 2)
    for i in (1, 2, 3):
        assert show_max_connections(cp1, f"192.168.1.{i}") == "250"
    for m in nodes.values():
        healthy(m)
    write(cp1)
    # Applied configs outlive machined restarts; applying again changes nothing.
    cp2.succeed("systemctl restart anastro-machined")
    cp1.wait_until_succeeds(anastroctl("operator", "both", "cluster config get -n cp2"), timeout=30)
    got = cp1.succeed(anastroctl("operator", "both", "cluster config get -n cp2"))
    assert "max_connections = 250" in got, got
    out = cp1.succeed(anastroctl("operator", "both", "-C /var/lib/operator/repo cluster apply --dry-run"))
    assert out.count("no changes") == 3, out
    # Some fields can't change on a running cluster; nothing is applied anywhere.
    cp1.succeed("sed -i 's/^id *= .*/id = \"c_other\"/' /var/lib/operator/repo/anastro.toml")
    cp1.succeed("sed -i 's/^max_connections = 250/max_connections = 300/' /var/lib/operator/repo/anastro.toml")
    out = cp1.fail(anastroctl("operator", "both", "-C /var/lib/operator/repo cluster apply"))
    assert "refused: can't change on a running cluster: cluster.id" in out, out
    assert show_max_connections(cp1, "192.168.1.1") == "250"

with subtest("backups: a live config change turns them on; WAL and base backups reach S3, encrypted"):
    s3.wait_for_open_port(9000)
    out = cp1.fail(anastroctl("operator", "both", "cluster backup now") + " 2>&1")
    assert "backups are off" in out, out
    cp1.succeed("rm -rf /var/lib/operator/repo && cp -rL /etc/anastro-repo /var/lib/operator/repo && chmod -R u+w /var/lib/operator/repo")
    cp1.succeed("sed -i 's/^max_connections = 200/max_connections = 250/' /var/lib/operator/repo/anastro.toml")
    cp1.succeed("sed -i '/^\\[backup\\]/,/^$/d' /var/lib/operator/repo/anastro.toml")
    cp1.succeed(f"printf %s {shlex.quote(BACKUPS)} >> /var/lib/operator/repo/anastro.toml")
    # The new config needs secrets the nodes don't have yet.
    out = cp1.fail(anastroctl("operator", "both", "-C /var/lib/operator/repo cluster apply") + " 2>&1")
    assert "needs secrets this node doesn't have: backup/encryption_key" in out, out
    out = cp1.succeed(anastroctl("operator", "both", "--identity /etc/anastro-dev/age.key -C /var/lib/operator/repo cluster unseal"))
    print(out)
    out = cp1.succeed(anastroctl("operator", "both", "-C /var/lib/operator/repo cluster apply"))
    print(out)
    assert out.count("WAL-G: backups on, to store backups") == 3, out
    # The next subtest may crash cp1: its edits to the repo must be on disk.
    cp1.succeed("sync")
    out = cp1.succeed(anastroctl("operator", "both", "cluster backup now"))
    primary = leader(cp1)
    assert out.startswith(f"{primary}: base backup base_"), out
    assert len(base_backups(cp1, "cp2")) == 1
    write(cp1)
    segment = nodes[primary].succeed(
        "runuser -u patroni -- psql -h /run/patroni -U postgres -tAc 'select pg_walfile_name(pg_switch_wal())'"
    ).strip()
    root = "/var/lib/s3/anastro-backups/pg/c_local_ha/wal-g"
    s3.wait_until_succeeds(f"ls {root}/wal_005/ | grep -q {segment}", timeout=60)
    status = cp1.succeed(anastroctl("operator", "both", f"cluster backup status -n {primary}"))
    assert f"WAL archive on {primary}: last 0000" in status, status
    s3.succeed(f"ls {root}/basebackups_005/ | grep -q base_")
    # Client-side encryption: the store never sees a plain lz4 frame.
    heads = s3.succeed(f"for f in {root}/wal_005/*; do head -c 4 $f | od -An -tx1; done")
    assert heads.strip() and "04 22 4d 18" not in heads, heads

with subtest("primary crash: Patroni fails over, apid follows the new primary"):
    old = leader(cp1)
    survivors = [m for n, m in nodes.items() if n != old]
    nodes[old].crash()
    wait_cluster(survivors[0], 1)
    assert leader(survivors[0]) != old
    for m in survivors:
        healthy(m)
    write(survivors[0])

with subtest("old primary rejoins as a replica"):
    nodes[old].start(allow_reboot=True)
    wait_cluster(survivors[0], 2)
    healthy(nodes[old])
    # Disks survive the crash, so cp1 still has the operator's client files.
    cp1.wait_until_succeeds(ctl("operator", "both"), timeout=60)
    # The new primary takes base backups; retain_full = 2 keeps the newest two.
    first = base_backups(cp1)[0]
    for _ in range(2):
        out = cp1.succeed(anastroctl("operator", "both", "cluster backup now"))
        assert out.startswith(f"{leader(cp1)}: base backup"), out
    kept = base_backups(cp1)
    assert len(kept) == 2 and first not in kept, kept

def sql(m, query, host=None):
    url = f"postgres://anastro@{host}/anastro" if host else dsn
    return m.succeed(
        f"PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro) psql {shlex.quote(url)} -tAc {shlex.quote(query)}"
    ).strip()


def events(m, subject, host=None):
    return sql(m, f"select count(*) from core.events where subject = '{subject}'", host)


with subtest("restore: the cluster goes back to a moment; every node copies the restored database"):
    sql(cp1, "insert into core.events (type, subject, payload) values ('test', 'before', '{}')")
    target = sql(cp1, "select to_char(clock_timestamp() at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
    time.sleep(1)
    sql(cp1, "insert into core.events (type, subject, payload) values ('test', 'after', '{}')")
    primary = leader(cp1)
    segment = nodes[primary].succeed(
        "runuser -u patroni -- psql -h /run/patroni -U postgres -tAc 'select pg_walfile_name(pg_switch_wal())'"
    ).strip()
    s3.wait_until_succeeds(f"ls {root}/wal_005/ | grep -q {segment}", timeout=60)
    # Whichever node restores leads the restored cluster: here a replica.
    restorer = next(n for n in nodes if n != primary)
    out = cp1.succeed(anastroctl("operator", "both", f"cluster backup restore -n {restorer} --target-time {target}"))
    print(out)
    assert out.count("held: stopped apid and Patroni, set its database aside") == 3, out
    assert f"{restorer}: restored base_" in out, out
    assert out.count("dropped its previous database, copies the restored database from the leader") == 2, out
    wait_cluster(cp1, 2)
    assert leader(cp1) == restorer
    for m in nodes.values():
        healthy(m)
        m.fail("test -e /var/lib/anastro-node/restore-hold || test -e /var/lib/patroni/pgdata.pre-restore")
    assert (events(cp1, "before"), events(cp1, "after")) == ("1", "0")
    for i, n in enumerate(nodes, start=1):
        if n != restorer:
            cp1.wait_until_succeeds(
                f"[ \"$(PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro) psql postgres://anastro@192.168.1.{i}/anastro -tAc \"select count(*) from core.events where subject = 'before'\")\" = 1 ]",
                timeout=60,
            )
            assert events(cp1, "after", f"192.168.1.{i}") == "0"
    # The restored database is the store's: base backups go on.
    out = cp1.succeed(anastroctl("operator", "both", "cluster backup now"))
    assert out.startswith(f"{restorer}: base backup base_"), out

with subtest("backups: verification runs on a replica and records its result on the primary"):
    out = cp1.succeed(anastroctl("operator", "both", "cluster backup verify"))
    print(out)
    verifier = sorted(n for n in nodes if n != leader(cp1))[0]
    assert out.startswith(f"{verifier}: base_") and "passed verification" in out, out
    for check in ("restore", "amcheck", "rows", "events"):
        assert f"  ok {check}:" in out, out
    nodes[verifier].fail("test -e /var/lib/patroni/pgdata.verify")
    found = sql(cp1, f"select count(*) from core.events where type = 'backup.verified' and subject = 'node:{verifier}'")
    assert found == "1", found

with subtest("config: a change that needs a reboot rolls through every node, one reboot at a time"):
    ids = node_ids()
    entries = ", ".join(
        f'{{ name = "{n}", node_id = "{ids[n]}", addrs = ["192.168.1.{i}:7444"] }}'
        for i, n in enumerate(nodes, start=1)
    )
    client = f'current = "s"\n[contexts.s]\nnodes = [{entries}]\n'
    s3.succeed(f"mkdir -p /var/lib/operator/s3 && printf %s {shlex.quote(client)} > /var/lib/operator/s3/client.toml")
    write_operator_key(s3, "/var/lib/operator/s3/operator.key")
    # The repo as cp1's operator last applied it, plus a second address per node.
    s3.succeed("cp -rL /etc/anastro-repo /var/lib/operator/repo && chmod -R u+w /var/lib/operator/repo")
    current = cp1.succeed("cat /var/lib/operator/repo/anastro.toml")
    s3.succeed(f"printf %s {shlex.quote(current)} > /var/lib/operator/repo/anastro.toml")
    for i, n in enumerate(nodes, start=1):
        s3.succeed(
            f"sed -i 's|^addresses = \\[\"192.168.1.{i}/24\"\\]|addresses = [\"192.168.1.{i}/24\", \"192.168.1.{i + 10}/24\"]|'"
            f" /var/lib/operator/repo/nodes/{n}.toml"
        )
    s3ctl = "anastroctl --anastroconfig /var/lib/operator/s3/client.toml -C /var/lib/operator/repo"
    out = s3.fail(f"{s3ctl} cluster apply 2>&1")
    assert "apply with --reboot" in out, out
    # With one etcd member cut off, rebooting another would cost etcd its
    # quorum: refused before anything changes.
    before = leader(cp1)
    target, victim = [n for n in nodes if n != before]
    boot = nodes[target].succeed("cat /proc/sys/kernel/random/boot_id")
    cut_off(victim)
    out = s3.fail(f"{s3ctl} cluster apply --reboot -n {target} 2>&1", timeout=300)
    print(out)
    assert f"rebooting {target} would leave etcd without quorum: 2 of its 3 members must be healthy, and without it 1 would be" in out, out
    nodes[victim].succeed("nft delete table inet cut")
    assert nodes[target].succeed("cat /proc/sys/kernel/random/boot_id") == boot
    nodes[target].fail(f"ip -4 addr show eth1 | grep -q 192.168.1.{list(nodes).index(target) + 11}/24")
    cp1.wait_until_succeeds(anastroctl("operator", "both", f"node status -n {victim}") + f" | grep -q '^{victim}  *ok  '", timeout=300)
    wait_cluster(cp1, 2)
    kept = events(cp1, "vm")
    out = s3.succeed(f"{s3ctl} cluster apply --reboot", timeout=1800)
    print(out)
    assert out.count("rebooting into the new config") == 3 and out.count("back up") == 3, out
    assert f"switched over from {before}" in out, out
    for i, m in enumerate(nodes.values(), start=1):
        reconnect(m)
        m.succeed(f"ip -4 addr show eth1 | grep -q 192.168.1.{i + 10}/24")
    wait_cluster(cp1, 2)
    for m in nodes.values():
        healthy(m)
    # Every node kept its data and its key.
    assert node_ids() == ids
    for i in (1, 2, 3):
        assert events(cp1, "vm", f"192.168.1.{i}") == kept
    write(cp1)

S3CTL = "anastroctl --anastroconfig /var/lib/operator/s3/client.toml"

with subtest("upgrade: every node moves to image version 2, leader last, and keeps it"):
    for version, port in (("2", 8082), ("3", 8083)):
        d = f"/var/lib/operator/release-{version}"
        s3.succeed(f"mkdir -p {d} && ln -s {RELEASES[version]}/* {d}/")
        s3.succeed(f"systemd-run --unit=release-{version} python3 -m http.server --directory {d} {port}")
        s3.wait_for_open_port(port)
    for m in nodes.values():
        m.succeed("grep -qE '^IMAGE_VERSION=\"?1\"?$' /etc/os-release")
    # Nodes take only releases an operator key signed.
    out = s3.fail(f"{S3CTL} cluster upgrade -n cp1 --url http://192.168.1.4:8082 --version 2 2>&1")
    assert "the release isn't signed" in out, out
    for version in ("2", "3"):
        out = s3.succeed(f"{S3CTL} cluster release sign /var/lib/operator/release-{version}")
        assert "signed /var/lib/operator/release-" in out, out
    before = leader(cp1)
    out = s3.succeed(f"{S3CTL} cluster upgrade --url http://192.168.1.4:8082 --version 2", timeout=3600)
    print(out)
    assert out.count("back up on version 2") == 3, out
    assert f"switched over from {before}" in out, out
    for m in nodes.values():
        reconnect(m)
        m.succeed("grep -qE '^IMAGE_VERSION=\"?2\"?$' /etc/os-release")
        # The store runs from the slot that was empty, through dm-verity.
        m.succeed("[ \"$(ls /sys/dev/block/$(mountpoint -d /usr)/slaves | sort | xargs)\" = 'vda4 vda5' ]")
        # Blessed: systemd-bless-boot dropped the boot counter from its name.
        m.succeed("test -e /efi/EFI/Linux/anastro_2.efi")
        m.wait_until_succeeds(
            "test \"$(jq -r '[.format,.version,.epoch,.generation,.uki_sha256] | @tsv'"
            " /var/lib/anastro-node/release-floor.json)\" = \"1\t2\t2\t1\t$(sha256sum"
            " /efi/EFI/Linux/anastro_2.efi | cut -d' ' -f1)\"",
            timeout=120,
        )
        m.succeed("[ \"$(stat -c '%U:%G:%a' /var/lib/anastro-node/release-floor.json)\" = root:root:600 ]")
        # Of epoch 2: once healthy, /var's key is sealed again for it, so
        # version 1's UKI no longer opens /var.
        m.wait_until_succeeds(
            "cryptsetup luksDump --dump-json-metadata /dev/disk/by-partlabel/var"
            " | jq -e '[.tokens[] | .tpm2_pubkey_ref] == [\"anastro-epoch-2\"]'",
            timeout=120,
        )
    wait_cluster(cp1, 2)
    for m in nodes.values():
        healthy(m)
    write(cp1)

with subtest("upgrade: a version that never gets healthy falls back on its own"):
    out = s3.fail(
        f"{S3CTL} cluster upgrade -n cp3 --url http://192.168.1.4:8083 --version 3 2>&1", timeout=3600
    )
    print(out)
    assert "rolled back to version 2" in out, out
    reconnect(cp3)
    cp3.succeed("grep -qE '^IMAGE_VERSION=\"?2\"?$' /etc/os-release")
    # Three tries spent, none left.
    cp3.succeed("ls /efi/EFI/Linux/ | grep -q 'anastro_3+0-3.efi'")
    wait_cluster(cp1, 2)
    healthy(cp3)
    write(cp1)


def etcd_members():
    out = cp1.succeed(anastroctl("operator", "both", "cluster etcd members"))
    print(out)
    return {l.split()[0]: l.split() for l in out.splitlines()[1:]}


with subtest("replace: a node with a new disk rejoins as a new etcd member and a new replica"):
    out = cp1.fail(anastroctl("operator", "both", "cluster etcd remove-member cp3") + " 2>&1")
    assert "cp3's etcd answers" in out, out
    old_id = etcd_members()["cp3"][1]
    # New hardware under cp3's name: an empty disk and another TPM.
    cp3.crash()
    (cp3.state_dir / "disk.qcow2").unlink()
    shutil.rmtree(cp3.state_dir / "tpm")
    cp3.start(allow_reboot=True)
    cp3.succeed("mkdir -p /var/lib/operator")
    # Sealed, and serving the node API to unseal it with.
    cp3.wait_until_succeeds(
        "journalctl -u anastro-machined | grep -A5 'sealed: waiting' | grep -q 'machined serving'", timeout=300
    )
    ids = node_ids()
    entries = ", ".join(
        f'{{ name = "{n}", node_id = "{ids[n]}", addrs = ["192.168.1.{i}:7444"] }}'
        for i, n in enumerate(nodes, start=1)
    )
    client = f'current = "u"\n[contexts.u]\nnodes = [{entries}]\n'
    cp1.succeed(f"printf %s {shlex.quote(client)} > /var/lib/operator/unseal/client.toml")
    operator = "anastroctl --anastroconfig /var/lib/operator/unseal/client.toml -C /var/lib/operator/repo"
    # Its seed config names no endpoints, so it waits for the operator, who
    # vouches for its new key with a config pinned to it. It then asks its
    # peers for its secrets (§8.4): no age identity needed.
    cp1.fail("journalctl -u anastro-machined | grep -q 'sent a sealed peer its secrets'")
    status, out = cp1.execute(f"{operator} apply -n cp3 2>&1")
    print(out)
    assert status == 0 and "stored: the node is sealed" in out, out
    cp3.wait_until_succeeds("journalctl -u anastro-machined | grep -q 'unsealed by a peer'", timeout=120)
    assert any(
        m.execute("journalctl -u anastro-machined | grep -q 'sent a sealed peer its secrets'")[0] == 0
        for m in (cp1, cp2)
    )
    cp3.wait_until_succeeds("systemctl is-active etcd.service", timeout=180)
    cp3.succeed("journalctl -u anastro-machined | grep -q 'replacing its member in the cluster'")
    wait_cluster(cp1, 2)
    healthy(cp3)
    make_client(cp1, "operator")
    cp1.succeed(anastroctl("operator", "both", "cluster config get -n cp3") + " | grep -qx 'max_connections = 250'")
    members = etcd_members()
    assert len(members) == 3 and members["cp3"][1] != old_id and members["cp3"][2] == "yes", members
    write(cp1)
    want = sql(cp1, "select count(*) from core.events where subject = 'vm'")
    cp1.wait_until_succeeds(
        f"[ \"$(PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro) psql postgres://anastro@192.168.1.3/anastro -tAc \"select count(*) from core.events where subject = 'vm'\")\" = {want} ]",
        timeout=60,
    )

with subtest("reset: a replica forgets its cluster, comes back by its ticket, and replicates again"):
    lead = leader(cp1)
    # Not cp1: the test's operator works from there.
    name, node = next((n, m) for n, m in nodes.items() if n not in (lead, "cp1"))
    old_id = node.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    old_member = etcd_members()[name][1]
    reset = anastroctl("operator", "both", f"node reset -n {name}")
    out = cp1.fail(f"{reset} 2>&1")
    assert "pass --yes" in out, out
    out = cp1.succeed(f"{reset} --yes")
    print(out)
    assert "erased its config, secrets, etcd and Postgres data; kept its key" in out, out
    assert f"comes back in maintenance mode as endpoint {old_id}" in out, out
    rebooted(node)
    # Its ANASTROCFG disk holds the config it was told to forget: ignored.
    node.wait_until_succeeds(
        "journalctl -b -u anastro-machined | grep -q 'not from an ANASTROCFG disk'", timeout=180
    )
    ticket = node.succeed(
        "journalctl -b -u anastro-machined -o cat | grep -oE '[0-9a-f]{64}@[^ \"]+' | head -1"
    ).strip()
    assert ticket.split("@")[0] == old_id, ticket
    for gone in (
        "/var/lib/anastro-node/config.json",
        "/var/lib/anastro-node/secrets",
        "/var/lib/anastro-node/postgres.json",
        "/var/lib/anastro/identities.json",
        "/var/lib/etcd/member",
        "/var/lib/patroni/pgdata",
    ):
        node.fail(f"test -e {gone}")
    node.fail("systemctl is-active patroni.service")
    # Without a config it has no address on the cluster's network (there's no
    # DHCP on it), so the operator works from the node itself, as on a fresh
    # machine's console.
    ids = node_ids()
    entries = ", ".join(
        f'{{ name = "{n}", node_id = "{ids[n]}", addrs = ["192.168.1.{i}:7444"] }}'
        for i, n in enumerate(nodes, start=1)
    )
    client = f'current = "r"\n[contexts.r]\nnodes = [{entries}]\n'
    node.succeed(f"mkdir -p /var/lib/operator/reset && printf %s {shlex.quote(client)} > /var/lib/operator/reset/client.toml")
    write_operator_key(node, "/var/lib/operator/reset/operator.key")
    node.succeed("rm -rf /var/lib/operator/repo && cp -rL /etc/anastro-repo /var/lib/operator/repo && chmod -R u+w /var/lib/operator/repo")
    current = cp1.succeed("cat /var/lib/operator/repo/anastro.toml")
    node.succeed(f"printf %s {shlex.quote(current)} > /var/lib/operator/repo/anastro.toml")
    here = "anastroctl --anastroconfig /var/lib/operator/reset/client.toml -C /var/lib/operator/repo"
    out = node.succeed(f"{here} apply -n {name} --maintenance {ticket}")
    print(out)
    assert f"{name}: adopted its config; starting its services" in out, out
    # The config pins its endpoint, so its peers send it its secrets (§8.4).
    node.wait_until_succeeds("journalctl -b -u anastro-machined | grep -q 'unsealed by a peer'", timeout=120)
    node.wait_until_succeeds("systemctl is-active etcd.service", timeout=180)
    node.succeed("journalctl -b -u anastro-machined | grep -q 'replacing its member in the cluster'")
    wait_cluster(cp1, 2)
    healthy(node)
    # The same endpoint: the operator's client file still reaches it.
    cp1.wait_until_succeeds(
        anastroctl("operator", "both", f"cluster config get -n {name}") + " | grep -qx 'max_connections = 250'", timeout=120
    )
    node.fail("test -e /var/lib/anastro-node/reset")
    members = etcd_members()
    assert len(members) == 3 and members[name][1] != old_member and members[name][2] == "yes", members
    write(cp1)
    want = sql(cp1, "select count(*) from core.events where subject = 'vm'")
    ip = f"192.168.1.{list(nodes).index(name) + 1}"
    cp1.wait_until_succeeds(
        f"[ \"$(PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro) psql postgres://anastro@{ip}/anastro -tAc \"select count(*) from core.events where subject = 'vm'\")\" = {want} ]",
        timeout=60,
    )

with subtest("lose everything: bootstrap --restore-from brings the cluster back from S3 onto new disks"):
    sql(cp1, "insert into core.events (type, subject, payload) values ('test', 'lost', '{}')")
    want = sql(cp1, "select count(*) from core.events where subject = 'vm'")
    primary = leader(cp1)
    segment = nodes[primary].succeed(
        "runuser -u patroni -- psql -h /run/patroni -U postgres -tAc 'select pg_walfile_name(pg_switch_wal())'"
    ).strip()
    s3.wait_until_succeeds(f"ls {root}/wal_005/ | grep -q {segment}", timeout=60)
    assert base_backups(cp1)
    # New hardware under every name: empty disks, other TPMs. They boot from
    # their seed configs (backups off), sealed.
    for m in nodes.values():
        m.crash()
    for m in nodes.values():
        (m.state_dir / "disk.qcow2").unlink()
        shutil.rmtree(m.state_dir / "tpm")
        m.start(allow_reboot=True)
    for m in nodes.values():
        m.wait_until_succeeds(
            "journalctl -u anastro-machined | grep -A5 'sealed: waiting' | grep -q 'machined serving'", timeout=300
        )
    # The operator has the config repo, secrets.age and its keys: here, on s3.
    ids = node_ids()
    entries = ", ".join(
        f'{{ name = "{n}", node_id = "{ids[n]}", addrs = ["192.168.1.{i}:7444"] }}'
        for i, n in enumerate(nodes, start=1)
    )
    client = f'current = "s"\n[contexts.s]\nnodes = [{entries}]\n'
    s3.succeed(f"printf %s {shlex.quote(client)} > /var/lib/operator/s3/client.toml")
    s3.succeed("cp -rL /etc/anastro-repo /var/lib/operator/lost && chmod -R u+w /var/lib/operator/lost")
    s3.succeed("sed -i '/^\\[backup\\]/,/^$/d' /var/lib/operator/lost/anastro.toml")
    s3.succeed(f"printf %s {shlex.quote(BACKUPS)} >> /var/lib/operator/lost/anastro.toml")
    boot = f"{S3CTL} --identity /etc/anastro-dev/age.key -C /var/lib/operator/lost cluster bootstrap"
    # A cluster restores from the store it backs up to.
    out = s3.fail(f"{boot} --restore-from elsewhere 2>&1")
    assert "anastro.toml has no [storage.elsewhere]" in out, out
    out = s3.succeed(f"{boot} --restore-from backups -n cp2", timeout=2400)
    print(out)
    assert out.count("stored: the node is sealed") == 3, out
    assert out.count("held: stopped apid and Patroni, set its database aside") == 3, out
    assert "cp2: restored base_" in out, out
    assert out.count("dropped its previous database, copies the restored database from the leader") == 2, out
    assert "cp2: base backup base_" in out, out
    assert out.rstrip().endswith("the cluster is back, from store backups"), out
    wait_cluster(cp1, 2)
    assert leader(cp1) == "cp2"
    for m in nodes.values():
        healthy(m)
    assert (events(cp1, "lost"), events(cp1, "vm")) == ("1", want)
    for i, n in enumerate(nodes, start=1):
        if n != "cp2":
            cp1.wait_until_succeeds(
                f"[ \"$(PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro) psql postgres://anastro@192.168.1.{i}/anastro -tAc \"select count(*) from core.events where subject = 'lost'\")\" = 1 ]",
                timeout=60,
            )
    # Base backups go on, and it's the store's database again.
    status = s3.succeed(f"{S3CTL} --as-operator cluster backup status -n cp2")
    print(status)
    assert "another database" not in status, status
    write(cp1)
    # Bootstrapping it again finds nothing to restore.
    out = s3.fail(f"{boot} --restore-from backups 2>&1", timeout=1200)
    assert "there's nothing to restore it from" in out, out


S3UP = f"{S3CTL} --as-operator cluster postgres upgrade"
IPS = {n: f"192.168.1.{i}" for i, n in enumerate(nodes, start=1)}
OTHER = "patronictl -c /run/anastro/patroni-other/patroni.yml list -f json"
# apid's migrations wait while an upgrade is under way.
migrations = "select coalesce(current_setting('anastro.migrations', true), '')"


def pg_major(m, host=None):
    return sql(m, "show server_version_num", host)[:2]


def other_leader(m):
    members = json.loads(m.succeed(OTHER))
    return next(x["Member"] for x in members if x["Role"] == "Leader")


def copied():
    s3.wait_until_succeeds(f"{S3UP} status | grep -qE 'tables copied: ([1-9][0-9]*)/\\1;'", timeout=300)
    # Green is HA before it takes writes: a Patroni cluster of its own on every node.
    cp1.wait_until_succeeds(f"{OTHER} | jq -e '[.[] | select(.State == \"streaming\")] | length == 2'", timeout=300)


# Requests through cp1's apid during a switch: a write (the operator's device
# approving a fresh probe key, over iroh) and a read (/healthz). Slower than
# single mode's: an HA switch restarts every Patroni.
HA_APID_CLIENT = """
mkdir -p /tmp/probe-keys
i=0
while true; do
  i=$((i + 1))
  start=$(date +%s.%N)
  key=$(anastroctl --anastroconfig /var/lib/operator/operator/both.toml --operator-key /tmp/probe-keys/$i.key cluster key operator)
  if timeout 60 anastroctl --anastroconfig /var/lib/operator/operator/both.toml account device approve "$key" --name probe >/dev/null 2>&1; then
    code=201
  else
    code=500
  fi
  awk -v c=$code -v s=$start -v e=$(date +%s.%N) 'BEGIN { printf "%s %.3f\\n", c, e - s }' >> /tmp/apid-writes
  curl -s -m 60 -o /dev/null -w '%{http_code} %{time_total}\\n' http://127.0.0.1:7443/healthz >> /tmp/apid-reads
  sleep 1
done
"""
ha_switches = 0


def through_apid(switch):
    """Run `switch` under requests through apid: they wait out the pause, none fails."""
    global ha_switches
    ha_switches += 1
    cp1.succeed(f"printf %s {shlex.quote(HA_APID_CLIENT)} > /tmp/apid-client.sh && rm -f /tmp/apid-writes /tmp/apid-reads")
    cp1.succeed(
        f"systemd-run --unit=apid-client-{ha_switches} -p Environment=PATH=/run/current-system/sw/bin sh /tmp/apid-client.sh"
    )
    # A few before the switch, so the count below doesn't hang on how long it takes.
    cp1.wait_until_succeeds("[ $(wc -l < /tmp/apid-writes) -ge 3 ]")
    out = switch()
    print(out)
    time.sleep(2)
    cp1.succeed(f"systemctl stop apid-client-{ha_switches}")
    for path, ok in (("/tmp/apid-writes", "201"), ("/tmp/apid-reads", "200")):
        results = [line.split() for line in cp1.succeed(f"cat {path}").splitlines()]
        results = [r for r in results if len(r) == 2]
        failed = [r for r in results if r[0] != ok]
        slowest = max((float(r[1]) for r in results), default=0.0)
        print(f"{path}: {len(results)} requests, {len(failed)} failed, slowest {slowest:.3f}s")
        assert len(results) > 3 and not failed, (path, len(results), failed)
    sql(cp1, "delete from auth.devices where name = 'probe'")
    return out


def cutover():
    out = through_apid(lambda: s3.succeed(f"{S3UP} cutover", timeout=900))
    assert "writes moved from Postgres 17 to 18" in out, out
    assert "'s Postgres 17 follows " in out, out
    wait_cluster(cp1, 2)
    for m in nodes.values():
        healthy(m)
    assert pg_major(cp1) == "18"
    return out


with subtest("postgres upgrade: the Patroni cluster moves from 17 to 18 online, rolls back, again, and finishes; no acknowledged write lost; failover on 18"):
    out = s3.succeed(f"{S3UP} plan --to 18")
    print(out)
    assert out.count("Postgres 17 -> 18: ready") == 3, out
    # Writes throughout, through the cluster's DSN; each one Postgres
    # acknowledged is recorded.
    writer = (
        "export PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro)\n"
        f"while true; do psql {shlex.quote(dsn)} -tAc "
        "\"insert into core.events (type, subject, payload) values ('test', 'writer', '{}') returning id\" "
        ">> /tmp/acked 2>/dev/null; sleep 0.1; done\n"
    )
    cp1.succeed(f"printf %s {shlex.quote(writer)} > /tmp/writer.sh && : > /tmp/acked")
    cp1.succeed("systemd-run --unit=writer -p Environment=PATH=/run/current-system/sw/bin sh /tmp/writer.sh")

    out = s3.succeed(f"{S3UP} start --to 18", timeout=1200)
    print(out)
    assert "cp1: Postgres 18 leads green (pg18-" in out, out
    assert out.count("joined green, copying from cp1") == 2, out
    assert "Postgres 18 follows 17" in out, out
    copied()
    for m in nodes.values():
        m.succeed("systemctl is-active patroni-other.service")
    assert sql(cp1, migrations) == "frozen"
    cutover()
    out = s3.succeed(f"{S3UP} status")
    assert "cut over: writes go to 18; 17 follows it for a rollback" in out, out
    for n in nodes:
        assert pg_major(cp1, IPS[n]) == "18", n
    # Blue follows green: a write on 18 reaches 17, on 5433.
    sql(cp1, "insert into core.events (type, subject, payload) values ('test', 'on18', '{}')")
    blue = IPS[other_leader(cp1)]
    cp1.wait_until_succeeds(
        f"[ \"$(PGPASSWORD=$(cat /run/anastro-secrets/postgres/anastro) psql postgres://anastro@{blue}:5433/anastro -tAc \"select count(*) from core.events where subject = 'on18'\")\" = 1 ]",
        timeout=60,
    )
    assert sql(cp1, "show server_version_num", f"{blue}:5433")[:2] == "17"
    # Green archives under its own prefix, from a base backup of its own.
    s3.wait_until_succeeds(
        "ls /var/lib/s3/anastro-backups/pg/c_local_ha/pg18-*/wal-g/basebackups_005/ | grep -q base_", timeout=300
    )

    out = through_apid(lambda: s3.succeed(f"{S3UP} rollback", timeout=900))
    assert "writes moved from Postgres 18 to 17" in out, out
    wait_cluster(cp1, 2)
    for m in nodes.values():
        healthy(m)
    s3.wait_until_succeeds(f"{S3UP} status | grep -q 'Postgres 17; no major upgrade under way'", timeout=60)
    assert pg_major(cp1) == "17"
    # What was written on 18 came back with it.
    assert events(cp1, "on18") == "1"
    assert sql(cp1, migrations) == ""
    for m in nodes.values():
        m.fail("systemctl is-active patroni-other.service")
        m.fail("ls -d /var/lib/patroni/pg18-*")
    write(cp1)

    # Again, under a prefix (and Patroni scope) of its own; then finished.
    out = s3.succeed(f"{S3UP} start --to 18", timeout=1200)
    print(out)
    copied()
    cutover()
    out = s3.succeed(f"{S3UP} finish", timeout=600)
    print(out)
    assert out.count("dropped the old major") == 3, out
    assert "Postgres 18; no major upgrade under way" in out, out
    assert sql(cp1, migrations) == ""
    for n, m in nodes.items():
        m.fail("systemctl is-active patroni-other.service")
        m.fail("test -e /var/lib/patroni/pgdata")
        assert pg_major(cp1, IPS[n]) == "18", n

    cp1.succeed("systemctl stop writer")
    acked = cp1.succeed("grep -xE '[0-9]+' /tmp/acked | sort -u").split()
    assert len(acked) > 100, len(acked)
    found = sql(cp1, f"select count(*) from core.events where id in ({','.join(acked)})")
    assert found == str(len(acked)), (found, len(acked))
    # Once the base backup the cutover left due is done.
    out = s3.wait_until_succeeds(f"{S3CTL} --as-operator cluster backup now", timeout=180)
    assert ": base backup base_" in out, out

    # Patroni fails over on 18 as it did on 17.
    old = leader(cp1)
    survivors = [m for n, m in nodes.items() if n != old]
    nodes[old].crash()
    wait_cluster(survivors[0], 1)
    assert leader(survivors[0]) != old
    for m in survivors:
        healthy(m)
    write(survivors[0])
    assert pg_major(survivors[0]) == "18"
    nodes[old].start(allow_reboot=True)
    wait_cluster(survivors[0], 2)
    healthy(nodes[old])
    assert pg_major(survivors[0], IPS[old]) == "18"
    nodes[old].fail("systemctl is-active patroni-other.service")
    assert sql(survivors[0], f"select count(*) from core.events where id in ({','.join(acked)})") == str(len(acked))
