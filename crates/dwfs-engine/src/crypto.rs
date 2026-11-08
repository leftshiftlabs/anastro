//! Keys and encryption (§13.13, §13.3).
//!
//! - **Blocks:** `block_id = BLAKE3-keyed(K_id, plaintext)`,
//!   `block_key = HKDF-SHA256(K_enc, block_id)`, AES-256-GCM with a fixed zero
//!   nonce (each key encrypts exactly one plaintext). `K_id` and `K_enc` come
//!   from the OCK, so only RW lease holders can make new blocks; a reader needs
//!   only the block key stored in the tree.
//! - **Tree nodes and snapshot bodies:** encrypted under the LMK with a
//!   synthetic IV (the nonce is a keyed hash of the plaintext), so equal nodes
//!   encrypt to equal bytes and keep their `BLAKE3(ciphertext)` ID.
//! - **Wrapping:** OCKs and LMKs are stored wrapped by the org KEK, which only
//!   the key provider holds; [`KeyProvider`] is the seam `keyd` (or an external
//!   KMS) plugs into, and [`UnwrapRequest::wire`] is its `dwfs-key/1` request.
//!   [`wrap_key`]/[`unwrap_key`] are `keyd`'s own format
//!   (`anastro_agent_proto::dwfs_key::wrap`), for [`LocalKeyProvider`].

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::{Error, Result};
use crate::ids::BlockId;

pub const TAG_LEN: usize = 16;
const NONCE_LEN: usize = 12;

/// A 256-bit secret, zeroized on drop (§13.13: unwrapped keys live only in
/// `dwfsd` memory).
#[derive(Clone, Zeroize, ZeroizeOnDrop, PartialEq, Eq)]
pub struct Key32([u8; 32]);

impl Key32 {
    pub fn from_bytes(b: [u8; 32]) -> Self {
        Self(b)
    }

    pub fn generate() -> Self {
        let mut k = [0u8; 32];
        OsRng.fill_bytes(&mut k);
        Self(k)
    }

    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }

    fn derive(&self, label: &[u8]) -> Key32 {
        Key32(hkdf32(&self.0, label))
    }
}

impl std::fmt::Debug for Key32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key32(..)")
    }
}

fn hkdf32(ikm: &[u8; 32], info: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    Hkdf::<Sha256>::new(None, ikm)
        .expand(info, &mut out)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    out
}

/// The per-block key stored in the tree (`B/` entries and inline block lists).
/// It is not secret from anyone who can decrypt the tree.
#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BlockKey(pub [u8; 32]);

impl std::fmt::Debug for BlockKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BlockKey(..)")
    }
}

/// Keys derived from an Org Chunk Key: computing block IDs and keys for new
/// writes, org-wide (the dedup domain).
#[derive(Clone)]
pub struct ChunkKeys {
    k_id: Key32,
    k_enc: Key32,
}

impl ChunkKeys {
    pub fn new(ock: &Key32) -> Self {
        Self {
            k_id: ock.derive(b"anastro dwfs v1 K_id"),
            k_enc: ock.derive(b"anastro dwfs v1 K_enc"),
        }
    }

    pub fn block_id(&self, plaintext: &[u8]) -> BlockId {
        BlockId(*blake3::keyed_hash(self.k_id.expose(), plaintext).as_bytes())
    }

    pub fn block_key(&self, id: &BlockId) -> BlockKey {
        let mut info = Vec::with_capacity(64);
        info.extend_from_slice(b"anastro dwfs v1 block key ");
        info.extend_from_slice(&id.0);
        BlockKey(hkdf32(self.k_enc.expose(), &info))
    }
}

const BLOCK_AAD: &[u8] = b"anastro dwfs v1 block";

pub fn seal_block(key: &BlockKey, plaintext: &[u8]) -> Vec<u8> {
    Aes256Gcm::new((&key.0).into())
        .encrypt(
            &Nonce::from([0u8; NONCE_LEN]),
            Payload {
                msg: plaintext,
                aad: BLOCK_AAD,
            },
        )
        .expect("AES-GCM encryption of an in-memory block cannot fail")
}

pub fn open_block(key: &BlockKey, ciphertext: &[u8]) -> Result<Vec<u8>> {
    Aes256Gcm::new((&key.0).into())
        .decrypt(
            &Nonce::from([0u8; NONCE_LEN]),
            Payload {
                msg: ciphertext,
                aad: BLOCK_AAD,
            },
        )
        .map_err(|_| Error::corrupt("block failed authentication"))
}

/// Keys derived from a Lineage Metadata Key.
#[derive(Clone)]
pub struct MetaKeys {
    siv: Key32,
    enc: Key32,
    /// Keys the prolly tree's chunk boundaries, so node sizes don't leak
    /// anything that could be matched across lineages.
    pub(crate) chunk_salt: [u8; 32],
    /// The `lineage_hash` part of NFS and FUSE file handles (§13.15).
    pub lineage_tag: [u8; 8],
}

