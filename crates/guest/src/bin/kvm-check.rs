//! Boots the guest image under Cloud Hypervisor and checks the agent end to
//! end: exec, signals with §14.6's SIGINT-then-SIGKILL, terminals, sync, writes, the
//! workspace, the writable root on the machine's disk, Nix, and shutdown. Run in
//! the KVM test container by `just kvm-test`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anastro_guest::agent_proto::ExecRequest;
use anastro_guest::agent_proto::guest::{GuestEvent, GuestRequest};
use anastro_guest::term::{WinSize, resize_sequence};
use anastro_guest::testvm::{Conn, TestVm, VmConfig};
use anyhow::{Context, bail, ensure};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{sleep, timeout};

/// A store path the image doesn't have.
const GONE: &str = "/nix/store/00000000000000000000000000000000-gone";

fn cmd(command: &str) -> ExecRequest {
    ExecRequest {
        command: command.into(),
        env: BTreeMap::new(),
        cwd: None,
        timeout_secs: None,
        session: None,
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let dir = PathBuf::from(std::env::var("ANASTRO_KVM_DIR").unwrap_or("/tmp/anastro-kvm".into()));
    let _ = std::fs::remove_dir_all(&dir);
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(workspace.join("sub"))?;
    std::fs::write(workspace.join("hello.txt"), "from the host\n")?;
    let disk = dir.join("disk.img");
    std::fs::File::create(&disk)?.set_len(1 << 30)?;

    let mut cfg = VmConfig::from_env(dir.join("run"))?;
    cfg.workspace = Some(workspace.clone());
    cfg.disk = Some(disk);

    let started = std::time::Instant::now();
    let mut vm = TestVm::boot(&cfg).await?;
    println!("ok boot ({:.1}s)", started.elapsed().as_secs_f64());

    let result = checks(&vm, &workspace).await;
    if let Err(e) = &result {
        eprintln!("FAILED: {e:#}\n--- console ---\n{}", vm.console());
        return result;
    }

    vm.call(&GuestRequest::Shutdown).await?;
    let status = vm.wait(Duration::from_secs(20)).await?;
    ensure!(status.success(), "cloud-hypervisor exited with {status}");
    println!("ok shutdown");

    // The root's changes are on the machine's disk: they survive a reboot.
    let mut vm = TestVm::boot(&cfg).await?;
    let r = vm.exec(cmd("cat /root/persisted")).await?;
    ensure!(r.stdout == "kept\n", "after a reboot: {r:?}");
    println!("ok disk persists across boots");
    let r = vm
        .exec(cmd(
            "nix-store --check-validity $(cat /root/nix-built) && cat $(cat /root/nix-built)",
        ))
        .await?;
    ensure!(r.stdout == "built in /build\n", "after a reboot: {r:?}");
    println!("ok what nix built persists across boots");
    let r = vm
        .exec(cmd(&format!(
            "for _ in $(seq 100); do cmp -s /etc/nix/registration /nix/var/nix/db/registration && break; sleep 0.2; done; \
             nix-store --check-validity {GONE} 2>/dev/null && echo still; \
             cmp /etc/nix/registration /nix/var/nix/db/registration && echo taken"
        )))
        .await?;
    ensure!(r.stdout == "taken\n", "after a reboot: {r:?}");
    println!("ok another image's paths are dropped from nix's database");
    vm.call(&GuestRequest::Shutdown).await?;
    vm.wait(Duration::from_secs(20)).await?;

    println!("all checks passed");
    Ok(())
}

async fn checks(vm: &TestVm, workspace: &std::path::Path) -> anyhow::Result<()> {
    let version = vm.ping().await?;
    println!("ok ping (anastro-guest {version})");

    let r = vm
        .exec(cmd(
            "awk '$5 == \"/workspace\" { for (i = 7; i <= NF && $i != \"-\"; i++); \
             if ($6 ~ /(^|,)nodev(,|$)/ && $6 ~ /(^|,)nosuid(,|$)/ \
                 && $6 ~ /(^|,)noexec(,|$)/ && $(i + 1) == \"virtiofs\" \
                 && $(i + 2) == \"workspace\") ok = 1 } \
             END { exit !ok }' /proc/self/mountinfo",
        ))
        .await?;
    ensure!(
        r.code == Some(0),
        "workspace mount lacks type, source, or security flags: {r:?}"
    );
    println!("ok workspace mount type, source, and security flags");

    let r = vm
        .exec(cmd(
            "printf '#!/bin/sh\\necho should-not-run\\n' > /workspace/noexec-test; \
             chmod 755 /workspace/noexec-test; \
             /workspace/noexec-test 2>/dev/null; code=$?; test \"$code\" -eq 126 -o \"$code\" -eq 127",
        ))
        .await?;
    ensure!(
        r.code == Some(0),
        "workspace script executed despite noexec: {r:?}"
    );
    println!("ok workspace blocks direct script execution");

    let r = vm.exec(cmd("echo out; echo err >&2; exit 3")).await?;
    ensure!(
        r.stdout == "out\n" && r.stderr == "err\n" && r.code == Some(3) && r.signal.is_none(),
        "{r:?}"
    );
    println!("ok exec output and exit code");

    let mut req = cmd("pwd; echo \"$FOO\"; cat hello.txt; echo $HOME");
    req.env.insert("FOO".into(), "bar baz".into());
    let r = vm.exec(req).await?;
    ensure!(
        r.stdout == "/workspace\nbar baz\nfrom the host\n/root\n",
        "{r:?}"
    );
    let mut req = cmd("pwd");
    req.cwd = Some("sub".into());
    let r = vm.exec(req).await?;
    ensure!(r.stdout == "/workspace/sub\n", "{r:?}");
    println!("ok exec env and cwd");

    let r = vm
        .exec(cmd("printf 'é€😀'; head -c 3000000 /dev/zero | tr '\\0' a"))
        .await?;
    ensure!(
        r.stdout.starts_with("é€😀") && r.stdout.len() == "é€😀".len() + 3_000_000,
        "output of {} bytes",
        r.stdout.len()
    );
    println!("ok exec large and multi-byte output");

    let r = vm
        .exec(cmd(
            "echo kept > /root/persisted && touch /etc/written && grep -c ' / overlay ' /proc/mounts \
             && git --version >/dev/null && curl --version >/dev/null && test -s /etc/ssl/certs/ca-certificates.crt && echo tools",
        ))
        .await?;
    ensure!(r.stdout == "1\ntools\n" && r.code == Some(0), "{r:?}");
    println!("ok writable overlay root, git, curl, certificates");

    // The clock comes from the RTC, or TLS refuses every certificate.
    let r = vm.exec(cmd("date +%s")).await?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let guest: u64 = r.stdout.trim().parse().with_context(|| format!("{r:?}"))?;
    ensure!(
        guest.abs_diff(now.as_secs()) < 300,
        "the guest's clock is {guest}, the host's {}",
        now.as_secs()
    );
    println!("ok the clock");

    // The image's own paths are valid in Nix's database, and a build lands
    // in its sandbox, on the machine's disk. No network here: nothing from a
    // substituter.
    let r = vm
        .exec(cmd(
            "nix --version && nix-store --check-validity \"$(dirname \"$(readlink /usr/bin)\")\" \
             && nix build --offline --no-link --impure --print-out-paths --expr 'derivation { name = \"t\"; \
             system = builtins.currentSystem; builder = \"/bin/sh\"; args = [ \"-c\" \"echo built in $PWD > $out\" ]; }' \
             | tee /root/nix-built | xargs cat",
        ))
        .await?;
    ensure!(
        r.stdout.starts_with("nix (Nix) ")
            && r.stdout.ends_with("\nbuilt in /build\n")
            && r.code == Some(0),
        "{r:?}"
    );
    println!("ok nix, its database, a build");

    // The tools an agent reaches for, a C program built and run, one built for
    // another Linux's loader run through nix-ld, and `nixpkgs#…` from the
    // image's own nixpkgs, with no network.
    let r = vm
        .exec(cmd(
            "for t in python3 uv node npm npx gcc cc make pkg-config rg fd jq tree file patch zip unzip bzip2 zstd \
               wget rsync sqlite3 lsof ip ss nc dig ssh git-lfs tmux vim nano; do command -v $t >/dev/null || echo missing $t; done \
             && python3 -c 'import ssl, sqlite3, venv; print(\"python\")' && node -e 'console.log(\"node\")' \
             && printf '#include <stdio.h>\\nint main(void){puts(\"c\");}\\n' > /tmp/c.c && cc -o /tmp/c /tmp/c.c && /tmp/c \
             && cc -o /tmp/fhs /tmp/c.c -Wl,--dynamic-linker=/$(cd / && ls lib64/ld-linux-x86-64.so.2 lib/ld-linux-aarch64.so.1 2>/dev/null) \
             && /tmp/fhs && test -e \"$NIX_LD_LIBRARY_PATH/libstdc++.so.6\" \
             && { pip install x 2>&1; true; } | grep -q 'uv pip install' && echo pip \
             && nix eval --offline --raw nixpkgs#hello.pname && echo",
        ))
        .await?;
    ensure!(r.stdout == "python\nnode\nc\nc\npip\nhello\n" && r.code == Some(0), "{r:?}");
    println!("ok an agent's tools, a C build, nix-ld, the image's nixpkgs");

    // As if the disk's database had taken another image, with a path that
    // image had and this one hasn't.
    let r = vm
        .exec(cmd(&format!(
            "printf '{GONE}\\nsha256:0prs0ri6g9mcblzndrg2p70xdy7cnqz95pdml7l8xf38fbzqv6j9\\n1\\n\\n0\\n' \
             | nix-store --load-db && nix-store --check-validity {GONE}"
        )))
        .await?;
    ensure!(r.code == Some(0), "{r:?}");

    // §14.6: SIGINT first...
    let mut c = vm.request(&GuestRequest::Exec(cmd("sleep 1000"))).await?;
    sleep(Duration::from_millis(300)).await;
    c.send(&GuestRequest::Signal { signal: 2 }).await?;
    let r = timeout(Duration::from_secs(5), c.exec_result()).await??;
    ensure!(r.signal == Some(2), "after SIGINT: {r:?}");
    println!("ok SIGINT ends a command");

    // ...then SIGKILL, for a command that ignores it.
    let mut c = vm
        .request(&GuestRequest::Exec(cmd(
            "trap '' INT; sleep 1000; echo survived",
        )))
        .await?;
    sleep(Duration::from_millis(300)).await;
    c.send(&GuestRequest::Signal { signal: 2 }).await?;
    ensure!(
        timeout(Duration::from_millis(700), c.recv()).await.is_err(),
        "it should ignore SIGINT"
    );
    c.send(&GuestRequest::Signal { signal: 9 }).await?;
    let r = timeout(Duration::from_secs(5), c.exec_result()).await??;
    ensure!(
        r.signal == Some(9) && r.stdout.is_empty(),
        "after SIGKILL: {r:?}"
    );
    println!("ok SIGKILL after an ignored SIGINT");

    // A signal on a connection of its own reaches every running command.
    let mut a = vm.request(&GuestRequest::Exec(cmd("sleep 1000"))).await?;
    let mut b = vm
        .request(&GuestRequest::Exec(cmd("sleep 1000 | cat")))
        .await?;
    sleep(Duration::from_millis(300)).await;
    vm.call(&GuestRequest::Signal { signal: 15 }).await?;
    for c in [&mut a, &mut b] {
        let r = timeout(Duration::from_secs(5), c.exec_result()).await??;
        ensure!(
            r.signal == Some(15) || r.code == Some(143),
            "after SIGTERM: {r:?}"
        );
    }
    println!("ok signal to every running command");

    let mut req = cmd("sleep 100");
    req.timeout_secs = Some(1);
    let r = timeout(Duration::from_secs(5), vm.exec(req)).await??;
    ensure!(
        r.signal == Some(9) && r.errors.iter().any(|e| e.contains("timed out")),
        "{r:?}"
    );
    println!("ok exec timeout");

    // Hanging up kills the command.
    let c = vm
        .request(&GuestRequest::Exec(cmd(
            "echo $$ > /tmp/hangup; exec sleep 1000",
        )))
        .await?;
    sleep(Duration::from_millis(300)).await;
    drop(c);
    sleep(Duration::from_millis(300)).await;
    let r = vm
        .exec(cmd(
            "kill -0 $(cat /tmp/hangup) 2>/dev/null && echo alive || echo gone",
        ))
        .await?;
    ensure!(r.stdout == "gone\n", "{r:?}");
    println!("ok hanging up kills the command");

    terminal(vm).await?;
    println!("ok terminal, env, resize and exit");

    vm.exec(cmd("echo synced > /workspace/synced.txt")).await?;
    vm.call(&GuestRequest::Sync).await?;
    let host = std::fs::read_to_string(workspace.join("synced.txt"))?;
    ensure!(host == "synced\n", "on the host: {host:?}");
    println!("ok sync; the workspace's writes are on the host");

    let write = |content: &str, expected: Option<String>| {
        GuestRequest::WriteFile(anastro_guest::agent_proto::WriteFile {
            path: "sub/saved.txt".into(),
            content: data_encoding::BASE64.encode(content.as_bytes()),
            expected_sha256: expected,
        })
    };
    let first = match vm.request(&write("saved\n", None)).await?.recv().await? {
        Some(GuestEvent::Written(w)) => w,
        other => bail!("write: {other:?}"),
    };
    let r = vm.exec(cmd("cat /workspace/sub/saved.txt")).await?;
    ensure!(r.stdout == "saved\n", "{r:?}");
    vm.exec(cmd("echo theirs > /workspace/sub/saved.txt"))
        .await?;
    match vm
        .request(&write("mine\n", Some(first.sha256)))
        .await?
        .recv()
        .await?
    {
        Some(GuestEvent::Conflict { sha256: Some(_) }) => {}
        other => bail!("a stale write: {other:?}"),
    }
    vm.call(&GuestRequest::Sync).await?;
    let host = std::fs::read_to_string(workspace.join("sub/saved.txt"))?;
    ensure!(host == "theirs\n", "on the host: {host:?}");
    println!("ok writing a file, and refusing a stale write");

    workspace_mount_attacks(vm).await?;

    Ok(())
}

fn root_cmd(command: &str) -> ExecRequest {
    let mut request = cmd(command);
    request.cwd = Some("/".into());
    request
}

async fn workspace_write_event(
    vm: &TestVm,
    path: &str,
    content: &str,
) -> anyhow::Result<GuestEvent> {
    vm.request(&GuestRequest::WorkspaceWrite {
        path: path.into(),
        mode: 0o600,
        content: content.into(),
    })
    .await?
    .recv()
    .await?
    .context("workspace write returned no event")
}

async fn workspace_mount_attacks(vm: &TestVm) -> anyhow::Result<()> {
    let r = vm
        .exec(root_cmd(
            "rm -rf /tmp/workspace-outside /tmp/workspace-moved; \
             mkdir -p /tmp/workspace-outside /tmp/workspace-moved; \
             printf OUTSIDE > /tmp/workspace-outside/sentinel",
        ))
        .await?;
    ensure!(r.code == Some(0), "preparing mount attack fixtures: {r:?}");

    for stack in 1..=2 {
        let mounts = (0..stack)
            .map(|_| "mount --bind /tmp/workspace-outside /workspace")
            .collect::<Vec<_>>()
            .join(" && ");
        let r = vm.exec(root_cmd(&mounts)).await?;
        ensure!(
            r.code == Some(0),
            "stacking workspace replacement {stack}: {r:?}"
        );
        let name = format!("pinned-after-stack-{stack}");
        ensure!(
            matches!(
                workspace_write_event(vm, &name, "PINNED").await?,
                GuestEvent::Done
            ),
            "pinned write was rejected under stack {stack}"
        );
        let unmounts = (0..stack)
            .map(|_| "umount /workspace")
            .collect::<Vec<_>>()
            .join(" && ");
        let r = vm
            .exec(root_cmd(&format!(
                "test \"$(cat /workspace/sentinel)\" = OUTSIDE; \
                 test ! -e /workspace/{name}; {unmounts}; \
                 test \"$(cat /workspace/{name})\" = PINNED; \
                 test \"$(cat /tmp/workspace-outside/sentinel)\" = OUTSIDE"
            )))
            .await?;
        ensure!(
            r.code == Some(0),
            "checking pinned root after stack {stack}: {r:?}"
        );
    }
    println!("ok pinned root survives bind and stacked pathname replacement");

    let r = vm
        .exec(root_cmd(
            "mkdir -p /workspace/nested; \
             mount --bind /tmp/workspace-outside /workspace/nested",
        ))
        .await?;
    ensure!(r.code == Some(0), "mounting nested replacement: {r:?}");
    ensure!(
        matches!(
            workspace_write_event(vm, "nested/sentinel", "PWNED").await?,
            GuestEvent::Error { .. }
        ),
        "nested bind mount was accepted"
    );
    let r = vm
        .exec(root_cmd(
            "test \"$(cat /tmp/workspace-outside/sentinel)\" = OUTSIDE; \
             umount /workspace/nested; rmdir /workspace/nested; \
             ln -s /tmp/workspace-outside /workspace/linked",
        ))
        .await?;
    ensure!(r.code == Some(0), "preparing symlink ancestor: {r:?}");
    ensure!(
        matches!(
            workspace_write_event(vm, "linked/sentinel", "PWNED").await?,
            GuestEvent::Error { .. }
        ),
        "symlink ancestor was accepted"
    );
    let r = vm
        .exec(root_cmd(
            "test \"$(cat /tmp/workspace-outside/sentinel)\" = OUTSIDE; rm /workspace/linked",
        ))
        .await?;
    ensure!(
        r.code == Some(0),
        "checking nested and symlink sentinels: {r:?}"
    );
    println!("ok nested bind and symlink ancestors leave outside files unchanged");

    let r = vm
        .exec(root_cmd("mount --move /workspace /tmp/workspace-moved"))
        .await?;
    ensure!(r.code == Some(0), "moving workspace mount: {r:?}");
    ensure!(
        matches!(
            workspace_write_event(vm, "moved-attack", "PWNED").await?,
            GuestEvent::Error { .. }
        ),
        "moved mount provenance was accepted"
    );
    let r = vm
        .exec(root_cmd("mount --move /tmp/workspace-moved /workspace"))
        .await?;
    ensure!(r.code == Some(0), "restoring moved workspace mount: {r:?}");

    let r = vm
        .exec(root_cmd("mount -o remount,dev,suid,exec /workspace"))
        .await?;
    ensure!(
        r.code == Some(0),
        "remounting workspace without security flags: {r:?}"
    );
    ensure!(
        matches!(
            workspace_write_event(vm, "remount-attack", "PWNED").await?,
            GuestEvent::Error { .. }
        ),
        "insecure remount was accepted"
    );
    let r = vm
        .exec(root_cmd("mount -o remount,nodev,nosuid,noexec /workspace"))
        .await?;
    ensure!(
        r.code == Some(0),
        "restoring workspace security flags: {r:?}"
    );
    println!("ok mount move and insecure remount fail closed");

    let r = vm.exec(root_cmd("umount /workspace")).await?;
    ensure!(r.code == Some(0), "unmounting workspace: {r:?}");
    ensure!(
        matches!(
            workspace_write_event(vm, "after-unmount", "PWNED").await?,
            GuestEvent::Error { .. }
        ),
        "detached workspace descriptor was accepted"
    );
    let r = vm
        .exec(root_cmd(
            "test \"$(cat /tmp/workspace-outside/sentinel)\" = OUTSIDE",
        ))
        .await?;
    ensure!(
        r.code == Some(0),
        "outside sentinel changed after unmount: {r:?}"
    );
    println!("ok unmount and stale mount identity fail closed");
    Ok(())
}

async fn terminal(vm: &TestVm) -> anyhow::Result<()> {
    let mut t = vm
        .request(&GuestRequest::Terminal {
            rows: 24,
            cols: 80,
            env: [("ANASTRO_T".to_owned(), "from-spec".to_owned())].into(),
            session: None,
        })
        .await?;
    t.w.write_all(b"stty size; echo M$((40+2)) \"$ANASTRO_T\"-seen\r")
        .await?;
    expect(&mut t, "24 80").await?;
    expect(&mut t, "M42 from-spec-seen").await?;
    let resize = resize_sequence(WinSize {
        rows: 50,
        cols: 132,
    });
    t.w.write_all(format!("{resize}stty size\r").as_bytes())
        .await?;
    expect(&mut t, "50 132").await?;
    t.w.write_all(b"exit\r").await?;
    let mut rest = Vec::new();
    timeout(Duration::from_secs(5), t.r.read_to_end(&mut rest))
        .await
        .context("the terminal stayed open after exit")??;
    Ok(())
}

/// Reads the terminal until `want` shows up.
async fn expect(t: &mut Conn, want: &str) -> anyhow::Result<()> {
    let mut seen = String::new();
    let mut buf = [0u8; 4096];
    timeout(Duration::from_secs(10), async {
        while !seen.contains(want) {
            let n = t.r.read(&mut buf).await?;
            if n == 0 {
                bail!("the terminal closed; it showed {seen:?}");
            }
            seen.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        Ok(())
    })
    .await
    .with_context(|| format!("waiting for {want:?}"))?
}
