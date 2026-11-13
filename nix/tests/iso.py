# The dev operator key (cluster.operator_keys in nix/clusters/*): publicly known, VMs only.
OPERATOR_KEY = "12120cf9a51739ba3610e8db086f453293ea695bcf8a4c50119d6e7a4ac1e8a6"
ctl = "anastroctl --anastroconfig /var/lib/operator/client.toml --identity /etc/anastro-dev/age.key"

# The devices under /dev/mapper/usr: the store and its hash tree.
STORE_PARTS = "ls /sys/dev/block/$(mountpoint -d /usr)/slaves"


def operator_files():
    # The root filesystem is a tmpfs: the test's operator keeps its files on /var.
    node1.succeed("mkdir -p /var/lib/operator")
    raw = "".join(f"\\x{OPERATOR_KEY[i:i + 2]}" for i in range(0, 64, 2))
    node1.succeed(f"printf '{raw}' > /var/lib/operator/operator.key")


def installed(node_id):
    """Booted from vda as the node it was: slot A through dm-verity, /var
    encrypted, its config adopted, apid up."""
    node1.succeed(f"[ \"$({STORE_PARTS} | sort | xargs)\" = 'vda2 vda3' ]")
    node1.succeed("grep -q '^CRYPT-VERITY-' /sys/dev/block/$(mountpoint -d /usr)/dm/uuid")
    node1.succeed("[ \"$(ls /sys/dev/block/$(mountpoint -d /var)/slaves)\" = vda6 ]")
    node1.fail("mountpoint -q /run/anastro-iso")
    node1.fail("test -e /dev/disk/anastro-installer")
    assert node_id == node1.succeed("cat /var/lib/anastro-node/iroh.id").strip()
    node1.fail("journalctl -b -u anastro-machined | grep -q 'maintenance mode'")
    node1.succeed("bootctl status --no-pager 2>&1 | grep -q 'Secure Boot: enabled (user)'")
    node1.wait_until_succeeds(
        "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'", timeout=180
    )


# Booted from the ISO as a CD-ROM (sr0), with an empty disk (vda) to install to.
# The ISO's disc in a drive, whichever: its volume ID is ANASTRO_<root hash>.
iso_in_drive = "blkid -c /dev/null -t TYPE=iso9660 -o value -s LABEL | grep -q '^ANASTRO_'"
node1.start(allow_reboot=True)
operator_files()

with subtest("maintenance mode, the store from the ISO's files through dm-verity"):
    node1.wait_until_succeeds("journalctl -u anastro-machined | grep -q 'maintenance mode'", timeout=180)
    ticket = node1.succeed(
        "journalctl -u anastro-machined -o cat | grep -oE '[0-9a-f]{64}@[^ \"]+' | head -1"
    ).strip()
    node_id = ticket.split("@")[0]
    # On the console's login screen too, which the getty would otherwise clear.
    node1.succeed(f"grep -qF {ticket} /etc/issue")
    node1.succeed("[ \"$(findmnt -no SOURCE /run/anastro-iso)\" = /dev/sr0 ]")
    node1.succeed("grep -q '^CRYPT-VERITY-' /sys/dev/block/$(mountpoint -d /usr)/dm/uuid")
    # The ISO's two files as loop devices, by the names its UKI gives dm-verity.
    named = sorted(
        node1.succeed(f"readlink -f /dev/disk/anastro-installer/{f}").strip().removeprefix("/dev/")
        for f in ["store", "verity"]
    )
    assert named == sorted(node1.succeed(STORE_PARTS).split()), named
    assert all(d.startswith("loop") for d in named), named
    info = node1.succeed(f"{ctl} node inspect {ticket}")
    print(info)
    assert node_id in info and "vda" in info and "installer:" in info, info

with subtest("installing from the ISO"):
    out = node1.succeed(f"{ctl} -C /etc/anastro-repo cluster apply -n node1 --maintenance {ticket}")
    print(out)
    assert "node1: adopted its config; installed to /dev/vda, rebooting into it" in out, out

with subtest("the installed node boots from its disk, the ISO still in the drive"):
    node1.wait_for_console_text("reboot: Restarting system")
    reconnect(node1)
    node1.succeed(iso_in_drive)
    installed(node_id)

with subtest("and without the ISO"):
    node1.shutdown()
    DETACHED.add(node1.name)
    node1.start(allow_reboot=True)
    # x86_64's QEMU keeps an empty IDE CD drive, so sr0 may be there: no disc in it.
    node1.fail(iso_in_drive)
    installed(node_id)
