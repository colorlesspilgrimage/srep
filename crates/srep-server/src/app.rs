use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::json;
use srep_auth::{auth_layer, routes as auth_routes, state::AppState};
use srep_browse::router as browse_router;
use srep_domain::router as domain_router;
use srep_import::router as import_router;
use srep_stats::router as stats_router;
use srep_study::router as study_router;
use tower::ServiceBuilder;
use tower_http::trace::TraceLayer;

use crate::static_files;

pub fn build_app(state: AppState) -> Router {
    let api = Router::new()
        .merge(auth_routes::router())
        .merge(domain_router())
        .merge(study_router())
        .merge(browse_router())
        .merge(stats_router())
        .merge(import_router())
        .route("/healthz", get(healthz))
        .route("/api", get(|| async { StatusCode::NOT_FOUND }));

    Router::new()
        .merge(api)
        .fallback(static_files::serve_static_or_spa)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_layer,
        ))
        .layer(axum::middleware::from_fn(security_headers))
        .layer(ServiceBuilder::new().layer(TraceLayer::new_for_http()))
        .with_state(state)
}

/// Content-Security-Policy for the app shell and every API response. Scripts and
/// workers come from this origin only; `wasm-unsafe-eval` lets the Leptos bundle
/// instantiate WebAssembly (it does not allow `eval`), and inline `style`
/// attributes are allowed because the UI sets custom properties with them.
/// Card images may come from any HTTPS host (the sanitizer allows them).
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; \
    script-src 'self' 'wasm-unsafe-eval'; \
    style-src 'self'; style-src-attr 'unsafe-inline'; \
    img-src 'self' data: blob: https:; \
    connect-src 'self'; \
    object-src 'none'; \
    base-uri 'self'; \
    form-action 'self'; \
    frame-ancestors 'none'";

/// Baseline browser hardening on every response. A handler that already set one
/// of these headers (the media route sets its own stricter policy) keeps it.
async fn security_headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        if !headers.contains_key(&name) {
            headers.insert(name, HeaderValue::from_static(value));
        }
    }
    response
}

#[cfg(test)]
pub fn build_app_for_test(state: AppState) -> Router {
    build_app(state)
}

async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.ping().await {
        Ok(()) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"status":"ok"})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(%e, "health check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({"status":"error"})),
            )
                .into_response()
        }
    }
}
