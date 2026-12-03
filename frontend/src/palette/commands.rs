//! The palette's command model: which commands exist in a given state and how
//! a typed query ranks them. Pure functions, so they are unit-tested on the
//! host without a browser.

use super::fuzzy::fuzzy_match;
use crate::themes;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Client-side navigation to an app URL (path plus optional query).
    Go(String),
    /// Switch to the theme with this id.
    Theme(&'static str),
    /// End the session and return to the login screen.
    Logout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub id: String,
    pub label: String,
    /// Short tag shown at the right of the row.
    pub category: &'static str,
    /// Extra words that also match, but are not highlighted.
    pub keywords: &'static str,
    pub action: Action,
}

/// A deck the user can study (active decks only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeckEntry {
    pub id: String,
    /// Full path with `::` separators, as the API returns it.
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub command: Command,
    /// Character positions in `command.label` to highlight.
    pub positions: Vec<usize>,
    /// True for the always-offered "search cards" command, which is not a
    /// fuzzy match of the typed text but a use of it.
    pub is_search: bool,
}

/// Ranking handicap for deck commands against the fixed commands.
const DECK_PENALTY: i32 = 8;

const NAV: [(&str, &str, &str, &str); 5] = [
    ("/", "Decks", "decks", "home library"),
    ("/study", "Study", "study", "review cards"),
    ("/browse", "Browse", "browse", "cards search find"),
    ("/stats", "Stats", "stats", "statistics progress heatmap"),
    (
        "/settings",
        "Settings",
        "settings",
        "preferences security passkey",
    ),
];

/// True when `path` (the current location) is the screen for nav `href`.
pub fn on_screen(path: &str, href: &str) -> bool {
    if href == "/" {
        path == "/" || path.is_empty()
    } else {
        path == href || path.starts_with(&format!("{href}/"))
    }
}

/// Commands that never depend on fetched data, valid for the current screen
/// and theme: no "go to" for the screen you are on, no switch to the theme
/// you already use.
pub fn static_commands(path: &str, theme_id: &str) -> Vec<Command> {
    let mut out = Vec::new();
    for (href, name, slug, keywords) in NAV {
        if on_screen(path, href) {
            continue;
        }
        out.push(Command {
            id: format!("go-{slug}"),
            label: format!("Go to {name}"),
            category: "Navigate",
            keywords,
            action: Action::Go(href.to_string()),
        });
    }
    for &id in themes::THEME_IDS {
        if id == theme_id {
            continue;
        }
        out.push(Command {
            id: format!("theme-{id}"),
            label: format!("Theme: {}", themes::theme_label(id)),
            category: "Appearance",
            keywords: "switch appearance dark light colour color",
            action: Action::Theme(id),
        });
    }
    out.push(Command {
        id: "logout".to_string(),
        label: "Log out".to_string(),
        category: "Account",
        keywords: "sign out logout exit",
        action: Action::Logout,
    });
    out
}

/// "Languages::Japanese" becomes "Languages / Japanese".
pub fn display_path(path: &str) -> String {
    path.split("::").collect::<Vec<_>>().join(" / ")
}

pub fn deck_commands(decks: &[DeckEntry]) -> Vec<Command> {
    let mut sorted: Vec<&DeckEntry> = decks.iter().collect();
    sorted.sort_by_key(|d| d.path.to_lowercase());
    sorted
        .into_iter()
        .map(|deck| Command {
            id: format!("deck-{}", deck.id),
            label: format!("Study deck: {}", display_path(&deck.path)),
            category: "Deck",
            keywords: "",
            action: Action::Go(format!("/study?deck={}", percent_encode(&deck.id))),
        })
        .collect()
}

pub fn browse_command(text: &str) -> Command {
    let text = text.trim();
    Command {
        id: "browse-search".to_string(),
        label: format!("Browse: search cards for “{text}”"),
        category: "Browse",
        keywords: "",
        action: Action::Go(format!("/browse?q={}", percent_encode(text))),
    }
}

