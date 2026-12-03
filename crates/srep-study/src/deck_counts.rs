//! Per-deck New / Learning / Due counts with subtree rollup.
//!
//! The own counts come from the same `remaining_quota` the study queue uses,
//! so a deck's own numbers match what `/api/study/next?deckId=` reports for it
//! and a parent's rollup equals the study counts for its whole subtree.

use crate::queue_choice::{remaining_quota, DeckQuota, DeckSnapshot};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CountTriple {
    pub new: u32,
    pub learning: u32,
    pub due: u32,
}

impl CountTriple {
    fn add(&mut self, other: &CountTriple) {
        self.new = self.new.saturating_add(other.new);
        self.learning = self.learning.saturating_add(other.learning);
        self.due = self.due.saturating_add(other.due);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeckCountRecord {
    pub id: String,
    pub parent_id: Option<String>,
    /// Cards in this deck alone.
    pub own: CountTriple,
    /// This deck plus every deck below it.
    pub subtree: CountTriple,
}

/// A non-archived deck taking part in the rollup.
#[derive(Debug, Clone)]
pub struct RollupDeck {
    pub id: String,
    pub parent_id: Option<String>,
}

fn own_counts(snapshot: Option<&DeckSnapshot>, quota: Option<&DeckQuota>) -> CountTriple {
    let (Some(snapshot), Some(_)) = (snapshot, quota) else {
        return CountTriple::default();
    };
    let (new_left, review_left) = remaining_quota(snapshot, quota);
    CountTriple {
        new: new_left,
        learning: snapshot.learning_today_count,
        due: review_left,
    }
}

fn subtree_of(
    id: &str,
    own: &HashMap<&str, CountTriple>,
    children: &HashMap<&str, Vec<&str>>,
    memo: &mut HashMap<String, CountTriple>,
    seen: &mut HashSet<String>,
) -> CountTriple {
    if let Some(cached) = memo.get(id) {
        return *cached;
    }
    if !seen.insert(id.to_string()) {
        return CountTriple::default();
    }
    let mut total = own.get(id).copied().unwrap_or_default();
    for child in children.get(id).into_iter().flatten() {
        total.add(&subtree_of(child, own, children, memo, seen));
    }
    memo.insert(id.to_string(), total);
    total
}

/// One record per deck in `decks`, in the same order.
pub fn rollup_deck_counts(
    decks: &[RollupDeck],
    quotas: &[DeckQuota],
    snapshots: &[DeckSnapshot],
) -> Vec<DeckCountRecord> {
    let quota_by_deck: HashMap<&str, &DeckQuota> =
        quotas.iter().map(|q| (q.deck_id.as_str(), q)).collect();
    let snapshot_by_deck: HashMap<&str, &DeckSnapshot> =
        snapshots.iter().map(|s| (s.deck_id.as_str(), s)).collect();
    let own: HashMap<&str, CountTriple> = decks
        .iter()
        .map(|d| {
            let id = d.id.as_str();
            (
                id,
                own_counts(
                    snapshot_by_deck.get(id).copied(),
                    quota_by_deck.get(id).copied(),
                ),
            )
        })
        .collect();
    let known: HashSet<&str> = decks.iter().map(|d| d.id.as_str()).collect();
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for deck in decks {
        if let Some(parent) = deck.parent_id.as_deref() {
            if known.contains(parent) {
                children.entry(parent).or_default().push(deck.id.as_str());
            }
        }
    }
    let mut memo = HashMap::new();
    decks
        .iter()
        .map(|deck| DeckCountRecord {
            id: deck.id.clone(),
            parent_id: deck.parent_id.clone(),
            own: own[deck.id.as_str()],
            subtree: subtree_of(&deck.id, &own, &children, &mut memo, &mut HashSet::new()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue_choice::NewOrder;

    fn deck(id: &str, parent: Option<&str>) -> RollupDeck {
        RollupDeck {
            id: id.into(),
            parent_id: parent.map(str::to_string),
        }
    }

    fn quota(id: &str, new_per_day: u32, reviews_per_day: u32) -> DeckQuota {
        DeckQuota {
            deck_id: id.into(),
            new_per_day,
            reviews_per_day,
            new_order: NewOrder::Added,
        }
    }

    fn snap(id: &str, new_count: u32, new_done: u32, review: u32, learning: u32) -> DeckSnapshot {
        DeckSnapshot {
            deck_id: id.into(),
            new_done,
            review_done: 0,
            learning_due_count: learning,
            learning_today_count: learning,
            learning_head: None,
            next_learning_due: None,
            review_due_count: review,
            review_head: None,
            new_count,
            new_head: None,
        }
    }

    fn find<'a>(rows: &'a [DeckCountRecord], id: &str) -> &'a DeckCountRecord {
        rows.iter().find(|r| r.id == id).unwrap()
    }

    #[test]
    fn parent_rolls_up_children_and_respects_each_decks_limit() {
        let decks = [
            deck("root", None),
            deck("a", Some("root")),
            deck("b", Some("root")),
            deck("a1", Some("a")),
        ];
        let quotas = [
            quota("root", 20, 100),
            quota("a", 2, 100),
            quota("b", 20, 100),
            quota("a1", 20, 100),
        ];
        let snaps = [
            snap("root", 1, 0, 0, 0),
            snap("a", 10, 0, 3, 1),
            snap("b", 4, 1, 2, 0),
            snap("a1", 5, 0, 1, 2),
        ];
        let rows = rollup_deck_counts(&decks, &quotas, &snaps);
        // a is capped at 2 by its own new-card limit.
        assert_eq!(
            find(&rows, "a").own,
            CountTriple {
                new: 2,
                learning: 1,
                due: 3
            }
        );
        assert_eq!(
            find(&rows, "a").subtree,
            CountTriple {
                new: 7,
                learning: 3,
                due: 4
            }
        );
        assert_eq!(find(&rows, "b").own.new, 4);
        assert_eq!(
            find(&rows, "root").subtree,
            CountTriple {
                new: 1 + 7 + 4,
                learning: 3,
                due: 6
            }
        );
        assert_eq!(find(&rows, "root").own.new, 1);
    }

    #[test]
    fn exhausted_daily_limit_and_missing_data_are_zero() {
        let decks = [deck("x", None), deck("y", Some("x")), deck("z", None)];
        let quotas = [quota("x", 3, 10), quota("y", 3, 10)];
        let snaps = [snap("x", 9, 3, 0, 0), snap("y", 9, 5, 0, 0)];
        let rows = rollup_deck_counts(&decks, &quotas, &snaps);
        assert_eq!(find(&rows, "x").subtree, CountTriple::default());
        // z has neither a quota nor a snapshot.
        assert_eq!(find(&rows, "z").own, CountTriple::default());
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn unknown_parent_and_cycles_do_not_hang() {
        let decks = [
            deck("orphan", Some("gone")),
            deck("c1", Some("c2")),
            deck("c2", Some("c1")),
        ];
        let quotas = [quota("orphan", 5, 5), quota("c1", 5, 5), quota("c2", 5, 5)];
        let snaps = [
            snap("orphan", 1, 0, 0, 0),
            snap("c1", 1, 0, 0, 0),
            snap("c2", 1, 0, 0, 0),
        ];
        let rows = rollup_deck_counts(&decks, &quotas, &snaps);
        assert_eq!(find(&rows, "orphan").subtree.new, 1);
        assert_eq!(rows.len(), 3);
    }
}
