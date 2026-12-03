//! Stats screen: today, streaks, retention, review heatmap, forecast, card
//! distribution and the FSRS optimizer (preview, compare, apply).
//!
//! Charts are plain SVG/HTML styled with theme tokens (no chart library, no
//! network). Every chart has a text equivalent: values appear in titles, in
//! visible labels, or in a visually hidden table.

use leptos::{prelude::*, task::spawn_local};
use serde::{de::DeserializeOwned, Deserialize};

use super::state::{StateKind, StatePanel};
use crate::api::{self, ApiError};

#[derive(Clone)]
enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// A GET that can be repeated: the state a panel renders plus the request that
/// fills it, so every panel can offer Retry on its own.
struct Fetched<T: Send + Sync + 'static> {
    state: RwSignal<Load<T>>,
    path: &'static str,
}

impl<T: Send + Sync + 'static> Clone for Fetched<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Send + Sync + 'static> Copy for Fetched<T> {}

impl<T> Fetched<T>
where
    T: DeserializeOwned + Send + Sync + 'static,
{
    fn load(self) {
        self.state.set(Load::Loading);
        spawn_local(async move {
            self.state.set(match api::get_json::<T>(self.path).await {
                Ok(value) => Load::Ready(value),
                Err(ApiError { status, .. }) => Load::Failed(format!("HTTP {status}")),
            });
        });
    }
}

