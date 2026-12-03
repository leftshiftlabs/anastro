//! axum routers and the OpenAPI documents generated from them (§5.3).

pub mod agent;
pub mod auth;
pub mod cluster;
pub mod dwfs;
pub mod hooks;
mod mcp_server;
pub mod node;
mod problem;
pub mod push;
mod ui;

use std::path::PathBuf;
use std::sync::Arc;

use anastro_db::Db;
use auth::Policies;
use axum::Router;
use tower_http::trace::TraceLayer;
use utoipa::openapi::OpenApi;
use utoipa_scalar::{Scalar, Servable};

pub use cluster::inference::{Inference, MachineGrant, ThreadGrant};
pub use problem::ApiError;

#[derive(Clone, Default)]
pub struct AppState {
    pub db: Option<Db>,
    /// The immutable `[cluster].id`, exposed with authenticated user identity
    /// so clients can scope account-owned local state.
    pub cluster_id: Option<String>,
    /// Narrow root-owned local machined bridge for operational views and checks.
    pub node_operations: Option<PathBuf>,
    /// `machined`'s last role-aware readiness result, for the public load-balancer check.
    pub readiness_file: Option<PathBuf>,
    /// The project notes this apid's editors have open, live (§15.3).
    pub notes: Arc<cluster::notes_live::NotesHub>,
    /// This apid's live hints (docs/board-automation.md §2).
    pub live: Arc<cluster::live::LiveHub>,
    /// The inference gateway's keys and caches (§17); None when inference
    /// isn't enabled.
    pub inference: Option<Arc<Inference>>,
    /// How `apid` reaches host agents' `anastro/host/1` (§5.2).
    pub hosts: Option<Arc<dyn agent::HostLink>>,
    /// `machined`'s signed config, whose endpoints vouch for worker nodes'
    /// host agents (§4.4).
    pub node_config: Option<PathBuf>,
    /// The agents sidecar on this node; without it the thread API is unavailable (§14.9).
    pub agents: Option<cluster::threads::Agents>,
    /// The cluster's filesystem is on: new machines get DWFS workspaces,
    /// which their hosts' `dwfsd` mounts (§13.11). Without it a machine's
    /// files stay on its host.
    pub workspaces: bool,
    /// `[pidurable] steer_grace`: how long a bash call whose caller went away
    /// has between SIGINT and SIGKILL (§14.6). Default 5 s.
    pub steer_grace: Option<std::time::Duration>,
    /// `[threads] archive_after_settled`: archive a thread once everyone has
    /// had it settled this long (§14.13). None: never.
    pub archive_after_settled: Option<std::time::Duration>,
    /// How long a terminal with input since its last checkpoint goes quiet
    /// (no input or output) before a thread's machine is checkpointed and
    /// the thread told what changed (§14.5); a busy one is checkpointed at
    /// least every ten times this. Default 30 s.
    pub terminal_quiet: Option<std::time::Duration>,
    /// The GitHub App and 1Password through `opd` (§19); None without
    /// `integrations/kek`.
    pub integrations: Option<Arc<cluster::integrations::Integrations>>,
    /// This node's name. Bash calls record it, so that `apid` starting
    /// again knows which it left running (§14.10).
    pub node_name: Option<String>,
    /// `[auth]`: the API key cap and the recovery key (§18.9).
    pub auth: Arc<auth::settings::AuthSettings>,
    /// `secretd` on this node, which serves the cluster secret store (§8.2);
    /// None where it doesn't run.
    pub secrets: Option<anastro_secretd::client::Client>,
    /// The node config's `cluster.operator_keys`, admitted to the host
    /// operations a rollout drains nodes with (§4.4, §9.6).
    pub operators: Option<tokio::sync::watch::Receiver<anastro_iroh_transport::EndpointSet>>,
    /// Its `cluster.deploy_keys`, admitted to the same operations (§4.4).
    pub deployers: Option<tokio::sync::watch::Receiver<anastro_iroh_transport::EndpointSet>>,
    /// Its ML-DSA pins, which those keys' sessions must prove (§4.4).
    pub ml_dsa: Option<tokio::sync::watch::Receiver<Arc<anastro_config::MlDsaPins>>>,
    /// The operator's APNs key, for phones' notifications (§15.7); None
    /// without `[push.apns]`.
    pub push: Option<Arc<push::Apns>>,
}

/// Follow the operator keys in `machined`'s signed config at `path`, as it
/// changes: the keys `apid` admits to drain nodes for a rollout (§9.6). A
/// config that won't read keeps the last keys.
pub fn follow_operator_keys(
    path: PathBuf,
) -> tokio::sync::watch::Receiver<anastro_iroh_transport::EndpointSet> {
    follow_config_keys(path, |c| &c.cluster.operator_keys)
}

