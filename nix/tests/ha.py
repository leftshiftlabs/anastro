import json
import shlex

nodes = {"cp1": cp1, "cp2": cp2, "cp3": cp3}
dsn = "postgres://anastro@192.168.1.1,192.168.1.2,192.168.1.3/anastro?target_session_attrs=read-write"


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
        f"PGPASSWORD=$(cat /run/anastro-secrets/pg-anastro) psql {shlex.quote(dsn)} -c {shlex.quote(sql)}"
    )


def node_ids():
    ids = {}
    for name, node in nodes.items():
        node.wait_for_file("/var/lib/anastro-node/iroh.id")
        ids[name] = node.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    return ids


def make_client(m, who):
    """Client files for one device key in /root/<who>: both.toml (relay + direct
    address hints) and relay.toml (relay only). Login goes to this node's own apid
    over loopback HTTP. Returns the device's endpoint ID."""
    ids = node_ids()
    for variant, direct in (("both", True), ("relay", False)):
        entries = []
        for i, n in enumerate(nodes, start=1):
            e = f'name = "{n}", node_id = "{ids[n]}", relay = "http://192.168.1.{i}:3340"'
            if direct:
                e += f', addrs = ["192.168.1.{i}:7444"]'
            entries.append("{ " + e + " }")
        text = (
            'current = "ha"\n[contexts.ha]\nhttps_api = "http://127.0.0.1:7443"\n'
            + "nodes = ["
            + ", ".join(entries)
            + "]\n"
        )
        m.succeed(f"mkdir -p /root/{who} && printf %s {shlex.quote(text)} > /root/{who}/{variant}.toml")
    return m.succeed(f"anastroctl --anastroconfig /root/{who}/both.toml device id").strip()


def anastroctl(who, variant, args):
    return f"anastroctl --anastroconfig /root/{who}/{variant}.toml {args}"


def ctl(who, variant, node=None):
    target = f" -n {node}" if node else ""
    return anastroctl(who, variant, f"health{target}")


def reachable(m, who, variant, node):
    status, out = m.execute(ctl(who, variant, node))
    print(out)
    return status == 0


def login(m, who, approver):
    """`anastroctl login` as <who> in the background, approved by <approver>."""
    out = f"/root/{who}/login.out"
    m.succeed(
        f"systemd-run --unit=login-{who} -p StandardOutput=file:{out} -p StandardError=file:{out} "
        + anastroctl(who, "relay", f"login --name {who}")
    )
    code = m.wait_until_succeeds(
        f"grep -o 'approve [0-9A-Z]\\{{3\\}}-[0-9A-Z]\\{{3\\}}' {out} | cut -d' ' -f2", timeout=60
    ).strip()
    m.succeed(anastroctl(approver, "relay", f"devices approve {code.lower()}"))
    m.wait_until_succeeds(f"grep -q 'Approved.' {out}", timeout=30)


def sync_standby(m):
    members = json.loads(m.succeed("patronictl list -f json"))
    return next(x["Member"] for x in members if x["Role"] == "Sync Standby")


def block_direct_udp(m):
    m.succeed(
        "nft add table inet test_block; "
        "nft add chain inet test_block input '{ type filter hook input priority -10; }'; "
        "nft add rule inet test_block input ip saddr 192.168.1.0/24 meta l4proto udp drop"
    )


# The dev operator key (cluster.operator_keys in nix/clusters/*): publicly known, VMs only.
OPERATOR_KEY = "12120cf9a51739ba3610e8db086f453293ea695bcf8a4c50119d6e7a4ac1e8a6"


def write_operator_key(m, path):
    raw = "".join(f"\\x{OPERATOR_KEY[i:i + 2]}" for i in range(0, 64, 2))
    m.succeed(f"printf '{raw}' > {path} && chmod 600 {path}")


def show_max_connections(m, ip):
    return m.succeed(
        f"PGPASSWORD=$(cat /run/anastro-secrets/pg-anastro) psql 'postgres://anastro@{ip}/anastro' -tAc 'show max_connections'"
    ).strip()


start_all()

with subtest("bootstrap: etcd quorum, Patroni leader + 2 streaming replicas, apid on every node"):
    for m in nodes.values():
        m.wait_for_unit("etcd.service")
    wait_cluster(cp1, 2)
    for m in nodes.values():
        healthy(m)
    write(cp1)
    cp1.succeed("anastroctl -C /etc/anastro validate")

