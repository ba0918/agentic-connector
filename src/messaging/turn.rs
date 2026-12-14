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
    pub fn reply_target_after<'a>(&'a self, kind: &str, message: &'a str) -> (usize, &'a str) {
        if kind == "waiting" {
            (self.next, &self.target)
        } else {
            (1 - self.next, message)
        }
    }
    pub fn delivered(&mut self, kind: &str, message: &str) {
        match kind {
            "waiting" => self.state = State::Waiting,
            "conclusion" => self.state = State::Closed,
            _ => {
                let (next, target) = self.reply_target_after(kind, message);
                self.target = target.into();
                self.next = next;
                if matches!(kind, "question" | "answer") {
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
            self.remaining = 8;
            self.state = State::Open;
        }
    }
}
