/// POSIX errors the filesystem API returns; frontends pass them to the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Errno {
    NoEnt,
    Exist,
    NotDir,
    IsDir,
    NotEmpty,
    ReadOnly,
    Perm,
    NotSup,
    TooBig,
    NameTooLong,
    Inval,
    CrossDev,
    TooManyLinks,
    NoAttr,
    Range,
    FileTooBig,
    NoSpace,
}

impl Errno {
    pub fn raw(self) -> i32 {
        match self {
            Errno::NoEnt => libc::ENOENT,
            Errno::Exist => libc::EEXIST,
            Errno::NotDir => libc::ENOTDIR,
            Errno::IsDir => libc::EISDIR,
            Errno::NotEmpty => libc::ENOTEMPTY,
            Errno::ReadOnly => libc::EROFS,
            Errno::Perm => libc::EPERM,
            Errno::NotSup => libc::ENOTSUP,
            Errno::TooBig => libc::E2BIG,
            Errno::NameTooLong => libc::ENAMETOOLONG,
            Errno::Inval => libc::EINVAL,
            Errno::CrossDev => libc::EXDEV,
            Errno::TooManyLinks => libc::EMLINK,
            #[cfg(target_os = "linux")]
            Errno::NoAttr => libc::ENODATA,
            #[cfg(not(target_os = "linux"))]
            Errno::NoAttr => libc::ENOATTR,
            Errno::Range => libc::ERANGE,
            Errno::FileTooBig => libc::EFBIG,
            Errno::NoSpace => libc::ENOSPC,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0:?}")]
    Fs(Errno),
    #[error("corrupt data: {0}")]
    Corrupt(String),
    #[error("{0} not found locally, remotely or in the location index")]
    Missing(String),
    #[error("unsupported format version {0}")]
    Format(String),
    #[error("key error: {0}")]
    Key(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Remote(#[from] object_store::Error),
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// The errno a frontend should answer with: the POSIX error, or `EIO`.
    pub fn errno(&self) -> i32 {
        match self {
            Error::Fs(e) => e.raw(),
            _ => libc::EIO,
        }
    }

    pub fn corrupt(what: impl Into<String>) -> Self {
        Error::Corrupt(what.into())
    }
}

impl From<Errno> for Error {
    fn from(e: Errno) -> Self {
        Error::Fs(e)
    }
}

impl From<postcard::Error> for Error {
    fn from(e: postcard::Error) -> Self {
        Error::Corrupt(e.to_string())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
