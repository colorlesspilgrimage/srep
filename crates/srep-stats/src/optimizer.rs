//! FSRS parameter optimizer: preview (train + compare) then apply.
//!
//! The history comes straight from `review_log`. Each review after a card's
//! first becomes one `fsrs::FSRSItem` holding the card's reviews up to and
//! including that one, with `delta_t` measured in study days (so several
//! reviews on one study day have `delta_t = 0`).

use crate::metrics::{day_number, ReviewStatRow};
use fsrs::{ComputeParametersInput, FSRSItem, FSRSReview, FSRS};
use serde::Serialize;
use srep_study::sched::{check_parameters, migrate_parameters, DEFAULT_W};
use srep_study::types::StudySettings;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Minimum number of reviews (for one preset) before the optimizer is offered.
pub const MIN_REVIEWS_FOR_OPTIMIZE: usize = 100;
/// How long a preview can be applied.
pub const PREVIEW_TTL_MS: i64 = 15 * 60 * 1000;

/// Builds one training item per non-first review of each card.
/// `rows` must be ordered by card, then time.
pub fn build_items(rows: &[ReviewStatRow], settings: &StudySettings) -> Vec<FSRSItem> {
    let mut items = Vec::new();
    let mut start = 0;
    while start < rows.len() {
        let mut end = start + 1;
        while end < rows.len() && rows[end].card_id == rows[start].card_id {
            end += 1;
        }
        let card = &rows[start..end];
        let mut reviews: Vec<FSRSReview> = Vec::with_capacity(card.len());
        let mut prev_day = day_number(card[0].reviewed_at, settings);
        for (i, row) in card.iter().enumerate() {
            let day = day_number(row.reviewed_at, settings);
            let delta_t = if i == 0 {
                0
            } else {
                (day - prev_day).max(0) as u32
            };
            prev_day = day;
            reviews.push(FSRSReview {
                rating: row.rating.clamp(1, 4) as u32,
                delta_t,
            });
            if i >= 1 {
                let item = FSRSItem {
                    reviews: reviews.clone(),
                };
                // fsrs needs at least one review with delta_t > 0.
                if item.long_term_review_cnt() > 0 {
                    items.push(item);
                }
            }
        }
        start = end;
    }
    items
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamsEvaluation {
    pub fsrs_params: Vec<f64>,
    /// Lower is better. `None` when there was too little data to evaluate.
    pub log_loss: Option<f64>,
    pub rmse_bins: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizerComparison {
    pub current: ParamsEvaluation,
    pub proposed: ParamsEvaluation,
    pub training_items: usize,
}

#[derive(Debug)]
pub enum OptimizerError {
    Fsrs(String),
    InvalidParams(String),
}

impl std::fmt::Display for OptimizerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fsrs(m) => write!(f, "fsrs: {m}"),
            Self::InvalidParams(m) => write!(f, "invalid parameters: {m}"),
        }
    }
}

fn to_f32(params: &[f64]) -> Vec<f32> {
    params.iter().map(|&p| p as f32).collect()
}

fn evaluate(params: &[f64], items: &[FSRSItem]) -> ParamsEvaluation {
    let metrics = FSRS::new(Some(&to_f32(params)))
        .and_then(|fsrs| fsrs.evaluate(items.to_vec(), |_| true))
        .ok();
    ParamsEvaluation {
        fsrs_params: params.to_vec(),
        log_loss: metrics.map(|m| f64::from(m.log_loss)),
        rmse_bins: metrics.map(|m| f64::from(m.rmse_bins)),
    }
}

