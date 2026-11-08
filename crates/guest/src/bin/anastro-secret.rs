//! `anastro-secret save NAME`: an agent saving a secret it made, to the org's
//! 1Password write vault, without the value passing through its output
//! (§19.7). The value comes from stdin (or a file, or an env var) and goes to
//! the host agent, which adds it to the machine's scrub set and hands it to
//! `apid`. Prints where it went: `saved NAME → op://… (pending approval)`.

use std::io::Read;
use std::process::ExitCode;

use anastro_guest::agent_proto::secrets::{HostReply, HostRequest};
use anastro_guest::host::{self, From};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut save, from) = match host::parse_save(&args) {
        Ok(p) => p,
        Err(usage) => {
            eprintln!("{usage}");
            return ExitCode::from(2);
        }
    };
    let value = match from {
        From::Stdin => {
            let mut v = String::new();
            std::io::stdin()
                .read_to_string(&mut v)
                .map(|_| host::trim_value(v))
        }
        From::File(path) => std::fs::read_to_string(&path).map(host::trim_value),
        From::Env(var) => {
            std::env::var(&var).map_err(|_| std::io::Error::other(format!("${var} isn't set")))
        }
    };
    save.value = match value {
        Ok(v) if !v.is_empty() => v,
        Ok(_) => {
            eprintln!("anastro-secret: the value is empty");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("anastro-secret: reading the value: {e}");
            return ExitCode::FAILURE;
        }
    };
    save.command = host::parent_command();
    match host::ask(&HostRequest::SaveSecret(save)).await {
        Ok(HostReply::Saved(s)) => {
            println!("{}", s.message);
            ExitCode::SUCCESS
        }
        Ok(HostReply::Error { message }) => {
            eprintln!("anastro-secret: {message}");
            ExitCode::FAILURE
        }
        Ok(other) => {
            eprintln!("anastro-secret: unexpected answer {other:?}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("anastro-secret: {e:#}");
            ExitCode::FAILURE
        }
    }
}
