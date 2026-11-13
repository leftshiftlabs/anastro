//! `git-credential-anastro`: git's credential helper in every machine
//! (`credential.helper = anastro`, §19.3). `get` asks the host agent for a
//! GitHub installation token for the repository git names (with
//! `credential.useHttpPath`); `erase` tells it the token failed. Tokens are
//! never written anywhere in the machine: `store` does nothing.

use anastro_guest::agent_proto::secrets::{HostReply, HostRequest};
use anastro_guest::host;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let op = std::env::args().nth(1).unwrap_or_default();
    if matches!(op.as_str(), "trailers" | "branch" | "commit" | "gh") {
        if let Err(error) =
            anastro_guest::git::run(&op, &std::env::args().skip(2).collect::<Vec<_>>()).await
        {
            eprintln!("anastro: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    let attrs = match host::read_attributes(std::io::stdin().lock()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("anastro: reading git's request: {e}");
            return;
        }
    };
    let Some(req) = host::credential_request(&attrs) else {
        return;
    };
    let req = match op.as_str() {
        "get" => HostRequest::GitCredential(req),
        "erase" => HostRequest::GitReject(req),
        _ => return,
    };
    // Whatever goes wrong, git goes on to its next helper: say why on stderr.
    match host::ask(&req).await {
        Ok(HostReply::GitCredential(c)) => print!("{}", host::credential_answer(&c)),
        Ok(HostReply::Done) => {}
        Ok(HostReply::Error { message }) => eprintln!("anastro: {message}"),
        Ok(other) => eprintln!("anastro: unexpected answer {other:?}"),
        Err(e) => eprintln!("anastro: {e:#}"),
    }
}