/// Trains parameters on `items` and compares them to `current` (the preset's
/// stored parameters, or the defaults) on the same history. CPU-bound: call
/// from `spawn_blocking`.
pub fn optimize(
    items: Vec<FSRSItem>,
    current: Option<&[f64]>,
    relearning_steps: usize,
) -> Result<OptimizerComparison, OptimizerError> {
    let current_params = migrate_parameters(current, relearning_steps, true);
    let trainer = FSRS::new(None).map_err(|e| OptimizerError::Fsrs(e.to_string()))?;
    let trained = trainer
        .compute_parameters(ComputeParametersInput {
            train_set: items.clone(),
            progress: None,
            enable_short_term: true,
            num_relearning_steps: Some(relearning_steps),
        })
        .map_err(|e| OptimizerError::Fsrs(e.to_string()))?;
    let trained: Vec<f64> = trained.iter().map(|&p| f64::from(p)).collect();
    // Clip into the bounds the scheduler accepts, then validate.
    let proposed_params = migrate_parameters(Some(&trained), relearning_steps, true);
    check_parameters(&proposed_params).map_err(|e| OptimizerError::InvalidParams(e.0))?;
    Ok(OptimizerComparison {
        current: evaluate(&current_params, &items),
        proposed: evaluate(&proposed_params, &items),
        training_items: items.len(),
    })
}

/// Parameters in use when the preset has none stored.
pub fn default_params() -> Vec<f64> {
    DEFAULT_W.to_vec()
}

/// A previewed proposal waiting to be applied (kept in memory; the app is a
/// single process and a restart simply invalidates outstanding previews).
#[derive(Debug, Clone)]
pub struct PendingPreview {
    pub preset_id: String,
    /// The preset's stored parameters when the preview was made; apply refuses
    /// if they changed in between.
    pub base_params: Option<Vec<f64>>,
    pub proposed_params: Vec<f64>,
    pub expires_at: i64,
}

fn store() -> &'static Mutex<HashMap<String, PendingPreview>> {
    static STORE: OnceLock<Mutex<HashMap<String, PendingPreview>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn stash_preview(token: String, preview: PendingPreview, now_ms: i64) {
    let mut map = store().lock().expect("preview store");
    map.retain(|_, p| p.expires_at >= now_ms);
    map.insert(token, preview);
}

/// Removes and returns the preview if it exists and has not expired.
pub fn take_preview(token: &str, now_ms: i64) -> Option<PendingPreview> {
    let mut map = store().lock().expect("preview store");
    let preview = map.remove(token)?;
    (preview.expires_at >= now_ms).then_some(preview)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> StudySettings {
        StudySettings {
            rollover_hour: 0,
            timezone: "UTC".into(),
        }
    }

    fn row(card: &str, day: i64, hour: i64, rating: i32) -> ReviewStatRow {
        ReviewStatRow {
            reviewed_at: day * 86_400_000 + hour * 3_600_000,
            rating,
            state_before: "review".into(),
            elapsed_ms: 1,
            card_id: card.into(),
            preset_id: None,
        }
    }

    #[test]
    fn items_cover_each_non_first_review_with_day_deltas() {
        let rows = vec![
            row("a", 100, 9, 3),
            row("a", 100, 10, 3), // same day: delta 0 -> no long-term review yet
            row("a", 103, 9, 4),
            row("a", 110, 9, 1),
            row("b", 100, 9, 3), // single review: no item
        ];
        let items = build_items(&rows, &settings());
        // 2nd review has delta 0 only -> dropped; 3rd and 4th kept.
        assert_eq!(items.len(), 2);
        let d: Vec<u32> = items[1].reviews.iter().map(|r| r.delta_t).collect();
        assert_eq!(d, vec![0, 0, 3, 7]);
        let r: Vec<u32> = items[1].reviews.iter().map(|r| r.rating).collect();
        assert_eq!(r, vec![3, 3, 4, 1]);
    }

    #[test]
    fn preview_store_is_single_use_and_expires() {
        let p = PendingPreview {
            preset_id: "p".into(),
            base_params: None,
            proposed_params: vec![1.0],
            expires_at: 1_000,
        };
        stash_preview("t1".into(), p.clone(), 0);
        assert!(take_preview("t1", 500).is_some());
        assert!(take_preview("t1", 500).is_none(), "tokens are single use");
        stash_preview("t2".into(), p, 0);
        assert!(take_preview("t2", 1_001).is_none(), "expired");
        assert!(take_preview("nope", 0).is_none());
    }
}