fn fetch<T>(path: &'static str) -> Fetched<T>
where
    T: DeserializeOwned + Send + Sync + 'static,
{
    let fetched = Fetched {
        state: RwSignal::new(Load::Loading),
        path,
    };
    fetched.load();
    fetched
}

/// A "nothing to chart yet" message in place of a blank chart.
fn empty_chart(title: &'static str, body: &'static str) -> AnyView {
    view! {
        <StatePanel kind=StateKind::Empty title=title flat=true>
            <p class="state-body">{body}</p>
        </StatePanel>
    }
    .into_any()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Today {
    reviews: u32,
    minutes: u32,
    new: u32,
    again: u32,
    hard: u32,
    good: u32,
    easy: u32,
}
#[derive(Clone, Debug, Deserialize)]
struct TodayReply {
    today: Today,
}

#[derive(Clone, Debug, Deserialize)]
struct Streak {
    current: u32,
    longest: u32,
}
#[derive(Clone, Debug, Deserialize)]
struct StreakReply {
    streak: Streak,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Retention {
    desired: f64,
    true_retention: Option<f64>,
    mature_reviews: u32,
    passed: u32,
}
#[derive(Clone, Debug, Deserialize)]
struct RetentionReply {
    retention: Retention,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeatCell {
    day_number: i64,
    date: String,
    count: u32,
}
#[derive(Clone, Debug, Deserialize)]
struct HeatmapReply {
    cells: Vec<HeatCell>,
}

#[derive(Clone, Debug, Deserialize)]
struct ForecastDay {
    date: String,
    due: u32,
}
#[derive(Clone, Debug, Deserialize)]
struct ForecastReply {
    days: Vec<ForecastDay>,
}

#[derive(Clone, Debug, Deserialize)]
struct IntervalBucket {
    label: String,
    count: u32,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Distribution {
    by_state: std::collections::BTreeMap<String, u32>,
    interval_buckets: Vec<IntervalBucket>,
}
#[derive(Clone, Debug, Deserialize)]
struct DistributionReply {
    distribution: Distribution,
}

#[derive(Clone, Debug, Deserialize)]
struct PresetOption {
    id: String,
    name: String,
}
#[derive(Clone, Debug, Deserialize)]
struct PresetsReply {
    presets: Vec<PresetOption>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParamsEval {
    fsrs_params: Vec<f64>,
    log_loss: Option<f64>,
    rmse_bins: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptimizerPreview {
    preset_id: String,
    review_count: usize,
    training_items: usize,
    current: ParamsEval,
    proposed: ParamsEval,
    preview_token: String,
}
#[derive(Clone, Debug, Deserialize)]
struct OptimizerPreviewReply {
    preview: OptimizerPreview,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptimizerError {
    error: String,
    review_count: Option<usize>,
    min_reviews: Option<usize>,
}

fn pct(value: f64) -> String {
    format!("{:.1}%", value * 100.0)
}

fn metric(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_string(), |v| format!("{v:.4}"))
}

fn plural(count: u32, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// A titled panel that shows loading / error / content.
fn panel<T, F>(title: &'static str, fetched: Fetched<T>, render: F) -> impl IntoView
where
    T: DeserializeOwned + Clone + Send + Sync + 'static,
    F: Fn(T) -> AnyView + Send + Sync + 'static,
{
    view! {
        <section class="settings-pane stats-panel" aria-label=title>
            <h2>{title}</h2>
            {move || match fetched.state.get() {
                Load::Loading => {
                    view! { <StatePanel kind=StateKind::Loading title="Loading…" flat=true /> }
                        .into_any()
                }
                Load::Failed(why) => view! {
                    <StatePanel
                        kind=StateKind::Error
                        title=format!("Could not load {title}: {why}")
                        flat=true
                    >
                        <div class="state-actions">
                            <button type="button" class="browse-btn" on:click=move |_| fetched.load()>
                                "Retry"
                            </button>
                        </div>
                    </StatePanel>
                }
                .into_any(),
                Load::Ready(value) => render(value),
            }}
        </section>
    }
}

fn today_view(reply: TodayReply) -> AnyView {
    let t = reply.today;
    view! {
        <dl class="stats-tiles">
            <div><dt>"Reviews"</dt><dd>{t.reviews}</dd></div>
            <div><dt>"Minutes"</dt><dd>{t.minutes}</dd></div>
            <div><dt>"New cards"</dt><dd>{t.new}</dd></div>
            <div><dt>"Again"</dt><dd>{t.again}</dd></div>
            <div><dt>"Hard"</dt><dd>{t.hard}</dd></div>
            <div><dt>"Good"</dt><dd>{t.good}</dd></div>
            <div><dt>"Easy"</dt><dd>{t.easy}</dd></div>
        </dl>
    }
    .into_any()
}

fn streak_view(reply: StreakReply) -> AnyView {
    let s = reply.streak;
    view! {
        <dl class="stats-tiles">
            <div><dt>"Current streak"</dt><dd>{plural(s.current, "day", "days")}</dd></div>
            <div><dt>"Longest streak"</dt><dd>{plural(s.longest, "day", "days")}</dd></div>
        </dl>
    }
    .into_any()
}

fn retention_view(reply: RetentionReply) -> AnyView {
    let r = reply.retention;
    let desired = if r.desired.is_finite() {
        r.desired.clamp(0.0, 1.0)
    } else {
        0.0
    };
    match r.true_retention.filter(|value| value.is_finite()) {
        None => view! {
            <p class="tui-dim">
                {format!("No review-state answers yet. Desired retention is {}.", pct(desired))}
            </p>
        }
        .into_any(),
        Some(actual) => {
            let actual_c = actual.clamp(0.0, 1.0);
            let verdict = if actual + 0.005 >= desired {
                "meets"
            } else {
                "is below"
            };
            view! {
                <div
                    class="stats-meter"
                    role="meter"
                    aria-label="True retention"
                    aria-valuemin="0"
                    aria-valuemax="100"
                    aria-valuenow=format!("{:.1}", actual * 100.0)
                    aria-valuetext=format!("{} true retention, {} desired", pct(actual), pct(desired))
                >
                    <div class="stats-meter-fill" style=format!("width: {:.2}%", actual_c * 100.0)></div>
                    <div class="stats-meter-mark" style=format!("left: {:.2}%", desired * 100.0)
                        title=format!("Desired {}", pct(desired))></div>
                </div>
                <p>
                    <strong>{pct(actual)}</strong>
                    {format!(
                        " true retention {verdict} the desired {} ({} of {} review answers passed).",
                        pct(desired), r.passed, r.mature_reviews
                    )}
                </p>
            }
            .into_any()
        }
    }
}

const CELL: i64 = 12;
const GAP: i64 = 3;

fn heatmap_view(reply: HeatmapReply) -> AnyView {
    let cells = reply.cells;
    let total: u32 = cells.iter().map(|c| c.count).sum();
    let max = cells.iter().map(|c| c.count).max().unwrap_or(0).max(1);
    let Some(first) = cells.first() else {
        return empty_chart(
            "No review history yet",
            "Your daily activity appears here after you answer cards on the Study screen.",
        );
    };
    if total == 0 {
        return empty_chart(
            "No reviews yet",
            "Your daily activity appears here after you answer cards on the Study screen.",
        );
    }
    // Column = week; row = weekday (Monday = 0). 1970-01-01 was a Thursday.
    let offset = (first.day_number + 3).rem_euclid(7);
    let weeks = (cells.len() as i64 + offset + 6) / 7;
    let width = weeks * (CELL + GAP);
    let height = 7 * (CELL + GAP);
    let label = format!(
        "Review heatmap: {} over the last {}",
        plural(total, "review", "reviews"),
        plural(cells.len() as u32, "day", "days")
    );
    let rects = cells
        .iter()
        .enumerate()
        .map(|(i, cell)| {
            let slot = i as i64 + offset;
            let (col, row) = (slot / 7, slot % 7);
            let level = if cell.count == 0 {
                0
            } else {
                ((cell.count as f64 / max as f64) * 4.0).ceil().clamp(1.0, 4.0) as u8
            };
            view! {
                <rect
                    class=format!("heat heat-{level}")
                    x=col * (CELL + GAP)
                    y=row * (CELL + GAP)
                    width=CELL
                    height=CELL
                    rx="2"
                >
                    <title>{format!("{}: {}", cell.date, plural(cell.count, "review", "reviews"))}</title>
                </rect>
            }
        })
        .collect_view();
    view! {
        <div class="stats-scroll stats-scroll-heat">
            <svg class="stats-heatmap" role="img" aria-label=label
                viewBox=format!("0 0 {width} {height}") width=width height=height>
                {rects}
            </svg>
        </div>
        <p class="tui-dim stats-legend">
            "Less " <span class="heat-key heat-0"></span><span class="heat-key heat-1"></span>
            <span class="heat-key heat-2"></span><span class="heat-key heat-3"></span>
            <span class="heat-key heat-4"></span>" More"
        </p>
    }
    .into_any()
}

fn forecast_view(reply: ForecastReply) -> AnyView {
    let days = reply.days;
    let max = days.iter().map(|d| d.due).max().unwrap_or(0).max(1);
    let total: u32 = days.iter().map(|d| d.due).sum();
    if days.is_empty() || total == 0 {
        return empty_chart(
            "Nothing scheduled",
            "No reviews are due in the next 30 days. Cards you have not studied yet are scheduled after their first answer.",
        );
    }
    let bar = 14i64;
    let step = bar + 4;
    let chart_h = 100i64;
    let width = days.len() as i64 * step;
    let first = days.first().map(|d| d.date.clone()).unwrap_or_default();
    let last = days.last().map(|d| d.date.clone()).unwrap_or_default();
    let bars = days
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let h = ((d.due as f64 / max as f64) * (chart_h - 4) as f64).round() as i64;
            let h = if d.due > 0 { h.max(2) } else { 0 };
            view! {
                <rect class="forecast-bar" x=i as i64 * step y=chart_h - h width=bar height=h rx="2">
                    <title>{format!("{}: {} due", d.date, d.due)}</title>
                </rect>
            }
        })
        .collect_view();
    let rows = days
        .iter()
        .map(|d| view! { <tr><td>{d.date.clone()}</td><td>{d.due}</td></tr> })
        .collect_view();
    view! {
        <div class="stats-scroll">
            <svg class="stats-forecast" role="img"
                aria-label=format!("Forecast: {} due over the next {} days", plural(total, "review", "reviews"), days.len())
                viewBox=format!("0 0 {width} {chart_h}") preserveAspectRatio="none" width=width height=chart_h>
                {bars}
            </svg>
        </div>
        <p class="tui-dim stats-axis"><span>{first}</span><span>{last}</span></p>
        <table class="visually-hidden">
            <caption>"Reviews due per day"</caption>
            <thead><tr><th scope="col">"Date"</th><th scope="col">"Due"</th></tr></thead>
            <tbody>{rows}</tbody>
        </table>
    }
    .into_any()
}

fn bars_view(caption: &'static str, rows: Vec<(String, u32)>) -> AnyView {
    let max = rows.iter().map(|(_, n)| *n).max().unwrap_or(0).max(1);
    view! {
        <ul class="stats-bars" aria-label=caption>
            {rows
                .into_iter()
                .map(|(label, count)| {
                    let width = (count as f64 / max as f64) * 100.0;
                    view! {
                        <li>
                            <span class="stats-bar-label">{label}</span>
                            <span class="stats-bar-track" aria-hidden="true">
                                <span class="stats-bar-fill" style=format!("width: {width:.1}%")></span>
                            </span>
                            <span class="stats-bar-count">{count}</span>
                        </li>
                    }
                })
                .collect_view()}
        </ul>
    }
    .into_any()
}

fn distribution_view(reply: DistributionReply) -> AnyView {
    let d = reply.distribution;
    let states: Vec<(String, u32)> = ["new", "learning", "review", "relearning"]
        .iter()
        .map(|s| ((*s).to_string(), d.by_state.get(*s).copied().unwrap_or(0)))
        .collect();
    let buckets: Vec<(String, u32)> = d
        .interval_buckets
        .into_iter()
        .map(|b| (b.label, b.count))
        .collect();
    if states.iter().chain(buckets.iter()).all(|(_, n)| *n == 0) {
        return empty_chart(
            "No cards yet",
            "Card states and review intervals appear here once the library has cards.",
        );
    }
    view! {
        <h3>"Card states"</h3>
        {bars_view("Cards by state", states)}
        <h3>"Review intervals"</h3>
        {bars_view("Cards by interval", buckets)}
    }
    .into_any()
}

#[derive(Clone)]
enum OptimizerState {
    Idle,
    Working(&'static str),
    Previewed(OptimizerPreview),
    Applied,
    Message(String),
}

fn optimizer_message(status: u16, body: &str) -> String {
    match serde_json::from_str::<OptimizerError>(body) {
        Ok(e) if e.error == "insufficient_reviews" => format!(
            "Not enough review history yet: {} reviews recorded, at least {} needed.",
            e.review_count.unwrap_or(0),
            e.min_reviews.unwrap_or(0)
        ),
        Ok(e) if e.error == "preset_changed" => {
            "The preset changed after the preview. Run the preview again.".to_string()
        }
        Ok(e) if e.error == "preview_expired" => {
            "The preview expired. Run the preview again.".to_string()
        }
        _ => format!("The optimizer request failed (HTTP {status})."),
    }
}

fn optimizer_view() -> impl IntoView {
    let presets = fetch::<PresetsReply>("/api/presets");
    let preset_id = RwSignal::new(String::new());
    let state = RwSignal::new(OptimizerState::Idle);

    Effect::new(move |_| {
        if let Load::Ready(reply) = presets.state.get() {
            if preset_id.get_untracked().is_empty() {
                if let Some(first) = reply.presets.first() {
                    preset_id.set(first.id.clone());
                }
            }
        }
    });

    let preview = move |_| {
        let id = preset_id.get_untracked();
        if id.is_empty() || matches!(state.get_untracked(), OptimizerState::Working(_)) {
            return;
        }
        state.set(OptimizerState::Working(
            "Training parameters from your review history…",
        ));
        spawn_local(async move {
            let encoded = String::from(js_sys::encode_uri_component(&id));
            let path = format!("/api/stats/optimizer/preview?presetId={encoded}");
            match api::post_json_csrf::<OptimizerPreviewReply, _>(&path, &serde_json::json!({}))
                .await
            {
                Ok(reply) => state.set(OptimizerState::Previewed(reply.preview)),
                Err(ApiError { status, body }) => {
                    state.set(OptimizerState::Message(optimizer_message(status, &body)));
                }
            }
        });
    };

    let apply = move |preview: OptimizerPreview| {
        if matches!(state.get_untracked(), OptimizerState::Working(_)) {
            return;
        }
        state.set(OptimizerState::Working("Applying…"));
        spawn_local(async move {
            let body = serde_json::json!({
                "presetId": preview.preset_id,
                "previewToken": preview.preview_token,
            });
            match api::post_json_csrf::<serde_json::Value, _>("/api/stats/optimizer/apply", &body)
                .await
            {
                Ok(_) => state.set(OptimizerState::Applied),
                Err(ApiError { status, body }) => {
                    state.set(OptimizerState::Message(optimizer_message(status, &body)));
                }
            }
        });
    };

    let rebuild = move |_| {
        state.set(OptimizerState::Working("Rebuilding card state…"));
        spawn_local(async move {
            let result = api::post_json_csrf::<serde_json::Value, _>(
                "/api/study/rebuild",
                &serde_json::json!({}),
            )
            .await;
            state.set(OptimizerState::Message(match result {
                Ok(_) => "Card state rebuilt from your review log.".to_string(),
                Err(ApiError { status, .. }) => format!("Rebuild failed (HTTP {status})."),
            }));
        });
    };

    view! {
        <section class="settings-pane stats-panel" aria-label="FSRS optimizer">
            <h2>"FSRS optimizer"</h2>
            <p class="tui-dim">
                "Trains scheduler parameters from your own review history and shows how they compare "
                "with the ones in use before anything changes. Lower log loss and RMSE mean better predictions."
            </p>
            {move || match presets.state.get() {
                Load::Loading => view! { <StatePanel kind=StateKind::Loading title="Loading presets…" flat=true /> }.into_any(),
                Load::Failed(why) => view! {
                    <StatePanel kind=StateKind::Error title=format!("Could not load presets: {why}") flat=true>
                        <div class="state-actions">
                            <button type="button" class="browse-btn" on:click=move |_| presets.load()>
                                "Retry"
                            </button>
                        </div>
                    </StatePanel>
                }.into_any(),
                Load::Ready(reply) => view! {
                    <div class="stats-optimizer-controls">
                        <label class="browse-field">
                            <span>"Preset"</span>
                            <select
                                aria-label="Preset"
                                prop:value=move || preset_id.get()
                                on:change=move |ev| {
                                    preset_id.set(event_target_value(&ev));
                                    state.set(OptimizerState::Idle);
                                }
                            >
                                {reply.presets.into_iter().map(|p| view! {
                                    <option value=p.id.clone()>{p.name.clone()}</option>
                                }).collect_view()}
                            </select>
                        </label>
                        <button type="button" class="browse-btn" on:click=preview
                            disabled=move || matches!(state.get(), OptimizerState::Working(_))>
                            "Preview optimizer"
                        </button>
                    </div>
                }.into_any(),
            }}
            <div role="status" aria-live="polite">
                {move || match state.get() {
                    OptimizerState::Idle => ().into_any(),
                    OptimizerState::Working(text) => view! { <p class="tui-dim">{text}</p> }.into_any(),
                    OptimizerState::Message(text) => view! { <p>{text}</p> }.into_any(),
                    OptimizerState::Applied => view! {
                        <p>"Parameters applied to the preset. Card state is rebuilt from the review log with the new parameters."</p>
                        <button type="button" class="browse-btn" on:click=rebuild>"Rebuild card state"</button>
                    }.into_any(),
                    OptimizerState::Previewed(p) => {
                        let better = match (p.proposed.log_loss, p.current.log_loss) {
                            (Some(new), Some(old)) => new < old,
                            _ => false,
                        };
                        let summary = if better {
                            "The proposed parameters fit your history better."
                        } else {
                            "The proposed parameters do not fit your history better than the current ones."
                        };
                        let p_apply = p.clone();
                        view! {
                            <p>{format!(
                                "Trained on {} reviews ({} usable review sequences).",
                                p.review_count, p.training_items
                            )}</p>
                            <table class="stats-compare">
                                <caption class="visually-hidden">"Current versus proposed parameters"</caption>
                                <thead>
                                    <tr><th scope="col">"Measure"</th><th scope="col">"Current"</th><th scope="col">"Proposed"</th></tr>
                                </thead>
                                <tbody>
                                    <tr><th scope="row">"Log loss"</th><td>{metric(p.current.log_loss)}</td><td>{metric(p.proposed.log_loss)}</td></tr>
                                    <tr><th scope="row">"RMSE (bins)"</th><td>{metric(p.current.rmse_bins)}</td><td>{metric(p.proposed.rmse_bins)}</td></tr>
                                    <tr><th scope="row">"Parameters"</th><td>{p.current.fsrs_params.len()}</td><td>{p.proposed.fsrs_params.len()}</td></tr>
                                </tbody>
                            </table>
                            <p class=if better { "" } else { "tui-dim" }>{summary}</p>
                            <div class="stats-optimizer-controls">
                                <button type="button" class="browse-btn" on:click=move |_| apply(p_apply.clone())>
                                    "Apply parameters"
                                </button>
                                <button type="button" class="browse-btn" on:click=move |_| state.set(OptimizerState::Idle)>
                                    "Discard"
                                </button>
                            </div>
                        }.into_any()
                    }
                }}
            </div>
        </section>
    }
}

#[component]
pub fn StatsScreen() -> impl IntoView {
    let today = fetch::<TodayReply>("/api/stats/today");
    let streak = fetch::<StreakReply>("/api/stats/streak");
    let retention = fetch::<RetentionReply>("/api/stats/retention");
    let heatmap = fetch::<HeatmapReply>("/api/stats/heatmap?days=365");
    let forecast = fetch::<ForecastReply>("/api/stats/forecast?days=30");
    let distribution = fetch::<DistributionReply>("/api/stats/distribution");

    view! {
        <section class="screen-stats">
            <p class="tui-eyebrow">"Stats"</p>
            <h1 class="screen-title">"Stats"</h1>
            {panel("Today", today, today_view)}
            {panel("Streaks", streak, streak_view)}
            {panel("Retention", retention, retention_view)}
            {panel("Review heatmap", heatmap, heatmap_view)}
            {panel("Forecast", forecast, forecast_view)}
            {panel("Card distribution", distribution, distribution_view)}
            {optimizer_view()}
        </section>
    }
}
