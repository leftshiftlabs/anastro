//! Commands used by the guest's Git hook, branch/commit aliases and gh wrapper.
//! Tokens are handed only to the gh child environment, never to disk.
use crate::{
    agent_proto::secrets::{GitCredentialRequest, HostReply, HostRequest},
    host,
};
use anastro_agent_proto::git::{CommitRequest, FileAddition, branch_allowed, with_trailers};
use anyhow::{Context, bail};
use std::process::{Command, Stdio};

fn git(args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let result = Command::new("git")
        .args(args)
        .output()
        .context("running git")?;
    if !result.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    Ok(result.stdout)
}
fn git_text(args: &[&str]) -> anyhow::Result<String> {
    Ok(String::from_utf8(git(args)?)?.trim().to_owned())
}

fn repository(remote: &str) -> anyhow::Result<String> {
    let path = remote
        .trim()
        .strip_prefix("https://github.com/")
        .or_else(|| remote.trim().strip_prefix("git@github.com:"))
        .or_else(|| remote.trim().strip_prefix("ssh://git@github.com/"))
        .unwrap_or(remote.trim())
        .trim_end_matches('/')
        .trim_end_matches(".git");
    let fields: Vec<_> = path.split('/').collect();
    if fields.len() != 2
        || fields.iter().any(|p| {
            p.is_empty()
                || *p == "."
                || *p == ".."
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        bail!("expected a github.com owner/repository, got {remote}");
    }
    Ok(path.to_ascii_lowercase())
}

pub async fn run(op: &str, args: &[String]) -> anyhow::Result<()> {
    match op {
        "trailers" => {
            let path = args.first().context("missing commit message file")?;
            let message = std::fs::read_to_string(path)?;
            let trailers = std::env::var("ANASTRO_GIT_TRAILERS").unwrap_or_default();
            std::fs::write(path, with_trailers(&message, &trailers))?;
        }
        "branch" => {
            let prefix =
                std::env::var("ANASTRO_GIT_BRANCH_PREFIX").unwrap_or_else(|_| "anastro/".into());
            let slug = args
                .first()
                .cloned()
                .or_else(|| std::env::var("ANASTRO_GIT_SLUG").ok())
                .context("supply a branch slug")?;
            let branch = if slug.starts_with(&prefix) {
                slug
            } else {
                format!("{prefix}{slug}")
            };
            if !branch_allowed(&branch, &prefix) {
                bail!("invalid branch or branch prefix");
            }
            git(&["switch", "-c", &branch])?;
            println!("{branch}");
        }
        "commit" => commit(args).await?,
        "gh" => {
            let executable = args.first().context("missing gh executable")?;
            let args = &args[1..];
            let mut repo = std::env::var("GH_REPO").ok();
            for (index, arg) in args.iter().enumerate() {
                if arg == "--repo" || arg == "-R" {
                    repo = args.get(index + 1).cloned();
                } else if let Some(value) = arg
                    .strip_prefix("--repo=")
                    .or_else(|| arg.strip_prefix("-R").filter(|v| !v.is_empty()))
                {
                    repo = Some(value.to_owned());
                }
            }
            let remote = repo
                .unwrap_or(git_text(&["config", "--get", "remote.origin.url"]).unwrap_or_default());
            if remote.trim().is_empty() {
                bail!(
                    "gh needs a repository to get credentials for: run it inside a clone of one of the project's repositories, or pass --repo owner/name"
                );
            }
            let repo = repository(&remote)?;
            let request = GitCredentialRequest {
                protocol: "https".into(),
                host: "github.com".into(),
                path: Some(repo.clone()),
            };
            let response = host::ask(&HostRequest::GitCredential(request.clone())).await?;
            let HostReply::GitCredential(credential) = response else {
                bail!("GitHub credential broker refused the request: {response:?}");
            };
            let status = Command::new(executable)
                .args(args)
                .env_remove("GITHUB_TOKEN")
                .env("GH_TOKEN", &credential.password)
                .env("GH_HOST", "github.com")
                .env("GH_REPO", repo)
                .status()?;
            if !status.success() {
                // A failed command is never replayed: it may have published already.
                let _ = host::ask(&HostRequest::GitReject(request)).await;
                bail!(
                    "gh exited with {status}; the cached credential was discarded for the next command"
                );
            }
        }
        _ => bail!("unknown git workflow {op}"),
    }
    Ok(())
}

async fn commit(args: &[String]) -> anyhow::Result<()> {
    let message = args.first().context("supply the commit message")?;
    if message.trim().is_empty() {
        bail!("supply a nonempty commit message");
    }
    if std::env::var("ANASTRO_GIT_SIGNING").as_deref() == Ok("unsigned") {
        git(&["commit", "-m", message])?;
        println!("{}", git_text(&["rev-parse", "HEAD"])?);
        return Ok(());
    }
    let repo = repository(&git_text(&["config", "--get", "remote.origin.url"])?)?;
    let branch = git_text(&["symbolic-ref", "--short", "HEAD"])?;
    let prefix = std::env::var("ANASTRO_GIT_BRANCH_PREFIX").unwrap_or_else(|_| "anastro/".into());
    if !branch_allowed(&branch, &prefix) {
        bail!("create a branch with git anastro-branch first");
    }
    let head = git_text(&["rev-parse", "HEAD"])?;
    let remote = git_text(&["ls-remote", "origin", &format!("refs/heads/{branch}")])?;
    if remote.is_empty() {
        bail!("push the branch once before creating an API commit: git push -u origin HEAD");
    }
    if remote.split_whitespace().next() != Some(head.as_str()) {
        bail!("the local and remote heads differ; synchronize them before committing");
    }
    let changes = git(&["diff", "--cached", "--name-status", "-z", "--no-renames"])?;
    let parts: Vec<_> = changes
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .collect();
    let mut additions = Vec::new();
    let mut deletions = Vec::new();
    for pair in parts.as_chunks::<2>().0 {
        let path = std::str::from_utf8(pair[1])?.to_owned();
        if pair[0] == b"D" {
            deletions.push(path);
        } else {
            let entry = git_text(&["ls-files", "--stage", "--", &path])?;
            if !entry.starts_with("100644 ") {
                bail!(
                    "GitHub's file API supports regular files only; use an unsigned git commit for {path}"
                );
            }
            let previous = git_text(&["ls-tree", "HEAD", "--", &path])?;
            if !previous.is_empty() && !previous.starts_with("100644 ") {
                bail!(
                    "GitHub's file API cannot change file modes; use an unsigned git commit for {path}"
                );
            }
            let content = git(&["show", &format!(":{path}")])?;
            additions.push(FileAddition {
                path,
                contents: data_encoding::BASE64.encode(&content),
            });
        }
    }
    if additions.is_empty() && deletions.is_empty() {
        bail!("no staged changes; stage the files to commit with git add");
    }
    let request = CommitRequest {
        repo,
        branch,
        expected_head: head.clone(),
        message: message.clone(),
        additions,
        deletions,
    };
    let json = serde_json::to_vec(&request)?;
    let broker = std::env::var("ANASTRO_GIT_BROKER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:7446/v1/git-commit".into());
    let mut child = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail-with-body",
            "--noproxy",
            "*",
            "--max-time",
            "120",
            "-H",
            "content-type: application/json",
            "--data-binary",
            "@-",
            &broker,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    use std::io::Write;
    child.stdin.take().context("curl stdin")?.write_all(&json)?;
    let result = child.wait_with_output()?;
    if !result.status.success() {
        bail!(
            "GitHub commit failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let reply: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    let sha = reply["sha"]
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("GitHub returned no commit SHA")?;
    // Fetch the signed object before moving HEAD. update-ref compares the old
    // head, and leaves both index and working tree alone, including unstaged edits.
    git(&["fetch", "origin", sha]).with_context(|| {
        format!("commit {sha} was created on GitHub; fetch it before updating local HEAD")
    })?;
    git(&["update-ref", "HEAD", sha, &head]).with_context(|| format!("commit {sha} was created on GitHub, but local HEAD changed; reconcile it before retrying"))?;
    println!("{}", serde_json::to_string(&reply)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_github_repositories() {
        assert_eq!(
            repository("https://github.com/Acme/api.git").unwrap(),
            "acme/api"
        );
        assert_eq!(
            repository("git@github.com:acme/api.git").unwrap(),
            "acme/api"
        );
        for invalid in [
            "https://evil.example/acme/api",
            "acme/../api",
            "../api",
            "acme/api?x=y",
            "acme/api/extra",
        ] {
            assert!(repository(invalid).is_err());
        }
    }
}
