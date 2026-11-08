//! `anastro-guest`: PID 1 of a machine's microVM ([`anastro_guest::init`]),
//! which runs itself again as the agent on vsock port
//! [`VSOCK_PORT`](anastro_guest::agent_proto::guest::VSOCK_PORT).
//! `anastro-guest --listen <path>` serves on a Unix socket instead, for tests
//! outside a VM.

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use anastro_guest::agent::{Listen, serve};
    use anastro_guest::agent_proto::guest::VSOCK_PORT;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let listen = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--version"] => {
            println!("anastro-guest {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        ["--listen", path] => Listen::Unix(path.into()),
        [] if std::process::id() == 1 => anastro_guest::init::run(),
        [] => Listen::Vsock(VSOCK_PORT),
        _ => anyhow::bail!("usage: anastro-guest [--listen <unix socket>]"),
    };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(serve(listen))
}

#[cfg(not(target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("anastro-guest runs inside a Linux microVM")
}