/// The same for its deploy keys (§4.4), which `apid` admits as narrowly.
pub fn follow_deploy_keys(
    path: PathBuf,
) -> tokio::sync::watch::Receiver<anastro_iroh_transport::EndpointSet> {
    follow_config_keys(path, |c| &c.cluster.deploy_keys)
}

/// The same for its ML-DSA pins (§4.4), which those keys' sessions prove.
pub fn follow_ml_dsa(
    path: PathBuf,
) -> tokio::sync::watch::Receiver<Arc<anastro_config::MlDsaPins>> {
    follow_config(path, |c| Arc::new(c.cluster.ml_dsa_pins()))
}

fn follow_config_keys(
    path: PathBuf,
    which: fn(&anastro_config::Config) -> &Vec<String>,
) -> tokio::sync::watch::Receiver<anastro_iroh_transport::EndpointSet> {
    follow_config(path, move |c| {
        Arc::new(
            which(c)
                .iter()
                .filter(|key| !anastro_config::insecure_operator_key(key))
                .filter_map(|key| key.parse().ok())
                .collect(),
        )
    })
}

fn follow_config<T, F>(path: PathBuf, which: F) -> tokio::sync::watch::Receiver<T>
where
    T: Default + Send + Sync + 'static,
    F: Fn(&anastro_config::Config) -> T + Send + 'static,
{
    let (tx, rx) =
        tokio::sync::watch::channel(read_config(&path).map(|c| which(&c)).unwrap_or_default());
    tokio::spawn(async move {
        let mut last = None;
        while !tx.is_closed() {
            let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            if stamp != last {
                match read_config(&path).map(|c| which(&c)) {
                    Ok(keys) => {
                        tx.send_replace(keys);
                        last = stamp;
                    }
                    Err(e) => {
                        tracing::warn!(path = %path.display(), error = %e, "reading the config's keys")
                    }
                }
            }
            tokio::time::sleep(operator_reload_interval()).await;
        }
    });
    rx
}

fn operator_reload_interval() -> std::time::Duration {
    #[cfg(test)]
    return std::time::Duration::from_millis(10);
    #[cfg(not(test))]
    return std::time::Duration::from_secs(2);
}

fn read_config(path: &std::path::Path) -> anyhow::Result<anastro_config::Config> {
    let signed: anastro_api_types::SignedConfig =
        serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let config: anastro_config::Config = anastro_config::from_stored(&signed.config)?;
    let issues = anastro_config::validate(&config);
    if !issues.is_empty() {
        anyhow::bail!(
            "invalid config: {}",
            issues
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    Ok(config)
}

pub struct ServeOptions {
    /// Serve the web UI from this directory (`web/dist`) instead of the build
    /// embedded at compile time (`ANASTRO_UI_DIST`), read on each request.
    pub ui_dir: Option<PathBuf>,
}

/// The node API served by `machined` over iroh. Callers are identified from the
/// snapshot `apid` writes, or as one of the config's operator keys; audit events
/// go to the journal.
pub fn node_app(state: node::NodeState, identities: auth::Identities) -> Router {
    let (router, spec) = node::router().split_for_parts();
    let policies = Arc::new(auth::Policies::from_spec(&spec).expect("x-roles compile to policies"));
    let gate = auth::Gate {
        identities,
        audit: None,
        policies,
        operators: Some(state.config.operators()),
        deployers: Some(state.config.deployers()),
        planners: Some(state.config.planners()),
        ml_dsa: Some(state.config.ml_dsa()),
        settings: Default::default(),
    };
    router
        .route_layer(axum::middleware::from_fn_with_state(gate, auth::gate))
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}

/// What `machined` serves over iroh while the node has no config (§3.4).
pub fn maintenance_app(state: node::maintenance::Maintenance) -> Router {
    let (router, spec) = node::maintenance::router().split_for_parts();
    let policies = Arc::new(auth::Policies::from_spec(&spec).expect("x-roles compile to policies"));
    let gate = auth::Gate {
        identities: auth::Identities::None,
        audit: None,
        policies,
        operators: None,
        deployers: None,
        planners: None,
        ml_dsa: None,
        settings: Default::default(),
    };
    router
        .route_layer(axum::middleware::from_fn_with_state(gate, auth::gate))
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}

/// `dwfs/1`, served by `apid` to the streams `machined` forwards (§13.10).
pub fn dwfs_app(state: dwfs::DwfsState) -> Router {
    let (router, spec) = dwfs::router().split_for_parts();
    let policies = Arc::new(Policies::from_spec(&spec).expect("x-roles compile to policies"));
    router
        .route_layer(axum::middleware::from_fn_with_state(policies, dwfs::gate))
        .with_state(state)
        .layer(axum::extract::DefaultBodyLimit::max(2 << 20))
        .layer(TraceLayer::new_for_http())
}

/// The full HTTP app served by `apid`: cluster API, docs, and the UI.
pub fn app(state: AppState, opts: ServeOptions) -> Router {
    let (router, spec) = cluster::router().split_for_parts();
    let policies = Arc::new(
        auth::Policies::from_spec_with_rules(&spec, auth::policy::CLUSTER_RULES)
            .expect("x-roles compile to policies"),
    );
    let gate = auth::Gate {
        identities: state
            .db
            .clone()
            .map_or(auth::Identities::None, auth::Identities::Db),
        audit: state.db.clone(),
        policies,
        operators: state.operators.clone(),
        deployers: state.deployers.clone(),
        planners: None,
        ml_dsa: state.ml_dsa.clone(),
        settings: state.auth.clone(),
    };
    let router = router.route_layer(axum::middleware::from_fn_with_state(gate, auth::gate));
    let spec_json = serde_json::to_string_pretty(&spec).expect("spec serializes");

    let backend = router.with_state(state.clone());
    let app = backend
        .clone()
        .merge(mcp_server::router(backend, &spec))
        .route(
            "/api/openapi/cluster.json",
            axum::routing::get(move || async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    spec_json,
                )
            }),
        )
        .merge(Scalar::with_url("/api/docs", spec));

    let ui = ui::Ui::new(opts.ui_dir);
    app.fallback(move |req| ui::serve(ui.clone(), req))
        .layer(TraceLayer::new_for_http())
}

