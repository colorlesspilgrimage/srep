//! Browse search parser (port of v1 `parse-query.ts`).
//!
//! Syntax: whitespace-separated tokens, ANDed together.
//! - `deck:Path::To::Deck` (the deck and its subtree), `deck:"Two Words"`
//! - `tag:name` (case-insensitive)
//! - `is:due` | `is:new` | `is:suspended`
//! - `prop:lapses>3` (`>`, `>=`, `<`, `<=`, `=`)
//! - anything else is free text matched against the note fields; a token that
//!   starts with a quote is always free text, even if it looks like `deck:x`.

const MAX_QUERY_CHARS: usize = 500;
const MAX_TOKENS: usize = 8;
const MAX_PROP: i64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Is {
    Due,
    New,
    Suspended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
}

impl Op {
    pub fn sql(self) -> &'static str {
        match self {
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Eq => "=",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prop {
    pub op: Op,
    pub value: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowseQuery {
    pub decks: Vec<String>,
    pub tags: Vec<String>,
    pub is: Vec<Is>,
    pub props: Vec<Prop>,
    pub texts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadQuery;

struct Token {
    text: String,
    force_free: bool,
}

fn tokenize(input: &str) -> Option<Vec<Token>> {
    if input.chars().filter(|&c| c == '"').count() % 2 != 0 {
        return None;
    }
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let force_free = chars[i] == '"';
        let mut text = String::new();
        let mut in_quote = false;
        while i < chars.len() {
            let ch = chars[i];
            if ch == '"' {
                in_quote = !in_quote;
                i += 1;
                continue;
            }
            if !in_quote && ch.is_whitespace() {
                break;
            }
            text.push(ch);
            i += 1;
        }
        if text.is_empty() {
            return None;
        }
        tokens.push(Token { text, force_free });
    }
    Some(tokens)
}

fn parse_prop(value: &str) -> Option<Prop> {
    let rest = value.strip_prefix("lapses")?;
    let (op, digits) = if let Some(d) = rest.strip_prefix(">=") {
        (Op::Ge, d)
    } else if let Some(d) = rest.strip_prefix("<=") {
        (Op::Le, d)
    } else if let Some(d) = rest.strip_prefix('>') {
        (Op::Gt, d)
    } else if let Some(d) = rest.strip_prefix('<') {
        (Op::Lt, d)
    } else {
        (Op::Eq, rest.strip_prefix('=')?)
    };
    // No sign, no decimals, no leading zeros (except "0" itself).
    let valid = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'));
    if !valid || digits.len() > 7 {
        return None;
    }
    let value: i64 = digits.parse().ok()?;
    (value <= MAX_PROP).then_some(Prop { op, value })
}

fn parse_tag(raw: &str) -> Option<String> {
    let tag = raw.trim().to_lowercase();
    let ok = !tag.is_empty()
        && tag.chars().count() <= 100
        && !tag.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then_some(tag)
}

pub fn parse_query(input: &str) -> Result<BrowseQuery, BadQuery> {
    if input.chars().count() > MAX_QUERY_CHARS || input.contains('\0') {
        return Err(BadQuery);
    }
    let tokens = tokenize(input).ok_or(BadQuery)?;
    if tokens.len() > MAX_TOKENS {
        return Err(BadQuery);
    }
    let mut q = BrowseQuery::default();
    for token in tokens {
        if token.force_free {
            q.texts.push(token.text);
        } else if let Some(deck) = token.text.strip_prefix("deck:") {
            let deck = deck.trim();
            if deck.is_empty() {
                return Err(BadQuery);
            }
            q.decks.push(deck.to_string());
        } else if let Some(tag) = token.text.strip_prefix("tag:") {
            q.tags.push(parse_tag(tag).ok_or(BadQuery)?);
        } else if let Some(flag) = token.text.strip_prefix("is:") {
            q.is.push(match flag {
                "due" => Is::Due,
                "new" => Is::New,
                "suspended" => Is::Suspended,
                _ => return Err(BadQuery),
            });
        } else if let Some(prop) = token.text.strip_prefix("prop:") {
            q.props.push(parse_prop(prop).ok_or(BadQuery)?);
        } else {
            q.texts.push(token.text);
        }
    }
    Ok(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(input: &str) -> BrowseQuery {
        parse_query(input).unwrap_or_else(|_| panic!("{input:?} should parse"))
    }

    #[test]
    fn parses_each_token_kind() {
        assert_eq!(ok("deck:Spanish::Verbs").decks, vec!["Spanish::Verbs"]);
        assert_eq!(ok("tag:animals").tags, vec!["animals"]);
        assert_eq!(ok("tag:ANIMALS").tags, vec!["animals"]);
        assert_eq!(ok("tag:\"lang::ja\"").tags, vec!["lang::ja"]);
        assert_eq!(
            ok("is:due is:new is:suspended").is,
            vec![Is::Due, Is::New, Is::Suspended]
        );
        assert_eq!(
            ok("prop:lapses>3").props,
            vec![Prop {
                op: Op::Gt,
                value: 3
            }]
        );
        assert_eq!(ok("prop:lapses>=3").props[0].op, Op::Ge);
        assert_eq!(ok("prop:lapses<3").props[0].op, Op::Lt);
        assert_eq!(ok("prop:lapses<=3").props[0].op, Op::Le);
        assert_eq!(
            ok("prop:lapses=0").props[0],
            Prop {
                op: Op::Eq,
                value: 0
            }
        );
        assert_eq!(ok("prop:lapses>1000000").props[0].value, 1_000_000);
        assert_eq!(ok("gato").texts, vec!["gato"]);
        assert_eq!(ok("\"hello world\"").texts, vec!["hello world"]);
        assert_eq!(ok("\"deck:Spanish\"").texts, vec!["deck:Spanish"]);
        assert_eq!(ok("deck:\"My Deck\"").decks, vec!["My Deck"]);
        assert_eq!(ok("deck:\"  Spanish  \"").decks, vec!["Spanish"]);
        assert_eq!(ok("deck:Spanish\u{a0}").decks, vec!["Spanish"]);
        assert_eq!(ok("   "), BrowseQuery::default());
        assert_eq!(ok(""), BrowseQuery::default());
    }

    #[test]
    fn combines_tokens() {
        let q = ok("deck:Spanish tag:animals is:due gato");
        assert_eq!(q.decks.len() + q.tags.len() + q.is.len() + q.texts.len(), 4);
    }

    #[test]
    fn rejects_malformed_queries() {
        let nine = (0..9)
            .map(|i| format!("t{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        for input in [
            "prop:lapses!",
            "prop:lapses>1000001",
            "prop:lapses>-1",
            "prop:lapses>1.5",
            "prop:lapses>01",
            "prop:ease>1",
            "prop:lapses>",
            "is:learning",
            "is:DUE",
            "tag:",
            "deck:",
            "is:",
            "prop:",
            "\"\"",
            "\"",
            "a\"b",
            "gato\0",
            "deck:\"   \"",
            &"a".repeat(501),
            &nine,
        ] {
            assert_eq!(parse_query(input), Err(BadQuery), "{input:?}");
        }
        assert!(parse_query(&"a".repeat(500)).is_ok());
        let eight = (0..8)
            .map(|i| format!("t{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(parse_query(&eight).is_ok());
    }

    #[test]
    fn never_panics_on_odd_input() {
        for input in [
            format!("prop:lapses>{}", "1".repeat(400)),
            format!("deck:{}", "%_\\".repeat(80)),
            format!("tag:{}", "é".repeat(80)),
            "\"".repeat(500),
            "((((".into(),
            ".*+".into(),
        ] {
            let _ = parse_query(&input);
        }
    }
}
