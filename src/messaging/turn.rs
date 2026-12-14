#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Open,
    Waiting,
    Paused,
    Closed,
}

pub struct Turn {
    pub state: State,
    pub next: usize,
    pub target: String,
    pub disconnected: bool,
    pub pause_generation: u64,
    remaining: u8,
}
impl Default for Turn {
    fn default() -> Self {
        Self {
            state: State::Open,
            next: 0,
            target: String::new(),
            disconnected: false,
            pause_generation: 0,
            remaining: REPLY_LIMIT,
        }
    }
}
impl Turn {
    pub fn label(&self) -> &'static str {
        if self.disconnected && self.state != State::Closed {
            return "disconnected";
        }
        match self.state {
            State::Open => "open",
            State::Waiting => "waiting",
            State::Paused => "paused",
            State::Closed => "closed",
        }
    }
    pub fn accepts(&self, side: usize, target: &str, kind: Kind) -> bool {
        !self.disconnected
            && self.next == side
            && self.target == target
            && !self.target.is_empty()
            && (self.state == State::Open || self.state == State::Waiting && kind != Kind::Waiting)
    }
    pub fn reply_target_after<'a>(&'a self, kind: Kind, message: &'a str) -> (usize, &'a str) {
        if kind == Kind::Waiting {
            (self.next, &self.target)
        } else {
            (1 - self.next, message)
        }
    }
    pub fn delivered(&mut self, kind: Kind, message: &str) {
        match kind {
            Kind::Waiting => self.state = State::Waiting,
            Kind::Conclusion => self.state = State::Closed,
            Kind::Proposal | Kind::Question | Kind::Answer => {
                let (next, target) = self.reply_target_after(kind, message);
                self.target = target.into();
                self.next = next;
                if matches!(kind, Kind::Question | Kind::Answer) {
                    self.remaining -= 1;
                }
                self.state = if self.remaining == 0 {
                    self.pause_generation += 1;
                    State::Paused
                } else {
                    State::Open
                };
            }
        }
    }
    pub fn disconnect(&mut self) {
        // A second disconnect invalidates consent even if the label stays the same.
        self.pause_generation += 1;
        self.disconnected = true;
    }
    pub fn can_resume(&self) -> bool {
        self.state != State::Closed && (self.disconnected || self.state == State::Paused)
    }
    pub fn resume(&mut self) {
        self.disconnected = false;
        if self.state == State::Paused {
            self.remaining = REPLY_LIMIT;
            self.state = State::Open;
        }
    }
}
const REPLY_LIMIT: u8 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Proposal,
    Question,
    Answer,
    Waiting,
    Conclusion,
}

impl Kind {
    pub fn reply(name: &str) -> Option<Self> {
        match name {
            "question" => Some(Self::Question),
            "answer" => Some(Self::Answer),
            "waiting" => Some(Self::Waiting),
            "conclusion" => Some(Self::Conclusion),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Proposal => "proposal",
            Self::Question => "question",
            Self::Answer => "answer",
            Self::Waiting => "waiting",
            Self::Conclusion => "conclusion",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_does_not_refresh_a_partly_used_reply_budget() {
        let mut turn = Turn::default();
        turn.delivered(Kind::Proposal, "proposal");
        for n in 1..8 {
            turn.delivered(Kind::Answer, &n.to_string());
        }
        turn.delivered(Kind::Waiting, "decision");
        turn.disconnect();
        assert!(!turn.accepts(0, "7", Kind::Question));
        turn.resume();
        assert!(turn.accepts(0, "7", Kind::Question));
        turn.delivered(Kind::Question, "8");
        assert_eq!(turn.state, State::Paused);
    }
}
