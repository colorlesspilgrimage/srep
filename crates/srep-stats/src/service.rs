//! Stats use-cases over a pool, independent of HTTP so they can be tested
//! against seeded data.

use crate::metrics::{self, CardDueRow, ReviewStatRow, DAY_MS};
use crate::optimizer::{self, PendingPreview, MIN_REVIEWS_FOR_OPTIMIZE, PREVIEW_TTL_MS};
use crate::queries::{self, ReviewFilter};
use serde::Serialize;
use srep_db::DbPool;
use srep_domain::builtin::DEFAULT_PRESET_ID;
use srep_domain::store::DomainStore;
use srep_study::day_clock::study_window;
use srep_study::store::StudyStore;
use srep_study::study_settings::get_settings_default;
use srep_study::types::StudySettings;

#[derive(Debug)]
pub enum StatsError {
    NotFound,
    InsufficientReviews { review_count: usize },
    PreviewExpired,
    PresetChanged,
    Internal(String),
}

impl From<anyhow::Error> for StatsError {
    fn from(e: anyhow::Error) -> Self {
        Self::Internal(e.to_string())
    }
}

pub type StatsResult<T> = Result<T, StatsError>;

pub async fn study_settings(pool: &DbPool) -> StatsResult<StudySettings> {
    let raw = StudyStore::new(pool).get_study_settings().await?;
    get_settings_default(raw.as_ref()).map_err(|e| StatsError::Internal(format!("{e:?}")))
}

pub async fn today(pool: &DbPool, now_ms: i64) -> StatsResult<metrics::TodayStats> {
    let settings = study_settings(pool).await?;
    let window = study_window(now_ms, &settings);
    let rows = queries::review_rows(
        pool,
        &ReviewFilter {
            since_ms: Some(window.start_ms),
            until_ms: Some(window.end_ms),
            preset_id: None,
        },
        false,
    )
    .await?;
    Ok(metrics::summarize_today(&rows))
}

pub fn clamp_days(raw: Option<&str>, fallback: i64, max: i64) -> i64 {
    match raw.and_then(|s| s.parse::<i64>().ok()) {
        Some(n) if n >= 1 => n.min(max),
        _ => fallback,
    }
}

pub async fn heatmap(
    pool: &DbPool,
    now_ms: i64,
    days: i64,
) -> StatsResult<Vec<metrics::HeatmapCell>> {
    let settings = study_settings(pool).await?;
    let today = metrics::day_number(now_ms, &settings);
    // One extra day of slack: the rollover hour shifts study-day boundaries.
    let since = now_ms - (days + 1) * DAY_MS;
    let rows = queries::review_rows(
        pool,
        &ReviewFilter {
            since_ms: Some(since),
            ..Default::default()
        },
        false,
    )
    .await?;
    Ok(metrics::build_heatmap(
        &rows,
        &settings,
        today - days + 1,
        today,
    ))
}

pub async fn streak(pool: &DbPool, now_ms: i64) -> StatsResult<metrics::StreakStats> {
    let settings = study_settings(pool).await?;
    let rows = queries::review_rows(pool, &ReviewFilter::default(), false).await?;
    Ok(metrics::study_streak(&rows, &settings, now_ms))
}

pub async fn retention(
    pool: &DbPool,
    preset_id: Option<&str>,
) -> StatsResult<metrics::RetentionStats> {
    let store = DomainStore::new(pool);
    store.ensure_seeded().await?;
    let lookup_id = preset_id.unwrap_or(DEFAULT_PRESET_ID);
    let desired = match store.get_preset(lookup_id).await? {
        Some(p) => p.desired_retention,
        None if preset_id.is_some() => return Err(StatsError::NotFound),
        None => 0.9,
    };
    let rows: Vec<ReviewStatRow> = queries::review_rows(
        pool,
        &ReviewFilter {
            preset_id: preset_id.map(str::to_string),
            ..Default::default()
        },
        false,
    )
    .await?;
    Ok(metrics::compute_retention(&rows, desired, preset_id))
}

