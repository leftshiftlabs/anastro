//! Git smart HTTP policy shared by the host gateway and control plane.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitRequest {
    pub repo: String,
    pub branch: String,
    pub expected_head: String,
    pub message: String,
    pub additions: Vec<FileAddition>,
    pub deletions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileAddition {
    pub path: String,
    /// Base64 encoded blob content, as GitHub's FileAddition requires.
    pub contents: String,
}

pub fn branch_allowed(branch: &str, prefix: &str) -> bool {
    branch != "@"
        && !branch.bytes().any(|b| b <= 0x20 || b == 0x7f)
        && branch.starts_with(prefix)
        && branch.len() > prefix.len()
        && !branch.starts_with('-')
        && !branch.contains([' ', '~', '^', ':', '?', '*', '[', '\\', '\0', '\n', '\r'])
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch.contains("//")
        && !branch.ends_with(['/', '.'])
        && branch
            .split('/')
            .all(|s| !s.starts_with('.') && !s.ends_with(".lock"))
}

/// Check every ref command before allowing any pack bytes upstream. Fail closed on
/// malformed packets, signed pushes and unsupported extensions. Pack data starts
/// after the command-list flush and is not interpreted as ref commands.
pub fn check_push(mut body: &[u8], prefix: &str) -> Result<(), &'static str> {
    let mut commands = 0;
    loop {
        if body.len() < 4 {
            return Err("truncated receive-pack command");
        }
        let len = std::str::from_utf8(&body[..4])
            .ok()
            .and_then(|v| usize::from_str_radix(v, 16).ok())
            .ok_or("invalid packet length")?;
        body = &body[4..];
        if len == 0 {
            return if commands > 0 {
                Ok(())
            } else {
                Err("no push commands")
            };
        }
        if len < 4 || len - 4 > body.len() {
            return Err("truncated receive-pack packet");
        }
        let packet = &body[..len - 4];
        body = &body[len - 4..];
        let command = packet
            .split(|c| *c == 0)
            .next()
            .ok_or("missing ref command")?;
        let command = std::str::from_utf8(command)
            .map_err(|_| "invalid ref command")?
            .trim_end_matches('\n');
        let fields: Vec<_> = command.split(' ').collect();
        if fields.len() != 3
            || fields[..2]
                .iter()
                .any(|v| ![40, 64].contains(&v.len()) || !v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("invalid ref command");
        }
        let branch = fields[2]
            .strip_prefix("refs/heads/")
            .ok_or("only branch refs may be pushed")?;
        if !branch_allowed(branch, prefix) {
            return Err("push is outside the organization's branch prefix");
        }
        commands += 1;
    }
}

/// Append rendered trailers once. Shared by the local hook and API commits.
pub fn with_trailers(message: &str, trailers: &str) -> String {
    let mut out = message.trim_end().to_owned();
    let missing: Vec<_> = trailers
        .lines()
        .filter(|t| !t.trim().is_empty() && !message.lines().any(|line| line.trim() == t.trim()))
        .collect();
    if !missing.is_empty() {
        out.push_str("\n\n");
        out.push_str(&missing.join("\n"));
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(branch: &str) -> String {
        let command = format!(
            "{} {} {branch}\0report-status side-band-64k",
            "a".repeat(40),
            "b".repeat(40)
        );
        format!("{:04x}{command}", command.len() + 4)
    }
    #[test]
    fn checks_every_ref_before_the_pack() {
        assert!(
            check_push(
                format!("{}0000PACK", packet("refs/heads/anastro/task")).as_bytes(),
                "anastro/"
            )
            .is_ok()
        );
        for bad in [
            "refs/heads/main",
            "refs/tags/anastro/v1",
            "refs/heads/anastro/../main",
            "refs/heads/anastro/",
            "refs/heads/anastro/x.lock",
        ] {
            assert!(
                check_push(
                    format!("{}{}0000", packet("refs/heads/anastro/ok"), packet(bad)).as_bytes(),
                    "anastro/"
                )
                .is_err(),
                "{bad}"
            );
        }
        for bad in [
            b"".as_slice(),
            b"0000",
            b"ffffx",
            b"0001",
            b"zzzz",
            b"0008oops0000",
        ] {
            assert!(check_push(bad, "anastro/").is_err());
        }
    }
}
