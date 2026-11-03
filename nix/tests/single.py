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

with subtest("survives a restart"):
    node1.shutdown()
    node1.start()
    node1.wait_until_succeeds(
        "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'", timeout=120
    )
