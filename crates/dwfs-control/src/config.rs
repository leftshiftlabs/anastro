//! What `apid` and `schedd` need of the node's config for DWFS: the
//! workspaces store (`filesystem.store`), `[filesystem]` and
//! `[machines.history]`. `machined` renders it as JSON beside the store's root
//! credentials, copied under a directory of their own at their secret paths
//! (§12.3: root credentials stay on the control plane), so neither service
//! reads the node's secrets.

use std::path::Path;
use std::sync::Arc;

use anastro_config::{Config, Filesystem, MachineHistory, SecretRef, Store};
use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::gc::GcOptions;
use crate::store::{Bucket, Credentials, LocalStore, ObjectStore};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DwfsConfig {
    /// The `[storage.<name>]` `filesystem.store` names.
    pub store_name: String,
    pub store: Store,
    pub filesystem: Filesystem,
    pub history: MachineHistory,
}

impl DwfsConfig {
    /// None unless the filesystem is on, with a store.
    pub fn from_config(cfg: &Config) -> Option<Self> {
        let name = cfg
            .filesystem
            .store
            .as_ref()
            .filter(|_| cfg.filesystem.enabled)?;
        Some(Self {
            store_name: name.clone(),
            store: cfg.storage.get(name)?.clone(),
            filesystem: cfg.filesystem.clone(),
            history: cfg.machines.history.clone(),
        })
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
    }

    /// The secrets the store's clients read: its root credentials and, for
    /// R2, the token that mints runners' credentials; for a `garage` store,
    /// the gateway key both are derived from (§12.5).
    pub fn secrets(&self) -> Vec<SecretRef> {
        let s = &self.store;
        if s.provider == anastro_config::StoreProvider::Garage {
            return vec![anastro_objstore::garage::gateway_key_ref(&self.store_name)];
        }
        [&s.access_key_id, &s.secret_access_key]
            .into_iter()
            .flatten()
            .chain(
                s.temp_credentials
                    .as_ref()
                    .and_then(|t| t.api_token.as_ref()),
            )
            .cloned()
            .collect()
    }

    /// The store with its root credentials from `secrets`, where
    /// [`Self::secrets`] were copied.
    pub fn root(&self, secrets: &Path) -> anyhow::Result<anastro_objstore::Root> {
        anastro_objstore::Root::load(&self.store_name, &self.store, secrets)
    }

    pub fn object_store(&self, secrets: &Path) -> anyhow::Result<Arc<dyn ObjectStore>> {
        if self.store.provider == anastro_config::StoreProvider::Local {
            let root = self
                .store
                .path
                .as_deref()
                .context("local workspaces store has no path")?;
            let prefix = anastro_objstore::object_store::path::Path::parse(self.store.prefix())
                .context("local workspaces store has an invalid prefix")?;
            return Ok(Arc::new(
                LocalStore::new(Path::new(root).join(prefix.to_string()))
                    .with_read_only(self.store.read_only),
            ));
        }
        Bucket::from_root(&self.root(secrets)?)
    }

    /// Runners' credentials and presigned PUTs (§12.3).
    pub fn credentials(&self, secrets: &Path) -> anyhow::Result<Arc<dyn Credentials>> {
        Ok(Arc::new(anastro_objstore::Minter::new(
            self.root(secrets)?,
            secrets,
        )?))
    }

    pub fn gc_options(&self) -> anyhow::Result<GcOptions> {
        GcOptions::from_parts(&self.filesystem, &self.history)
    }
}
