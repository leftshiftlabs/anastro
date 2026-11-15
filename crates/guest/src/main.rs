//! `anastro-guest`: PID 1 of a machine's microVM ([`anastro_guest::init`]),
//! which runs itself again as the agent on vsock port
//! [`VSOCK_PORT`](anastro_guest::agent_proto::guest::VSOCK_PORT).
//! `anastro-guest --listen <path>` serves on a Unix socket instead, for tests
//! outside a VM.

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    use anastro_guest::agent::{Listen, serve};
    #[cfg(target_os = "linux")]
    use anastro_guest::agent_proto::guest::VSOCK_PORT;

    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(target_os = "linux")]
    if args.first().is_some_and(|arg| arg == "--attach-cgroup") {
        return anastro_guest::containment::exec_attached(&args);
    }
    let listen = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--version"] => {
            println!("anastro-guest {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        ["--listen", path, "--test-workspace", workspace] => Listen::TestUnix {
            socket: path.into(),
            workspace: workspace.into(),
        },
        #[cfg(target_os = "macos")]
        [
            "--listen",
            path,
            "--trusted-peer-uid",
            trusted_peer_uid,
            "--workspace-owner",
            uid,
            gid,
        ] => Listen::Unix {
            socket: path.into(),
            trusted_peer_uid: trusted_peer_uid.parse()?,
            workspace_owner: anastro_guest::workspace_io::WorkspaceOwner {
                uid: uid.parse()?,
                gid: gid.parse()?,
            },
        },
        #[cfg(target_os = "linux")]
        ["--listen", path] => Listen::Unix(path.into()),
        #[cfg(target_os = "linux")]
        [] if std::process::id() == 1 => anastro_guest::init::run(),
        #[cfg(target_os = "linux")]
        [] => Listen::Vsock(VSOCK_PORT),
        _ => anyhow::bail!(
            "usage: anastro-guest [--listen <unix socket> --trusted-peer-uid <uid> --workspace-owner <uid> <gid> | --listen <unix socket> --test-workspace <directory>]"
        ),
    };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(serve(listen))
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("anastro-guest runs inside a Linux microVM")
}