/// Rank `commands` against `query`. An empty query keeps the given order. A
/// non-empty query drops what does not match, orders by score, and always ends
/// with the "Browse: search cards for <query>" command.
pub fn search(commands: &[Command], query: &str) -> Vec<Hit> {
    let query = query.trim();
    if query.is_empty() {
        return commands
            .iter()
            .map(|command| Hit {
                command: command.clone(),
                positions: Vec::new(),
                is_search: false,
            })
            .collect();
    }
    let mut scored: Vec<(i32, usize, Hit)> = commands
        .iter()
        .enumerate()
        .filter_map(|(index, command)| {
            let (score, positions) = if let Some(m) = fuzzy_match(query, &command.label) {
                (m.score, m.positions)
            } else {
                // Keywords are a weaker signal and leave nothing to highlight.
                let m = fuzzy_match(query, command.keywords)?;
                (m.score - 40, Vec::new())
            };
            // "study" should reach the Study screen before a deck whose
            // label merely starts with the same word.
            let score = if command.category == "Deck" {
                score - DECK_PENALTY
            } else {
                score
            };
            Some((
                score,
                index,
                Hit {
                    command: command.clone(),
                    positions,
                    is_search: false,
                },
            ))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut hits: Vec<Hit> = scored.into_iter().map(|(_, _, hit)| hit).collect();
    hits.push(Hit {
        command: browse_command(query),
        positions: Vec::new(),
        is_search: true,
    });
    hits
}

/// Percent-encode for a URL query value (RFC 3986 unreserved set kept).
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The path part of an app URL ("/study?deck=x" gives "/study").
pub fn path_of(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(commands: &[Command]) -> Vec<&str> {
        commands.iter().map(|c| c.id.as_str()).collect()
    }

    fn decks() -> Vec<DeckEntry> {
        vec![
            DeckEntry {
                id: "b".into(),
                path: "Languages::Spanish".into(),
            },
            DeckEntry {
                id: "a".into(),
                path: "Languages::Japanese".into(),
            },
            DeckEntry {
                id: "c".into(),
                path: "Biology".into(),
            },
        ]
    }

    #[test]
    fn static_commands_skip_the_current_screen_and_theme() {
        let on_browse = static_commands("/browse", "xai-dark");
        let browse_ids = ids(&on_browse);
        assert!(!browse_ids.contains(&"go-browse"));
        assert!(browse_ids.contains(&"go-decks"));
        assert!(browse_ids.contains(&"go-settings"));
        assert!(!browse_ids.contains(&"theme-xai-dark"));
        assert!(browse_ids.contains(&"theme-xai-light"));
        assert!(browse_ids.contains(&"theme-high-contrast"));
        assert!(browse_ids.contains(&"logout"));

        let on_home = static_commands("/", "xai-light");
        assert!(!ids(&on_home).contains(&"go-decks"));
        assert!(ids(&on_home).contains(&"go-study"));
    }

    #[test]
    fn on_screen_matches_nested_paths_only_on_segment_boundaries() {
        assert!(on_screen("/", "/"));
        assert!(on_screen("/study", "/study"));
        assert!(on_screen("/study/deck", "/study"));
        assert!(!on_screen("/studying", "/study"));
        assert!(!on_screen("/browse", "/"));
    }

    #[test]
    fn deck_commands_are_sorted_labelled_and_link_to_study() {
        let commands = deck_commands(&decks());
        let labels: Vec<_> = commands.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Study deck: Biology",
                "Study deck: Languages / Japanese",
                "Study deck: Languages / Spanish",
            ]
        );
        assert_eq!(commands[1].action, Action::Go("/study?deck=a".to_string()));
    }

    #[test]
    fn empty_query_keeps_order_and_adds_no_search_command() {
        let commands = static_commands("/", "xai-dark");
        let hits = search(&commands, "   ");
        assert_eq!(hits.len(), commands.len());
        assert!(hits.iter().all(|h| !h.is_search && h.positions.is_empty()));
    }

    #[test]
    fn query_filters_ranks_and_ends_with_a_search_command() {
        let mut commands = static_commands("/", "xai-dark");
        commands.extend(deck_commands(&decks()));
        let hits = search(&commands, "jap");
        let labels: Vec<_> = hits.iter().map(|h| h.command.label.as_str()).collect();
        assert_eq!(labels[0], "Study deck: Languages / Japanese");
        assert_eq!(*labels.last().unwrap(), "Browse: search cards for “jap”");
        assert!(hits.last().unwrap().is_search);
        assert_eq!(hits[0].positions, vec![24, 25, 26]);
    }

    #[test]
    fn a_screen_outranks_a_deck_that_starts_with_the_same_word() {
        let mut commands = static_commands("/browse", "xai-dark");
        commands.extend(deck_commands(&decks()));
        commands.extend(deck_commands(&[DeckEntry {
            id: "s".into(),
            path: "Study skills".into(),
        }]));
        let hits = search(&commands, "study");
        assert_eq!(hits[0].command.id, "go-study");
        assert_eq!(hits[1].command.category, "Deck");
    }

    #[test]
    fn keywords_match_without_highlighting() {
        let commands = static_commands("/", "xai-dark");
        let hits = search(&commands, "preferences");
        assert_eq!(hits[0].command.id, "go-settings");
        assert!(hits[0].positions.is_empty());
    }

    #[test]
    fn nothing_matching_leaves_only_the_search_command() {
        let commands = static_commands("/", "xai-dark");
        let hits = search(&commands, "zzzqq");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].is_search);
    }

    #[test]
    fn browse_command_encodes_the_typed_text() {
        let command = browse_command("  tag:n5 deck:\"A & B\" ");
        assert_eq!(
            command.action,
            Action::Go("/browse?q=tag%3An5%20deck%3A%22A%20%26%20B%22".to_string())
        );
        assert_eq!(
            command.label,
            "Browse: search cards for “tag:n5 deck:\"A & B\"”"
        );
    }

    #[test]
    fn percent_encode_handles_multibyte_text() {
        assert_eq!(percent_encode("犬 a"), "%E7%8A%AC%20a");
    }

    #[test]
    fn path_of_drops_query_and_fragment() {
        assert_eq!(path_of("/study?deck=x"), "/study");
        assert_eq!(path_of("/browse#a"), "/browse");
        assert_eq!(path_of("/"), "/");
    }
}
