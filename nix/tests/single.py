import base64
import json
import re
import shlex
import time

ctl = "anastroctl --anastroconfig /var/lib/operator/client.toml --identity /etc/anastro-dev/age.key"


BACKUPS = """
[backup]
enabled = true
store   = "backups"

[backup.policy]
base_backup    = "daily 03:15"
retain_full    = 2
pitr_window    = "7d"
encryption_key = "secret:backup/encryption_key"
"""


OBSERVABILITY = """
[observability]
otlp_endpoint = "http://192.168.1.2:4318"
otlp_headers  = { authorization = "secret:observability/otlp_token" }
"""

# What the collector on `otel` got (nix/tests/default.nix), one export per line.
OTEL = "/var/lib/opentelemetry-collector"


def otel_attrs(o):
    return {a["key"]: a["value"].get("stringValue") for a in o.get("attributes", [])}


def otel_metric(name, **attrs):
    """The newest point of metric `name` with `attrs`: (resource attributes, value)."""
    found = (None, None)
    for line in otel.succeed(f"cat {OTEL}/metrics.json 2>/dev/null || true").splitlines():
        for rm in json.loads(line)["resourceMetrics"]:
            for sm in rm["scopeMetrics"]:
                for m in sm["metrics"]:
                    if m["name"] != name:
                        continue
                    for p in (m.get("gauge") or m.get("sum"))["dataPoints"]:
                        if all(otel_attrs(p).get(k) == v for k, v in attrs.items()):
                            found = (otel_attrs(rm["resource"]), p["asInt"])
    return found


def otel_alerts():
    """Each alert record: (event, alert name)."""
    out = otel.succeed(f"cat {OTEL}/logs.json 2>/dev/null || true")
    return [
        (r["eventName"], otel_attrs(r)["alert.name"])
        for line in out.splitlines()
        for rl in json.loads(line)["resourceLogs"]
        for sl in rl["scopeLogs"]
        for r in sl["logRecords"]
    ]


def otel_wait(check, timeout=120):
    """Until `check()` holds for what the collector has: a round is 30 s."""
    deadline = time.monotonic() + timeout
    while not check():
        assert time.monotonic() < deadline, "timed out waiting for the collector"
        time.sleep(5)


def psql(sql, db="postgres"):
    return node1.succeed(f"runuser -u postgres -- psql -d {db} -tAc {shlex.quote(sql)}").strip()


def base_backups():
    out = node1.succeed(f"{ctl} cluster backup status")
    print(out)
    return [line.split()[0] for line in out.splitlines() if line.startswith("base_")]


def max_connections():
    return node1.succeed("runuser -u anastro -- psql -d anastro -tAc 'show max_connections'").strip()


def operator_files():
    # The root filesystem is a tmpfs: the test's operator keeps its files on /var.
    node1.succeed("mkdir -p /var/lib/operator")
    raw = "".join(f"\\x{OPERATOR_KEY[i:i + 2]}" for i in range(0, 64, 2))
    node1.succeed(f"printf '{raw}' > /var/lib/operator/operator.key")
    node1.succeed(f"{ctl} --operator-key /var/lib/operator/stranger.key cluster key operator")


# The partitions under /dev/mapper/usr: the store and its hash tree.
STORE_PARTS = "ls /sys/dev/block/$(mountpoint -d /usr)/slaves"

# Booted from the installer, with an empty disk (vda) to install to.
node1.start(allow_reboot=True)
otel.start()
operator_files()

with subtest("maintenance mode: no config, so only the maintenance API runs"):
    node1.wait_until_succeeds("journalctl -u anastro-machined | grep -q 'maintenance mode'", timeout=120)
    ticket = node1.succeed(
        "journalctl -u anastro-machined -o cat | grep -oE '[0-9a-f]{64}@[^ \"]+' | head -1"
    ).strip()
    node_id = ticket.split("@")[0]
    assert node_id == node1.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    node1.fail("systemctl is-active postgresql.service")
    # Nor its address: machined configures the network from the config.
    node1.fail("ip -4 addr show eth1 | grep -q 192.168.1.1/24")
    # The store runs from the installer's own disk, through dm-verity.
    node1.succeed(f"{STORE_PARTS} | grep -q vdb")
    info = node1.succeed(f"{ctl} node inspect {ticket}")
    print(info)
    assert node_id in info and "eth1" in info and "vda" in info and "installer:" in info, info

with subtest("maintenance mode: takes a first config that vouches for itself"):
    out = node1.fail(
        f"{ctl} -C /etc/anastro-repo --operator-key /var/lib/operator/stranger.key cluster apply -n node1 --maintenance {ticket} 2>&1"
    )
    assert "isn't one of" in out, out
    # Not onto the installer's own disk; the node keeps no config then.
    node1.succeed("cp -rL /etc/anastro-repo /tmp/bad && chmod -R u+w /tmp/bad")
    node1.succeed("sed -i 's|^install_disk = .*|install_disk = \"/dev/vdb\"|' /tmp/bad/nodes/node1.toml")
    out = node1.fail(f"{ctl} -C /tmp/bad cluster apply -n node1 --maintenance {ticket} 2>&1")
    assert "/dev/vdb is the installer's own disk" in out, out
    out = node1.succeed(f"{ctl} -C /etc/anastro-repo cluster apply -n node1 --maintenance {ticket}")
    print(out)
    assert "node1: adopted its config; installed to /dev/vda, rebooting into it" in out and node_id in out, out

