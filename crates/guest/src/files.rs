//! Saving a file a person edited in the web UI (§13.11): the guest agent
//! replaces it in the workspace as an editor would, so the write reaches the
//! host's mount the way a command's does, and is in the next checkpoint.

use std::fs;
use std::io;
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};

use anastro_agent_proto::{FileWritten, WriteFile};
use data_encoding::BASE64;
use sha2::{Digest, Sha256};

pub fn sha256_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Written(FileWritten),
    /// The file doesn't hold what the writer read: the SHA-256 of what it
    /// holds, `None` if it's gone.
    Conflict(Option<String>),
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

/// Replace `req.path` under `root` with `req.content`, unless it no longer
/// holds what `expected_sha256` says. Without an expected hash, a symlink is
/// written through if it stays in `root`. Conditional writes accept only a
/// regular file reached without symlinks. The new contents go to a file beside
/// it and are atomically installed with its mode, so nothing reads half a save.
pub fn write(root: &Path, req: &WriteFile) -> io::Result<Outcome> {
    write_with(root, req, crate::workspace_io::write_file_if_hash)
}

type CompareAndWrite =
    fn(&Path, &str, &str, &[u8]) -> anyhow::Result<crate::workspace_io::ConditionalWrite>;

fn write_with(
    root: &Path,
    req: &WriteFile,
    compare_and_write: CompareAndWrite,
) -> io::Result<Outcome> {
    let rel = Path::new(&req.path);
    if req.path.is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(invalid(format!(
            "{:?} isn't a path relative to the workspace",
            req.path
        )));
    }
    let data = BASE64
        .decode(req.content.as_bytes())
        .map_err(|e| invalid(format!("the contents aren't base64: {e}")))?;
    let root = fs::canonicalize(root)?;
    if let Some(expected) = &req.expected_sha256 {
        return match compare_and_write(&root, &req.path, expected, &data) {
            Ok(crate::workspace_io::ConditionalWrite::Written) => {
                Ok(Outcome::Written(FileWritten {
                    sha256: sha256_hex(&data),
                }))
            }
            Ok(crate::workspace_io::ConditionalWrite::Conflict(actual)) => {
                Ok(Outcome::Conflict(actual))
            }
            Err(error) => Err(invalid(format!(
                "cannot compare {} safely: {error}; expected a stable, non-sparse regular file no larger than {} bytes",
                req.path,
                crate::workspace_io::WRITE_HASH_MAX
            ))),
        };
    }
    let path = root.join(rel);
    let target = match fs::canonicalize(&path) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(&path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{} links to nothing", req.path),
                ));
            }
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(invalid(format!("{} has no parent", req.path)));
            };
            fs::canonicalize(parent)?.join(name)
        }
        Err(e) => return Err(e),
    };
    if !target.starts_with(&root) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} links outside the workspace", req.path),
        ));
    }
    let meta = match fs::metadata(&target) {
        Ok(m) if m.is_dir() => return Err(invalid(format!("{} is a directory", req.path))),
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(invalid(format!("{} has no parent", req.path)));
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = dir.join(format!(
        ".{}.anastro-save-{}-{nanos}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let written = (|| {
        fs::write(&tmp, &data)?;
        if let Some(m) = &meta {
            fs::set_permissions(&tmp, m.permissions())?;
        }
        fs::rename(&tmp, &target)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(Outcome::Written(FileWritten {
        sha256: sha256_hex(&data),
    }))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::*;

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn dir(name: &str) -> Dir {
        let d =
            std::env::temp_dir().join(format!("anastro-guest-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("src")).unwrap();
        Dir(d)
    }

    fn req(path: &str, content: &str, expected: Option<&str>) -> WriteFile {
        WriteFile {
            path: path.into(),
            content: BASE64.encode(content.as_bytes()),
            expected_sha256: expected.map(Into::into),
        }
    }

    fn compare_for_test(
        root: &Path,
        path: &str,
        expected: &str,
        data: &[u8],
    ) -> anyhow::Result<crate::workspace_io::ConditionalWrite> {
        crate::workspace_io::write_file_if_hash_for_test(
            root,
            path,
            expected,
            data,
            crate::workspace_io::WRITE_HASH_MAX,
            || {},
            || {},
        )
    }

    fn write_for_test(root: &Path, request: &WriteFile) -> io::Result<Outcome> {
        write_with(root, request, compare_for_test)
    }

    #[test]
    fn writes_keeping_the_mode_and_refuses_a_changed_file() {
        let d = dir("write");
        let file = d.0.join("src/main.rs");
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();

        let out =
            write_for_test(&d.0, &req("src/main.rs", "new", Some(&sha256_hex(b"old")))).unwrap();
        assert_eq!(
            out,
            Outcome::Written(FileWritten {
                sha256: sha256_hex(b"new")
            })
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            fs::read_dir(d.0.join("src")).unwrap().count(),
            1,
            "no temporary file left"
        );

        // Saved over what was read: what it holds now is someone else's.
        let out =
            write_for_test(&d.0, &req("src/main.rs", "mine", Some(&sha256_hex(b"old")))).unwrap();
        assert_eq!(out, Outcome::Conflict(Some(sha256_hex(b"new"))));
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        let out =
            write_for_test(&d.0, &req("src/gone.rs", "x", Some(&sha256_hex(b"old")))).unwrap();
        assert_eq!(out, Outcome::Conflict(None));

        let oversized = fs::File::create(d.0.join("src/oversized")).unwrap();
        oversized
            .set_len(crate::workspace_io::WRITE_HASH_MAX as u64 + 1)
            .unwrap();
        let error = write_for_test(&d.0, &req("src/oversized", "x", Some(&sha256_hex(b"old"))))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(
            error.to_string().contains(
                "expected a stable, non-sparse regular file no larger than 67108864 bytes"
            ),
            "{error}"
        );

        // Without a hash it's replaced, or made.
        write(&d.0, &req("src/main.rs", "forced", None)).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "forced");
        write(&d.0, &req("new.txt", "made", None)).unwrap();
        assert_eq!(fs::read_to_string(d.0.join("new.txt")).unwrap(), "made");
    }

    #[test]
    fn stays_in_the_workspace() {
        let d = dir("escape");
        for path in ["", "../x", "/etc/passwd", "src/../../x", "./x"] {
            let e = write(&d.0, &req(path, "x", None)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{path}");
        }
        assert_eq!(
            write(&d.0, &req("src", "x", None)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let outside = dir("outside");
        fs::write(outside.0.join("f"), "theirs").unwrap();
        std::os::unix::fs::symlink(outside.0.join("f"), d.0.join("link")).unwrap();
        assert_eq!(
            write(&d.0, &req("link", "x", None)).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read_to_string(outside.0.join("f")).unwrap(), "theirs");
        std::os::unix::fs::symlink(outside.0.join("nothing"), d.0.join("dangling")).unwrap();
        assert_eq!(
            write(&d.0, &req("dangling", "x", None)).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(
            fs::symlink_metadata(d.0.join("dangling"))
                .unwrap()
                .is_symlink()
        );
        fs::write(d.0.join("src/target"), "before").unwrap();
        std::os::unix::fs::symlink("src/target", d.0.join("inside")).unwrap();
        write(&d.0, &req("inside", "through", None)).unwrap();
        assert_eq!(
            fs::read_to_string(d.0.join("src/target")).unwrap(),
            "through"
        );
        assert!(
            fs::symlink_metadata(d.0.join("inside"))
                .unwrap()
                .is_symlink()
        );
    }
}
