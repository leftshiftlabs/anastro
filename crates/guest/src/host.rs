//! What programs inside a machine ask its host agent for (§19.3, §19.7):
//! `git-credential-anastro`, git's credential helper, and `anastro-secret`,
//! which saves a secret without printing it. Each request is one connection
//! to the host's vsock port [`HOST_PORT`]; `ANASTRO_HOST_SOCKET` names a Unix
//! socket instead, for tests outside a VM.

use std::collections::BTreeMap;
use std::io::{self, BufRead};

use anastro_agent_proto::guest::{read_frame, write_frame};
use anastro_agent_proto::secrets::{
    GitCredential, GitCredentialRequest, HOST_PORT, HostReply, HostRequest, SaveSecret,
};
use tokio::io::{AsyncRead, AsyncWrite};

pub async fn ask(req: &HostRequest) -> anyhow::Result<HostReply> {
    if let Some(path) = std::env::var_os("ANASTRO_HOST_SOCKET") {
        let mut s = tokio::net::UnixStream::connect(path).await?;
        return exchange(&mut s, req).await;
    }
    #[cfg(target_os = "linux")]
    {
        use tokio_vsock::{VMADDR_CID_HOST, VsockAddr, VsockStream};
        let mut s = VsockStream::connect(VsockAddr::new(VMADDR_CID_HOST, HOST_PORT)).await?;
        exchange(&mut s, req).await
    }
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("no host agent: this runs inside a machine (vsock port {HOST_PORT})")
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    req: &HostRequest,
) -> anyhow::Result<HostReply> {
    write_frame(s, req).await?;
    read_frame(s)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the host agent closed the connection"))
}

/// Git's `key=value` lines, up to a blank line.
pub fn read_attributes(r: impl BufRead) -> io::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for line in r.lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.insert(k.to_owned(), v.to_owned());
        }
    }
    Ok(out)
}

/// The request git's attributes describe; only HTTPS gets credentials.
pub fn credential_request(attrs: &BTreeMap<String, String>) -> Option<GitCredentialRequest> {
    let protocol = attrs.get("protocol")?.clone();
    let host = attrs.get("host")?.clone();
    (protocol == "https").then(|| GitCredentialRequest {
        protocol,
        host,
        path: attrs.get("path").cloned(),
    })
}

/// What git reads back from `get`.
pub fn credential_answer(c: &GitCredential) -> String {
    format!(
        "username={}\npassword={}\npassword_expiry_utc={}\n",
        c.username,
        c.password,
        c.expires_at.unix_timestamp()
    )
}

pub const SAVE_USAGE: &str =
    "usage: anastro-secret save NAME [--kind api-credential|password|secure-note|document] \
[--host HOST] [--bind] [--replace] [--from-file PATH | --from-env VAR]
The value is read from stdin unless --from-file or --from-env say otherwise; it's never printed.";

/// Where the value comes from.
#[derive(Debug, PartialEq, Eq)]
pub enum From {
    Stdin,
    File(String),
    Env(String),
}

/// `anastro-secret save ...`, parsed; the value still to read.
pub fn parse_save(args: &[String]) -> Result<(SaveSecret, From), String> {
    let mut it = args.iter();
    match it.next().map(String::as_str) {
        Some("save") => {}
        _ => return Err(SAVE_USAGE.into()),
    }
    let mut save = SaveSecret {
        name: String::new(),
        value: String::new(),
        kind: "api-credential".into(),
        host: None,
        bind: false,
        replace: false,
        command: None,
    };
    let mut from = From::Stdin;
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--kind" => save.kind = value()?,
            "--host" => save.host = Some(value()?),
            "--bind" => save.bind = true,
            "--replace" => save.replace = true,
            "--from-file" => from = From::File(value()?),
            "--from-env" => from = From::Env(value()?),
            s if s.starts_with('-') => return Err(format!("unknown option {s}\n{SAVE_USAGE}")),
            name if save.name.is_empty() => save.name = name.to_owned(),
            extra => return Err(format!("unexpected {extra:?}\n{SAVE_USAGE}")),
        }
    }
    if save.name.is_empty() {
        return Err(SAVE_USAGE.into());
    }
    Ok((save, from))
}

/// A value read from stdin or a file loses one trailing newline, the one
/// `echo` and `jq -r` add.
pub fn trim_value(mut v: String) -> String {
    if v.ends_with('\n') {
        v.pop();
        if v.ends_with('\r') {
            v.pop();
        }
    }
    v
}

/// The command line of the shell that ran us: what produced the value, for
/// the approval card (§19.7).
pub fn parent_command() -> Option<String> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let ppid: u32 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    let raw = std::fs::read(format!("/proc/{ppid}/cmdline")).ok()?;
    let args: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    // `bash -lc <command>`: the command itself.
    match &args[..] {
        [_, flag, command, ..] if flag.starts_with('-') && flag.ends_with('c') => {
            Some(command.clone())
        }
        _ => (!args.is_empty()).then(|| args.join(" ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_protocol() {
        let attrs = read_attributes(
            &b"protocol=https\nhost=github.com\npath=acme/api.git\n\nignored=1\n"[..],
        )
        .unwrap();
        let req = credential_request(&attrs).unwrap();
        assert_eq!(req.path.as_deref(), Some("acme/api.git"));
        let mut ssh = attrs.clone();
        ssh.insert("protocol".into(), "ssh".into());
        assert!(credential_request(&ssh).is_none());
        let answer = credential_answer(&GitCredential {
            username: "x-access-token".into(),
            password: "ghs_1".into(),
            expires_at: time::OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap(),
        });
        assert_eq!(
            answer,
            "username=x-access-token\npassword=ghs_1\npassword_expiry_utc=1800000000\n"
        );
    }

    #[test]
    fn save_arguments() {
        let args = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let (save, from) = parse_save(&args(
            "save STRIPE_RESTRICTED_KEY --kind api-credential --host api.stripe.com --bind",
        ))
        .unwrap();
        assert_eq!(save.name, "STRIPE_RESTRICTED_KEY");
        assert_eq!(save.host.as_deref(), Some("api.stripe.com"));
        assert!(save.bind && !save.replace);
        assert_eq!(from, From::Stdin);
        let (_, from) = parse_save(&args("save K --from-env TOKEN")).unwrap();
        assert_eq!(from, From::Env("TOKEN".into()));
        assert!(parse_save(&args("save")).is_err());
        assert!(parse_save(&args("save K --nope")).is_err());
        assert!(parse_save(&args("save K --host")).is_err());
        assert_eq!(trim_value("v\n".into()), "v");
        assert_eq!(trim_value("v\n\n".into()), "v\n");
    }

    #[tokio::test]
    async fn asks_over_a_socket() {
        let dir = std::env::temp_dir().join(format!("anastro-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("host.sock");
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let req: HostRequest = read_frame(&mut s).await.unwrap().unwrap();
            assert!(matches!(req, HostRequest::GitReject(_)));
            write_frame(&mut s, &HostReply::Done).await.unwrap();
        });
        let mut s = tokio::net::UnixStream::connect(&path).await.unwrap();
        let reply = exchange(
            &mut s,
            &HostRequest::GitReject(GitCredentialRequest {
                protocol: "https".into(),
                host: "github.com".into(),
                path: None,
            }),
        )
        .await
        .unwrap();
        assert!(matches!(reply, HostReply::Done));
        std::fs::remove_dir_all(dir).ok();
    }
}