with subtest("installing: the node boots from the disk it installed to, as the node it was"):
    node1.wait_for_console_text("reboot: Restarting system")
    reconnect(node1)
    # Slot A: the hash partition and the store, checked by dm-verity.
    node1.succeed(f"[ \"$({STORE_PARTS} | sort | xargs)\" = 'vda2 vda3' ]")
    node1.succeed("grep -q '^CRYPT-VERITY-' /sys/dev/block/$(mountpoint -d /usr)/dm/uuid")
    # /var: encrypted, its key sealed by the TPM alone.
    node1.succeed("[ \"$(ls /sys/dev/block/$(mountpoint -d /var)/slaves)\" = vda6 ]")
    node1.succeed("grep -q '^CRYPT-LUKS2-' /sys/dev/block/$(mountpoint -d /var)/dm/uuid")
    node1.succeed("[ \"$(systemd-cryptenroll /dev/vda6 | awk 'NR > 1 { print $2 }' | xargs)\" = tpm2 ]")
    node1.succeed("test -x /usr/bin/env")
    assert node_id == node1.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    node1.fail("journalctl -b -u anastro-machined | grep -q 'maintenance mode'")
    # Slot B waits for the first upgrade; systemd-boot is first in line.
    node1.succeed("[ \"$(lsblk -no PARTLABEL /dev/vda4 /dev/vda5 | xargs)\" = '_empty _empty' ]")
    node1.succeed("bootctl list --no-pager | grep -q anastro_1")
    node1.succeed("bootctl status --no-pager 2>&1 | grep -q 'Linux Boot Manager'")
    # Signed: systemd-boot enrolled the image's keys from the installer, and
    # the installed disk's systemd-boot and UKI boot with Secure Boot on.
    node1.succeed("bootctl status --no-pager 2>&1 | grep -q 'Secure Boot: enabled (user)'")
    operator_files()

with subtest("apid comes up on local Postgres"):
    node1.wait_until_succeeds("systemctl is-active postgresql.service", timeout=120)
    node1.wait_until_succeeds("systemctl is-active anastro-apid.service", timeout=120)
    node1.wait_until_succeeds(
        "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'", timeout=120
    )
    node1.succeed("anastroctl -C /etc/anastro-repo cluster validate")

with subtest("migrations applied"):
    node1.succeed("runuser -u anastro -- psql -d anastro -c 'select count(*) from core.events'")

with subtest("machined owns the node key; apid registers it"):
    # The image carries no config: the installer took it over the maintenance
    # API and wrote it to /var.
    node1.succeed("jq -e '.config | contains(\"node1\")' /var/lib/anastro-node/config.json")
    node1.succeed("ip -4 addr show eth1 | grep -q 192.168.1.1/24")
    node1.succeed("grep -q MACAddress=52:54:00:12:01:01 /run/systemd/network/10-anastro-0.network")
    # /etc/anastro holds only the guest image machines boot (§14.2).
    node1.succeed("[ \"$(ls /etc/anastro)\" = guest-base ]")
    node1.wait_until_succeeds(
        f"runuser -u anastro -- psql -d anastro -tAc \"select name from auth.nodes where endpoint_id = '{node_id}'\" | grep -qx node1"
    )
    node1.wait_for_file("/var/lib/anastro/identities.json")

with subtest("operator keys reach the node API before anyone has logged in"):
    client = f'current = "s"\n[contexts.s]\nnodes = [{{ name = "node1", node_id = "{node_id}", addrs = ["127.0.0.1:7444"] }}]\n'
    node1.succeed(f"printf %s {shlex.quote(client)} > /var/lib/operator/client.toml")
    out = node1.fail(f"{ctl} cluster config get -n node1 2>&1")
    assert "doesn't know this device" in out, out
    node1.succeed(f"{ctl} --as-operator cluster config get -n node1 | grep -q 'name = \"node1\"'")
    out = node1.fail(f"{ctl} --operator-key /var/lib/operator/stranger.key --as-operator cluster config get -n node1 2>&1")
    assert "doesn't trust this operator key" in out, out

with subtest("config: a signed change restarts Postgres with it"):
    device = node1.succeed(f"{ctl} account device id").strip()
    node1.succeed(f"mkdir -p /var/lib/anastro-bootstrap && echo {device} > /var/lib/anastro-bootstrap/admin")
    node1.wait_until_succeeds(f"{ctl} whoami | grep -q cluster:admin", timeout=60)
    assert max_connections() == "200"
    node1.succeed("cp -rL /etc/anastro-repo /var/lib/operator/repo && chmod -R u+w /var/lib/operator/repo")
    node1.succeed("sed -i 's/^mode = \"single\"/mode = \"single\"\\nmax_connections = 250/' /var/lib/operator/repo/anastro.toml")
    out = node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster apply")
    print(out)
    assert "restarted postgresql.service" in out, out
    assert max_connections() == "250"

with subtest("web UI: built into anastrod, client routes get index.html; anastroctl ui signs a browser in as the device"):
    index = node1.succeed("curl -sf -D /tmp/ui-headers http://127.0.0.1:7443/")
    assert '<div id="root"></div>' in index, index
    headers = node1.succeed("cat /tmp/ui-headers").lower()
    assert "content-type: text/html; charset=utf-8" in headers, headers
    assert "cache-control: no-cache" in headers, headers
    assert node1.succeed("curl -sf http://127.0.0.1:7443/projects/p/threads/t") == index
    m = re.search(r'src="(/assets/[^"]+\.js)"', index)
    assert m, index
    asset = m.group(1)
    headers = node1.succeed(f"curl -sf -o /dev/null -D - http://127.0.0.1:7443{asset}").lower()
    assert "content-type: text/javascript" in headers and "immutable" in headers, headers
    node1.succeed("[ \"$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:7443/assets/missing.js)\" = 404 ]")

    node1.succeed(
        f"systemd-run --unit=anastroctl-ui -p Environment=PATH=/run/current-system/sw/bin {ctl} ui --no-open"
    )
    node1.wait_until_succeeds("journalctl -u anastroctl-ui | grep -q 'sign in (once) with'", timeout=60)
    journal = node1.succeed("journalctl -u anastroctl-ui")
    m = re.search(r"sign in \(once\) with (\S+)", journal)
    assert m, journal
    link = m.group(1)
    ui = link.split("/.anastroctl/sign-in", 1)[0]
    node1.fail(f"curl -sf {ui}/v1/auth/whoami")
    node1.succeed(f"curl -sf -c /tmp/ui-jar -o /dev/null '{link}'")
    me = json.loads(node1.succeed(f"curl -sf -b /tmp/ui-jar {ui}/v1/auth/whoami"))
    assert me["kind"] == "user" and me["device"] == device and me["cluster_role"] == "cluster:admin", me
    assert node1.succeed(f"curl -sf -b /tmp/ui-jar {ui}/machines") == index
    # Passkeys take localhost, which the proxy passes on, as the relying party.
    reg = json.loads(node1.succeed(f"curl -sf -b /tmp/ui-jar -X POST {ui}/v1/auth/passkeys/registrations"))
    assert reg["options"]["publicKey"]["rp"]["id"] == "localhost", reg
    node1.fail(f"curl -sf '{link}'")
    node1.fail(f"curl -sf -b /tmp/ui-jar -H 'Origin: http://localhost:3000' {ui}/v1/auth/whoami")
    node1.fail(f"curl -sf -b /tmp/ui-jar -H 'Host: rebound.example' {ui}/v1/auth/whoami")
    node1.succeed("systemctl stop anastroctl-ui")

