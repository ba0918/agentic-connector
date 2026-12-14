use crate::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const MAX_TRANSITIONS: usize = 65536;

#[derive(PartialEq, Eq, Hash)]
enum Transition {
    Permission([u8; 32]),
    Tool([u8; 32]),
    Plan([u8; 32]),
}

fn plan_transition(entries: &[Value]) -> Option<Transition> {
    if entries.is_empty() {
        return None;
    }
    // Keep a fixed-size key rather than retaining every revision of the plan.
    let mut digest = Sha256::new();
    for entry in entries {
        let step = (&entry["content"], &entry["status"]);
        digest.update(serde_json::to_vec(&step).ok()?);
    }
    Some(Transition::Plan(digest.finalize().into()))
}

pub struct Progress {
    idle: f64,
    total: f64,
    last: f64,
    message_checkpoint: Option<f64>,
    seen: HashSet<Transition>,
}
impl Progress {
    pub fn new(idle: f64, total: f64) -> Self {
        Self {
            idle,
            total,
            last: 0.,
            message_checkpoint: None,
            seen: HashSet::new(),
        }
    }
    pub fn limit(&self) -> (f64, &'static str) {
        let idle = self.last + self.idle;
        if idle <= self.total {
            (idle, "idle")
        } else {
            (self.total, "total")
        }
    }
    fn advance(
        &mut self,
        at: f64,
        kind: &str,
        status: &str,
        transition: Option<Transition>,
    ) -> Option<Value> {
        // Eviction would let replayed IDs keep a stalled agent alive indefinitely.
        if at >= self.limit().0
            || transition
                .is_some_and(|key| self.seen.len() >= MAX_TRANSITIONS || !self.seen.insert(key))
        {
            return None;
        }
        self.last = at;
        if kind == "message" {
            if self.message_checkpoint.is_some_and(|last| at - last < 1.) {
                return None;
            }
            self.message_checkpoint = Some(at);
        } else {
            self.message_checkpoint = None;
        }
        Some(json!({"kind":kind,"status":status}))
    }
    pub fn permission(&mut self, at: f64, id: &Value) -> Option<Value> {
        self.advance(
            at,
            "permission",
            "requested",
            Some(Transition::Permission(
                Sha256::digest(serde_json::to_vec(id).ok()?).into(),
            )),
        )
    }
    pub fn update(&mut self, at: f64, event: &Value) -> Option<Value> {
        match event["sessionUpdate"].as_str()? {
            "agent_message_chunk"
                if event["content"]["text"]
                    .as_str()
                    .is_some_and(|t| !t.is_empty()) =>
            {
                self.advance(at, "message", "received", None)
            }
            kind @ ("tool_call" | "tool_call_update") => {
                let status = event["status"]
                    .as_str()
                    .or((kind == "tool_call").then_some("pending"))?;
                if !matches!(status, "pending" | "in_progress" | "completed" | "failed") {
                    return None;
                }
                self.advance(
                    at,
                    "tool",
                    status,
                    Some(Transition::Tool(
                        Sha256::digest(
                            serde_json::to_vec(&(event.get("toolCallId")?, status)).ok()?,
                        )
                        .into(),
                    )),
                )
            }
            "plan" => {
                let key = plan_transition(event["entries"].as_array()?)?;
                self.advance(at, "plan", "updated", Some(key))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn excess_ids_do_not_evict_replay_protection_or_block_text() {
        let mut state = Progress::new(5., 30.);
        for i in 0..MAX_TRANSITIONS {
            assert!(state.permission(1., &json!(i)).is_some());
        }
        assert!(state.permission(2., &json!("new")).is_none());
        assert!(state.permission(3., &json!(0)).is_none());
        assert_eq!(state.limit(), (6., "idle"));
        let chunk = json!({"sessionUpdate":"agent_message_chunk","content":{"text":"x"}});
        assert!(state.update(4., &chunk).is_some());
    }
    #[test]
    fn continuous_text_extends_idle_without_a_checkpoint_per_chunk() {
        let mut state = Progress::new(5., 30.);
        let chunk = json!({"sessionUpdate":"agent_message_chunk","content":{"text":"x"}});
        assert!(state.update(1., &chunk).is_some());
        assert!(state.update(1.5, &chunk).is_none());
        assert_eq!(state.limit(), (6.5, "idle"));
        assert!(state.update(2., &chunk).is_some());
        assert!(state.permission(2.1, &json!(1)).is_some());
        assert!(state.update(2.2, &chunk).is_some());
    }
    #[test]
    fn replayed_plans_and_cosmetic_changes_do_not_reset_idle() {
        let mut state = Progress::new(5., 30.);
        let plan = |content: &str, status: &str, priority: &str| {
            json!({
                "sessionUpdate":"plan", "entries":[{"content":content,"status":status,"priority":priority}]
            })
        };
        let first = plan("a", "pending", "low");
        assert!(state.update(1., &first).is_some());
        assert!(state.update(2., &plan("a", "pending", "high")).is_none());
        assert!(state.update(3., &plan("a", "completed", "high")).is_some());
        assert!(state.update(4., &plan("b", "completed", "high")).is_some());
        assert!(state.update(5., &first).is_none());
        assert_eq!(state.limit(), (9., "idle"));
    }
    #[test]
    fn only_new_transitions_extend_idle_and_never_total() {
        let mut state = Progress::new(5., 12.);
        for (at, event) in [
            (1., json!({"sessionUpdate":"tool_call","toolCallId":"1"})),
            (
                3.,
                json!({"sessionUpdate":"tool_call_update","toolCallId":"1","status":"completed"}),
            ),
            (
                5.,
                json!({"sessionUpdate":"plan","entries":[{"content":"private","status":"pending"}]}),
            ),
        ] {
            assert!(state.update(at, &event).is_some());
            assert!(state.update(at + 1., &event).is_none());
            assert_eq!(state.limit(), (at + 5., "idle"));
        }
        assert!(
            state
                .update(
                    7.,
                    &json!({"sessionUpdate":"tool_call_update","toolCallId":"1","title":"new"})
                )
                .is_none()
        );
        assert!(state.permission(8., &json!("request")).is_some());
        assert!(state.permission(9., &json!("request")).is_none());
        assert_eq!(state.limit(), (12., "total"));
        assert!(
            state
                .update(
                    12.,
                    &json!({"sessionUpdate":"agent_message_chunk","content":{"text":"late"}})
                )
                .is_none()
        );
    }
}
