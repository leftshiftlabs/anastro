//! Names and xattr names (§13.4).
//!
//! Names are stored byte-exact. A non-ASCII name also gets a normalization
//! index entry `N/<dir>/<nfc(name)>`, so a second byte form of the same name
//! is refused (`EEXIST`) and a lookup in another form (a Mac app sending NFD)
//! finds the file. Names that aren't UTF-8 are byte-exact only.

use unicode_normalization::UnicodeNormalization;

use crate::error::{Errno, Result};
use crate::model::NAME_MAX;

pub fn validate(name: &[u8]) -> Result<()> {
    if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') || name.contains(&0)
    {
        return Err(Errno::Inval.into());
    }
    if name.len() > NAME_MAX {
        return Err(Errno::NameTooLong.into());
    }
    Ok(())
}

/// The NFC form a non-ASCII UTF-8 name is indexed under; `None` for names
/// that skip the index.
pub fn nfc(name: &[u8]) -> Option<Vec<u8>> {
    if name.is_ascii() {
        return None;
    }
    let s = std::str::from_utf8(name).ok()?;
    Some(s.nfc().collect::<String>().into_bytes())
}

const LINUX_USER: &[u8] = b"user.";

/// Linux exposes canonical (macOS-style) xattr names as `user.<name>` and
/// rejects other namespaces.
pub fn xattr_from_linux(name: &[u8]) -> Result<&[u8]> {
    match name.strip_prefix(LINUX_USER) {
        Some(n) if !n.is_empty() => Ok(n),
        _ => Err(Errno::NotSup.into()),
    }
}

pub fn xattr_to_linux(name: &[u8]) -> Vec<u8> {
    [LINUX_USER, name].concat()
}

/// xattrs kept on the live mount but never written to snapshots.
pub fn xattr_stripped_from_snapshots(name: &[u8]) -> bool {
    name == b"com.apple.quarantine" || name == b"com.apple.provenance"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfc_forms() {
        let nfd = "e\u{301}.txt".as_bytes();
        let nfc_ = "\u{e9}.txt".as_bytes();
        assert_eq!(nfc(nfd).unwrap(), nfc_);
        assert_eq!(nfc(nfc_).unwrap(), nfc_);
        assert_eq!(nfc(b"plain"), None);
        assert_eq!(nfc(&[0xff, 0xfe]), None);
        // Kelvin sign normalizes to an ASCII K.
        assert_eq!(nfc("\u{212a}".as_bytes()).unwrap(), b"K");
    }

    #[test]
    fn validation() {
        assert!(validate(b"ok").is_ok());
        for bad in [&b""[..], b".", b"..", b"a/b", b"a\0"] {
            assert!(validate(bad).is_err());
        }
        assert!(validate(&[b'a'; 256]).is_err());
        assert_eq!(xattr_from_linux(b"user.foo").unwrap(), b"foo");
        assert!(xattr_from_linux(b"security.selinux").is_err());
        assert_eq!(
            xattr_to_linux(b"com.apple.FinderInfo"),
            b"user.com.apple.FinderInfo"
        );
    }
}