with subtest("alerts: a node without backups says so; turning them on clears it"):
    node1.wait_until_succeeds(f"{ctl} node status | grep -q '^  alert BackupsDisabled: backups are off'", timeout=90)
    # Recorded once Postgres takes it, the round after if not this one.
    node1.wait_until_succeeds(
        "[ \"$(runuser -u postgres -- psql -d anastro -tAc \"select count(*) from core.events where type = 'alert.raised' and subject = 'alert:BackupsDisabled'\")\" = 1 ]",
        timeout=90,
    )

with subtest("otlp: a live config change exports metrics and alerts, with a header from a secret"):
    otel.wait_for_open_port(4318)
    node1.succeed(
        f"printf %s 'Bearer otlp-test-token' | {ctl} -C /var/lib/operator/repo cluster bundle set observability/otlp_token"
    )
    node1.succeed(f"printf %s {shlex.quote(OBSERVABILITY)} >> /var/lib/operator/repo/anastro.toml")
    out = node1.fail(f"{ctl} -C /var/lib/operator/repo cluster apply 2>&1")
    assert "needs secrets this node doesn't have: observability/otlp_token" in out, out
    node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster unseal")
    out = node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster apply")
    print(out)
    assert "OTLP: metrics to http://192.168.1.2:4318/v1/metrics every 30 s" in out, out
    otel_wait(lambda: otel_metric("anastro.alert.active", alert="BackupsDisabled")[1] == "1")
    res, _ = otel_metric("anastro.alert.active", alert="BackupsDisabled")
    print(res)
    assert res["service.name"] == "anastro-machined" and res["anastro.node.name"] == "node1", res
    assert res["anastro.cluster.id"] == "c_local_single", res
    assert res["test.authorization"] == "Bearer otlp-test-token", res
    assert otel_metric("anastro.alert.active", alert="WalArchiveStalled")[1] == "0"
    assert otel_metric("anastro.node.healthy")[1] in ("0", "1")
    assert otel_metric("anastro.node.sealed")[1] == "0"
    assert otel_metric("anastro.postgres.primary")[1] == "1"
    # Postgres's own, from its statistics views, labeled with its role.
    otel_wait(lambda: otel_metric("anastro.postgres.commits", database="anastro", role="primary")[1] is not None)
    assert int(otel_metric("anastro.postgres.commits", database="anastro", role="primary")[1]) > 0
    assert int(otel_metric("anastro.postgres.database_size_bytes", database="anastro", role="primary")[1]) > 0
    assert otel_metric("anastro.postgres.max_connections")[1] == "250"
    assert int(otel_metric("anastro.postgres.xid_headroom")[1]) > 2_000_000_000
    assert int(otel_metric("anastro.postgres.wal_bytes")[1]) > 0
    assert otel_metric("anastro.postgres.replica_lag_bytes") == (None, None)
    # Raised before the export was on, so not a record. keyd and secretd,
    # which this unseal gave their keys, may have cleared theirs since.
    assert [
        a for a in otel_alerts() if a[1] not in ("KeyProviderUnavailable", "SecretStoreUnavailable")
    ] == [], otel_alerts()
    # A collector that's down is logged once, and again once it's back.
    otel.succeed("systemctl stop opentelemetry-collector")
    node1.wait_until_succeeds("journalctl -u anastro-machined | grep -q 'OTLP export failed'", timeout=60)
    node1.succeed("sleep 35")
    assert node1.succeed("journalctl -u anastro-machined | grep -c 'OTLP export failed'").strip() == "1"
    otel.succeed("systemctl start opentelemetry-collector")
    node1.wait_until_succeeds("journalctl -u anastro-machined | grep -q 'OTLP export works again'", timeout=60)

with subtest("secret store: secretd holds the KEK; admins set, reveal and rotate through apid"):
    node1.wait_until_succeeds("systemctl is-active anastro-secretd.service", timeout=60)
    node1.succeed(f"printf %s s3cr3t-value | {ctl} cluster secret set app/token --consumer apid")
    assert node1.succeed(f"{ctl} cluster secret get app/token --reveal").strip() == "s3cr3t-value"
    out = node1.succeed(f"{ctl} cluster secret rotate app/token")
    assert out.startswith("app/token  v2 "), out
    assert len(node1.succeed(f"{ctl} cluster secret get app/token --reveal").strip()) == 64
    assert "consumers: apid" in node1.succeed(f"{ctl} cluster secret list")
    # Postgres holds ciphertext; the events name who, never the value.
    psql_anastro = "runuser -u anastro -- psql -d anastro -tAc"
    rows = node1.succeed(f"{psql_anastro} \"select encode(ciphertext, 'escape') from secrets.secrets\"")
    assert "s3cr3t" not in rows, rows
    events = node1.succeed(f"{psql_anastro} \"select type, payload from core.events where type like 'secret.%' order by id\"")
    print(events)
    assert "secret.set" in events and "secret.revealed" in events and "s3cr3t" not in events, events
    # The KEK is secretd's credential alone: not apid's user's, nor a file under /run/anastro.
    node1.succeed("test -s /run/credentials/anastro-secretd.service/kek")
    node1.fail("runuser -u anastro -- cat /run/credentials/anastro-secretd.service/kek")
    node1.fail("runuser -u anastro -- cat /run/anastro-secrets/secrets/kek")
    node1.fail("grep -rq \"$(cat /run/anastro-secrets/secrets/kek)\" /run/anastro")