impl MetaKeys {
    pub fn new(lmk: &Key32) -> Self {
        let tag = hkdf32(lmk.expose(), b"anastro dwfs v1 lineage tag");
        Self {
            siv: lmk.derive(b"anastro dwfs v1 meta siv"),
            enc: lmk.derive(b"anastro dwfs v1 meta enc"),
            chunk_salt: hkdf32(lmk.expose(), b"anastro dwfs v1 chunk salt"),
            lineage_tag: tag[..8].try_into().unwrap(),
        }
    }

    /// Deterministic authenticated encryption: `nonce || AES-256-GCM(ct)`,
    /// with the nonce a keyed hash of `(aad, plaintext)`.
    pub fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let mut h = blake3::Hasher::new_keyed(self.siv.expose());
        h.update(&(aad.len() as u64).to_le_bytes());
        h.update(aad);
        h.update(plaintext);
        let nonce: [u8; NONCE_LEN] = h.finalize().as_bytes()[..NONCE_LEN].try_into().unwrap();
        let ct = Aes256Gcm::new(self.enc.expose().into())
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .expect("AES-GCM encryption of in-memory metadata cannot fail");
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    pub fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < NONCE_LEN + TAG_LEN {
            return Err(Error::corrupt("sealed metadata too short"));
        }
        let (nonce, ct) = sealed.split_at(NONCE_LEN);
        Aes256Gcm::new(self.enc.expose().into())
            .decrypt(
                &Nonce::from(<[u8; NONCE_LEN]>::try_from(nonce).unwrap()),
                Payload { msg: ct, aad },
            )
            .map_err(|_| Error::corrupt("metadata failed authentication (wrong lineage key?)"))
    }
}

/// The keys a mount holds. RO mounts never get the OCK (§13.13).
#[derive(Clone)]
pub struct VolumeKeys {
    pub meta: MetaKeys,
    pub chunk: Option<ChunkKeys>,
}

impl VolumeKeys {
    pub fn new(lmk: &Key32, ock: Option<&Key32>) -> Self {
        Self {
            meta: MetaKeys::new(lmk),
            chunk: ock.map(ChunkKeys::new),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// Org Chunk Key; wrapped per org.
    Ock,
    /// Lineage Metadata Key; wrapped per lineage.
    Lmk,
}

impl From<KeyKind> for anastro_agent_proto::dwfs_key::KeyKind {
    fn from(k: KeyKind) -> Self {
        match k {
            KeyKind::Ock => Self::Ock,
            KeyKind::Lmk => Self::Lmk,
        }
    }
}

impl KeyKind {
    /// The lineage a key of this kind is bound to: an LMK's, none for an OCK.
    fn lineage(self, lineage: Uuid) -> Option<Uuid> {
        (self == KeyKind::Lmk).then_some(lineage)
    }
}

/// One unwrap: the key provider checks the lease token (signed by `apid`,
/// bound to `{org, workspace, lineage, mode, epoch, runner endpoint ID,
/// expiry}`, §13.10) against the caller's iroh endpoint before unwrapping.
pub struct UnwrapRequest<'a> {
    pub lease_token: &'a str,
    pub kind: KeyKind,
    pub org: Uuid,
    /// The lineage for an LMK; ignored for an OCK.
    pub lineage: Uuid,
    pub wrapped: &'a [u8],
}

impl UnwrapRequest<'_> {
    /// This key as `keyd` takes it in `POST /v1/unwrap`'s `keys` (with
    /// `lease_token` as its `token`); `keyd` reads the org from the token.
    pub fn wire(&self) -> anastro_agent_proto::dwfs_key::WrappedKey {
        use base64::Engine;
        anastro_agent_proto::dwfs_key::WrappedKey {
            kind: self.kind.into(),
            lineage: self.kind.lineage(self.lineage),
            wrapped: base64::engine::general_purpose::STANDARD.encode(self.wrapped),
        }
    }
}

/// A key from `keyd`'s `UnwrapResponse`.
pub fn unwrapped(k: &anastro_agent_proto::dwfs_key::UnwrappedKey) -> Result<Key32> {
    use base64::Engine;
    let mut bytes = base64::engine::general_purpose::STANDARD
        .decode(&k.key)
        .map_err(|_| Error::Key("an unwrapped key isn't base64".into()))?;
    let key = <[u8; 32]>::try_from(bytes.as_slice())
        .map(Key32)
        .map_err(|_| Error::Key("an unwrapped key isn't 32 bytes".into()));
    bytes.zeroize();
    key
}

/// The catalog's wrapped key (base64, as `keyd` returns it) as
/// [`UnwrapRequest::wrapped`] takes it.
pub fn decode_wrapped(wrapped: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(wrapped)
        .map_err(|_| Error::Key("a wrapped key isn't base64".into()))
}