/// The cluster OpenAPI document (`api/openapi/cluster.json`).
pub fn cluster_openapi() -> OpenApi {
    cluster::router().into_openapi()
}

/// The node OpenAPI document (`api/openapi/node.json`).
pub fn node_openapi() -> OpenApi {
    node::router().into_openapi()
}

/// The DWFS OpenAPI document (`api/openapi/dwfs.json`).
pub fn dwfs_openapi() -> OpenApi {
    dwfs::router().into_openapi()
}

/// The `anastro/agent/1` OpenAPI document (`api/openapi/host-agent.json`).
pub fn agent_openapi() -> OpenApi {
    agent::router().into_openapi()
}

/// The maintenance OpenAPI document (`api/openapi/maintenance.json`).
pub fn maintenance_openapi() -> OpenApi {
    node::maintenance::router().into_openapi()
}

/// Cedar schema and policies generated from a spec's `x-roles`
/// (`api/policies/<name>.cedarschema`, `api/policies/<name>.cedar`). `source`
/// names the spec file in the header.
pub fn policies(spec: &OpenApi, source: &str) -> anyhow::Result<(String, String)> {
    policies_with_rules(spec, source, "")
}

/// [`policies`], followed by hand-written rules: for the cluster API,
/// [`auth::policy::CLUSTER_RULES`].
pub fn policies_with_rules(
    spec: &OpenApi,
    source: &str,
    rules: &str,
) -> anyhow::Result<(String, String)> {
    let ops = auth::policy::operations(spec)?;
    Ok((
        auth::policy::schema(&ops, source),
        auth::policy::policies_with_rules(&ops, source, rules),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anastro_api_types::SignedConfig;
    use anastro_iroh_transport::SecretKey;

    fn stored_config(key: &str) -> Vec<u8> {
        serde_json::to_vec(&SignedConfig {
            pq: None,
            config: format!(
                "[cluster]\nname = \"test\"\nid = \"c_test\"\ncontrol_plane = [\"cp1\"]\noperator_keys = [\"{key}\"]\n"
            ),
            issued_at: 1,
            signer: key.into(),
            signature: String::new(),
            endpoints: Default::default(),
            wellknown: None,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn operator_key_reload_keeps_the_last_safe_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let first = SecretKey::generate().public();
        std::fs::write(&path, stored_config(&first.to_string())).unwrap();
        let mut keys = follow_operator_keys(path.clone());
        assert!(keys.borrow().contains(&first));

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            &path,
            stored_config(anastro_config::INSECURE_OPERATOR_KEYS[0]),
        )
        .unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(80), keys.changed())
                .await
                .is_err()
        );
        assert!(keys.borrow().contains(&first));

        let second = SecretKey::generate().public();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, stored_config(&second.to_string())).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), keys.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(keys.borrow().contains(&second));
        assert!(!keys.borrow().contains(&first));
    }
}