with subtest("secret store: a KEK rekey re-wraps every data key, then drops the old KEK"):
    kek_ids = f"{psql_anastro} \"select distinct encode(kek_id, 'hex') from secrets.secrets\""
    before = node1.succeed(kek_ids).strip()
    value = node1.succeed(f"{ctl} cluster secret get app/token --reveal").strip()
    out = node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster bundle rekey --kek")
    print(out)
    assert "is gone from secrets.age and node1" in out, out
    after = node1.succeed(kek_ids).strip()
    assert after != before and len(after.split()) == 1, (before, after)
    assert node1.succeed(f"{ctl} cluster secret get app/token --reveal").strip() == value
    node1.fail("test -e /run/anastro-secrets/secrets/kek_previous")
    node1.fail("ls /var/lib/anastro-node/secrets | grep -q kek_previous")
    node1.wait_until_succeeds(
        "! grep -q previous-kek /run/systemd/system/anastro-secretd.service.d/50-anastro.conf", timeout=60
    )
    node1.wait_until_succeeds("systemctl is-active anastro-secretd.service", timeout=60)
    bundle = node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster bundle list")
    assert "secrets/kek\n" in bundle and "kek_previous" not in bundle, bundle
    node1.succeed(f"{ctl} cluster secret delete app/token")
    assert node1.succeed(f"{ctl} cluster secret list").strip() == ""

with subtest("backups: on by config; a base backup plus archived WAL restore to a new instance"):
    node1.succeed("sed -i '/^\\[backup\\]/,/^$/d' /var/lib/operator/repo/anastro.toml")
    node1.succeed(f"printf %s {shlex.quote(BACKUPS)} >> /var/lib/operator/repo/anastro.toml")
    # The new config needs a secret the node doesn't have yet (§8).
    out = node1.fail(f"{ctl} -C /var/lib/operator/repo cluster apply 2>&1")
    assert "needs secrets this node doesn't have: backup/encryption_key" in out, out
    out = node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster unseal")
    # The filesystem is off in this cluster, so the DWFS keys stay behind:
    # the OTLP token, the backup key and the KEK (§8.2).
    assert "node1: sent 3 secrets; unsealed" in out, out
    out = node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster apply")
    assert "WAL-G: backups on, to store backups, base backups daily 03:15 UTC" in out, out
    out = node1.succeed(f"{ctl} cluster backup now")
    assert out.startswith("node1: base backup base_"), out
    node1.wait_until_succeeds(f"{ctl} node status | grep -q '^node1  *ok  '", timeout=90)
    node1.wait_until_succeeds(f"! {ctl} node status | grep -q alert", timeout=90)
    # The filesystem is off, so keyd has nothing to serve.
    node1.fail("systemctl is-active anastro-keyd.service")
    assert psql("select count(*) from core.events where type = 'alert.cleared' and subject = 'alert:BackupsDisabled'", db="anastro") == "1"
    psql("insert into core.events (type, subject, payload) values ('test', 'canary', '{}')", db="anastro")
    segment = psql("select pg_walfile_name(pg_switch_wal())")
    node1.wait_until_succeeds(
        f"[ \"$(runuser -u postgres -- psql -tAc 'select last_archived_wal >= $${segment}$$ from pg_stat_archiver')\" = t ]",
        timeout=60,
    )
    # Restore into a scratch instance and replay the archive up to its end.
    node1.succeed("runuser -u postgres -- sh -euc 'rm -rf /tmp/restore; anastro-walg backup-fetch /tmp/restore LATEST'")
    conf = (
        # Recovery needs at least the primary's max_connections (rendered by
        # machined, so not part of the data directory).
        "port = 5499\nlisten_addresses = ''\nunix_socket_directories = '/tmp'\nmax_connections = 250\n"
        "restore_command = '/run/current-system/sw/bin/anastro-walg wal-fetch %f %p'\n"
    )
    node1.succeed(
        "cd /tmp/restore && rm -f postgresql.conf pg_hba.conf"
        f" && printf %s {shlex.quote(conf)} > postgresql.conf"
        " && echo 'local all all trust' > pg_hba.conf && touch recovery.signal"
        " && chown postgres: postgresql.conf pg_hba.conf recovery.signal"
    )
    status, out = node1.execute("runuser -u postgres -- pg_ctl -D /tmp/restore -l /tmp/restore.log -w start")
    assert status == 0, node1.succeed("cat /tmp/restore.log")
    restored = "runuser -u postgres -- psql -h /tmp -p 5499 -tAc"
    node1.wait_until_succeeds(f"[ \"$({restored} 'select pg_is_in_recovery()')\" = f ]", timeout=60)
    found = node1.succeed(f"{restored} \"select count(*) from core.events where subject = 'canary'\" anastro").strip()
    assert found == "1", found
    node1.succeed("runuser -u postgres -- pg_ctl -D /tmp/restore -w stop")
    # The store holds ciphertext: no lz4 frame header on any WAL segment.
    heads = node1.succeed(
        "for f in /var/lib/anastro-objects/backups/c_local_single/wal-g/wal_005/*; do head -c 4 $f | od -An -tx1; done"
    )
    assert heads.strip() and "04 22 4d 18" not in heads, heads
    # retain_full = 2 keeps the newest two.
    first = base_backups()[0]
    for _ in range(2):
        node1.succeed(f"{ctl} cluster backup now")
    kept = base_backups()
    assert len(kept) == 2 and first not in kept, kept

with subtest("backups: a live schedule change takes a base backup on time"):
    at = node1.succeed("date -u -d '+2 min' +%H:%M").strip()
    node1.succeed(f"sed -i 's/^base_backup    = .*/base_backup    = \"daily {at}\"/' /var/lib/operator/repo/anastro.toml")
    out = node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster apply")
    assert f"base backups daily {at} UTC" in out, out
    node1.wait_until_succeeds("journalctl -u anastro-machined | grep -q 'scheduled base backup'", timeout=240)

with subtest("machined puts back what drifts from the config"):
    node1.succeed("nft delete table inet anastro")
    node1.wait_until_succeeds("nft list table inet anastro", timeout=30)
    # Bogus settings machined can't replace (a read-only bind mount) until
    # systemd gives up on Postgres; then let it put them back and restart it.
    node1.succeed(
        "echo 'max_connections = bogus' > /tmp/bogus.conf"
        " && mount --bind -o ro /tmp/bogus.conf /run/anastro/postgresql.conf"
    )
    node1.execute("systemctl restart postgresql.service")
    node1.wait_until_succeeds("systemctl is-failed postgresql.service", timeout=120)
    node1.succeed("umount /run/anastro/postgresql.conf")
    node1.wait_until_succeeds("systemctl is-active postgresql.service", timeout=60)
    assert max_connections() == "250"
    node1.succeed("journalctl -u anastro-machined | grep -q 'systemd gave up on it'")
    node1.succeed("journalctl -u anastro-machined | grep -q 'the firewall table was gone'")

