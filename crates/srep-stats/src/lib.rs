pub mod metrics;
pub mod optimizer;
pub mod queries;
pub mod service;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use srep_auth::middleware::RequestAuth;
use srep_auth::AppState;

use service::StatsError;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/stats/today", get(stats_today))
        .route("/api/stats/heatmap", get(stats_heatmap))
        .route("/api/stats/streak", get(stats_streak))
        .route("/api/stats/retention", get(stats_retention))
        .route("/api/stats/forecast", get(stats_forecast))
        .route("/api/stats/distribution", get(stats_distribution))
        .route("/api/stats/optimizer/preview", post(optimizer_preview))
        .route("/api/stats/optimizer/apply", post(optimizer_apply))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn error_response(err: StatsError) -> Response {
    match err {
        StatsError::NotFound => {
            (StatusCode::NOT_FOUND, Json(json!({"error":"not_found"}))).into_response()
        }
        StatsError::InsufficientReviews { review_count } => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "insufficient_reviews",
                "reviewCount": review_count,
                "minReviews": optimizer::MIN_REVIEWS_FOR_OPTIMIZE,
            })),
        )
            .into_response(),
        StatsError::PreviewExpired => (
            StatusCode::CONFLICT,
            Json(json!({"error":"preview_expired"})),
        )
            .into_response(),
        StatsError::PresetChanged => (
            StatusCode::CONFLICT,
            Json(json!({"error":"preset_changed"})),
        )
            .into_response(),
        StatsError::Internal(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"bad_request"})),
        )
            .into_response(),
    }
}

async fn stats_today(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    match service::today(&state.db, now_ms()).await {
        Ok(today) => Json(json!({ "today": today })).into_response(),
        Err(e) => error_response(e),
    }
}

#[derive(Deserialize)]
struct DaysParam {
    days: Option<String>,
}

async fn stats_heatmap(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
    Query(q): Query<DaysParam>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    let days = service::clamp_days(q.days.as_deref(), 365, 730);
    match service::heatmap(&state.db, now_ms(), days).await {
        Ok(cells) => Json(json!({ "cells": cells })).into_response(),
        Err(e) => error_response(e),
    }
}

async fn stats_streak(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    match service::streak(&state.db, now_ms()).await {
        Ok(streak) => Json(json!({ "streak": streak })).into_response(),
        Err(e) => error_response(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetentionParams {
    preset_id: Option<String>,
}

async fn stats_retention(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
    Query(q): Query<RetentionParams>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    match service::retention(&state.db, q.preset_id.as_deref()).await {
        Ok(retention) => Json(json!({ "retention": retention })).into_response(),
        Err(e) => error_response(e),
    }
}

async fn stats_forecast(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
    Query(q): Query<DaysParam>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    let horizon = service::clamp_days(q.days.as_deref(), 30, 90);
    match service::forecast(&state.db, now_ms(), horizon).await {
        Ok(days) => Json(json!({ "days": days })).into_response(),
        Err(e) => error_response(e),
    }
}

async fn stats_distribution(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    match service::distribution(&state.db, now_ms()).await {
        Ok(distribution) => Json(json!({ "distribution": distribution })).into_response(),
        Err(e) => error_response(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptimizerPreviewQuery {
    preset_id: String,
}

async fn optimizer_preview(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
    Query(q): Query<OptimizerPreviewQuery>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    let token = uuid::Uuid::new_v4().to_string();
    match service::optimizer_preview(&state.db, &q.preset_id, now_ms(), token).await {
        Ok(preview) => Json(json!({ "preview": preview })).into_response(),
        Err(e) => error_response(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptimizerApplyBody {
    preset_id: String,
    preview_token: String,
}

async fn optimizer_apply(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
    Json(body): Json<OptimizerApplyBody>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    match service::optimizer_apply(&state.db, &body.preset_id, &body.preview_token, now_ms()).await
    {
        // The new parameters change what a replay of the log produces, so the
        // cached card state is stale until `POST /api/study/rebuild` is run.
        Ok(()) => Json(json!({
            "ok": true,
            "presetId": body.preset_id,
            "rebuildRecommended": true,
        }))
        .into_response(),
        Err(e) => error_response(e),
    }
}

fn require_auth(req_auth: Option<axum::Extension<RequestAuth>>) -> Option<Response> {
    let Some(axum::Extension(auth)) = req_auth else {
        return Some(unauthorized());
    };
    if auth.session_token.is_none() && auth.bearer.is_none() {
        return Some(unauthorized());
    }
    None
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"error":"unauthorized"})),
    )
        .into_response()
}
