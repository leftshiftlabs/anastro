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


def leader(m):
    members = json.loads(m.succeed("patronictl list -f json"))
    return next(x["Member"] for x in members if x["Role"] == "Leader")


def write(m):
    sql = "insert into core.events (type, subject, payload) values ('test', 'vm', '{}')"
    m.succeed(
        f"PGPASSWORD=$(cat /run/anastro-secrets/pg-anastro) psql {shlex.quote(dsn)} -c {shlex.quote(sql)}"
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
