//! Small fuzzy matcher for the command palette.
//!
//! Every whitespace-separated term of the query must match the text as a
//! case-insensitive subsequence. Each term is aligned with a dynamic
//! programme so that the best-scoring alignment wins: word starts and runs of
//! consecutive characters score higher, gaps cost a little. The matched
//! character positions are returned so the UI can highlight them.

/// A successful match: a score (higher is better) and the matched character
/// positions (indices into `text.chars()`), sorted and without duplicates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    pub positions: Vec<usize>,
}

const BASE: i32 = 10;
const BOUNDARY_BONUS: i32 = 8;
const CONSECUTIVE_BONUS: i32 = 8;
const GAP_COST_CAP: i32 = 6;
const LEADING_COST_CAP: i32 = 3;
const NONE: i32 = i32::MIN / 2;

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_boundary(text: &[char], j: usize) -> bool {
    if j == 0 {
        return true;
    }
    let (prev, cur) = (text[j - 1], text[j]);
    !prev.is_alphanumeric() || (prev.is_lowercase() && cur.is_uppercase())
}

/// Best alignment of a single term, or `None` when it is not a subsequence.
// The table is indexed by (term position, text position); indices read clearest.
#[allow(clippy::needless_range_loop)]
fn match_term(term: &[char], text: &[char], folded_text: &[char]) -> Option<(i32, Vec<usize>)> {
    let n = term.len();
    let m = text.len();
    if n == 0 {
        return Some((0, Vec::new()));
    }
    if n > m {
        return None;
    }
    let folded_term: Vec<char> = term.iter().copied().map(fold).collect();

    // dp[i][j]: best score with term[i] matched at text[j].
    let mut dp = vec![vec![NONE; m]; n];
    let mut prev = vec![vec![usize::MAX; m]; n];
    for i in 0..n {
        for j in i..m {
            if folded_text[j] != folded_term[i] {
                continue;
            }
            let here = BASE
                + if is_boundary(text, j) {
                    BOUNDARY_BONUS
                } else {
                    0
                };
            if i == 0 {
                dp[0][j] = here - (j as i32).min(LEADING_COST_CAP);
                continue;
            }
            let mut best = NONE;
            let mut best_k = usize::MAX;
            for k in (i - 1)..j {
                if dp[i - 1][k] == NONE {
                    continue;
                }
                let link = if k + 1 == j {
                    CONSECUTIVE_BONUS
                } else {
                    -((j - k - 1) as i32).min(GAP_COST_CAP)
                };
                let candidate = dp[i - 1][k] + link;
                if candidate > best {
                    best = candidate;
                    best_k = k;
                }
            }
            if best != NONE {
                dp[i][j] = best + here;
                prev[i][j] = best_k;
            }
        }
    }

    // Best final score; on a tie the earliest end wins.
    let (end, score) = (0..m)
        .filter(|&j| dp[n - 1][j] != NONE)
        .map(|j| (j, dp[n - 1][j]))
        .max_by_key(|&(j, score)| (score, std::cmp::Reverse(j)))?;

    let mut positions = vec![0; n];
    let mut j = end;
    for i in (0..n).rev() {
        positions[i] = j;
        if i > 0 {
            j = prev[i][j];
        }
    }
    Some((score, positions))
}

/// Match `query` against `text`. An empty (or all-whitespace) query matches
/// everything with score 0 and no highlighted positions.
pub fn fuzzy_match(query: &str, text: &str) -> Option<Match> {
    let text_chars: Vec<char> = text.chars().collect();
    let folded: Vec<char> = text_chars.iter().copied().map(fold).collect();
    let mut score = 0;
    let mut positions = Vec::new();
    for term in query.split_whitespace() {
        let term: Vec<char> = term.chars().collect();
        let (s, p) = match_term(&term, &text_chars, &folded)?;
        score += s;
        positions.extend(p);
    }
    positions.sort_unstable();
    positions.dedup();
    // Between equally good matches the shorter text is the closer one.
    if !positions.is_empty() {
        score -= (text_chars.len() as i32) / 8;
    }
    Some(Match { score, positions })
}

#[cfg(test)]
mod tests {
    use super::fuzzy_match;

    fn score(query: &str, text: &str) -> i32 {
        fuzzy_match(query, text)
            .unwrap_or_else(|| panic!("{query:?} should match {text:?}"))
            .score
    }

    #[test]
    fn empty_query_matches_everything_without_highlights() {
        let m = fuzzy_match("", "Go to Decks").unwrap();
        assert_eq!(m.score, 0);
        assert!(m.positions.is_empty());
        assert!(fuzzy_match("   ", "anything").unwrap().positions.is_empty());
    }

    #[test]
    fn requires_an_in_order_subsequence() {
        assert!(fuzzy_match("gts", "Go to Settings").is_some());
        assert!(fuzzy_match("stg", "Go to Settings").is_some());
        assert!(fuzzy_match("sgt", "Go to Settings").is_none());
        assert!(fuzzy_match("zzz", "Go to Settings").is_none());
        assert!(fuzzy_match("decks!", "Go to Decks").is_none());
        assert!(fuzzy_match("a", "").is_none());
    }

    #[test]
    fn is_case_insensitive() {
        assert!(fuzzy_match("DECKS", "go to decks").is_some());
        assert!(fuzzy_match("xai", "Theme: xAI Dark").is_some());
        assert!(fuzzy_match("ÉCOLE", "école").is_some());
    }

    #[test]
    fn reports_positions_of_the_best_alignment() {
        let m = fuzzy_match("set", "Go to Settings").unwrap();
        assert_eq!(m.positions, vec![6, 7, 8]);
        let m = fuzzy_match("日本", "Study deck: 日本語").unwrap();
        assert_eq!(m.positions, vec![12, 13]);
    }

    #[test]
    fn prefers_word_starts_over_scattered_letters() {
        let phrases = score("jp", "Study deck: Japanese Phrases");
        let scattered = score("jp", "Study deck: Jumpstart");
        assert!(phrases > scattered, "{phrases} vs {scattered}");
        let m = fuzzy_match("jp", "Study deck: Japanese Phrases").unwrap();
        assert_eq!(m.positions, vec![12, 21]);
    }

    #[test]
    fn prefers_consecutive_runs() {
        assert!(score("deck", "Go to Decks") > score("deck", "Delete every cheap knob"));
    }

    #[test]
    fn prefers_shorter_text_when_otherwise_equal() {
        assert!(score("log", "Log out") > score("log", "Log out of everything now"));
    }

    #[test]
    fn every_term_must_match() {
        assert!(fuzzy_match("study jap", "Study deck: Japanese").is_some());
        assert!(fuzzy_match("jap study", "Study deck: Japanese").is_some());
        assert!(fuzzy_match("study rust", "Study deck: Japanese").is_none());
        let m = fuzzy_match("study jap", "Study deck: Japanese").unwrap();
        assert_eq!(m.positions, vec![0, 1, 2, 3, 4, 12, 13, 14]);
    }

    #[test]
    fn camel_case_humps_count_as_word_starts() {
        let m = fuzzy_match("cs", "ComputerScience").unwrap();
        assert_eq!(m.positions, vec![0, 8]);
    }
}
