use super::{Failure, Result};
use crate::{Value, json};

const MAX_BYTES: usize = 4 << 20;
const MAX_CHUNKS: usize = 16_384;

#[derive(Default)]
pub(super) struct Transcript {
    history: Vec<Value>,
    answer: String,
    chunks: usize,
    bytes: usize,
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
        result["answer"] = Value::String(std::mem::take(&mut self.answer));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
