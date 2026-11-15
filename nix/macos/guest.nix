# Run this provisioner as root in a dedicated macOS Tart base image. It
# installs the guest agent and a root-owned DWFS runner inside the VM.
# The storage implementation chooses the macOS loopback NFS frontend.
{
  pkgs,
  package,
  guestAgent,
  authorizedKey,
}:
let
  gitHook = pkgs.writeShellScript "anastro-tart-git-hook" (
    builtins.replaceStrings [ "@helper@" ] [ "${guestAgent}/bin/git-credential-anastro" ] (
      builtins.readFile ../../crates/guest/src/git-hook.sh
    )
  );
  gitHooks = pkgs.runCommand "anastro-tart-git-hooks" { } ''
    mkdir -p $out
    for hook in applypatch-msg pre-applypatch post-applypatch pre-commit pre-merge-commit \
      prepare-commit-msg commit-msg post-commit pre-rebase post-checkout post-merge pre-push \
      pre-receive update proc-receive post-receive post-update reference-transaction \
      push-to-checkout pre-auto-gc post-rewrite sendemail-validate fsmonitor-watchman \
      p4-changelist p4-prepare-changelist p4-post-changelist post-index-change; do
      ln -s ${gitHook} "$out/$hook"
    done
  '';
  gitConfig = pkgs.writeText "anastro-tart-gitconfig" ''
    [alias]
      anastro-branch = !git-credential-anastro branch
      anastro-commit = !git-credential-anastro commit
    [core]
      hooksPath = ${gitHooks}
    [url "http://127.0.0.1:7446/v1/git/"]
      pushInsteadOf = https://github.com/
    [credential "https://github.com"]
      helper = anastro
      useHttpPath = true
  '';
  gh = pkgs.writeShellScriptBin "gh" ''
    exec ${guestAgent}/bin/git-credential-anastro gh ${pkgs.gh}/bin/gh "$@"
  '';
  runtime = pkgs.symlinkJoin {
    name = "anastro-tart-runtime";
    paths = [
      package
      guestAgent
      gh
    ];
  };
in
pkgs.writeShellScriptBin "anastro-provision-tart-guest" ''
  set -eu
  [ "$(/usr/bin/id -u)" = 0 ] || { echo 'run as root in the Tart guest' >&2; exit 1; }
  /usr/bin/id anastro >/dev/null 2>&1 || { echo 'create the non-admin user anastro before provisioning' >&2; exit 1; }
  user_uid=$(/usr/bin/id -u anastro)
  user_gid=$(/usr/bin/id -g anastro)
  /usr/bin/install -d -m 700 /var/root/.ssh
  /usr/bin/touch /var/root/.ssh/authorized_keys
  /usr/bin/grep -qxF ${pkgs.lib.escapeShellArg authorizedKey} /var/root/.ssh/authorized_keys || \
    echo ${pkgs.lib.escapeShellArg authorizedKey} >> /var/root/.ssh/authorized_keys
  /bin/chmod 600 /var/root/.ssh/authorized_keys
  # Root-owned sockets and the sandbox profile need a root-owned parent
  # chain too. A directory under anastro's home could be renamed by its user.
  /usr/bin/install -d -m 755 /var/lib
  /usr/sbin/chown root:wheel /var/lib
  /usr/bin/install -d -m 711 /var/lib/anastro-guest
  /usr/sbin/chown root:wheel /var/lib/anastro-guest
  /bin/ln -sfn ${runtime}/bin /var/lib/anastro-guest/bin
  /bin/ln -sfn ${gitConfig} /var/lib/anastro-guest/gitconfig
  /usr/bin/install -d /nix/var/nix/gcroots
  /bin/ln -sfn ${runtime} /nix/var/nix/gcroots/anastro-tart-runtime
  /bin/ln -sfn ${gitConfig} /nix/var/nix/gcroots/anastro-tart-gitconfig
  /usr/bin/install -d -m 700 /Users/anastro/workspace /Users/anastro/Library/Caches/anastro/browser
  /usr/sbin/chown anastro:staff /Users/anastro/workspace /Users/anastro/Library/Caches/anastro /Users/anastro/Library/Caches/anastro/browser
  /bin/cat > /var/lib/anastro-guest/guest.sb <<'PROFILE'
  (version 1)
  (allow default)
  (deny file-read* file-write* (subpath "/var/root"))
  (deny process-fork)
  (deny process-exec)
  (allow process-exec (literal "${guestAgent}/bin/anastro-guest"))
  PROFILE
  # The privileged agent creates its socket in a root-owned directory. The
  # SSH forward arrives as root. Production process requests fail closed;
  # files created through the agent are assigned to anastro.
  /usr/bin/install -d -m 700 /var/lib/anastro-guest/agent
  /usr/sbin/chown root:wheel /var/lib/anastro-guest/agent
  /bin/cat > /Library/LaunchDaemons/dev.anastro.guest.plist <<PLIST
  <?xml version="1.0" encoding="UTF-8"?>
  <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
  <plist version="1.0"><dict>
    <key>Label</key><string>dev.anastro.guest</string>
    <key>ProgramArguments</key><array>
      <string>/usr/bin/sandbox-exec</string><string>-f</string><string>/var/lib/anastro-guest/guest.sb</string>
      <string>${guestAgent}/bin/anastro-guest</string><string>--listen</string><string>/var/lib/anastro-guest/agent/guest.sock</string>
      <string>--trusted-peer-uid</string><string>0</string>
      <string>--workspace-owner</string><string>$user_uid</string><string>$user_gid</string>
    </array>
    <key>Umask</key><integer>63</integer>
    <key>KeepAlive</key><true/><key>RunAtLoad</key><true/>
    <key>StandardErrorPath</key><string>/var/log/anastro-guest.log</string>
  </dict></plist>
  PLIST
  /bin/cat > /Library/LaunchDaemons/dev.anastro.dwfsd.plist <<PLIST
  <?xml version="1.0" encoding="UTF-8"?>
  <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
  <plist version="1.0"><dict>
    <key>Label</key><string>dev.anastro.dwfsd</string>
    <key>ProgramArguments</key><array>
      <string>${package}/bin/anastrod</string><string>dwfsd</string>
      <string>--socket</string><string>/var/lib/anastro-guest/dwfsd.sock</string>
      <string>--upstream</string><string>/var/lib/anastro-guest/upstream.sock</string>
      <string>--state-dir</string><string>/var/lib/anastro/dwfs</string>
      <string>--uid</string><string>$user_uid</string><string>--gid</string><string>$user_gid</string>
    </array>
    <key>KeepAlive</key><true/><key>RunAtLoad</key><true/>
    <key>StandardErrorPath</key><string>/var/log/anastro-dwfsd.log</string>
  </dict></plist>
  PLIST
  /usr/sbin/chown root:wheel /Library/LaunchDaemons/dev.anastro.{guest,dwfsd}.plist
  /bin/chmod 644 /Library/LaunchDaemons/dev.anastro.{guest,dwfsd}.plist
  for service in guest dwfsd; do
    /bin/launchctl bootout system/dev.anastro.$service 2>/dev/null || true
    /bin/launchctl bootstrap system /Library/LaunchDaemons/dev.anastro.$service.plist
  done
  echo 'Enable Remote Login with root public-key login before cloning this base image.'
''