with subtest("survives a restart"):
    machine_id = node1.succeed("cat /etc/machine-id").strip()
    node1.succeed("test -s /var/lib/systemd/credential.secret")
    node1.shutdown()
    node1.start(allow_reboot=True)
    # The root is a tmpfs; the node's identity lives on /var.
    assert node1.succeed("cat /etc/machine-id").strip() == machine_id
    node1.wait_until_succeeds(
        "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'", timeout=120
    )
    node1.fail("journalctl -b -u anastro-machined | grep -q 'maintenance mode'")
    # The node unsealed its own secrets; nothing was sent this boot.
    node1.succeed("[ \"$(cat /run/anastro-secrets/backup/encryption_key)\" = \"$(printf '%064d' 7)\" ]")
    node1.fail("journalctl -b -u anastro-machined | grep -q 'stored secrets'")
    assert max_connections() == "250"
    node1.wait_until_succeeds(f"{ctl} cluster config get -n node1 | grep -qx 'max_connections = 250'", timeout=60)
    assert len(base_backups()) == 2

def events(subject):
    return psql(f"select count(*) from core.events where subject = '{subject}'", db="anastro")


def archive_through(segment):
    node1.wait_until_succeeds(
        f"[ \"$(runuser -u postgres -- psql -tAc 'select last_archived_wal >= $${segment}$$ from pg_stat_archiver')\" = t ]",
        timeout=60,
    )


def apid_up():
    node1.wait_until_succeeds(
        "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'", timeout=120
    )


