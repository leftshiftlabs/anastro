import shlex

# The dev operator key (cluster.operator_keys in nix/clusters/*): publicly known, VMs only.
OPERATOR_KEY = "12120cf9a51739ba3610e8db086f453293ea695bcf8a4c50119d6e7a4ac1e8a6"
ctl = "anastroctl --anastroconfig /root/client.toml"


def max_connections():
    return node1.succeed("runuser -u anastro -- psql -d anastro -tAc 'show max_connections'").strip()


start_all()

with subtest("apid comes up on local Postgres"):
    node1.wait_for_unit("postgresql.service")
    node1.wait_for_unit("anastro-apid.service")
    node1.wait_until_succeeds(
        "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'", timeout=120
    )
    node1.succeed("anastroctl -C /etc/anastro validate")

with subtest("migrations applied"):
    node1.succeed("runuser -u anastro -- psql -d anastro -c 'select count(*) from core.events'")

with subtest("machined owns the node key; apid registers it"):
    node1.wait_for_unit("anastro-machined.service")
    node_id = node1.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    node1.wait_until_succeeds(
        f"runuser -u anastro -- psql -d anastro -tAc \"select name from auth.nodes where endpoint_id = '{node_id}'\" | grep -qx node1"
    )
    node1.wait_for_file("/var/lib/anastro/identities.json")

with subtest("config: a signed change restarts Postgres with it"):
    node_id = node1.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    client = f'current = "s"\n[contexts.s]\nnodes = [{{ name = "node1", node_id = "{node_id}", addrs = ["127.0.0.1:7444"] }}]\n'
    node1.succeed(f"printf %s {shlex.quote(client)} > /root/client.toml")
    raw = "".join(f"\\x{OPERATOR_KEY[i:i + 2]}" for i in range(0, 64, 2))
    node1.succeed(f"printf '{raw}' > /root/operator.key")
    device = node1.succeed(f"{ctl} device id").strip()
    node1.succeed(f"mkdir -p /var/lib/anastro-bootstrap && echo {device} > /var/lib/anastro-bootstrap/admin")
    node1.wait_until_succeeds(f"{ctl} whoami | grep -q cluster:admin", timeout=60)
    assert max_connections() == "200"
    node1.succeed("cp -rL /etc/anastro /root/repo && chmod -R u+w /root/repo")
    node1.succeed("sed -i 's/^mode = \"single\"/mode = \"single\"\\nmax_connections = 250/' /root/repo/anastro.toml")
    out = node1.succeed(f"{ctl} -C /root/repo apply")
    print(out)
    assert "restarted postgresql.service" in out, out
    assert max_connections() == "250"

with subtest("survives a restart"):
    node1.shutdown()
    node1.start()
    node1.wait_until_succeeds(
        "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'", timeout=120
    )
    assert max_connections() == "250"
    node1.wait_until_succeeds(f"{ctl} config get -n node1 | grep -qx 'max_connections = 250'", timeout=60)
