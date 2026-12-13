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
    remaining: u8,
}
impl Default for Turn {
    fn default() -> Self {
        Self {
            state: State::Open,
            next: 0,
            target: String::new(),
            disconnected: false,
            remaining: 8,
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
    pub fn accepts(&self, side: usize, target: &str, kind: &str) -> bool {
        !self.disconnected
            && self.next == side
            && self.target == target
            && !self.target.is_empty()
            && (self.state == State::Open || self.state == State::Waiting && kind != "waiting")
    }
    pub fn delivered(&mut self, kind: &str, message: &str) {
        match kind {
            "waiting" => self.state = State::Waiting,
            "conclusion" => self.state = State::Closed,
            _ => {
                self.next = 1 - self.next;
                self.target = message.into();
                if matches!(kind, "question" | "answer") {
                    self.remaining -= 1;
                }
                self.state = if self.remaining == 0 {
                    State::Paused
                } else {
                    State::Open
                };
            }
        }
    }
    pub fn resume(&mut self) -> bool {
        if self.state == State::Closed || (!self.disconnected && self.state != State::Paused) {
            return false;
        }
        self.disconnected = false;
        if self.state == State::Paused {
            self.remaining = 8;
            self.state = State::Open;
        }
        true
    }
}
