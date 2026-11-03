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


ENROLLED = "/var/lib/anastro-enrolled/endpoints"


def node_ids():
    ids = {}
    for name, node in nodes.items():
        node.wait_for_file("/var/lib/anastro/iroh.id")
        ids[name] = node.succeed("cat /var/lib/anastro/iroh.id").strip()
    return ids


def make_client(m, who):
    """Client files for one device key in /root/<who>: both.toml (relay + direct
    address hints) and relay.toml (relay only). Returns the device's endpoint ID."""
    ids = node_ids()
    for variant, direct in (("both", True), ("relay", False)):
        entries = []
        for i, n in enumerate(nodes, start=1):
            e = f'name = "{n}", node_id = "{ids[n]}", relay = "http://192.168.1.{i}:3340"'
            if direct:
                e += f', addrs = ["192.168.1.{i}:7444"]'
            entries.append("{ " + e + " }")
        text = 'current = "ha"\n[contexts.ha]\nnodes = [' + ", ".join(entries) + "]\n"
        m.succeed(f"mkdir -p /root/{who} && printf %s {shlex.quote(text)} > /root/{who}/{variant}.toml")
    return m.succeed(f"anastroctl --anastroconfig /root/{who}/both.toml device id").strip()


def ctl(who, variant, node=None):
    target = f" -n {node}" if node else ""
    return f"anastroctl --anastroconfig /root/{who}/{variant}.toml health{target}"


def reachable(m, who, variant, node):
    status, out = m.execute(ctl(who, variant, node))
    print(out)
    return status == 0


def enroll(ids, on=None):
    text = "".join(f"{i}\n" for i in ids)
    for node in on or nodes.values():
        node.succeed(f"printf %s {shlex.quote(text)} > {ENROLLED}.tmp && mv {ENROLLED}.tmp {ENROLLED}")


def block_direct_udp(m):
    m.succeed(
        "nft add table inet test_block; "
        "nft add chain inet test_block input '{ type filter hook input priority -10; }'; "
        "nft add rule inet test_block input ip saddr 192.168.1.0/24 meta l4proto udp drop"
    )


start_all()

with subtest("bootstrap: etcd quorum, Patroni leader + 2 streaming replicas, apid on every node"):
    for m in nodes.values():
        m.wait_for_unit("etcd.service")
    wait_cluster(cp1, 2)
    for m in nodes.values():
        healthy(m)
    write(cp1)
    cp1.succeed("anastroctl -C /etc/anastro validate")

with subtest("iroh: nothing gets in until enrolled, and strangers never do"):
    ids = node_ids()
    operator = make_client(cp1, "operator")
    make_client(cp1, "stranger")
    assert not reachable(cp1, "operator", "both", "cp2")
    everyone = list(ids.values()) + [operator]
    enroll(everyone)
    cp1.wait_until_succeeds(ctl("operator", "both"), timeout=60)
    assert not reachable(cp1, "stranger", "both", "cp2")

with subtest("iroh: with direct UDP blocked, every node is reachable through its own relay"):
    for m in nodes.values():
        block_direct_udp(m)
    cp1.wait_until_succeeds(ctl("operator", "relay"), timeout=60)
    assert not reachable(cp1, "stranger", "relay", "cp2")

with subtest("iroh: a node's relay shares its fate; revocation drops the peer"):
    cp3.succeed("systemctl stop anastro-relay")
    assert not reachable(cp1, "operator", "relay", "cp3")
    cp3.succeed("systemctl start anastro-relay")
    cp1.wait_until_succeeds(ctl("operator", "relay", "cp3"), timeout=60)

    enroll(ids.values(), on=[cp2])
    cp1.wait_until_fails(ctl("operator", "relay", "cp2"), timeout=60)
    assert reachable(cp1, "operator", "relay", "cp1")
    enroll(everyone, on=[cp2])
    cp1.wait_until_succeeds(ctl("operator", "relay", "cp2"), timeout=60)
    for m in nodes.values():
        m.succeed("nft delete table inet test_block")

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
