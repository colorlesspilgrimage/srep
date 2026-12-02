//! Pure stats computations (port of the v1 `metrics/pure.ts`). No I/O, so they
//! are cheap to test against seeded rows.

use serde::Serialize;
use srep_study::day_clock::study_window;
use srep_study::types::StudySettings;
use std::collections::{BTreeMap, BTreeSet};

pub const DAY_MS: i64 = 86_400_000;

/// One `review_log` row joined with its card's deck preset.
#[derive(Debug, Clone)]
pub struct ReviewStatRow {
    pub reviewed_at: i64,
    pub rating: i32,
    pub state_before: String,
    pub elapsed_ms: i64,
    pub card_id: String,
    pub preset_id: Option<String>,
}

/// The scheduling columns of one card.
#[derive(Debug, Clone)]
pub struct CardDueRow {
    pub due: i64,
    pub sched_state: String,
    pub state: String,
    pub stability: f64,
    pub last_review: Option<i64>,
}

impl CardDueRow {
    fn is_parked(&self) -> bool {
        self.state == "suspended" || self.state == "buried"
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayStats {
    pub reviews: u32,
    pub minutes: u32,
    pub elapsed_ms: i64,
    pub new: u32,
    pub again: u32,
    pub hard: u32,
    pub good: u32,
    pub easy: u32,
}

pub fn summarize_today(rows: &[ReviewStatRow]) -> TodayStats {
    let mut stats = TodayStats {
        reviews: 0,
        minutes: 0,
        elapsed_ms: 0,
        new: 0,
        again: 0,
        hard: 0,
        good: 0,
        easy: 0,
    };
    for row in rows {
        stats.reviews += 1;
        stats.elapsed_ms += row.elapsed_ms.max(0);
        if row.state_before == "new" {
            stats.new += 1;
        }
        match row.rating {
            1 => stats.again += 1,
            2 => stats.hard += 1,
            3 => stats.good += 1,
            4 => stats.easy += 1,
            _ => {}
        }
    }
    stats.minutes = ((stats.elapsed_ms as f64) / 60_000.0).round() as u32;
    stats
}

pub fn day_number(ms: i64, settings: &StudySettings) -> i64 {
    study_window(ms, settings).day_number
}

/// `YYYY-MM-DD` for a study-day number (days since 1970-01-01).
pub fn day_date(day_number: i64) -> String {
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).expect("epoch");
    epoch
        .checked_add_signed(chrono::Duration::days(day_number))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeatmapCell {
    pub day_number: i64,
    pub date: String,
    pub count: u32,
}

/// One cell per study day in `min_day..=max_day`, zero-filled.
pub fn build_heatmap(
    rows: &[ReviewStatRow],
    settings: &StudySettings,
    min_day: i64,
    max_day: i64,
) -> Vec<HeatmapCell> {
    let mut counts: BTreeMap<i64, u32> = BTreeMap::new();
    for row in rows {
        let day = day_number(row.reviewed_at, settings);
        if day < min_day || day > max_day {
            continue;
        }
        *counts.entry(day).or_default() += 1;
    }
    (min_day..=max_day)
        .map(|day| HeatmapCell {
            day_number: day,
            date: day_date(day),
            count: counts.get(&day).copied().unwrap_or(0),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionStats {
    pub desired: f64,
    /// Same as `true_retention`; kept as the original stub's key.
    pub estimated: Option<f64>,
    pub true_retention: Option<f64>,
    pub mature_reviews: u32,
    pub passed: u32,
}

/// True retention: the share of review-state answers rated Good or Easy
/// (rating >= 3), matching the v1 definition.
pub fn compute_retention(
    rows: &[ReviewStatRow],
    desired: f64,
    preset_filter: Option<&str>,
) -> RetentionStats {
    let mut mature = 0u32;
    let mut passed = 0u32;
    for row in rows {
        if row.state_before != "review" {
            continue;
        }
        if let Some(preset) = preset_filter {
            if row.preset_id.as_deref() != Some(preset) {
                continue;
            }
        }
        mature += 1;
        if row.rating >= 3 {
            passed += 1;
        }
    }
    let true_retention = (mature > 0).then(|| f64::from(passed) / f64::from(mature));
    RetentionStats {
        desired,
        estimated: true_retention,
        true_retention,
        mature_reviews: mature,
        passed,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastDay {
    pub day_number: i64,
    pub date: String,
    pub due: u32,
}

/// Cards due per study day over `horizon_days + 1` days starting today.
/// Overdue cards count toward today; new cards (never scheduled) and
/// suspended/buried cards are excluded.
pub fn forecast_due(
    cards: &[CardDueRow],
    settings: &StudySettings,
    now_ms: i64,
    horizon_days: i64,
) -> Vec<ForecastDay> {
    let today = day_number(now_ms, settings);
    let end_day = today + horizon_days;
    let mut counts: BTreeMap<i64, u32> = (today..=end_day).map(|d| (d, 0)).collect();
    for card in cards {
        if card.is_parked() || card.sched_state == "new" {
            continue;
        }
        if card.due > now_ms + (horizon_days + 1) * DAY_MS {
            continue;
        }
        let day = day_number(card.due, settings).max(today);
        if day > end_day {
            continue;
        }
        *counts.entry(day).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(day_number, due)| ForecastDay {
            day_number,
            date: day_date(day_number),
            due,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntervalBucket {
    pub label: String,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DistributionStats {
    pub by_state: BTreeMap<String, u32>,
    pub interval_buckets: Vec<IntervalBucket>,
}

const BUCKETS: [(f64, &str); 5] = [
    (1.0, "<1d"),
    (7.0, "1–7d"),
    (30.0, "8–30d"),
    (90.0, "31–90d"),
    (f64::INFINITY, "90d+"),
];

fn interval_days(card: &CardDueRow, now_ms: i64) -> f64 {
    if let (Some(last), "review") = (card.last_review, card.sched_state.as_str()) {
        return ((card.due - last) as f64 / DAY_MS as f64).max(0.0);
    }
    if card.stability > 0.0 {
        return card.stability;
    }
    if card.due > now_ms {
        return (card.due - now_ms) as f64 / DAY_MS as f64;
    }
    0.0
}

pub fn card_distribution(cards: &[CardDueRow], now_ms: i64) -> DistributionStats {
    let mut by_state: BTreeMap<String, u32> = ["new", "learning", "review", "relearning"]
        .iter()
        .map(|s| ((*s).to_string(), 0))
        .collect();
    let mut buckets: Vec<IntervalBucket> = BUCKETS
        .iter()
        .map(|(_, label)| IntervalBucket {
            label: (*label).to_string(),
            count: 0,
        })
        .collect();
    for card in cards {
        if card.is_parked() {
            continue;
        }
        *by_state.entry(card.sched_state.clone()).or_default() += 1;
        // New cards have no interval yet, so they stay out of the buckets.
        if card.sched_state == "new" {
            continue;
        }
        let days = interval_days(card, now_ms);
        if let Some(i) = BUCKETS.iter().position(|(max, _)| days <= *max) {
            buckets[i].count += 1;
        }
    }
    DistributionStats {
        by_state,
        interval_buckets: buckets,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreakStats {
    pub current: u32,
    pub longest: u32,
}

/// Consecutive study days with at least one review. A streak stays alive
/// through today until the day rolls over: if nothing has been reviewed yet
/// today, the count runs back from yesterday.
pub fn study_streak(rows: &[ReviewStatRow], settings: &StudySettings, now_ms: i64) -> StreakStats {
    let days: BTreeSet<i64> = rows
        .iter()
        .map(|r| day_number(r.reviewed_at, settings))
        .collect();
    let today = day_number(now_ms, settings);
    let mut cursor = if days.contains(&today) {
        today
    } else {
        today - 1
    };
    let mut current = 0u32;
    while days.contains(&cursor) {
        current += 1;
        cursor -= 1;
    }
    let mut longest = 0u32;
    let mut run = 0u32;
    let mut prev: Option<i64> = None;
    for &day in &days {
        run = if prev == Some(day - 1) { run + 1 } else { 1 };
        longest = longest.max(run);
        prev = Some(day);
    }
    StreakStats { current, longest }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> StudySettings {
        StudySettings {
            rollover_hour: 4,
            timezone: "UTC".into(),
        }
    }

    // 2026-01-10T12:00:00Z
    const NOW: i64 = 1_768_046_400_000;

    fn review(days_ago: i64, rating: i32, state: &str, elapsed_ms: i64) -> ReviewStatRow {
        ReviewStatRow {
            reviewed_at: NOW - days_ago * DAY_MS,
            rating,
            state_before: state.into(),
            elapsed_ms,
            card_id: "c".into(),
            preset_id: Some("p".into()),
        }
    }

    fn card(days_from_now: i64, sched: &str, state: &str) -> CardDueRow {
        CardDueRow {
            due: NOW + days_from_now * DAY_MS,
            sched_state: sched.into(),
            state: state.into(),
            stability: 0.0,
            last_review: None,
        }
    }

    #[test]
    fn today_sums_ratings_and_minutes() {
        let rows = vec![
            review(0, 1, "new", 30_000),
            review(0, 3, "review", 45_000),
            review(0, 4, "review", 15_000),
            review(0, 2, "learning", 0),
        ];
        let s = summarize_today(&rows);
        assert_eq!(
            (s.reviews, s.new, s.again, s.hard, s.good, s.easy),
            (4, 1, 1, 1, 1, 1)
        );
        assert_eq!(s.elapsed_ms, 90_000);
        assert_eq!(s.minutes, 2); // 1.5 rounds to 2
    }

    #[test]
    fn heatmap_zero_fills_and_counts_by_study_day() {
        let st = settings();
        let today = day_number(NOW, &st);
        let rows = vec![
            review(0, 3, "review", 1),
            review(0, 3, "review", 1),
            review(2, 3, "review", 1),
            review(40, 3, "review", 1), // outside the window
        ];
        let cells = build_heatmap(&rows, &st, today - 4, today);
        assert_eq!(cells.len(), 5);
        assert_eq!(cells[4].count, 2);
        assert_eq!(cells[2].count, 1);
        assert_eq!(cells[0].count + cells[1].count + cells[3].count, 0);
        assert_eq!(cells[4].date, "2026-01-10");
    }

    #[test]
    fn heatmap_respects_rollover_hour() {
        let st = settings(); // rollover 04:00
        let at = |h: i64| ReviewStatRow {
            reviewed_at: (NOW - 12 * 3_600_000) + h * 3_600_000, // 2026-01-10T00:00Z + h
            ..review(0, 3, "review", 1)
        };
        let day = day_number(at(5).reviewed_at, &st);
        let cells = build_heatmap(&[at(1), at(3), at(5)], &st, day - 1, day);
        // 01:00 and 03:00 belong to the previous study day.
        assert_eq!((cells[0].count, cells[1].count), (2, 1));
    }

    #[test]
    fn retention_counts_only_review_state_and_filters_preset() {
        let mut other = review(1, 1, "review", 1);
        other.preset_id = Some("other".into());
        let rows = vec![
            review(1, 3, "review", 1),
            review(1, 4, "review", 1),
            review(1, 1, "review", 1),
            review(1, 3, "learning", 1), // ignored: not a mature review
            other,
        ];
        let all = compute_retention(&rows, 0.9, None);
        assert_eq!((all.mature_reviews, all.passed), (4, 2));
        let p = compute_retention(&rows, 0.9, Some("p"));
        assert_eq!((p.mature_reviews, p.passed), (3, 2));
        assert!((p.true_retention.unwrap() - 2.0 / 3.0).abs() < 1e-12);
        assert_eq!(p.estimated, p.true_retention);
        assert_eq!(compute_retention(&[], 0.9, None).true_retention, None);
    }

    #[test]
    fn forecast_folds_overdue_into_today_and_skips_new_and_parked() {
        let st = settings();
        let cards = vec![
            card(-3, "review", "review"), // overdue -> today
            card(0, "learning", "learning"),
            card(2, "review", "review"),
            card(2, "review", "suspended"), // parked
            card(-5, "new", "new"),         // never scheduled
            card(400, "review", "review"),  // beyond horizon
        ];
        let days = forecast_due(&cards, &st, NOW, 7);
        assert_eq!(days.len(), 8);
        assert_eq!(days[0].due, 2);
        assert_eq!(days[2].due, 1);
        assert_eq!(days.iter().map(|d| d.due).sum::<u32>(), 3);
    }

    #[test]
    fn distribution_buckets_and_skips_parked() {
        let mut review_card = card(10, "review", "review");
        review_card.last_review = Some(NOW - 5 * DAY_MS); // interval 15d
        let mut young = card(1, "review", "review");
        young.last_review = Some(NOW - DAY_MS); // interval 2d
        let mut mature = card(100, "review", "review");
        mature.last_review = Some(NOW - 100 * DAY_MS); // 200d
        let cards = vec![
            review_card,
            young,
            mature,
            card(0, "new", "new"),
            card(0, "learning", "learning"),
            card(0, "review", "buried"),
        ];
        let d = card_distribution(&cards, NOW);
        assert_eq!(d.by_state["new"], 1);
        assert_eq!(d.by_state["review"], 3);
        assert_eq!(d.by_state["learning"], 1);
        let counts: Vec<u32> = d.interval_buckets.iter().map(|b| b.count).collect();
        // learning card: no last_review, no stability, due<=now -> 0d
        assert_eq!(counts, vec![1, 1, 1, 0, 1]);
    }

    #[test]
    fn streak_current_and_longest() {
        let st = settings();
        // Study days: today-1, today-2, today-3, then a gap, then today-10, today-11.
        let rows: Vec<_> = [1, 2, 3, 10, 11]
            .into_iter()
            .map(|d| review(d, 3, "review", 1))
            .collect();
        let s = study_streak(&rows, &st, NOW);
        // Nothing yet today: the streak runs back from yesterday.
        assert_eq!((s.current, s.longest), (3, 3));
        let mut with_today = rows.clone();
        with_today.push(review(0, 3, "review", 1));
        let s = study_streak(&with_today, &st, NOW);
        assert_eq!((s.current, s.longest), (4, 4));
        assert_eq!(
            study_streak(&[], &st, NOW),
            StreakStats {
                current: 0,
                longest: 0
            }
        );
        // Missing yesterday breaks it.
        let s = study_streak(&[review(2, 3, "review", 1)], &st, NOW);
        assert_eq!((s.current, s.longest), (0, 1));
    }
}