with subtest("iroh: nothing gets in until enrolled; the bootstrap device becomes admin"):
    operator = make_client(cp1, "operator")
    make_client(cp1, "stranger")
    make_client(cp1, "phone")
    assert not reachable(cp1, "operator", "both", "cp2")
    cp1.succeed(f"mkdir -p /var/lib/anastro-bootstrap && echo {operator} > /var/lib/anastro-bootstrap/admin")
    cp1.wait_until_succeeds(ctl("operator", "both"), timeout=60)
    me = cp1.succeed(anastroctl("operator", "both", "whoami"))
    assert "admin (cluster:admin)" in me, me
    listed = cp1.succeed(anastroctl("operator", "both", "nodes"))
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
    cp1.succeed(anastroctl("operator", "relay", "devices revoke phone"))
    for node in nodes:
        cp1.wait_until_fails(ctl("phone", "relay", node), timeout=30)
    cp1.succeed(ctl("operator", "relay"))
    for m in nodes.values():
        m.succeed("nft delete table inet test_block")

with subtest("node API: services, logs and restart work with apid down"):
    out = cp1.succeed(anastroctl("operator", "both", "version"))
    for name in nodes:
        assert f"{name} " in out, out
    out = cp1.succeed(anastroctl("operator", "both", "services -n cp2"))
    for service in ("apid", "postgres", "etcd", "relay"):
        assert f" {service} " in out, out
    cp2.succeed("systemctl stop anastro-apid")
    out = cp1.fail(anastroctl("operator", "both", "services -n cp2"))
    assert "inactive/dead" in out, out
    cp1.fail(ctl("operator", "both", "cp2"))
    cp1.succeed(anastroctl("operator", "both", "restart apid -n cp2"))
    cp1.wait_until_succeeds(anastroctl("operator", "both", "services -n cp2"), timeout=30)
    logs = cp1.succeed(anastroctl("operator", "both", "logs apid -n cp2 --lines 200"))
    assert "serving anastro/api/1 streams from machined" in logs, logs
    out = cp1.fail(anastroctl("stranger", "both", "version -n cp2") + " 2>&1")
    assert "run `anastroctl login`" in out, out

with subtest("node API: a planned switchover moves the primary without losing writes"):
    old, target = leader(cp1), sync_standby(cp1)
    # Patroni's unsafe endpoints need machined's credentials; reads don't.
    for creds in ("", "-u anastro:wrong "):
        code = cp1.succeed(
            f"curl -s -o /dev/null -w '%{{http_code}}' {creds}-X POST -d '{{\"leader\": \"{old}\"}}' http://192.168.1.2:8008/switchover"
        )
        assert code == "401", code
    cp1.succeed("curl -sf http://192.168.1.2:8008/cluster")
    status = cp1.succeed(anastroctl("operator", "both", "postgres status"))
    assert old in status and "leader" in status, status
    out = cp1.succeed(anastroctl("operator", "both", f"postgres switchover --to {target}"))
    assert f"switched over from {old} to {target}" in out, out
    wait_cluster(cp1, 2)
    assert leader(cp1) == target
    for m in nodes.values():
        healthy(m)
    write(cp1)

with subtest("config: a signed restart-mode change rolls through every node, leader last"):
    write_operator_key(cp1, "/root/operator/operator.key")
    cp1.succeed("cp -rL /etc/anastro /root/repo && chmod -R u+w /root/repo")
    cp1.succeed("sed -i 's/^max_connections = 200/max_connections = 250/' /root/repo/anastro.toml")
    # A key the nodes don't trust gets nowhere.
    cp1.succeed(anastroctl("operator", "both", "--operator-key /root/rogue.key operator-key id"))
    out = cp1.fail(anastroctl("operator", "both", "-C /root/repo --operator-key /root/rogue.key apply") + " 2>&1")
    assert "isn't one of this node's operator keys" in out, out
    out = cp1.succeed(anastroctl("operator", "both", "-C /root/repo apply --dry-run"))
    for name in nodes:
        assert f"{name}:" in out, out
    assert out.count("postgres.max_connections  restart    200 -> 250") == 3, out
    old = leader(cp1)
    out = cp1.succeed(anastroctl("operator", "both", "-C /root/repo apply"))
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
    cp1.wait_until_succeeds(anastroctl("operator", "both", "config get -n cp2"), timeout=30)
    got = cp1.succeed(anastroctl("operator", "both", "config get -n cp2"))
    assert "max_connections = 250" in got, got
    out = cp1.succeed(anastroctl("operator", "both", "-C /root/repo apply --dry-run"))
    assert out.count("no changes") == 3, out
    # Some fields can't change on a running cluster; nothing is applied anywhere.
    cp1.succeed("sed -i 's/^id *= .*/id = \"c_other\"/' /root/repo/anastro.toml")
    cp1.succeed("sed -i 's/^max_connections = 250/max_connections = 300/' /root/repo/anastro.toml")
    out = cp1.fail(anastroctl("operator", "both", "-C /root/repo apply"))
    assert "refused: can't change on a running cluster: cluster.id" in out, out
    assert show_max_connections(cp1, "192.168.1.1") == "250"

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
    nodes[old].start()
    wait_cluster(survivors[0], 2)
    healthy(nodes[old])
    # Disks survive the crash, so cp1 still has the operator's client files.
    cp1.wait_until_succeeds(ctl("operator", "both"), timeout=60)