pub async fn forecast(
    pool: &DbPool,
    now_ms: i64,
    horizon_days: i64,
) -> StatsResult<Vec<metrics::ForecastDay>> {
    let settings = study_settings(pool).await?;
    let cards: Vec<CardDueRow> = queries::card_due_rows(pool).await?;
    Ok(metrics::forecast_due(
        &cards,
        &settings,
        now_ms,
        horizon_days,
    ))
}

pub async fn distribution(pool: &DbPool, now_ms: i64) -> StatsResult<metrics::DistributionStats> {
    let cards = queries::card_due_rows(pool).await?;
    Ok(metrics::card_distribution(&cards, now_ms))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizerPreview {
    pub preset_id: String,
    pub review_count: usize,
    pub min_reviews: usize,
    #[serde(flatten)]
    pub comparison: optimizer::OptimizerComparison,
    pub preview_token: String,
    pub expires_at: i64,
}

pub async fn optimizer_preview(
    pool: &DbPool,
    preset_id: &str,
    now_ms: i64,
    token: String,
) -> StatsResult<OptimizerPreview> {
    let store = DomainStore::new(pool);
    store.ensure_seeded().await?;
    let preset = store
        .get_preset(preset_id)
        .await?
        .ok_or(StatsError::NotFound)?;
    let review_count = queries::count_preset_reviews(pool, preset_id).await?;
    if review_count < MIN_REVIEWS_FOR_OPTIMIZE {
        return Err(StatsError::InsufficientReviews { review_count });
    }
    let settings = study_settings(pool).await?;
    let rows = queries::review_rows(
        pool,
        &ReviewFilter {
            preset_id: Some(preset_id.to_string()),
            ..Default::default()
        },
        true,
    )
    .await?;
    let items = optimizer::build_items(&rows, &settings);
    let current = preset.fsrs_params.clone();
    let relearning = preset.relearning_steps.len().max(1);
    let comparison = tokio::task::spawn_blocking(move || {
        optimizer::optimize(items, current.as_deref(), relearning)
    })
    .await
    .map_err(|e| StatsError::Internal(e.to_string()))?
    .map_err(|e| match e {
        // Too little usable history even though the raw count passed
        // (e.g. every review happened on the same study day).
        optimizer::OptimizerError::Fsrs(_) => StatsError::InsufficientReviews { review_count },
        other => StatsError::Internal(other.to_string()),
    })?;
    let expires_at = now_ms + PREVIEW_TTL_MS;
    optimizer::stash_preview(
        token.clone(),
        PendingPreview {
            preset_id: preset_id.to_string(),
            base_params: preset.fsrs_params.clone(),
            proposed_params: comparison.proposed.fsrs_params.clone(),
            expires_at,
        },
        now_ms,
    );
    Ok(OptimizerPreview {
        preset_id: preset_id.to_string(),
        review_count,
        min_reviews: MIN_REVIEWS_FOR_OPTIMIZE,
        comparison,
        preview_token: token,
        expires_at,
    })
}

/// Writes a previewed proposal into the preset. Single use per token.
pub async fn optimizer_apply(
    pool: &DbPool,
    preset_id: &str,
    token: &str,
    now_ms: i64,
) -> StatsResult<()> {
    let store = DomainStore::new(pool);
    let mut preset = store
        .get_preset(preset_id)
        .await?
        .ok_or(StatsError::NotFound)?;
    let pending = optimizer::take_preview(token, now_ms)
        .filter(|p| p.preset_id == preset_id)
        .ok_or(StatsError::PreviewExpired)?;
    if pending.base_params != preset.fsrs_params {
        return Err(StatsError::PresetChanged);
    }
    let review_count = queries::count_preset_reviews(pool, preset_id).await?;
    if review_count < MIN_REVIEWS_FOR_OPTIMIZE {
        return Err(StatsError::InsufficientReviews { review_count });
    }
    preset.fsrs_params = Some(pending.proposed_params);
    match store.update_preset(&preset).await? {
        "not_found" => Err(StatsError::NotFound),
        _ => Ok(()),
    }
}
