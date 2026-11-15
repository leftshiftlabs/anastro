{ pkgs }:

let
  guestAgent = pkgs.writeShellScriptBin "anastro-guest" "exit 0";
  package = pkgs.writeShellScriptBin "anastrod" "exit 0";
  provisioner = import ../macos/guest.nix {
    inherit pkgs package guestAgent;
    authorizedKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest anastro-test";
  };
  agentExecRule = ''(allow process-exec (literal "${guestAgent}/bin/anastro-guest"))'';
in
pkgs.runCommand "macos-guest-security" { } ''
  script=${provisioner}/bin/anastro-provision-tart-guest

  grep -F -- '/usr/bin/install -d -m 755 /var/lib' "$script"
  grep -F -- '/usr/sbin/chown root:wheel /var/lib' "$script"
  grep -F -- '/usr/bin/install -d -m 711 /var/lib/anastro-guest' "$script"
  grep -F -- '/usr/sbin/chown root:wheel /var/lib/anastro-guest' "$script"
  grep -F -- '/usr/bin/install -d -m 700 /var/lib/anastro-guest/agent' "$script"
  grep -F -- '/usr/sbin/chown root:wheel /var/lib/anastro-guest/agent' "$script"
  grep -F -- '<string>--trusted-peer-uid</string><string>0</string>' "$script"
  grep -F -- '<string>--workspace-owner</string><string>$user_uid</string><string>$user_gid</string>' "$script"
  grep -F -- '(deny process-fork)' "$script"
  grep -F -- '(deny process-exec)' "$script"
  grep -F -- ${pkgs.lib.escapeShellArg agentExecRule} "$script"
  grep -F -- '<key>Umask</key><integer>63</integer>' "$script"
  grep -F -- '<key>StandardErrorPath</key><string>/var/log/anastro-guest.log</string>' "$script"

  if grep -F -- '<key>UserName</key><string>anastro</string>' "$script"; then
    echo 'guest agent still runs as the workload user' >&2
    exit 1
  fi

  if grep -F -- '/usr/bin/sudo' "$script"; then
    echo 'guest agent still launches workloads through sudo' >&2
    exit 1
  fi

  touch "$out"
''
