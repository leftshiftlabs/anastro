use std::ffi::{OsStr, OsString};
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, Stat};
use zeroize::Zeroizing;

use crate::SecretKey;

const KEY_BYTES: usize = 32;
const TEMP_ATTEMPTS: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Checkpoint {
    DirectoryCreated(usize),
    DirectoryVerified(usize),
    BeforeParentSync(usize),
    ParentSynced(usize),
    DirectoryOpened,
    TemporaryCreated,
    TemporaryWritten,
    TemporarySynced,
    BeforePublication,
    Published,
    BeforeDirectorySync,
    DirectorySynced,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReadCheckpoint {
    DirectoryOpened(usize),
    KeyOpened,
}

pub(crate) fn load_or_create(path: &Path) -> anyhow::Result<SecretKey> {
    load_or_create_with(path, |_| Ok(()))
}

pub(crate) fn load(path: &Path) -> anyhow::Result<SecretKey> {
    load_with(path, |_| Ok(()))
}

fn load_with(
    path: &Path,
    mut checkpoint: impl FnMut(ReadCheckpoint) -> anyhow::Result<()>,
) -> anyhow::Result<SecretKey> {
    let key_path = KeyPath::open_existing(path, &mut checkpoint)?;
    key_path
        .load_with(&mut checkpoint)
        .map_err(|error| error.into_anyhow(path))
}

fn load_or_create_with(
    path: &Path,
    mut checkpoint: impl FnMut(Checkpoint) -> anyhow::Result<()>,
) -> anyhow::Result<SecretKey> {
    let key_path = KeyPath::open_durable(path, &mut checkpoint)?;
    checkpoint(Checkpoint::DirectoryOpened)?;
    match key_path.load() {
        Ok(key) => return sync_and_reload(&key_path, path, key, &mut checkpoint),
        Err(error) if error.is_missing() => {}
        Err(error) => return Err(error.into_anyhow(path)),
    }

    let key = SecretKey::generate();
    let bytes = Zeroizing::new(key.to_bytes());
    let mut temporary = Temporary::create(&key_path)?;
    checkpoint(Checkpoint::TemporaryCreated)?;
    write_all(&temporary.file, bytes.as_ref())
        .with_context(|| format!("writing private key temporary for {}", path.display()))?;
    checkpoint(Checkpoint::TemporaryWritten)?;
    rustix::fs::fsync(&temporary.file)
        .with_context(|| format!("syncing private key temporary for {}", path.display()))?;
    checkpoint(Checkpoint::TemporarySynced)?;
    temporary.verify(&key_path)?;
    key_path.verify_chain()?;
    checkpoint(Checkpoint::BeforePublication)?;

    match rustix::fs::renameat_with(
        key_path.directory(),
        temporary.name.as_os_str(),
        key_path.directory(),
        key_path.name(),
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {
            temporary.live = false;
            checkpoint(Checkpoint::Published)?;
            sync_key_directory(&key_path, path, &mut checkpoint)?;
            key_path.verify_chain()?;
            verify_published(&key_path, &temporary.file)?;
            Ok(key)
        }
        Err(error) if error == rustix::io::Errno::EXIST => {
            temporary.cleanup(&key_path)?;
            key_path.verify_chain()?;
            let winner = key_path
                .load()
                .map_err(|error| error.into_anyhow(path))
                .context("another process published an invalid private key")?;
            sync_and_reload(&key_path, path, winner, &mut checkpoint)
                .context("making another process's private key durable")
        }
        Err(error) => {
            Err(error).with_context(|| format!("publishing private key {}", path.display()))
        }
    }
}

fn sync_key_directory(
    key_path: &KeyPath,
    path: &Path,
    checkpoint: &mut impl FnMut(Checkpoint) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    checkpoint(Checkpoint::BeforeDirectorySync)?;
    rustix::fs::fsync(key_path.directory())
        .with_context(|| format!("syncing key directory for {}", path.display()))?;
    checkpoint(Checkpoint::DirectorySynced)
}

fn sync_and_reload(
    key_path: &KeyPath,
    path: &Path,
    key: SecretKey,
    checkpoint: &mut impl FnMut(Checkpoint) -> anyhow::Result<()>,
) -> anyhow::Result<SecretKey> {
    sync_key_directory(key_path, path, checkpoint)?;
    key_path.verify_chain()?;
    let durable = key_path.load().map_err(|error| error.into_anyhow(path))?;
    ensure!(
        durable.public() == key.public(),
        "private key changed while syncing {}",
        path.display()
    );
    Ok(durable)
}

#[derive(Debug)]
enum LoadError {
    Missing,
    Other(anyhow::Error),
}

impl LoadError {
    fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    fn into_anyhow(self, path: &Path) -> anyhow::Error {
        match self {
            Self::Missing => anyhow::anyhow!("private key {} is missing", path.display()),
            Self::Other(error) => error,
        }
    }
}

impl From<anyhow::Error> for LoadError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

struct DirectoryComponent {
    name: OsString,
    descriptor: OwnedFd,
    opened: DirectoryIdentity,
}

struct DirectoryIdentity {
    stat: Stat,
    #[cfg(any(target_os = "android", target_os = "linux"))]
    mount_id: u64,
}

struct KeyPath {
    path: PathBuf,
    directories: Vec<DirectoryComponent>,
    name: OsString,
}

impl KeyPath {
    fn open_existing(
        path: &Path,
        checkpoint: &mut impl FnMut(ReadCheckpoint) -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        Self::open_with(path, false, None, Some(checkpoint))
    }

    fn open_durable(
        path: &Path,
        checkpoint: &mut impl FnMut(Checkpoint) -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        Self::open_with(path, true, Some(checkpoint), None)
    }

    fn open_with(
        path: &Path,
        create_missing: bool,
        mut checkpoint: Option<&mut dyn FnMut(Checkpoint) -> anyhow::Result<()>>,
        mut read_checkpoint: Option<&mut dyn FnMut(ReadCheckpoint) -> anyhow::Result<()>>,
    ) -> anyhow::Result<Self> {
        ensure!(
            path.file_name().is_some(),
            "private-key path must name a file"
        );
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let mut components = parent.components();
        let (base_name, base_path) = if parent.is_absolute() {
            match components.next() {
                Some(Component::RootDir) => {}
                _ => bail!("private-key path has an invalid absolute root"),
            }
            (OsString::from("/"), Path::new("/"))
        } else {
            (OsString::from("."), Path::new("."))
        };
        let base = open_directory(base_path)
            .with_context(|| format!("opening private-key path root for {}", path.display()))?;
        let base_stat = inspect_directory(&base, base_path)?;
        let mut directories = vec![DirectoryComponent {
            name: base_name,
            descriptor: base,
            opened: base_stat,
        }];

        for component in components {
            let name = match component {
                Component::CurDir => continue,
                Component::Normal(name) => name,
                Component::ParentDir | Component::Prefix(_) | Component::RootDir => {
                    bail!(
                        "private-key path {} contains an unsupported component",
                        path.display()
                    )
                }
            };
            let parent = &directories
                .last()
                .expect("base directory is present")
                .descriptor;
            let component_index = directories.len() - 1;
            let mut created = false;
            let descriptor = match rustix::fs::openat(
                parent,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(descriptor) => descriptor,
                Err(error) if error == rustix::io::Errno::NOENT && create_missing => {
                    match rustix::fs::mkdirat(parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                        Ok(()) => {
                            created = true;
                            if let Some(checkpoint) = checkpoint.as_deref_mut() {
                                checkpoint(Checkpoint::DirectoryCreated(component_index))?;
                            }
                        }
                        Err(error) if error == rustix::io::Errno::EXIST => {}
                        Err(error) => {
                            return Err(error).with_context(|| {
                                format!("creating private-key directory for {}", path.display())
                            });
                        }
                    }
                    rustix::fs::openat(
                        parent,
                        name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .with_context(|| {
                        format!("opening new private-key directory for {}", path.display())
                    })?
                }
                Err(error) if error == rustix::io::Errno::NOENT => {
                    bail!("private key {} is missing", path.display());
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("opening private-key directory for {}", path.display())
                    });
                }
            };
            let opened = inspect_directory(&descriptor, path)?;
            if let Some(checkpoint) = read_checkpoint.as_deref_mut() {
                checkpoint(ReadCheckpoint::DirectoryOpened(component_index))?;
            }
            let entry = verify_directory_entry(parent, name, &opened, path)?;
            if created {
                verify_new_directory(&opened, &entry, &directories[component_index].opened, path)?;
            }
            if let Some(checkpoint) = checkpoint.as_deref_mut() {
                checkpoint(Checkpoint::DirectoryVerified(component_index))?;
                checkpoint(Checkpoint::BeforeParentSync(component_index))?;
                rustix::fs::fsync(parent).with_context(|| {
                    format!(
                        "syncing parent of private-key directory for {}",
                        path.display()
                    )
                })?;
                checkpoint(Checkpoint::ParentSynced(component_index))?;
            }
            let after = inspect_directory(&descriptor, path)?;
            ensure_same_directory(&opened, &after, path)?;
            let entry_after = verify_directory_entry(parent, name, &opened, path)?;
            if created {
                verify_new_directory(
                    &after,
                    &entry_after,
                    &directories[component_index].opened,
                    path,
                )?;
            }
            directories.push(DirectoryComponent {
                name: name.to_os_string(),
                descriptor,
                opened,
            });
            verify_directory_chain(path, &directories)?;
        }

        let result = Self {
            path: path.to_owned(),
            directories,
            name: path.file_name().expect("checked above").to_os_string(),
        };
        result.verify_chain()?;
        Ok(result)
    }

    fn directory(&self) -> &OwnedFd {
        &self
            .directories
            .last()
            .expect("key path always has a base directory")
            .descriptor
    }

    fn name(&self) -> &OsStr {
        &self.name
    }

    fn verify_chain(&self) -> anyhow::Result<()> {
        verify_directory_chain(&self.path, &self.directories)
    }

    fn load(&self) -> Result<SecretKey, LoadError> {
        self.load_with(&mut |_| Ok(()))
    }

    fn load_with(
        &self,
        checkpoint: &mut impl FnMut(ReadCheckpoint) -> anyhow::Result<()>,
    ) -> Result<SecretKey, LoadError> {
        let file = match rustix::fs::openat(
            self.directory(),
            self.name(),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(file) => file,
            Err(error) if error == rustix::io::Errno::NOENT => return Err(LoadError::Missing),
            Err(error) => {
                return Err(anyhow::Error::from(error)
                    .context(format!("opening private key {}", self.path.display()))
                    .into());
            }
        };
        let opened = verify_key_file(&file, &self.path)?;
        #[cfg(any(target_os = "android", target_os = "linux"))]
        let opened_mount_id = file_mount_id(&file)?;
        checkpoint(ReadCheckpoint::KeyOpened)?;
        let entry = rustix::fs::statat(self.directory(), self.name(), AtFlags::SYMLINK_NOFOLLOW)
            .with_context(|| format!("checking private key path {}", self.path.display()))?;
        ensure_same_identity(&opened, &entry, "private-key file")?;
        #[cfg(any(target_os = "android", target_os = "linux"))]
        verify_file_mount(self, opened_mount_id)?;
        self.verify_chain()?;

        let mut file = std::fs::File::from(file);
        let mut bytes = Zeroizing::new([0_u8; KEY_BYTES + 1]);
        let mut length = 0;
        while length < bytes.len() {
            let read = file
                .read(&mut bytes[length..])
                .with_context(|| format!("reading private key {}", self.path.display()))?;
            if read == 0 {
                break;
            }
            length += read;
        }
        if length != KEY_BYTES {
            return Err(anyhow::anyhow!(
                "{}: expected exactly {KEY_BYTES} private-key bytes, found {}{}; replace it through a secure migration",
                self.path.display(),
                if length > KEY_BYTES { "more than " } else { "" },
                length.min(KEY_BYTES)
            )
            .into());
        }
        let after = rustix::fs::fstat(&file).map_err(anyhow::Error::from)?;
        ensure_same_file_state(&opened, &after, "private-key file")?;
        let entry = rustix::fs::statat(self.directory(), self.name(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(anyhow::Error::from)?;
        ensure_same_identity(&opened, &entry, "private-key file")?;
        #[cfg(any(target_os = "android", target_os = "linux"))]
        verify_file_mount(self, opened_mount_id)?;
        self.verify_chain()?;

        let key_bytes = <&[u8; KEY_BYTES]>::try_from(&bytes[..KEY_BYTES])
            .expect("the checked key length is 32 bytes");
        Ok(SecretKey::from_bytes(key_bytes))
    }
}

fn verify_directory_chain(path: &Path, directories: &[DirectoryComponent]) -> anyhow::Result<()> {
    let reopened = open_directory(if path.is_absolute() {
        Path::new("/")
    } else {
        Path::new(".")
    })
    .with_context(|| format!("reopening private-key path root for {}", path.display()))?;
    let reopened_stat = inspect_directory(&reopened, path)?;
    ensure_same_directory_identity(
        &directories[0].opened,
        &reopened_stat,
        "private-key path root",
    )?;

    for (index, component) in directories.iter().enumerate() {
        let descriptor = inspect_directory(&component.descriptor, path)?;
        ensure_same_directory(&component.opened, &descriptor, path)?;
        if index > 0 {
            let parent = &directories[index - 1].descriptor;
            verify_directory_entry(parent, component.name.as_os_str(), &component.opened, path)?;
        }
    }
    Ok(())
}

fn open_directory(path: &Path) -> rustix::io::Result<OwnedFd> {
    rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

fn verify_directory(descriptor: &OwnedFd, path: &Path) -> anyhow::Result<Stat> {
    let stat = rustix::fs::fstat(descriptor)?;
    ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
        "private-key path component {} is not a directory",
        path.display()
    );
    let euid = rustix::process::geteuid().as_raw();
    ensure!(
        stat.st_uid == euid || stat.st_uid == 0,
        "private-key path component {} is owned by an untrusted user",
        path.display()
    );
    let mode = stat.st_mode & 0o7777;
    let trusted_sticky = stat.st_uid == 0 && mode & 0o1000 != 0;
    ensure!(
        mode & 0o022 == 0 || trusted_sticky,
        "private-key path component {} is group- or world-writable without trusted sticky-directory protection",
        path.display()
    );
    Ok(stat)
}

fn inspect_directory(descriptor: &OwnedFd, path: &Path) -> anyhow::Result<DirectoryIdentity> {
    let stat = verify_directory(descriptor, path)?;
    #[cfg(any(target_os = "android", target_os = "linux"))]
    let mount_id = directory_mount_id(descriptor)?;
    Ok(DirectoryIdentity {
        stat,
        #[cfg(any(target_os = "android", target_os = "linux"))]
        mount_id,
    })
}

fn verify_directory_entry(
    parent: &OwnedFd,
    name: &OsStr,
    expected: &DirectoryIdentity,
    path: &Path,
) -> anyhow::Result<Stat> {
    let entry = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .with_context(|| format!("checking private-key directory for {}", path.display()))?;
    ensure_same_identity(&expected.stat, &entry, "private-key directory")?;
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        let mount_id = directory_entry_mount_id(parent, name)?;
        ensure!(
            mount_id == expected.mount_id,
            "private-key directory mount changed during private-key access"
        );
    }
    Ok(entry)
}

fn verify_new_directory(
    directory: &DirectoryIdentity,
    entry: &Stat,
    parent: &DirectoryIdentity,
    path: &Path,
) -> anyhow::Result<()> {
    let stat = &directory.stat;
    ensure!(
        stat.st_uid == rustix::process::geteuid().as_raw(),
        "new private-key directory {} is not owned by the current user",
        path.display()
    );
    ensure!(
        stat.st_mode & 0o7777 == 0o700,
        "new private-key directory {} is not mode 0700",
        path.display()
    );
    ensure!(
        stat.st_nlink > 0,
        "new private-key directory {} is unlinked",
        path.display()
    );
    ensure!(
        stat.st_nlink == entry.st_nlink,
        "new private-key directory {} link count changed during verification",
        path.display()
    );
    ensure!(
        stat.st_dev == parent.stat.st_dev,
        "new private-key directory {} crossed a mount boundary",
        path.display()
    );
    #[cfg(any(target_os = "android", target_os = "linux"))]
    ensure!(
        directory.mount_id == parent.mount_id,
        "new private-key directory {} crossed a mount boundary",
        path.display()
    );
    Ok(())
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn directory_mount_id(directory: &OwnedFd) -> anyhow::Result<u64> {
    use rustix::fs::StatxFlags;

    let stat = rustix::fs::statx(directory, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)
        .context("reading private-key directory mount identity")?;
    ensure!(
        stat.stx_mask & StatxFlags::MNT_ID.bits() != 0,
        "the kernel did not report a private-key directory mount identity"
    );
    Ok(stat.stx_mnt_id)
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn directory_entry_mount_id(directory: &OwnedFd, path: &OsStr) -> anyhow::Result<u64> {
    use rustix::fs::StatxFlags;

    let stat = rustix::fs::statx(
        directory,
        path,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
        StatxFlags::MNT_ID,
    )
    .context("reading private-key directory entry mount identity")?;
    ensure!(
        stat.stx_mask & StatxFlags::MNT_ID.bits() != 0,
        "the kernel did not report a private-key directory entry mount identity"
    );
    Ok(stat.stx_mnt_id)
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn file_mount_id(file: &OwnedFd) -> anyhow::Result<u64> {
    use rustix::fs::StatxFlags;

    let stat = rustix::fs::statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)
        .context("reading private-key file mount identity")?;
    ensure!(
        stat.stx_mask & StatxFlags::MNT_ID.bits() != 0,
        "the kernel did not report a private-key file mount identity"
    );
    Ok(stat.stx_mnt_id)
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn verify_file_mount(path: &KeyPath, expected: u64) -> anyhow::Result<()> {
    use rustix::fs::StatxFlags;

    let stat = rustix::fs::statx(
        path.directory(),
        path.name(),
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
        StatxFlags::MNT_ID,
    )
    .context("reading private-key file entry mount identity")?;
    ensure!(
        stat.stx_mask & StatxFlags::MNT_ID.bits() != 0,
        "the kernel did not report a private-key file entry mount identity"
    );
    ensure!(
        stat.stx_mnt_id == expected,
        "private-key file mount changed during private-key access"
    );
    Ok(())
}

fn verify_key_file(descriptor: &OwnedFd, path: &Path) -> anyhow::Result<Stat> {
    let stat = rustix::fs::fstat(descriptor)?;
    ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
        "private key {} is not a regular file",
        path.display()
    );
    ensure!(
        stat.st_nlink == 1,
        "private key {} has {}; expected exactly one link",
        path.display(),
        stat.st_nlink
    );
    ensure!(
        stat.st_uid == rustix::process::geteuid().as_raw(),
        "private key {} is not owned by the current user",
        path.display()
    );
    let mode = stat.st_mode & 0o7777;
    ensure!(
        mode & !0o600 == 0,
        "private key {} has mode {mode:04o}; permissions must be no broader than 0600",
        path.display()
    );
    ensure!(
        stat.st_size == 32,
        "{}: expected exactly {KEY_BYTES} private-key bytes, found {}; replace it through a secure migration",
        path.display(),
        stat.st_size
    );
    Ok(stat)
}

fn write_all(file: &OwnedFd, mut bytes: &[u8]) -> rustix::io::Result<()> {
    while !bytes.is_empty() {
        match rustix::io::write(file, bytes) {
            Ok(0) => return Err(rustix::io::Errno::IO),
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error == rustix::io::Errno::INTR => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn ensure_same_identity(expected: &Stat, actual: &Stat, what: &str) -> anyhow::Result<()> {
    ensure!(
        actual.st_dev == expected.st_dev
            && actual.st_ino == expected.st_ino
            && actual.st_mode == expected.st_mode
            && actual.st_uid == expected.st_uid
            && actual.st_gid == expected.st_gid,
        "{what} was replaced during private-key access"
    );
    Ok(())
}

fn ensure_same_directory(
    expected: &DirectoryIdentity,
    actual: &DirectoryIdentity,
    path: &Path,
) -> anyhow::Result<()> {
    verify_directory_state(&actual.stat, path)?;
    ensure_same_directory_identity(expected, actual, "private-key directory")
}

fn ensure_same_directory_identity(
    expected: &DirectoryIdentity,
    actual: &DirectoryIdentity,
    what: &str,
) -> anyhow::Result<()> {
    ensure_same_identity(&expected.stat, &actual.stat, what)?;
    #[cfg(any(target_os = "android", target_os = "linux"))]
    ensure!(
        expected.mount_id == actual.mount_id,
        "{what} mount changed during private-key access"
    );
    Ok(())
}

fn verify_directory_state(stat: &Stat, path: &Path) -> anyhow::Result<()> {
    ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
        "private-key path component {} stopped being a directory",
        path.display()
    );
    let euid = rustix::process::geteuid().as_raw();
    ensure!(
        stat.st_uid == euid || stat.st_uid == 0,
        "private-key path component {} acquired an untrusted owner",
        path.display()
    );
    let mode = stat.st_mode & 0o7777;
    ensure!(
        mode & 0o022 == 0 || (stat.st_uid == 0 && mode & 0o1000 != 0),
        "private-key path component {} acquired unsafe permissions",
        path.display()
    );
    Ok(())
}

fn ensure_same_file_state(expected: &Stat, actual: &Stat, what: &str) -> anyhow::Result<()> {
    ensure_same_identity(expected, actual, what)?;
    ensure!(
        actual.st_nlink == expected.st_nlink
            && actual.st_size == expected.st_size
            && actual.st_mtime == expected.st_mtime
            && actual.st_mtime_nsec == expected.st_mtime_nsec
            && actual.st_ctime == expected.st_ctime
            && actual.st_ctime_nsec == expected.st_ctime_nsec,
        "{what} changed during private-key access"
    );
    Ok(())
}

struct Temporary {
    directory: OwnedFd,
    name: OsString,
    file: OwnedFd,
    opened: Stat,
    live: bool,
}

impl Temporary {
    fn create(path: &KeyPath) -> anyhow::Result<Self> {
        for _ in 0..TEMP_ATTEMPTS {
            let mut random = [0_u8; 16];
            getrandom::fill(&mut random)
                .map_err(|error| anyhow::anyhow!("OS randomness: {error}"))?;
            let mut suffix = String::with_capacity(random.len() * 2);
            for byte in random {
                use std::fmt::Write as _;
                write!(&mut suffix, "{byte:02x}").expect("writing to a string cannot fail");
            }
            let name = OsString::from(format!(".anastro-key-{suffix}.tmp"));
            let file = match rustix::fs::openat(
                path.directory(),
                name.as_os_str(),
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(file) => file,
                Err(error) if error == rustix::io::Errno::EXIST => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("creating private key temporary for {}", path.path.display())
                    });
                }
            };
            rustix::fs::fchmod(&file, Mode::RUSR | Mode::WUSR)?;
            let opened = rustix::fs::fstat(&file)?;
            let directory = rustix::fs::openat(
                path.directory(),
                ".",
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            return Ok(Self {
                directory,
                name,
                file,
                opened,
                live: true,
            });
        }
        bail!(
            "could not allocate a unique private key temporary for {}",
            path.path.display()
        )
    }

    fn verify(&self, path: &KeyPath) -> anyhow::Result<()> {
        let descriptor = verify_key_file(&self.file, &path.path)?;
        ensure!(
            descriptor.st_mode & 0o777 == 0o600,
            "new private key temporary for {} is not mode 0600",
            path.path.display()
        );
        ensure_same_identity(
            &self.opened,
            &descriptor,
            "private key temporary descriptor",
        )?;
        ensure!(
            descriptor.st_nlink == self.opened.st_nlink,
            "private key temporary acquired a hard link"
        );
        let entry = rustix::fs::statat(
            path.directory(),
            self.name.as_os_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        )?;
        ensure_same_identity(&descriptor, &entry, "private key temporary")
    }

    fn cleanup(&mut self, path: &KeyPath) -> anyhow::Result<()> {
        if !self.live {
            return Ok(());
        }
        let descriptor = rustix::fs::fstat(&self.file)?;
        let entry = match rustix::fs::statat(
            &self.directory,
            self.name.as_os_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(entry) => entry,
            Err(error) if error == rustix::io::Errno::NOENT => {
                self.live = false;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        ensure_same_identity(
            &self.opened,
            &descriptor,
            "private key temporary descriptor",
        )?;
        ensure_same_identity(&descriptor, &entry, "private key temporary cleanup")?;
        ensure!(
            descriptor.st_nlink == 1,
            "refusing to clean a hard-linked private key temporary"
        );
        rustix::fs::unlinkat(&self.directory, self.name.as_os_str(), AtFlags::empty())
            .with_context(|| {
                format!("cleaning private key temporary for {}", path.path.display())
            })?;
        self.live = false;
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.live {
            return;
        }
        let Ok(descriptor) = rustix::fs::fstat(&self.file) else {
            return;
        };
        let Ok(entry) = rustix::fs::statat(
            &self.directory,
            self.name.as_os_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        ) else {
            return;
        };
        if descriptor.st_dev == self.opened.st_dev
            && descriptor.st_ino == self.opened.st_ino
            && descriptor.st_mode == self.opened.st_mode
            && descriptor.st_uid == self.opened.st_uid
            && descriptor.st_dev == entry.st_dev
            && descriptor.st_ino == entry.st_ino
            && descriptor.st_mode == entry.st_mode
            && descriptor.st_uid == entry.st_uid
            && descriptor.st_nlink == 1
        {
            let _ = rustix::fs::unlinkat(&self.directory, self.name.as_os_str(), AtFlags::empty());
        }
    }
}

fn verify_published(path: &KeyPath, file: &OwnedFd) -> anyhow::Result<()> {
    let descriptor = verify_key_file(file, &path.path)?;
    ensure!(
        descriptor.st_mode & 0o777 == 0o600,
        "new private key {} is not mode 0600",
        path.path.display()
    );
    let entry = rustix::fs::statat(path.directory(), path.name(), AtFlags::SYMLINK_NOFOLLOW)?;
    ensure_same_identity(&descriptor, &entry, "published private key")?;
    #[cfg(any(target_os = "android", target_os = "linux"))]
    verify_file_mount(path, file_mount_id(file)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, symlink};
    use std::sync::{Arc, Barrier};

    use super::*;

    fn tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("anastro-private-key-")
            .tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap()
    }

    fn temporary_names(directory: &Path) -> Vec<OsString> {
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn canonical_key_is_created_and_loaded() {
        let directory = tempdir();
        let path = directory.path().join("nested/operator.key");
        let first = load_or_create(&path).unwrap();
        let second = load_or_create(&path).unwrap();
        assert_eq!(first.public(), second.public());
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.nlink(), 1);
        assert_eq!(metadata.len(), 32);
        assert!(temporary_names(path.parent().unwrap()).is_empty());
    }

    #[test]
    fn read_only_load_never_creates_missing_parents_or_key() {
        let directory = tempdir();
        let missing_parent = directory.path().join("missing/nested/operator.key");
        for _ in 0..2 {
            let error = load(&missing_parent).unwrap_err().to_string();
            assert!(error.contains("private key"), "{error}");
            assert!(error.contains("is missing"), "{error}");
            assert!(fs::read_dir(directory.path()).unwrap().next().is_none());
        }

        let existing_parent = directory.path().join("existing");
        fs::create_dir(&existing_parent).unwrap();
        let missing_key = existing_parent.join("operator.key");
        for _ in 0..2 {
            let error = load(&missing_key).unwrap_err().to_string();
            assert!(error.contains("private key"), "{error}");
            assert!(error.contains("is missing"), "{error}");
            assert!(fs::read_dir(&existing_parent).unwrap().next().is_none());
        }
    }

    #[test]
    fn repeated_read_only_loads_do_not_change_key_state() {
        let directory = tempdir();
        let path = directory.path().join("keys/operator.key");
        let created = load_or_create(&path).unwrap();
        let parent = path.parent().unwrap();
        let entries = fs::read_dir(parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        let before = fs::symlink_metadata(&path).unwrap();
        let bytes = fs::read(&path).unwrap();

        assert_eq!(load(&path).unwrap().public(), created.public());
        assert_eq!(load(&path).unwrap().public(), created.public());

        let after = fs::symlink_metadata(&path).unwrap();
        assert_eq!(
            fs::read_dir(parent)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>(),
            entries
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.mode(), before.mode());
        assert_eq!(after.uid(), before.uid());
        assert_eq!(after.gid(), before.gid());
        assert_eq!(after.nlink(), before.nlink());
    }

    #[test]
    fn read_only_load_rejects_symlinked_parent_and_key() {
        let directory = tempdir();
        let real = directory.path().join("real");
        fs::create_dir(&real).unwrap();
        let target = real.join("operator.key");
        fs::write(&target, [7_u8; 32]).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&real, directory.path().join("linked")).unwrap();

        let error = load(&directory.path().join("linked/operator.key"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("opening private-key directory"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), [7_u8; 32]);

        let linked_key = directory.path().join("operator.key");
        symlink(&target, &linked_key).unwrap();
        let error = load(&linked_key).unwrap_err().to_string();
        assert!(error.contains("opening private key"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), [7_u8; 32]);
    }

    #[test]
    fn read_only_load_preserves_permission_errors_without_creating_a_key() {
        if rustix::process::geteuid().is_root() {
            return;
        }
        let directory = tempdir();
        let protected = directory.path().join("protected");
        fs::create_dir(&protected).unwrap();
        fs::set_permissions(&protected, fs::Permissions::from_mode(0o000)).unwrap();
        let path = protected.join("operator.key");

        let error = load(&path).unwrap_err().to_string();
        fs::set_permissions(&protected, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(error.contains("opening private-key directory"), "{error}");
        assert!(!path.exists());
        assert!(fs::read_dir(&protected).unwrap().next().is_none());
    }

    #[test]
    fn read_only_load_detects_directory_rename_race() {
        let root = tempdir();
        let directory = root.path().join("keys");
        fs::create_dir(&directory).unwrap();
        let path = directory.join("operator.key");
        fs::write(&path, SecretKey::generate().to_bytes()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let key_component = path
            .parent()
            .unwrap()
            .components()
            .filter(|component| matches!(component, Component::Normal(_)))
            .count()
            - 1;
        let mut swapped = false;

        let error = load_with(&path, |point| {
            if point == ReadCheckpoint::DirectoryOpened(key_component) && !swapped {
                fs::rename(&directory, root.path().join("old")).unwrap();
                fs::create_dir(&directory).unwrap();
                swapped = true;
            }
            Ok(())
        })
        .unwrap_err()
        .to_string();

        assert!(
            error.contains("replaced during private-key access"),
            "{error}"
        );
        assert!(!path.exists());
        assert!(root.path().join("old/operator.key").exists());
    }

    #[test]
    fn read_only_load_detects_key_rename_race() {
        let directory = tempdir();
        let path = directory.path().join("operator.key");
        let replacement = directory.path().join("replacement.key");
        fs::write(&path, SecretKey::generate().to_bytes()).unwrap();
        fs::write(&replacement, SecretKey::generate().to_bytes()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
        let mut swapped = false;

        let error = load_with(&path, |point| {
            if point == ReadCheckpoint::KeyOpened && !swapped {
                fs::rename(&path, directory.path().join("old.key")).unwrap();
                fs::rename(&replacement, &path).unwrap();
                swapped = true;
            }
            Ok(())
        })
        .unwrap_err()
        .to_string();

        assert!(
            error.contains("replaced during private-key access"),
            "{error}"
        );
    }

    #[test]
    fn predictable_temporary_symlink_is_never_used() {
        let directory = tempdir();
        let path = directory.path().join("operator.key");
        let target = directory.path().join("attacker-readable");
        fs::write(&target, b"unchanged").unwrap();
        symlink(&target, path.with_extension("tmp")).unwrap();
        load_or_create(&path).unwrap();
        assert_eq!(fs::read(target).unwrap(), b"unchanged");
        assert!(path.with_extension("tmp").is_symlink());
    }

    #[test]
    fn destination_symlink_is_rejected() {
        let directory = tempdir();
        let path = directory.path().join("operator.key");
        let target = directory.path().join("target");
        fs::write(&target, [7_u8; 32]).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&target, &path).unwrap();
        let error = load_or_create(&path).unwrap_err().to_string();
        assert!(error.contains("opening private key"), "{error}");
        assert_eq!(fs::read(target).unwrap(), [7_u8; 32]);
    }

    #[test]
    fn hardlink_and_permissive_mode_are_rejected() {
        let directory = tempdir();
        let path = directory.path().join("operator.key");
        fs::write(&path, [3_u8; 32]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&path, directory.path().join("copy")).unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("expected exactly one link"), "{error}");
        let error = load_or_create(&path).unwrap_err().to_string();
        assert!(error.contains("expected exactly one link"), "{error}");
        fs::remove_file(directory.path().join("copy")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("permissions must be no broader"), "{error}");
        let error = load_or_create(&path).unwrap_err().to_string();
        assert!(error.contains("permissions must be no broader"), "{error}");
    }

    #[test]
    fn short_and_long_keys_are_rejected_without_replacement() {
        for length in [31, 33] {
            let directory = tempdir();
            let path = directory.path().join("operator.key");
            fs::write(&path, vec![9_u8; length]).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let before = fs::metadata(&path).unwrap().ino();
            let error = load_or_create(&path).unwrap_err().to_string();
            assert!(error.contains("expected exactly 32"), "{error}");
            assert_eq!(fs::metadata(&path).unwrap().ino(), before);
            assert_eq!(fs::read(&path).unwrap(), vec![9_u8; length]);
        }
    }

    #[test]
    fn symlinked_and_writable_directory_components_are_rejected() {
        let directory = tempdir();
        let real = directory.path().join("real");
        fs::create_dir(&real).unwrap();
        symlink(&real, directory.path().join("linked")).unwrap();
        assert!(load(&directory.path().join("linked/operator.key")).is_err());
        assert!(load_or_create(&directory.path().join("linked/operator.key")).is_err());

        let writable = directory.path().join("writable");
        fs::create_dir(&writable).unwrap();
        fs::set_permissions(&writable, fs::Permissions::from_mode(0o770)).unwrap();
        let error = load(&writable.join("operator.key"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("group- or world-writable"), "{error}");
        let error = load_or_create(&writable.join("operator.key"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("group- or world-writable"), "{error}");
    }

    #[test]
    fn directory_swap_is_detected_and_does_not_publish() {
        let root = tempdir();
        let directory = root.path().join("keys");
        let replacement = root.path().join("replacement");
        fs::create_dir(&directory).unwrap();
        fs::create_dir(&replacement).unwrap();
        let path = directory.join("operator.key");
        let mut swapped = false;
        let error = load_or_create_with(&path, |point| {
            if point == Checkpoint::TemporarySynced && !swapped {
                fs::rename(&directory, root.path().join("old")).unwrap();
                fs::rename(&replacement, &directory).unwrap();
                swapped = true;
            }
            Ok(())
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("replaced during private-key access"),
            "{error}"
        );
        assert!(!path.exists());
        assert!(temporary_names(&root.path().join("old")).is_empty());
    }

    #[test]
    fn concurrent_creators_all_load_one_winner() {
        const CREATORS: usize = 24;
        let directory = tempdir();
        let path = Arc::new(directory.path().join("nested/state/operator.key"));
        let barrier = Arc::new(Barrier::new(CREATORS));
        let threads: Vec<_> = (0..CREATORS)
            .map(|_| {
                let path = Arc::clone(&path);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    load_or_create(&path).unwrap().public()
                })
            })
            .collect();
        let keys: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert!(keys.iter().all(|key| key == &keys[0]));
        assert!(temporary_names(path.parent().unwrap()).is_empty());
        assert_eq!(fs::metadata(path.as_ref()).unwrap().nlink(), 1);
    }

    #[test]
    fn every_durability_boundary_restarts_without_rotating_a_published_key() {
        for failure_number in 0..20 {
            let directory = tempdir();
            let path = directory.path().join("one/two/three/operator.key");
            let first_new_component = path
                .parent()
                .unwrap()
                .components()
                .filter(|component| matches!(component, Component::Normal(_)))
                .count()
                - 3;
            let mut failures = Vec::new();
            for index in first_new_component..first_new_component + 3 {
                failures.extend([
                    Checkpoint::DirectoryCreated(index),
                    Checkpoint::DirectoryVerified(index),
                    Checkpoint::BeforeParentSync(index),
                    Checkpoint::ParentSynced(index),
                ]);
            }
            failures.extend([
                Checkpoint::TemporaryCreated,
                Checkpoint::TemporaryWritten,
                Checkpoint::TemporarySynced,
                Checkpoint::BeforePublication,
                Checkpoint::Published,
                Checkpoint::BeforeDirectorySync,
                Checkpoint::DirectorySynced,
                Checkpoint::DirectoryOpened,
            ]);
            let failure = failures[failure_number];
            let result = load_or_create_with(&path, |point| {
                if point == failure {
                    bail!("injected failure at {failure:?}")
                }
                Ok(())
            });
            assert!(result.is_err());
            let published = path.exists().then(|| load(&path).unwrap());
            if let Some(parent) = path.parent().filter(|parent| parent.exists()) {
                assert!(temporary_names(parent).is_empty());
            }
            let mut directory_synced = false;
            let restarted = load_or_create_with(&path, |point| {
                if point == Checkpoint::DirectorySynced {
                    directory_synced = true;
                }
                Ok(())
            })
            .unwrap();
            assert!(directory_synced, "{failure:?}");
            if let Some(published) = published {
                assert_eq!(restarted.public(), published.public(), "{failure:?}");
            }
            assert_eq!(
                load_or_create(&path).unwrap().public(),
                restarted.public(),
                "{failure:?}"
            );
            for component in ["one", "one/two", "one/two/three"] {
                assert_eq!(
                    fs::metadata(directory.path().join(component))
                        .unwrap()
                        .mode()
                        & 0o777,
                    0o700
                );
            }
        }
    }

    #[test]
    fn replacement_after_new_directory_verification_fails_closed() {
        let root = tempdir();
        let path = root.path().join("keys/operator.key");
        let key_component = path
            .parent()
            .unwrap()
            .components()
            .filter(|component| matches!(component, Component::Normal(_)))
            .count()
            - 1;
        let mut swapped = false;
        let error = load_or_create_with(&path, |point| {
            if point == Checkpoint::DirectoryVerified(key_component) && !swapped {
                fs::rename(root.path().join("keys"), root.path().join("created")).unwrap();
                fs::create_dir(root.path().join("keys")).unwrap();
                fs::write(root.path().join("keys/foreign"), b"keep").unwrap();
                swapped = true;
            }
            Ok(())
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("replaced during private-key access"),
            "{error}"
        );
        assert_eq!(fs::read(root.path().join("keys/foreign")).unwrap(), b"keep");
        assert!(!root.path().join("created/operator.key").exists());
        assert!(!path.exists());
    }

    #[test]
    fn retry_syncs_a_partial_directory_even_after_its_mode_changes() {
        let root = tempdir();
        let path = root.path().join("partial/operator.key");
        let partial_component = path
            .parent()
            .unwrap()
            .components()
            .filter(|component| matches!(component, Component::Normal(_)))
            .count()
            - 1;
        let error = load_or_create_with(&path, |point| {
            if point == Checkpoint::DirectoryCreated(partial_component) {
                bail!("cancel after mkdir")
            }
            Ok(())
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("cancel after mkdir"), "{error}");
        fs::set_permissions(
            root.path().join("partial"),
            fs::Permissions::from_mode(0o750),
        )
        .unwrap();

        let mut parent_sync_reached = false;
        load_or_create_with(&path, |point| {
            if point == Checkpoint::BeforeParentSync(partial_component) {
                parent_sync_reached = true;
            }
            Ok(())
        })
        .unwrap();
        assert!(parent_sync_reached);
        assert!(path.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bind_mount_change_with_the_same_inode_fails_closed() {
        use rustix::mount::{UnmountFlags, mount_bind, unmount};

        let root = tempdir();
        let path = root.path().join("keys/operator.key");
        let keys = root.path().join("keys");
        let key_component = path
            .parent()
            .unwrap()
            .components()
            .filter(|component| matches!(component, Component::Normal(_)))
            .count()
            - 1;
        let mut mounted = false;
        let mut mount_error = None;
        let result = load_or_create_with(&path, |point| {
            if point == Checkpoint::DirectoryVerified(key_component) && !mounted {
                match mount_bind(&keys, &keys) {
                    Ok(()) => mounted = true,
                    Err(error) => {
                        mount_error = Some(error);
                        bail!("bind mount unavailable: {error}")
                    }
                }
            }
            Ok(())
        });
        if mounted {
            unmount(&keys, UnmountFlags::DETACH).unwrap();
        }
        if mount_error == Some(rustix::io::Errno::PERM) {
            return;
        }
        assert!(mounted, "bind mount failed: {mount_error:?}");
        let error = result.unwrap_err().to_string();
        assert!(error.contains("mount changed"), "{error}");
        assert!(!path.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn read_only_bind_mount_change_with_the_same_inode_fails_closed() {
        use rustix::mount::{UnmountFlags, mount_bind, unmount};

        let root = tempdir();
        let keys = root.path().join("keys");
        fs::create_dir(&keys).unwrap();
        let path = keys.join("operator.key");
        fs::write(&path, SecretKey::generate().to_bytes()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let key_component = path
            .parent()
            .unwrap()
            .components()
            .filter(|component| matches!(component, Component::Normal(_)))
            .count()
            - 1;
        let mut mounted = false;
        let mut mount_error = None;
        let result = load_with(&path, |point| {
            if point == ReadCheckpoint::DirectoryOpened(key_component) && !mounted {
                match mount_bind(&keys, &keys) {
                    Ok(()) => mounted = true,
                    Err(error) => {
                        mount_error = Some(error);
                        bail!("bind mount unavailable: {error}")
                    }
                }
            }
            Ok(())
        });
        if mounted {
            unmount(&keys, UnmountFlags::DETACH).unwrap();
        }
        if mount_error == Some(rustix::io::Errno::PERM) {
            return;
        }
        assert!(mounted, "bind mount failed: {mount_error:?}");
        let error = result.unwrap_err().to_string();
        assert!(error.contains("mount changed"), "{error}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn read_only_key_file_bind_mount_swap_fails_closed() {
        use rustix::mount::{UnmountFlags, mount_bind, unmount};

        let root = tempdir();
        let path = root.path().join("operator.key");
        fs::write(&path, SecretKey::generate().to_bytes()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut mounted = false;
        let mut mount_error = None;
        let result = load_with(&path, |point| {
            if point == ReadCheckpoint::KeyOpened && !mounted {
                match mount_bind(&path, &path) {
                    Ok(()) => mounted = true,
                    Err(error) => {
                        mount_error = Some(error);
                        bail!("bind mount unavailable: {error}")
                    }
                }
            }
            Ok(())
        });
        if mounted {
            unmount(&path, UnmountFlags::DETACH).unwrap();
        }
        if mount_error == Some(rustix::io::Errno::PERM) {
            return;
        }
        assert!(mounted, "bind mount failed: {mount_error:?}");
        let error = result.unwrap_err().to_string();
        assert!(error.contains("file mount changed"), "{error}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn published_key_file_bind_mount_swap_fails_closed() {
        use rustix::mount::{UnmountFlags, mount_bind, unmount};

        let root = tempdir();
        let path = root.path().join("operator.key");
        let mut mounted = false;
        let mut mount_error = None;
        let result = load_or_create_with(&path, |point| {
            if point == Checkpoint::Published && !mounted {
                match mount_bind(&path, &path) {
                    Ok(()) => mounted = true,
                    Err(error) => {
                        mount_error = Some(error);
                        bail!("bind mount unavailable: {error}")
                    }
                }
            }
            Ok(())
        });
        if mounted {
            unmount(&path, UnmountFlags::DETACH).unwrap();
        }
        if mount_error == Some(rustix::io::Errno::PERM) {
            return;
        }
        assert!(mounted, "bind mount failed: {mount_error:?}");
        let error = result.unwrap_err().to_string();
        assert!(error.contains("file mount changed"), "{error}");
        assert!(path.exists());
    }

    #[test]
    fn stale_random_temporary_does_not_block_creation() {
        let directory = tempdir();
        let stale = directory
            .path()
            .join(".anastro-key-0123456789abcdef0123456789abcdef.tmp");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&stale)
            .unwrap()
            .write_all(&[1_u8; 32])
            .unwrap();
        let path = directory.path().join("operator.key");
        load_or_create(&path).unwrap();
        assert_eq!(fs::read(stale).unwrap(), [1_u8; 32]);
    }

    #[test]
    fn cleanup_never_removes_a_replacement_temporary() {
        let directory = tempdir();
        let path = directory.path().join("operator.key");
        let mut replacement = None;
        let error = load_or_create_with(&path, |point| {
            if point == Checkpoint::TemporaryWritten {
                let name = temporary_names(directory.path())
                    .into_iter()
                    .next()
                    .unwrap();
                let original = directory.path().join(&name);
                fs::rename(&original, directory.path().join("captured")).unwrap();
                fs::write(&original, b"attacker replacement").unwrap();
                replacement = Some(original);
                bail!("stop after replacement")
            }
            Ok(())
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("stop after replacement"), "{error}");
        assert_eq!(
            fs::read(replacement.unwrap()).unwrap(),
            b"attacker replacement"
        );
    }

    #[test]
    fn wrong_owner_is_rejected_when_running_as_root() {
        if !rustix::process::geteuid().is_root() {
            return;
        }
        let directory = tempdir();
        let path = directory.path().join("operator.key");
        fs::write(&path, [4_u8; 32]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        rustix::fs::chown(&path, Some(rustix::fs::Uid::from_raw(1)), None).unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("not owned by the current user"), "{error}");
    }
}
