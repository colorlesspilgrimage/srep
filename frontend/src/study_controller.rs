#![allow(async_fn_in_trait)]

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::api::{self, ApiError};

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum NextReply {
    Card {
        card: StudyCard,
        counts: StudyCounts,
        #[serde(rename = "window")]
        _window: serde_json::Value,
    },
    Wait {
        until: f64,
        counts: StudyCounts,
        #[serde(rename = "window")]
        _window: serde_json::Value,
    },
    Done {
        counts: StudyCounts,
        #[serde(rename = "window")]
        _window: serde_json::Value,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyCard {
    pub id: String,
    pub note_id: String,
    pub reps: u32,
    pub front: String,
    pub back: String,
    pub previews: HashMap<String, [f64; 2]>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct StudyCounts {
    pub new: u32,
    pub learning: u32,
    pub review: u32,
}

impl NextReply {
    pub fn counts(&self) -> &StudyCounts {
        match self {
            Self::Card { counts, .. } | Self::Wait { counts, .. } | Self::Done { counts, .. } => {
                counts
            }
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AnswerRequest {
    card_id: String,
    rating: u8,
    reps: u32,
    elapsed_ms: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CardIdsRequest {
    card_ids: [String; 1],
}

/// R12's offline implementation should sit behind this small scheduling seam.
pub trait StudyController {
    async fn next(&self, deck: Option<String>) -> Result<NextReply, ApiError>;
    async fn answer(
        &self,
        card_id: &str,
        rating: u8,
        reps: u32,
        elapsed_ms: u64,
    ) -> Result<(), ApiError>;
    async fn undo(&self) -> Result<(), ApiError>;
    async fn suspend(&self, card_id: &str) -> Result<(), ApiError>;
    async fn bury(&self, card_id: &str) -> Result<(), ApiError>;
}

#[derive(Clone, Copy, Default)]
pub struct OnlineStudyController;

impl StudyController for OnlineStudyController {
    async fn next(&self, deck: Option<String>) -> Result<NextReply, ApiError> {
        let path = match deck {
            Some(deck) => format!("/api/study/next?deckId={deck}"),
            None => "/api/study/next".to_string(),
        };
        api::get_json(&path).await
    }

    async fn answer(
        &self,
        card_id: &str,
        rating: u8,
        reps: u32,
        elapsed_ms: u64,
    ) -> Result<(), ApiError> {
        let request = AnswerRequest {
            card_id: card_id.to_string(),
            rating,
            reps,
            elapsed_ms,
        };
        match api::post_json_csrf::<serde_json::Value, _>("/api/study/answer", &request).await {
            Ok(_) => Ok(()),
            Err(error) if error.status == 409 => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn undo(&self) -> Result<(), ApiError> {
        api::post_json_csrf::<serde_json::Value, _>("/api/study/undo", &serde_json::json!({}))
            .await
            .map(|_| ())
    }

    async fn suspend(&self, card_id: &str) -> Result<(), ApiError> {
        self.set_cards("/api/cards/suspend", card_id).await
    }

    async fn bury(&self, card_id: &str) -> Result<(), ApiError> {
        self.set_cards("/api/cards/bury", card_id).await
    }
}

impl OnlineStudyController {
    async fn set_cards(&self, path: &str, card_id: &str) -> Result<(), ApiError> {
        let request = CardIdsRequest {
            card_ids: [card_id.to_string()],
        };
        api::post_json_csrf::<serde_json::Value, _>(path, &request)
            .await
            .map(|_| ())
    }
}

/// True when the rendered back side already starts with the rendered front.
///
/// The built-in templates render the back as `{{Front}}<hr>{{Back}}` and
/// imported Anki templates have `{{FrontSide}}` expanded at import time, so the
/// server's `back` usually repeats the question. The study screen then shows
/// `back` alone after Reveal. When a template's back does not repeat the front
/// (for example a bare `{{Back}}`), the screen keeps the front visible.
///
/// The front only counts as repeated when it is followed by the end of the
/// string or by markup (`<hr>`, `<br>`, a closing tag), so a front of "apple"
/// is not mistaken for the start of an answer reading "apple pie".
pub fn back_repeats_front(front: &str, back: &str) -> bool {
    let front = front.trim();
    if front.is_empty() {
        return false;
    }
    match back.trim_start().strip_prefix(front) {
        Some(rest) => {
            let rest = rest.trim_start();
            rest.is_empty() || rest.starts_with('<')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::back_repeats_front;

    #[test]
    fn builtin_basic_back_repeats_the_front() {
        assert!(back_repeats_front("gato", "gato<hr>cat"));
        assert!(back_repeats_front("gato", "gato<br>cat"));
        assert!(back_repeats_front(
            "What does ARP resolve?",
            "What does ARP resolve?<hr>An IPv4 address to a MAC address."
        ));
    }

    #[test]
    fn reversed_and_cloze_backs_repeat_the_front() {
        assert!(back_repeats_front("cat", "cat<hr>gato"));
        assert!(back_repeats_front(
            "The <b>mitochondrion</b> makes ATP.",
            "The <b>mitochondrion</b> makes ATP.<br>Extra"
        ));
    }

    #[test]
    fn surrounding_whitespace_is_ignored() {
        assert!(back_repeats_front("  gato\n", "\ngato \n<hr>cat"));
        assert!(back_repeats_front("gato", "gato"));
    }

    #[test]
    fn a_back_that_does_not_repeat_the_front_keeps_it_visible() {
        assert!(!back_repeats_front("gato", "cat"));
        assert!(!back_repeats_front("gato", "<b>cat</b>"));
        assert!(!back_repeats_front(
            "What is TCP?",
            "Transmission Control Protocol"
        ));
    }

    #[test]
    fn a_front_that_only_prefixes_the_answer_text_does_not_count() {
        assert!(!back_repeats_front("apple", "apple pie"));
        assert!(!back_repeats_front("a", "answer"));
        assert!(!back_repeats_front("ser", "ser: to be"));
    }

    #[test]
    fn an_empty_front_never_counts() {
        assert!(!back_repeats_front("", "<hr>cat"));
        assert!(!back_repeats_front("   ", "cat"));
    }
}
