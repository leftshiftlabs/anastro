//! `anastrod opd`: the resolver's HTTP API on a Unix socket only `apid` can
//! reach (§19.4). It keeps nothing: each request carries the connection's
//! sealed token, which `opd` opens with its key for that request alone.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};

use super::backend::{Backend, ConnectApi, OpSdk, find_vault};
use super::{
    Connect, Connected, GetItem, ItemFields, ItemSummary, Keys, ListItems, OpError, Rekey, Resolve,
    Resolved, Rewrapped, Save, Saved, Token, Vault, token_context,
};
use crate::seal::{Kek, Sealed};

/// The key's HKDF purpose: `onepassword/kek` serves nothing else.
pub const PURPOSE: &str = "anastro-opd/1";

#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    /// Where `apid` reaches it. Only `apid`'s group may enter the directory.
    #[arg(
        long,
        env = "ANASTRO_OPD_SOCKET",
        default_value = "/run/anastro-opd/opd.sock"
    )]
    pub socket: PathBuf,

    /// The key sealing service account tokens (`onepassword/kek`).
    #[arg(long, env = "ANASTRO_OPD_KEY_FILE")]
    pub key_file: PathBuf,

    /// The key before it (`onepassword/kek_previous`), while it's rotated:
    /// tokens open with either, and `apid` moves them under the new one.
    #[arg(long, env = "ANASTRO_OPD_PREVIOUS_KEY_FILE")]
    pub previous_key_file: Option<PathBuf>,

    /// `integrations.onepassword.connect_url`: a 1Password Connect server
    /// instead of 1Password's SDK.
    #[arg(long, env = "ANASTRO_OPD_CONNECT_URL")]
    pub connect_url: Option<String>,

    /// `anastro-op-sdk`'s socket: 1Password's SDK, without a Connect server.
    #[arg(
        long,
        env = "ANASTRO_OPD_SDK_SOCKET",
        default_value = "/run/anastro-op-sdk/op-sdk.sock"
    )]
    pub sdk_socket: PathBuf,
}

pub struct Opd {
    pub kek: Kek,
    pub backend: Backend,
}

impl Opd {
    pub fn from_args(args: &Args) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(&args.key_file)
            .with_context(|| format!("reading {}", args.key_file.display()))?;
        let mut kek = Kek::parse(&text, PURPOSE).context("onepassword/kek")?;
        if let Some(path) = &args.previous_key_file {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            kek =
                kek.with_previous(Kek::parse(&text, PURPOSE).context("onepassword/kek_previous")?);
        }
        let backend = match args.connect_url.as_deref().filter(|u| !u.is_empty()) {
            Some(url) => Backend::Connect(ConnectApi::new(url)),
            None => Backend::Sdk(OpSdk::new(args.sdk_socket.clone())),
        };
        Ok(Self { kek, backend })
    }

    fn open(&self, t: &Token) -> Result<String, OpError> {
        let sealed = Sealed::from_text(&t.sealed)
            .map_err(|_| OpError::invalid("the connection's token doesn't open"))?;
        let context = token_context(t.connection);
        let plain = match t.org {
            Some(org) => self.kek.open_for_org(org, &context, &sealed),
            None => self.kek.open(&context, &sealed),
        }
        .map_err(|_| OpError::unopened())?;
        String::from_utf8(plain).map_err(|_| OpError::invalid("bad token"))
    }

    async fn vault(&self, token: &str, key: &str) -> Result<Vault, OpError> {
        let vaults = self.backend.vaults(token).await?;
        find_vault(&vaults, key)
            .cloned()
            .ok_or_else(|| OpError::not_found(format!("no vault {key:?} for this token")))
    }
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let opd = Arc::new(Opd::from_args(&args)?);
    if let Some(dir) = args.socket.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(&args.socket);
    let listener = tokio::net::UnixListener::bind(&args.socket)
        .with_context(|| format!("binding {}", args.socket.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The directory's group decides who reaches it.
        std::fs::set_permissions(&args.socket, std::fs::Permissions::from_mode(0o660))?;
    }
    tracing::info!(
        socket = %args.socket.display(),
        backend = if matches!(opd.backend, Backend::Connect(_)) { "connect" } else { "sdk" },
        "1Password resolver listening"
    );
    axum::serve(listener, router(opd)).await?;
    Ok(())
}

pub fn router(opd: Arc<Opd>) -> Router {
    Router::new()
        .route("/v1/connect", post(connect))
        .route("/v1/vaults", post(vaults))
        .route("/v1/items", post(items))
        .route("/v1/item", post(item))
        .route("/v1/resolve", post(resolve))
        .route("/v1/save", post(save))
        .route("/v1/rewrap", post(rewrap))
        .route("/v1/rekey", post(rekey))
        .route("/v1/keys", post(keys))
        .with_state(opd)
}

