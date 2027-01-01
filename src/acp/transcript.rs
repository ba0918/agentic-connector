use super::{Failure, Result};
use crate::{Value, json};

const MAX_BYTES: usize = 4 << 20;
const MAX_CHUNKS: usize = 16_384;

#[derive(Default)]
pub(super) struct Transcript {
    history: Vec<Value>,
    answer: String,
    messages: MessageBoundaries,
    chunks: usize,
    bytes: usize,
}

#[derive(Default)]
struct MessageBoundaries {
    current: Option<String>,
    previous: std::collections::HashSet<String>,
    current_start: usize,
    last_nonblank: usize,
    ambiguous: bool,
}

impl MessageBoundaries {
    fn observe(&mut self, update: &Value, offset: usize) {
        if self.ambiguous {
            return;
        }
        // IDs are retained for this turn only. Bound their size independently of text.
        let Some(id) = update["messageId"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        else {
            self.ambiguous = true;
            return;
        };
        if self.current.as_deref() == Some(id) {
            return;
        }
        if self.previous.contains(id) {
            self.ambiguous = true;
            return;
        }
        if let Some(old) = self.current.replace(id.to_owned()) {
            self.previous.insert(old);
            self.current_start = offset;
        }
    }
}

impl Transcript {
    pub(super) fn collect(&mut self, update: &Value, history: bool) -> Result<()> {
        let role = match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => "agent",
            Some("user_message_chunk") => "user",
            _ => return Ok(()),
        };
        let content = &update["content"];
        if content["type"] != "text" {
            return Ok(());
        }
        let text = content["text"].as_str().ok_or(Failure::Lost)?;
        if text.len() > MAX_BYTES - self.bytes || self.chunks == MAX_CHUNKS {
            return Err(Failure::MessageLimit);
        }
        self.bytes += text.len();
        self.chunks += 1;
        if history {
            self.history.push(json!({"role":role,"text":text}));
        } else if role == "agent" {
            self.messages.observe(update, self.answer.len());
            if !text.trim().is_empty() {
                self.messages.last_nonblank = self.messages.current_start;
            }
            self.answer.push_str(text);
        }
        Ok(())
    }

    pub(super) fn take_history(&mut self) -> Value {
        Value::Array(std::mem::take(&mut self.history))
    }

    pub(super) fn finish_answer(&mut self) -> Value {
        if self.answer.is_empty() {
            return json!({"status":"no_answer"});
        }
        let mut result = json!({"status":"answered"});
        if !self.messages.ambiguous && self.messages.last_nonblank > 0 {
            result["last_message_start"] = json!(self.messages.last_nonblank);
        }
        result["answer"] = Value::String(std::mem::take(&mut self.answer));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(parts: &[(Option<&str>, &str)]) -> Value {
        let mut transcript = Transcript::default();
        for (id, text) in parts {
            let update = json!({"sessionUpdate":"agent_message_chunk","messageId":id,
                "content":{"type":"text","text":text}});
            assert!(transcript.collect(&update, false).is_ok());
        }
        transcript.finish_answer()
    }

    #[test]
    fn last_message_keeps_all_chunks_and_the_original_answer() {
        let result = reply(&[(Some("a"), "確認"), (Some("b"), "{"), (Some("b"), "}")]);
        assert_eq!(result["answer"], "確認{}");
        assert_eq!(result["last_message_start"], "確認".len());
    }

    #[test]
    fn trailing_whitespace_does_not_replace_the_last_message() {
        for blank in ["", " \n"] {
            let single = reply(&[(Some("a"), "{}"), (Some("b"), blank)]);
            assert!(single.get("last_message_start").is_none());
            let multiple = reply(&[(Some("a"), "確認"), (Some("b"), "{}"), (Some("c"), blank)]);
            assert_eq!(multiple["last_message_start"], "確認".len());
            assert_eq!(multiple["answer"], format!("確認{{}}{blank}"));
        }
    }

    #[test]
    fn incomplete_or_interleaved_ids_never_select_a_suffix() {
        for parts in [
            [(Some("a"), "x"), (None, "y"), (Some("b"), "{}")],
            [(Some("a"), "x"), (Some("b"), "y"), (Some("a"), "{}")],
            [(Some("a"), "x"), (Some("a"), "y"), (Some("a"), "{}")],
        ] {
            assert!(reply(&parts).get("last_message_start").is_none());
        }
    }

    #[test]
    fn empty_chunks_still_count_towards_the_limit() {
        let mut transcript = Transcript::default();
        let chunk =
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":""}});
        for _ in 0..MAX_CHUNKS {
            assert!(transcript.collect(&chunk, false).is_ok());
        }
        assert!(matches!(
            transcript.collect(&chunk, false),
            Err(Failure::MessageLimit)
        ));
    }

    #[test]
    fn only_agent_text_contributes_to_the_answer() {
        let mut transcript = Transcript::default();
        for (kind, text) in [
            ("agent_message_chunk", "前"),
            ("user_message_chunk", "private"),
            ("agent_message_chunk", "後"),
        ] {
            let update = json!({"sessionUpdate":kind,"content":{"type":"text","text":text}});
            assert!(transcript.collect(&update, false).is_ok());
        }
        assert_eq!(
            transcript.finish_answer(),
            json!({"status":"answered","answer":"前後"})
        );
    }
}
