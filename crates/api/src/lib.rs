//! axum routers and the OpenAPI documents generated from them (§5.3).

pub mod cluster;
mod problem;

use std::path::PathBuf;

use anastro_db::PgPool;
use axum::Router;
use tower_http::{services::ServeDir, trace::TraceLayer};
use utoipa::openapi::OpenApi;
use utoipa_scalar::{Scalar, Servable};

pub use problem::ApiError;

#[derive(Clone)]
pub struct AppState {
    pub db: Option<PgPool>,
}

pub struct ServeOptions {
    /// Directory containing the built web UI (`web/dist`). Embedded in release builds later.
    pub ui_dir: Option<PathBuf>,
}

/// The full HTTP app served by `apid`: cluster API, docs, and the UI.
pub fn app(state: AppState, opts: ServeOptions) -> Router {
    let (router, spec) = cluster::router().split_for_parts();
    let spec_json = serde_json::to_string_pretty(&spec).expect("spec serializes");

    let mut app = router
        .with_state(state)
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

    if let Some(dir) = opts.ui_dir {
        let index = dir.join("index.html");
        app = app.fallback_service(
            ServeDir::new(dir).fallback(tower_http::services::ServeFile::new(index)),
        );
    }

    app.layer(TraceLayer::new_for_http())
}

/// The cluster OpenAPI document (`api/openapi/cluster.json`).
pub fn cluster_openapi() -> OpenApi {
    cluster::router().into_openapi()
}

/// Every operation must declare `x-roles` (§5.3). Returns offending `METHOD path`s.
pub fn operations_missing_roles(spec: &OpenApi) -> Vec<String> {
    let value = serde_json::to_value(spec).expect("spec serializes");
    let mut missing = Vec::new();
    if let Some(paths) = value["paths"].as_object() {
        for (path, item) in paths {
            for (method, op) in item.as_object().into_iter().flatten() {
                if op.get("x-roles").is_none() {
                    missing.push(format!("{} {path}", method.to_uppercase()));
                }
            }
        }
    }
    missing
}