impl IntoResponse for OpError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status()).unwrap_or(StatusCode::BAD_GATEWAY);
        (status, Json(self)).into_response()
    }
}

type Answer<T> = Result<Json<T>, OpError>;

async fn connect(State(opd): State<Arc<Opd>>, Json(req): Json<Connect>) -> Answer<Connected> {
    let token = req.token.trim();
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return Err(OpError::invalid("that isn't a service account token"));
    }
    let vaults = opd.backend.vaults(token).await?;
    let context = token_context(req.connection);
    let sealed = match req.org {
        Some(org) => opd.kek.seal_for_org(org, &context, token.as_bytes()),
        None => opd.kek.seal(&context, token.as_bytes()),
    }
    .to_text();
    tracing::info!(connection = %req.connection, vaults = vaults.len(), "connected a 1Password token");
    Ok(Json(Connected { sealed, vaults }))
}

async fn vaults(State(opd): State<Arc<Opd>>, Json(t): Json<Token>) -> Answer<Vec<Vault>> {
    let token = opd.open(&t)?;
    Ok(Json(opd.backend.vaults(&token).await?))
}

async fn items(
    State(opd): State<Arc<Opd>>,
    Json(req): Json<ListItems>,
) -> Answer<Vec<ItemSummary>> {
    let token = opd.open(&req.token)?;
    let vault = opd.vault(&token, &req.vault).await?;
    Ok(Json(opd.backend.items(&token, &vault).await?))
}

async fn item(State(opd): State<Arc<Opd>>, Json(req): Json<GetItem>) -> Answer<ItemFields> {
    let token = opd.open(&req.token)?;
    let vault = opd.vault(&token, &req.vault).await?;
    Ok(Json(
        opd.backend.item(&token, &vault, &req.item).await?.names(),
    ))
}

async fn resolve(State(opd): State<Arc<Opd>>, Json(req): Json<Resolve>) -> Answer<Resolved> {
    let token = opd.open(&req.token)?;
    let resolved = opd.backend.resolve(&token, &req.references).await?;
    tracing::info!(
        connection = %req.token.connection,
        resolved = resolved.values.len(),
        failed = resolved.errors.len(),
        "resolved secrets"
    );
    Ok(Json(resolved))
}

async fn rewrap(State(opd): State<Arc<Opd>>, Json(t): Json<Token>) -> Answer<Rewrapped> {
    let org = t
        .org
        .ok_or_else(|| OpError::invalid("rewrapping needs the connection's org"))?;
    let mut sealed = Sealed::from_text(&t.sealed)
        .map_err(|_| OpError::invalid("the connection's token doesn't open"))?;
    let rewrapped = opd
        .kek
        .rewrap_for_org(org, &token_context(t.connection), &sealed.wrapped_dek)
        .map_err(|_| OpError::unopened())?;
    let changed = rewrapped.is_some();
    if let Some(w) = rewrapped {
        sealed.wrapped_dek = w;
        tracing::info!(connection = %t.connection, %org, "sealed a 1Password token with its org's key");
    }
    Ok(Json(Rewrapped {
        sealed: sealed.to_text(),
        changed,
        previous: false,
    }))
}

async fn rekey(State(opd): State<Arc<Opd>>, Json(req): Json<Rekey>) -> Answer<Rewrapped> {
    let t = &req.token;
    let mut sealed = Sealed::from_text(&t.sealed)
        .map_err(|_| OpError::invalid("the connection's token doesn't open"))?;
    let context = token_context(t.connection);
    let previous = !opd
        .kek
        .opens_with_current(t.org, &context, &sealed.wrapped_dek);
    let rewrapped = opd
        .kek
        .rewrap(t.org, req.org_keyed, &context, &sealed.wrapped_dek)
        .map_err(|_| OpError::unopened())?;
    let changed = rewrapped.is_some();
    if let Some(w) = rewrapped {
        sealed.wrapped_dek = w;
        tracing::debug!(connection = %t.connection, previous, "sealed a 1Password token with opd's key");
    }
    Ok(Json(Rewrapped {
        sealed: sealed.to_text(),
        changed,
        previous,
    }))
}

async fn keys(State(opd): State<Arc<Opd>>) -> Json<Keys> {
    Json(Keys {
        kek: opd.kek.id().to_owned(),
        previous: opd.kek.previous_id().map(str::to_owned),
    })
}

async fn save(State(opd): State<Arc<Opd>>, Json(req): Json<Save>) -> Answer<Saved> {
    let token = opd.open(&req.token)?;
    let vault = opd.vault(&token, &req.vault).await?;
    let item = opd.backend.save(&token, &vault, &req).await?;
    tracing::info!(connection = %req.token.connection, vault = vault.name, item = item.id, "saved an item");
    Ok(Json(Saved {
        reference: format!("op://{}/{}/{}", vault.name, item.title, req.kind.field()),
        id: item.id,
        title: item.title,
        vault,
    }))
}
