use std::collections::HashMap;

use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen_futures::spawn_local;

use crate::api::{self, ApiError};

const IMPORT_GUIDE: &str =
    "https://github.com/colorlesspilgrimage/srep/blob/main/docs/import-export.md";

#[derive(Debug, Clone, Deserialize)]
struct DeckRow {
    id: String,
    name: String,
    #[serde(rename = "parentId")]
    parent_id: Option<String>,
    #[serde(rename = "archivedAt", default)]
    archived_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct DeckListResponse {
    decks: Vec<DeckRow>,
}

/// New / learning / due for one deck. `/api/decks/counts` reports these for
/// the deck alone (`own`) and rolled up over its subdecks (`subtree`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
struct Counts {
    new: u32,
    learning: u32,
    due: u32,
}

#[derive(Debug, Deserialize)]
struct CountRecord {
    id: String,
    subtree: Counts,
}

#[derive(Debug, Deserialize)]
struct CountsResponse {
    counts: Vec<CountRecord>,
}

#[derive(Clone, Debug)]
struct DeckView {
    id: String,
    name: String,
    depth: usize,
    counts: Option<Counts>,
}

fn visible_tree(decks: &[DeckRow], counts: &HashMap<String, Counts>) -> Vec<DeckView> {
    let active: Vec<_> = decks.iter().filter(|d| d.archived_at.is_none()).collect();
    let mut roots: Vec<_> = active
        .iter()
        .filter(|d| d.parent_id.is_none())
        .map(|d| (*d).clone())
        .collect();
    roots.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    let mut out = Vec::new();
    fn walk(
        decks: &[&DeckRow],
        counts: &HashMap<String, Counts>,
        parent: &str,
        depth: usize,
        out: &mut Vec<DeckView>,
    ) {
        let mut kids: Vec<_> = decks
            .iter()
            .filter(|d| d.parent_id.as_deref() == Some(parent))
            .copied()
            .collect();
        kids.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        for kid in kids {
            out.push(DeckView {
                id: kid.id.clone(),
                name: kid.name.clone(),
                depth,
                counts: counts.get(&kid.id).copied(),
            });
            walk(decks, counts, &kid.id, depth + 1, out);
        }
    }
    let refs: Vec<_> = active.to_vec();
    for root in roots {
        out.push(DeckView {
            id: root.id.clone(),
            name: root.name.clone(),
            depth: 0,
            counts: counts.get(&root.id).copied(),
        });
        walk(&refs, counts, &root.id, 1, &mut out);
    }
    out
}

/// A plain-language reason for a failed deck request.
fn failure_text(error: &ApiError) -> String {
    match error.status {
        0 => "The server could not be reached. Check your connection and try again.".to_string(),
        401 | 403 => "Your session has ended. Sign in again to see your decks.".to_string(),
        500..=599 => "The server ran into a problem while loading your decks.".to_string(),
        status => format!("Something went wrong while loading your decks (HTTP {status})."),
    }
}

#[derive(Clone, Debug)]
enum Screen {
    Loading,
    Failed(String),
    Empty,
    Ready {
        rows: Vec<DeckView>,
        counts_unavailable: bool,
    },
}

async fn load_screen() -> Screen {
    let decks = match api::get_json::<DeckListResponse>("/api/decks").await {
        Ok(body) => body.decks,
        Err(error) => return Screen::Failed(failure_text(&error)),
    };
    // The counts are secondary: if they fail the decks are still usable.
    let (counts, counts_unavailable) =
        match api::get_json::<CountsResponse>("/api/decks/counts").await {
            Ok(body) => (
                body.counts
                    .into_iter()
                    .map(|record| (record.id, record.subtree))
                    .collect(),
                false,
            ),
            Err(_) => (HashMap::new(), true),
        };
    let rows = visible_tree(&decks, &counts);
    if rows.is_empty() {
        Screen::Empty
    } else {
        Screen::Ready {
            rows,
            counts_unavailable,
        }
    }
}

fn count_cell(kind: &'static str, label: &'static str, n: u32) -> impl IntoView {
    let class = if n == 0 {
        "deck-count is-zero"
    } else {
        "deck-count"
    };
    view! {
        <span class=class data-kind=kind>
            <span class="deck-count-label">{label}</span>
            " "
            <span class="deck-count-n">{n}</span>
        </span>
    }
}

fn counts_view(counts: Option<Counts>) -> impl IntoView {
    counts.map(|c| {
        let summary = format!("{} new, {} learning, {} due", c.new, c.learning, c.due);
        view! {
            <span class="deck-counts" role="group" aria-label=summary>
                {(c.learning > 0).then(|| count_cell("learning", "Learning", c.learning))}
                {count_cell("new", "New", c.new)}
                {count_cell("due", "Due", c.due)}
            </span>
        }
    })
}

fn skeleton_view() -> impl IntoView {
    view! {
        <div aria-busy="true">
            <p class="visually-hidden" role="status">"Loading decks…"</p>
            <ul class="deck-tree deck-tree-skeleton" aria-hidden="true">
                {[0usize, 1, 1, 0, 0]
                    .into_iter()
                    .map(|depth| {
                        view! {
                            <li class="deck-tree-item deck-skeleton-row" style=format!("--depth: {depth}")>
                                <span class="deck-skeleton-bar deck-skeleton-name"></span>
                                <span class="deck-skeleton-bar deck-skeleton-counts"></span>
                                <span class="deck-skeleton-bar deck-skeleton-study"></span>
                            </li>
                        }
                    })
                    .collect_view()}
            </ul>
        </div>
    }
}

#[component]
pub fn DecksHome() -> impl IntoView {
    let screen = RwSignal::new(Screen::Loading);
    let reload = RwSignal::new(0u32);

    Effect::new(move |_| {
        reload.track();
        screen.set(Screen::Loading);
        spawn_local(async move {
            screen.set(load_screen().await);
        });
    });

    view! {
        <section class="screen-decks">
            <p class="tui-eyebrow">"Decks"</p>
            <h1 class="screen-title">"Your library"</h1>
            {move || match screen.get() {
                Screen::Loading => skeleton_view().into_any(),
                Screen::Failed(message) => {
                    view! {
                        <div class="deck-state deck-state-error" role="alert">
                            <h2 class="deck-state-title">"Could not load your decks"</h2>
                            <p class="deck-state-text">{message}</p>
                            <button
                                type="button"
                                class="deck-retry"
                                on:click=move |_| reload.update(|n| *n += 1)
                            >
                                "Retry"
                            </button>
                        </div>
                    }
                    .into_any()
                }
                Screen::Empty => {
                    view! {
                        <div class="deck-state deck-state-empty" role="status">
                            <h2 class="deck-state-title">"No decks yet"</h2>
                            <p class="deck-state-text">
                                "Your decks and their due counts will show up here. Import an Anki package (.apkg) or a CSV/TSV file to get started, or create a deck through the API."
                            </p>
                            <a
                                class="deck-state-link"
                                href=IMPORT_GUIDE
                                target="_blank"
                                rel="noopener noreferrer"
                            >
                                "Read the import guide"
                            </a>
                        </div>
                    }
                    .into_any()
                }
                Screen::Ready { rows, counts_unavailable } => {
                    view! {
                        {counts_unavailable
                            .then(|| {
                                view! {
                                    <p class="tui-dim deck-counts-note" role="status">
                                        "Counts are unavailable right now."
                                    </p>
                                }
                            })}
                        <ul class="deck-tree" role="tree" aria-label="Decks">
                            {rows
                                .into_iter()
                                .map(|row| {
                                    let depth = format!("--depth: {}", row.depth);
                                    let study_href = format!("/study?deck={}", row.id);
                                    let level = row.depth + 1;
                                    let title = row.name.clone();
                                    view! {
                                        <li
                                            role="treeitem"
                                            class="deck-tree-item"
                                            style=depth
                                            attr:aria-level=level
                                        >
                                            <span class="deck-name" title=title>
                                                {row.name}
                                            </span>
                                            {counts_view(row.counts)}
                                            <a class="deck-study" href=study_href>"Study"</a>
                                        </li>
                                    }
                                })
                                .collect_view()}
                        </ul>
                    }
                    .into_any()
                }
            }}
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck(id: &str, name: &str, parent: Option<&str>, archived: Option<i64>) -> DeckRow {
        DeckRow {
            id: id.into(),
            name: name.into(),
            parent_id: parent.map(str::to_string),
            archived_at: archived,
        }
    }

    #[test]
    fn tree_orders_by_name_nests_and_attaches_counts() {
        let decks = [
            deck("b", "beta", None, None),
            deck("a", "Alpha", None, None),
            deck("a2", "zed", Some("a"), None),
            deck("a1", "one", Some("a"), None),
            deck("a1x", "deep", Some("a1"), None),
            deck("gone", "Archived", None, Some(5)),
        ];
        let mut counts = HashMap::new();
        counts.insert(
            "a".to_string(),
            Counts {
                new: 3,
                learning: 0,
                due: 1,
            },
        );
        let rows = visible_tree(&decks, &counts);
        let names: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.depth)).collect();
        assert_eq!(
            names,
            [
                ("Alpha", 0),
                ("one", 1),
                ("deep", 2),
                ("zed", 1),
                ("beta", 0)
            ]
        );
        assert_eq!(rows[0].counts.unwrap().new, 3);
        assert!(rows[1].counts.is_none());
    }

    #[test]
    fn counts_response_reads_the_subtree_triple() {
        let body = r#"{"counts":[{"id":"a","parentId":null,
            "own":{"new":1,"learning":0,"due":0},
            "subtree":{"new":4,"learning":2,"due":7}}]}"#;
        let parsed: CountsResponse = serde_json::from_str(body).unwrap();
        assert_eq!(
            parsed.counts[0].subtree,
            Counts {
                new: 4,
                learning: 2,
                due: 7
            }
        );
    }

    #[test]
    fn failures_get_plain_language() {
        let err = |status| ApiError {
            status,
            body: String::new(),
        };
        assert!(failure_text(&err(0)).contains("could not be reached"));
        assert!(failure_text(&err(401)).contains("Sign in"));
        assert!(failure_text(&err(503)).contains("problem"));
        assert!(failure_text(&err(418)).contains("418"));
    }
}
