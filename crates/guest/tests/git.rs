//! Git workflows in isolated repositories and a fake credential broker.
use std::{
    path::{Path, PathBuf},
    process::Command,
};

struct Repo(PathBuf);
impl Repo {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "anastro-git-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let repo = Self(path);
        repo.git(&["init"]);
        repo.git(&["config", "user.name", "Test"]);
        repo.git(&["config", "user.email", "test@example.com"]);
        repo
    }
    fn git(&self, args: &[&str]) -> String {
        let result = Command::new("git")
            .args(args)
            .current_dir(&self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn helper() -> PathBuf {
    std::fs::canonicalize(env!("CARGO_BIN_EXE_git-credential-anastro")).unwrap()
}
fn workflow(repo: &Path, op: &str, args: &[&str]) -> std::process::Output {
    Command::new(helper())
        .arg(op)
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ANASTRO_GIT_BRANCH_PREFIX", "agents/")
        .env("ANASTRO_GIT_SLUG", "thread-123")
        .env("ANASTRO_GIT_SIGNING", "unsigned")
        .env(
            "ANASTRO_GIT_TRAILERS",
            "Co-authored-by: Alice <alice@example.com>",
        )
        .output()
        .unwrap()
}

#[test]
fn prefixed_branches_and_automatic_trailers_without_network() {
    let repo = Repo::new();
    repo.git(&["commit", "--allow-empty", "-m", "Initial"]);
    assert!(workflow(&repo.0, "branch", &[]).status.success());
    assert_eq!(
        repo.git(&["branch", "--show-current"]).trim(),
        "agents/thread-123"
    );
    assert!(!workflow(&repo.0, "branch", &["../main"]).status.success());
    let hooks = repo.0.join("hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("commit-msg");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n{}",
            include_str!("../src/git-hook.sh").replace("@helper@", helper().to_str().unwrap())
        ),
    )
    .unwrap();
    let local_hook = repo.0.join(".git/hooks/commit-msg");
    std::fs::write(&local_hook, "#!/bin/sh\necho local-hook-ran >> \"$1\"\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&local_hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    repo.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    std::fs::write(repo.0.join("file.txt"), "staged\n").unwrap();
    repo.git(&["add", "file.txt"]);
    let result = workflow(&repo.0, "commit", &["Change file"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let message = repo.git(&["log", "-1", "--format=%B"]);
    assert!(message.contains("Co-authored-by: Alice <alice@example.com>"));
    assert!(message.contains("local-hook-ran"));
    let message_file = repo.0.join("message");
    std::fs::write(&message_file, &message).unwrap();
    assert!(
        workflow(&repo.0, "trailers", &[message_file.to_str().unwrap()])
            .status
            .success()
    );
    assert_eq!(
        std::fs::read_to_string(message_file)
            .unwrap()
            .matches("Co-authored-by:")
            .count(),
        1
    );
}

#[tokio::test]
async fn gh_gets_one_repository_token_in_its_child_environment() {
    use anastro_agent_proto::{
        guest::{read_frame, write_frame},
        secrets::{GitCredential, HostReply, HostRequest},
    };
    let repo = Repo::new();
    let socket = repo.0.join("host.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let broker = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let Some(HostRequest::GitCredential(request)) = read_frame(&mut stream).await.unwrap()
        else {
            panic!("credential request")
        };
        assert_eq!(request.host, "github.com");
        assert_eq!(request.path.as_deref(), Some("acme/api"));
        write_frame(
            &mut stream,
            &HostReply::GitCredential(GitCredential {
                username: "x-access-token".into(),
                password: "short-lived-test-token".into(),
                expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
            }),
        )
        .await
        .unwrap();
    });
    // sh stands in for gh and asserts the environment without printing its token.
    let result = tokio::process::Command::new(helper()).args(["gh","/bin/sh","-c","test \"$GH_TOKEN\" = short-lived-test-token && test \"$GH_REPO\" = acme/api && test \"$GH_HOST\" = github.com"])
        .env("ANASTRO_HOST_SOCKET",&socket).env("GH_REPO","acme/api").env("GH_TOKEN","old").current_dir(&repo.0).output().await.unwrap();
    broker.await.unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.is_empty());
    assert!(!repo.0.join("hosts.yml").exists());
}

#[test]
fn api_commit_updates_head_and_preserves_unstaged_changes() {
    use std::io::{Read, Write};
    let repo = Repo::new();
    std::fs::write(repo.0.join("file.txt"), "before\n").unwrap();
    repo.git(&["add", "file.txt"]);
    repo.git(&["commit", "-m", "Initial"]);
    repo.git(&["switch", "-c", "agents/task"]);
    let remote = repo.0.join("remote.git");
    repo.git(&[
        "clone",
        "--bare",
        repo.0.to_str().unwrap(),
        remote.to_str().unwrap(),
    ]);
    repo.git(&["remote", "add", "origin", "https://github.com/acme/api.git"]);
    repo.git(&[
        "config",
        &format!("url.{}.insteadOf", remote.display()),
        "https://github.com/acme/api.git",
    ]);
    std::fs::write(repo.0.join("file.txt"), "staged\n").unwrap();
    repo.git(&["add", "file.txt"]);
    std::fs::write(repo.0.join("file.txt"), "unstaged\n").unwrap();
    let head = repo.git(&["rev-parse", "HEAD"]).trim().to_owned();
    let staged_tree = repo.git(&["write-tree"]).trim().to_owned();
    // The fake GitHub creates the requested commit in a separate bare repository.
    // Its signature is a contract fixture; no real signature is asserted here.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let root = repo.0.clone();
    let fake = std::thread::spawn(move || {
        let (mut connection, _) = server.accept().unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0; 4096];
        let body_start = loop {
            let n = connection.read(&mut buffer).unwrap();
            assert_ne!(n, 0);
            bytes.extend_from_slice(&buffer[..n]);
            if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
        };
        let headers = String::from_utf8_lossy(&bytes[..body_start]);
        let length: usize = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse().unwrap())
            })
            .unwrap();
        while bytes.len() < body_start + length {
            let n = connection.read(&mut buffer).unwrap();
            assert_ne!(n, 0);
            bytes.extend_from_slice(&buffer[..n]);
        }
        let request: serde_json::Value =
            serde_json::from_slice(&bytes[body_start..body_start + length]).unwrap();
        assert_eq!(request["repo"], "acme/api");
        assert_eq!(request["branch"], "agents/task");
        assert_eq!(request["expected_head"], head);
        assert_eq!(
            request["additions"][0]["contents"],
            data_encoding::BASE64.encode(b"staged\n")
        );
        let result = Command::new("git")
            .args([
                "commit-tree",
                &staged_tree,
                "-p",
                &head,
                "-m",
                "Signed fixture",
            ])
            .current_dir(&root)
            .env("GIT_AUTHOR_NAME", "GitHub fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "GitHub fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(result.status.success());
        let sha = String::from_utf8(result.stdout).unwrap().trim().to_owned();
        // Push only to this test's file-backed bare repository.
        assert!(
            Command::new("git")
                .args([
                    "push",
                    remote.to_str().unwrap(),
                    &format!("{sha}:refs/heads/agents/task")
                ])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let body =
            serde_json::json!({"sha":sha,"verified":true,"acting_as":"fixture[bot]"}).to_string();
        write!(connection,"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",body.len()).unwrap();
        sha
    });
    let result = Command::new(helper())
        .args(["commit", "Change file"])
        .current_dir(&repo.0)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ANASTRO_GIT_SIGNING", "verified")
        .env("ANASTRO_GIT_BRANCH_PREFIX", "agents/")
        .env(
            "ANASTRO_GIT_BROKER_URL",
            format!("http://{address}/v1/git-commit"),
        )
        .output()
        .unwrap();
    let sha = fake.join().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD"]).trim(), sha);
    assert!(repo.git(&["diff", "--cached"]).is_empty());
    assert_eq!(
        std::fs::read_to_string(repo.0.join("file.txt")).unwrap(),
        "unstaged\n"
    );
    assert!(repo.git(&["diff"]).contains("+unstaged"));
}