/// Where wrapped keys are unwrapped: `keyd` over `dwfs-key/1` in a cluster,
/// [`LocalKeyProvider`] in tests and single-process tools.
#[async_trait::async_trait]
pub trait KeyProvider: Send + Sync {
    async fn unwrap(&self, req: UnwrapRequest<'_>) -> Result<Key32>;
}

/// Unwraps the keys for a mount: the LMK always, the OCK only for RW.
pub async fn unwrap_volume_keys(
    provider: &dyn KeyProvider,
    lease_token: &str,
    org: Uuid,
    lineage: Uuid,
    wrapped_lmk: &[u8],
    wrapped_ock: Option<&[u8]>,
) -> Result<VolumeKeys> {
    let lmk = provider
        .unwrap(UnwrapRequest {
            lease_token,
            kind: KeyKind::Lmk,
            org,
            lineage,
            wrapped: wrapped_lmk,
        })
        .await?;
    let ock = match wrapped_ock {
        Some(w) => Some(
            provider
                .unwrap(UnwrapRequest {
                    lease_token,
                    kind: KeyKind::Ock,
                    org,
                    lineage,
                    wrapped: w,
                })
                .await?,
        ),
        None => None,
    };
    Ok(VolumeKeys::new(&lmk, ock.as_ref()))
}

/// Wraps `key` in the built-in format: `keyd`'s
/// (`anastro_agent_proto::dwfs_key::wrap`), bound to the kind, org and (for
/// an LMK) lineage, so a wrapped key can't be replayed as another org's or
/// lineage's.
pub fn wrap_key(kek: &Key32, kind: KeyKind, org: Uuid, lineage: Uuid, key: &Key32) -> Vec<u8> {
    anastro_agent_proto::dwfs_key::wrap::wrap_key(
        kek.expose(),
        kind.into(),
        org,
        kind.lineage(lineage),
        key.expose(),
    )
}

pub fn unwrap_key(
    kek: &Key32,
    kind: KeyKind,
    org: Uuid,
    lineage: Uuid,
    wrapped: &[u8],
) -> Result<Key32> {
    anastro_agent_proto::dwfs_key::wrap::unwrap_key(
        kek.expose(),
        kind.into(),
        org,
        kind.lineage(lineage),
        wrapped,
    )
    .map(|k| Key32(*k))
    .ok_or_else(|| Error::Key("not a wrapped key of this kind, org and lineage".into()))
}

/// Unwraps with a KEK held in process and ignores the lease token. For tests
/// and tools that already hold the KEK; never for runners in a cluster.
pub struct LocalKeyProvider {
    kek: Key32,
}

impl LocalKeyProvider {
    pub fn new(kek: Key32) -> Self {
        Self { kek }
    }

    pub fn wrap(&self, kind: KeyKind, org: Uuid, lineage: Uuid, key: &Key32) -> Vec<u8> {
        wrap_key(&self.kek, kind, org, lineage, key)
    }
}

#[async_trait::async_trait]
impl KeyProvider for LocalKeyProvider {
    async fn unwrap(&self, req: UnwrapRequest<'_>) -> Result<Key32> {
        unwrap_key(&self.kek, req.kind, req.org, req.lineage, req.wrapped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_round_trip_and_determinism() {
        let ck = ChunkKeys::new(&Key32::from_bytes([7; 32]));
        let data = b"hello block".to_vec();
        let id = ck.block_id(&data);
        let key = ck.block_key(&id);
        let ct = seal_block(&key, &data);
        assert_eq!(ct.len(), data.len() + TAG_LEN);
        assert_eq!(ct, seal_block(&key, &data));
        assert_eq!(open_block(&key, &ct).unwrap(), data);
        let mut bad = ct.clone();
        bad[0] ^= 1;
        assert!(open_block(&key, &bad).is_err());
        // Another org's OCK gives another ID for the same content.
        let other = ChunkKeys::new(&Key32::from_bytes([8; 32]));
        assert_ne!(other.block_id(&data), id);
    }

    #[test]
    fn meta_siv_is_deterministic_and_bound_to_aad() {
        let mk = MetaKeys::new(&Key32::from_bytes([1; 32]));
        let a = mk.seal(b"node", b"payload");
        assert_eq!(a, mk.seal(b"node", b"payload"));
        assert_ne!(a, mk.seal(b"node", b"payload2"));
        assert_eq!(mk.open(b"node", &a).unwrap(), b"payload");
        assert!(mk.open(b"snap", &a).is_err());
        let other = MetaKeys::new(&Key32::from_bytes([2; 32]));
        assert!(other.open(b"node", &a).is_err());
    }

    #[tokio::test]
    async fn wrap_is_bound_to_org_lineage_and_kind() {
        let p = LocalKeyProvider::new(Key32::generate());
        let (org, lin) = (Uuid::new_v4(), Uuid::new_v4());
        let lmk = Key32::generate();
        let w = p.wrap(KeyKind::Lmk, org, lin, &lmk);
        let req = |kind, org, lineage| UnwrapRequest {
            lease_token: "t",
            kind,
            org,
            lineage,
            wrapped: &w,
        };
        assert_eq!(p.unwrap(req(KeyKind::Lmk, org, lin)).await.unwrap(), lmk);
        assert!(
            p.unwrap(req(KeyKind::Lmk, org, Uuid::new_v4()))
                .await
                .is_err()
        );
        assert!(p.unwrap(req(KeyKind::Ock, org, lin)).await.is_err());
        assert!(
            p.unwrap(req(KeyKind::Lmk, Uuid::new_v4(), lin))
                .await
                .is_err()
        );
    }
}