with subtest("restore: back to a moment, then archiving on a new timeline"):
    psql("insert into core.events (type, subject, payload) values ('test', 'before', '{}')", db="anastro")
    target = psql("select to_char(clock_timestamp() at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
    node1.succeed("sleep 1")
    psql("insert into core.events (type, subject, payload) values ('test', 'after', '{}')", db="anastro")
    archive_through(psql("select pg_walfile_name(pg_switch_wal())"))
    out = node1.fail(f"{ctl} cluster backup restore -n node1 --target-time 2001-01-01T00:00:00Z 2>&1")
    assert "no base backup finished by 2001-01-01T00:00:00Z" in out, out
    out = node1.succeed(f"{ctl} cluster backup restore -n node1 --target-time {target}")
    print(out)
    assert out.startswith("node1: restored base_") and "it writes on timeline 2" in out, out
    assert (events("canary"), events("before"), events("after")) == ("1", "1", "0")
    psql("insert into core.events (type, subject, payload) values ('test', 'restored', '{}')", db="anastro")
    segment = psql("select pg_walfile_name(pg_switch_wal())")
    assert segment.startswith("00000002"), segment
    archive_through(segment)
    node1.fail("test -e /var/lib/postgresql/17.pre-restore")
    assert psql("show restore_command") == ""
    apid_up()

with subtest("restore: a new database finds the store holds another's backups, and restores them"):
    # As on new hardware with the same config: an empty database.
    node1.succeed("systemctl stop anastro-apid postgresql && rm -rf /var/lib/postgresql/17")
    node1.succeed("systemctl start postgresql anastro-apid")
    apid_up()
    assert events("canary") == "0"
    # The new database doesn't know the operator's device: the operator key does.
    out = node1.fail(f"{ctl} --as-operator cluster backup now 2>&1")
    assert "the store holds base backups of another database" in out, out
    out = node1.succeed(f"{ctl} --as-operator cluster backup restore -n node1")
    print(out)
    assert "to the end of the archive; it writes on timeline 3" in out, out
    assert (events("canary"), events("after"), events("restored")) == ("1", "0", "1")
    apid_up()
    node1.wait_until_succeeds(f"{ctl} whoami | grep -q cluster:admin", timeout=60)
    node1.succeed(f"{ctl} cluster backup now")

with subtest("backups: verification restores the newest into a scratch instance, and finds a gap in the archive"):
    out = node1.succeed(f"{ctl} cluster backup verify")
    print(out)
    assert out.startswith("node1: base_") and "passed verification" in out, out
    for check in ("restore", "amcheck", "rows", "events"):
        assert f"  ok {check}:" in out, out
    node1.fail("test -e /var/lib/postgresql/17.verify")
    assert psql("select count(*) from core.events where type = 'backup.verified'", db="anastro") == "1"
    # A table made in one segment and filled in the next; then the first
    # goes missing from the store, so replay stops short of both.
    archive_through(psql("select pg_walfile_name(pg_switch_wal())"))
    psql("create table public.probe (id int)", db="anastro")
    gap = psql("select pg_walfile_name(pg_switch_wal())")
    archive_through(gap)
    psql("insert into public.probe select generate_series(1, 1000)", db="anastro")
    archive_through(psql("select pg_walfile_name(pg_switch_wal())"))
    wal = "/var/lib/anastro-objects/backups/c_local_single/wal-g/wal_005"
    node1.succeed(f"mkdir -p /tmp/gap && mv {wal}/{gap}.* /tmp/gap/")
    out = node1.fail(f"{ctl} cluster backup verify 2>&1")
    print(out)
    assert "failed verification" in out and "FAILED rows: public.probe: 1000 live, missing from the restore" in out, out
    assert psql("select count(*) from core.events where type = 'backup.verify_failed'", db="anastro") == "1"
    node1.wait_until_succeeds(f"{ctl} node status | grep -q '^  alert BackupVerifyFailed: .*public.probe: 1000 live'", timeout=90)
    node1.succeed(f"mv /tmp/gap/* {wal}/")
    psql("drop table public.probe", db="anastro")
    node1.succeed(f"{ctl} cluster backup verify")
    node1.wait_until_succeeds(f"! {ctl} node status | grep -q BackupVerifyFailed", timeout=90)

with subtest("otlp: backups' metrics, and alerts raised and cleared as log records"):
    otel_wait(lambda: ("anastro.alert.cleared", "BackupVerifyFailed") in otel_alerts())
    alerts = otel_alerts()
    print(alerts)
    for record in [
        ("anastro.alert.cleared", "BackupsDisabled"),
        ("anastro.alert.raised", "BackupVerifyFailed"),
    ]:
        assert record in alerts, alerts
    otel_wait(lambda: otel_metric("anastro.alert.active", alert="BackupVerifyFailed")[1] == "0")
    assert otel_metric("anastro.alert.active", alert="BackupsDisabled")[1] == "0"
    otel_wait(lambda: otel_metric("anastro.node.healthy")[1] == "1")
    assert otel_metric("anastro.backup.verify_ok")[1] == "1"
    assert int(otel_metric("anastro.backup.verify_age_seconds")[1]) < 300
    assert int(otel_metric("anastro.backup.base_backups")[1]) >= 1
    assert int(otel_metric("anastro.backup.base_backup_age_seconds")[1]) >= 0
    assert int(otel_metric("anastro.backup.wal_archive_age_seconds")[1]) < 3600
    assert otel_metric("anastro.backup.wal_archive_failures")[1] is not None

def server_major():
    return psql("show server_version_num")[:2]


def copied():
    node1.wait_until_succeeds(f"{ctl} cluster postgres upgrade status | grep -qE 'tables copied: ([1-9][0-9]*)/\\1;'", timeout=120)


def green_backed_up():
    """The newest attempt's own prefix (pg18-<started>) holds a base backup."""
    store = "/var/lib/anastro-objects/backups/c_local_single"
    node1.succeed(f"ls $(ls -d {store}/pg18-* | sort | tail -1)/wal-g/basebackups_005 | grep -q base_")


def frozen(port=5432):
    """Whether apid's migrations are frozen in its database on the instance at `port`."""
    q = (
        "select count(*) from pg_db_role_setting s join pg_database d on d.oid = s.setdatabase"
        " where d.datname = 'anastro' and 'anastro.migrations=frozen' = any(s.setconfig)"
    )
    return node1.succeed(f"runuser -u postgres -- psql -p {port} -tAc {shlex.quote(q)}").strip() == "1"


# A short rollback window, so the second upgrade finishes on its own.
ROLLBACK_WINDOW = """
[postgres.upgrade]
max_write_pause = "5s"
rollback_window = "20s"
auto_cutover    = false
"""


# Requests through apid during a switch: a write (the admin approving a fresh
# probe key as a device, over iroh) and a read (/healthz), each logged with its
# status and duration. Nothing writes the database unauthenticated (§18.3).
APID_CLIENT = """
mkdir -p /tmp/probe-keys
i=0
while true; do
  i=$((i + 1))
  start=$(date +%s.%N)
  key=$(anastroctl --anastroconfig /var/lib/operator/client.toml --operator-key /tmp/probe-keys/$i.key cluster key operator)
  if timeout 60 anastroctl --anastroconfig /var/lib/operator/client.toml account device approve "$key" --name probe >/dev/null 2>&1; then
    code=201
  else
    code=500
  fi
  awk -v c=$code -v s=$start -v e=$(date +%s.%N) 'BEGIN { printf "%s %.3f\\n", c, e - s }' >> /tmp/apid-writes
  curl -s -m 60 -o /dev/null -w '%{http_code} %{time_total}\\n' http://127.0.0.1:7443/healthz >> /tmp/apid-reads
  sleep 0.05
done
"""
switches = 0


def through_apid(switch):
    """Run `switch`, a cutover or a rollback, under requests through apid.
    apid pauses rather than stops, so none of them fail: they wait."""
    global switches
    switches += 1
    node1.succeed(f"printf %s {shlex.quote(APID_CLIENT)} > /tmp/apid-client.sh && rm -f /tmp/apid-writes /tmp/apid-reads")
    node1.succeed(
        f"systemd-run --unit=apid-client-{switches} -p Environment=PATH=/run/current-system/sw/bin sh /tmp/apid-client.sh"
    )
    node1.wait_until_succeeds("test -s /tmp/apid-reads")
    out = switch()
    node1.succeed("sleep 1")
    node1.succeed(f"systemctl stop apid-client-{switches}")
    for path, ok in (("/tmp/apid-writes", "201"), ("/tmp/apid-reads", "200")):
        results = [line.split() for line in node1.succeed(f"cat {path}").splitlines()]
        results = [r for r in results if len(r) == 2]
        failed = [r for r in results if r[0] != ok]
        assert len(results) > 5 and not failed, (path, len(results), failed)
        slowest = max(float(r[1]) for r in results)
        print(f"{path}: {len(results)} requests, none failed, slowest {slowest:.3f}s")
    # These were only ever probes.
    psql("delete from auth.devices where name = 'probe'", db="anastro")
    return out


def cutover():
    def switch():
        out = node1.succeed(f"{ctl} cluster postgres upgrade cutover")
        print(out)
        # machined restarts with the major it now runs.
        node1.wait_until_succeeds(f"{ctl} cluster postgres upgrade status", timeout=60)
        apid_up()
        return out

    return through_apid(switch)


with subtest("postgres upgrade: 17 to 18 online, rolled back, again, and finished once its rollback window passed; no acknowledged write lost, no request through apid failed"):
    out = node1.succeed(f"{ctl} cluster postgres upgrade plan --to 18")
    print(out)
    assert "Postgres 17 -> 18: ready" in out, out
    assert "FAILED" in node1.fail(f"{ctl} cluster postgres upgrade plan --to 16 2>&1")
    # Writes throughout; each insert Postgres acknowledged is recorded.
    writer = (
        "while true; do psql -h /run/postgresql -d anastro -tAc "
        "\"insert into core.events (type, subject, payload) values ('test', 'writer', '{}') returning id\" "
        ">> /tmp/acked 2>/dev/null; sleep 0.1; done\n"
    )
    node1.succeed(f"printf %s {shlex.quote(writer)} > /tmp/writer.sh && touch /tmp/acked && chmod 666 /tmp/acked")
    node1.succeed("systemd-run --unit=writer -p User=postgres -p Environment=PATH=/run/current-system/sw/bin sh /tmp/writer.sh")

    out = node1.succeed(f"{ctl} cluster postgres upgrade start --to 18")
    print(out)
    assert "Postgres 18 follows 17" in out, out
    # Green archives under its own prefix, from a base backup of its own taken
    # before it takes any write. Each attempt its own (pg18-<started>), so a
    # second can't clash with it.
    green_backed_up()
    # Migrations wait for the upgrade: logical replication carries no DDL.
    # apid, restarted with one pending, comes up without running it.
    assert frozen() and frozen(5433)
    last = psql("select max(version) from _sqlx_migrations", db="anastro")
    row = psql(
        "select format('(%L, %L, %L, %L, %L, %L)', version, description, installed_on, success, checksum, execution_time)"
        f" from _sqlx_migrations where version = {last}",
        db="anastro",
    )
    psql(f"delete from _sqlx_migrations where version = {last}", db="anastro")
    node1.succeed("systemctl restart anastro-apid")
    apid_up()
    node1.wait_until_succeeds("journalctl -u anastro-apid | grep -q 'a Postgres major upgrade is under way: migrations wait'", timeout=30)
    assert psql(f"select count(*) from _sqlx_migrations where version = {last}", db="anastro") == "0"
    # As if it had run, on both.
    psql(
        "insert into _sqlx_migrations (version, description, installed_on, success, checksum, execution_time)"
        f" values {row}",
        db="anastro",
    )
    copied()
    out = cutover()
    assert "writes moved from Postgres 17 to 18" in out, out
    assert server_major() == "18"
    out = node1.succeed(f"{ctl} cluster postgres upgrade status")
    assert "cut over: writes go to 18; 17 follows it" in out, out
    assert frozen() and frozen(5433)
    out = node1.succeed(f"{ctl} cluster backup verify")
    print(out)
    assert "passed verification" in out, out

    out = through_apid(lambda: node1.succeed(f"{ctl} cluster postgres upgrade rollback"))
    print(out)
    assert "writes moved from Postgres 18 to 17" in out, out
    node1.wait_until_succeeds(f"{ctl} cluster postgres upgrade status | grep -q 'Postgres 17; no major upgrade under way'", timeout=60)
    apid_up()
    assert server_major() == "17"
    node1.fail("test -e /var/lib/postgresql/18")
    assert not frozen()
    # The base backup a rollback leaves due.
    node1.wait_until_succeeds("jq -e '.base_backup_due == false' /var/lib/anastro-node/postgres.json", timeout=120)

    node1.succeed(f"printf %s {shlex.quote(ROLLBACK_WINDOW)} >> /var/lib/operator/repo/anastro.toml")
    node1.succeed(f"{ctl} -C /var/lib/operator/repo cluster apply")
    node1.succeed(f"{ctl} cluster postgres upgrade start --to 18")
    green_backed_up()
    # A moment on 17 before this cutover, to restore to once 18 runs.
    psql("insert into core.events (type, subject, payload) values ('test', 'on-17', '{}')", db="anastro")
    on_17 = psql("select to_char(clock_timestamp() at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
    node1.succeed("sleep 1")
    psql("insert into core.events (type, subject, payload) values ('test', 'later-on-17', '{}')", db="anastro")
    archive_through(psql("select pg_walfile_name(pg_switch_wal())"))
    copied()
    cutover()
    node1.wait_until_succeeds(f"{ctl} cluster postgres upgrade status | grep -q 'Postgres 18; no major upgrade under way'", timeout=120)
    node1.succeed("journalctl -u anastro-machined | grep -q 'the rollback window has passed'")
    assert "no cutover to finish" in node1.fail(f"{ctl} cluster postgres upgrade finish 2>&1")
    node1.fail("test -e /var/lib/postgresql/17/PG_VERSION")
    assert not frozen()

    node1.succeed("systemctl stop writer")
    acked = node1.succeed("grep -xE '[0-9]+' /tmp/acked | sort -u").split()
    assert len(acked) > 50, len(acked)
    found = psql(f"select count(*) from core.events where id in ({','.join(acked)})", db="anastro")
    assert found == str(len(acked)), (found, len(acked))
    # The next major survives a reboot: machined puts it back in place.
    node1.shutdown()
    node1.start(allow_reboot=True)
    apid_up()
    assert server_major() == "18"
    assert int(psql("select count(*) from core.events where subject = 'writer'", db="anastro")) >= len(acked)
    # The second attempt archives too: its WAL doesn't clash with the first's.
    archive_through(psql("select pg_walfile_name(pg_switch_wal())"))
    assert psql("select failed_count from pg_stat_archiver") == "0"

with subtest("restore: to before a cutover, from the old major's backups and with its binaries"):
    machined = node1.succeed("systemctl show -p MainPID --value anastro-machined").strip()
    out = node1.succeed(f"{ctl} cluster backup restore -n node1 --target-time {on_17}")
    print(out)
    assert out.startswith("node1: restored base_"), out
    # machined starts again with the major the node now runs.
    node1.wait_until_succeeds(f"[ \"$(systemctl show -p MainPID --value anastro-machined)\" != {machined} ]", timeout=60)
    node1.wait_until_succeeds(f"{ctl} cluster postgres upgrade status | grep -q 'Postgres 17; no major upgrade under way'", timeout=60)
    apid_up()
    assert server_major() == "17"
    assert (events("on-17"), events("later-on-17")) == ("1", "0")
    node1.fail("test -e /var/lib/postgresql/18")
    # Restored to a moment the upgrade was under way: none of it is left.
    assert not frozen()
    assert psql("select count(*) from pg_publication", db="anastro") == "0"
    # Archiving goes on under 17's prefix, on a new timeline.
    archive_through(psql("select pg_walfile_name(pg_switch_wal())"))
    assert psql("select failed_count from pg_stat_archiver") == "0"

with subtest("reset --full: the node forgets everything, /var too, and comes back as a new machine"):
    old_id = node1.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    machine_id = node1.succeed("cat /etc/machine-id").strip()
    luks = node1.succeed("cat /sys/dev/block/$(mountpoint -d /var)/dm/uuid").strip()
    out = node1.fail(f"{ctl} node reset -n node1 --full 2>&1")
    assert "pass --yes" in out, out
    out = node1.succeed(f"{ctl} node reset -n node1 --full --yes")
    print(out)
    assert "erased /var's key slots and dropped its partition (/dev/vda6)" in out, out
    assert "comes back in maintenance mode as a new endpoint" in out, out
    rebooted(node1)
    node1.wait_until_succeeds("journalctl -b -u anastro-machined | grep -q 'maintenance mode'", timeout=120)
    ticket = node1.succeed(
        "journalctl -b -u anastro-machined -o cat | grep -oE '[0-9a-f]{64}@[^ \"]+' | head -1"
    ).strip()
    node_id = ticket.split("@")[0]
    assert node_id != old_id and node_id == node1.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    # The first boot's systemd-repart made /var again: another LUKS volume,
    # its only key sealed by the TPM, and a new machine ID on it.
    node1.succeed("[ \"$(ls /sys/dev/block/$(mountpoint -d /var)/slaves)\" = vda6 ]")
    assert node1.succeed("cat /sys/dev/block/$(mountpoint -d /var)/dm/uuid").strip() != luks
    node1.succeed("[ \"$(systemd-cryptenroll /dev/vda6 | awk 'NR > 1 { print $2 }' | xargs)\" = tpm2 ]")
    assert node1.succeed("cat /etc/machine-id").strip() != machine_id
    node1.fail("test -e /var/lib/operator || test -e /var/lib/postgresql/18")
    node1.fail("systemctl is-active postgresql.service")
    operator_files()
    out = node1.succeed(f"{ctl} -C /etc/anastro-repo cluster apply -n node1 --maintenance {ticket}")
    print(out)
    assert "node1: adopted its config; starting its services" in out and node_id in out, out
    apid_up()
    # A new database, on the image's Postgres.
    assert server_major() == "17"
    assert events("canary") == "0"

with subtest("/var: its key unseals only for a UKI the image's PCR key signed, of its epoch, in the Secure Boot state it was sealed to"):
    # A copy of /var's LUKS header and first blocks: /dev/vda6 itself is in use.
    node1.succeed("dd if=/dev/vda6 of=/tmp/var.img bs=1M count=32")
    # Its one key slot: PCR 7, and PCR 11 as signed for epoch 1 by the key the
    # booted UKI carries.
    [token] = json.loads(node1.succeed("cryptsetup luksDump --dump-json-metadata /tmp/var.img"))["tokens"].values()
    assert token["type"] == "systemd-tpm2" and token["tpm2-pcrs"] == [7], token
    assert token["tpm2_pubkey_pcrs"] == [11] and token["tpm2_pubkey_ref"] == "anastro-epoch-1", token
    pubkey = node1.succeed("cat /run/systemd/tpm2-pcr-public-key.pem")
    assert base64.b64decode(token["tpm2_pubkey"]).decode().strip("\0\n") == pubkey.strip("\0\n")
    attach = "systemd-cryptsetup attach probe {} - tpm2-device=auto,headless=true"
    detach = "systemd-cryptsetup detach probe"

    def signed(img, key, epoch=1):
        """Attaching `img` with PCR 11's current value signed by `key` for
        `epoch`, as a UKI signed with it would carry it."""
        sig = f"/tmp/pcr-{node1.succeed('date +%s%N').strip()}.json"
        node1.succeed(
            "/run/current-system/systemd/lib/systemd/systemd-measure sign --current --phase=: --bank=sha256"
            f" --private-key={key} --policyref=anastro-epoch-{epoch} > {sig}"
        )
        # Without token modules: the systemd-tpm2 one never sees
        # tpm2-signature=, and takes the booted UKI's signatures instead.
        return "SYSTEMD_CRYPTSETUP_USE_TOKEN_MODULE=0 " + attach.format(img) + f",tpm2-signature={sig}"

    dev_key = "/etc/anastro-dev/tpm2-pcr-private-key.pem"
    # With the booted UKI's own signatures.
    node1.succeed(attach.format("/tmp/var.img"))
    node1.succeed(detach)
    # Not signed with the image's PCR key: no.
    node1.succeed("openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out /tmp/stranger.pem")
    node1.fail(signed("/tmp/var.img", "/tmp/stranger.pem"))
    node1.succeed(signed("/tmp/var.img", dev_key))
    node1.succeed(detach)
    # Sealed again for epoch 2, as anastro-var-epoch does once a release of
    # epoch 2 is healthy: this UKI, of epoch 1, no longer opens it; one signed
    # for epoch 2 does.
    node1.succeed("cp /tmp/var.img /tmp/var-2.img")
    node1.succeed(
        "systemd-cryptenroll /tmp/var-2.img --unlock-tpm2-device=auto --tpm2-device=auto --tpm2-pcrs=7"
        " --tpm2-public-key=/run/systemd/tpm2-pcr-public-key.pem --tpm2-public-key-pcrs=11"
        " --tpm2-public-key-policyref=anastro-epoch-2 --wipe-slot=tpm2"
    )
    node1.succeed("[ \"$(systemd-cryptenroll /tmp/var-2.img | awk 'NR > 1 { print $2 }' | xargs)\" = tpm2 ]")
    node1.fail(attach.format("/tmp/var-2.img"))
    node1.fail(signed("/tmp/var-2.img", dev_key, epoch=1))
    node1.succeed(signed("/tmp/var-2.img", dev_key, epoch=2))
    node1.succeed(detach)
    # PCR 11 changed: the UKI's signatures no longer apply.
    node1.succeed("/run/current-system/systemd/lib/systemd/systemd-pcrextend --pcr=11 tampered")
    node1.fail(attach.format("/tmp/var.img"))
    node1.succeed(signed("/tmp/var.img", dev_key))
    node1.succeed(detach)
    # PCR 7 changed: not even a signature for PCR 11 as it is now opens it.
    node1.succeed("/run/current-system/systemd/lib/systemd/systemd-pcrextend --pcr=7 tampered")
    node1.fail(signed("/tmp/var.img", dev_key))

with subtest("dm-verity: a store block changed on disk reads as an I/O error"):
    # Last: the node's store is no longer intact afterwards.
    node1.succeed("dd if=/dev/urandom of=/dev/vda3 bs=4096 seek=100 count=1 conv=notrunc oflag=direct")
    node1.fail("dd if=/dev/block/$(mountpoint -d /usr) of=/dev/null bs=4096 skip=100 count=1 iflag=direct")
    node1.succeed("journalctl -k | grep -q 'data block 100 is corrupted'")
