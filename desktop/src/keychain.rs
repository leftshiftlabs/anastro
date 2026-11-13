//! The phone's device key in the Keychain (§15.7): a generic password,
//! readable after the first unlock since a restart (so the app can reconnect
//! in the background), never synced, backed up or moved to another device.
//! The key is Ed25519, which the Secure Enclave doesn't hold; the Keychain's
//! own encryption, under keys the Secure Enclave guards, is what protects it.

use anastro_iroh_transport::SecretKey;
use anyhow::Context as _;
use security_framework::access_control::{ProtectionMode, SecAccessControl};
use security_framework::base::Error;
use security_framework::passwords::{
    PasswordOptions, delete_generic_password_options, generic_password,
    set_generic_password_options,
};

const SERVICE: &str = "com.leftshift.anastro.device-key";
/// The key the app connects with.
pub const DEVICE: &str = "device";
/// A key made while pairing, until the cluster takes it: a spent or expired
/// code leaves the working key alone.
pub const PENDING: &str = "pending";
/// `errSecItemNotFound`.
const NOT_FOUND: i32 = -25300;

fn options(account: &str) -> PasswordOptions {
    PasswordOptions::new_generic_password(SERVICE, account)
}

/// The key kept as `account`, if there is one.
pub fn load(account: &str) -> anyhow::Result<Option<SecretKey>> {
    match generic_password(options(account)) {
        Ok(bytes) => {
            let bytes: [u8; 32] = bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("the Keychain's device key isn't 32 bytes"))?;
            Ok(Some(SecretKey::from_bytes(&bytes)))
        }
        Err(e) if e.code() == NOT_FOUND => Ok(None),
        Err(e) => Err(e).context("reading the device key from the Keychain"),
    }
}

/// Forget the key kept as `account`, if any.
pub fn delete(account: &str) -> anyhow::Result<()> {
    match delete_generic_password_options(options(account)) {
        Ok(()) => Ok(()),
        Err(e) if e.code() == NOT_FOUND => Ok(()),
        Err(e) => Err(e).context("removing a key from the Keychain"),
    }
}

/// Keep `key` as `account`, in place of any other.
pub fn store(account: &str, key: &SecretKey) -> anyhow::Result<()> {
    delete(account)?;
    let mut options = options(account);
    options.set_access_control(
        SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly),
            0,
        )
        .map_err(|e: Error| anyhow::anyhow!("Keychain access control: {e}"))?,
    );
    set_generic_password_options(&key.to_bytes(), options)
        .context("writing the device key to the Keychain")
}
