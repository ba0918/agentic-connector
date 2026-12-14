use super::{View, clean, field, line_breaks, time};
use crate::Value;
use crossterm::style::{Color, ContentStyle, Stylize};
use std::{fmt::Write, ops::Range};

#[derive(Default)]
pub(super) struct Text {
    pub text: String,
    spans: Vec<(Range<usize>, ContentStyle)>,
}

fn status(value: &str) -> ContentStyle {
    let style = ContentStyle::new();
    match value {
        "answered" | "recorded" | "finished" | "following" | "delivered" | "open" => style.green(),
        "receiving" | "running" | "starting" | "pending" | "paused" => style.yellow(),
        "sent" => style.dim(),
        _ => style.red().bold(),
    }
}

impl Text {
    fn push(&mut self, text: &str, style: ContentStyle) {
        let start = self.text.len();
        self.text.push_str(text);
        if start != self.text.len() && style != ContentStyle::new() {
            self.spans.push((start..self.text.len(), style));
        }
    }

    // Wrap plain text first. Only the visible slices get terminal escape sequences.
    pub fn render(&self, start: usize, len: usize, color: bool) -> String {
        let end = start + len;
        if !color {
            return self.text[start..end].to_owned();
        }
        let mut result = String::new();
        let mut pos = start;
        let first = self.spans.partition_point(|(range, _)| range.end <= start);
        for (range, style) in &self.spans[first..] {
            if range.start >= end {
                break;
            }
            let left = range.start.max(start);
            let right = range.end.min(end);
            result.push_str(&self.text[pos..left]);
            let _ = write!(result, "{}", style.apply(&self.text[left..right]));
            pos = right;
        }
        result.push_str(&self.text[pos..end]);
        result
    }

    pub fn clipped(&self, width: usize, color: bool) -> String {
        let end = line_breaks(&self.text, width)
            .next()
            .unwrap_or(self.text.len());
        let len = self.text[..end].trim_end_matches('\n').len();
        self.render(0, len, color)
    }

    fn actor(&mut self, view: &View, name: &str) {
        let colors = [
            Color::Cyan,
            Color::Magenta,
            Color::Yellow,
            Color::Blue,
            Color::Green,
        ];
        let index = view.row["participants"]
            .as_array()
            .and_then(|names| names.iter().position(|n| n == name));
        let style = ContentStyle::new().bold();
        let style = index.map_or(style, |i| style.with(colors[i % colors.len()]));
        self.push(
            &clean(&super::speaker(&view.row, name)).replace('\n', " "),
            style,
        );
    }

    fn markdown(&mut self, body: &str) {
        let normal = ContentStyle::new();
        let mut fenced = false;
        for raw in body.split('\n') {
            self.text.push('\n');
            if raw.trim_start().starts_with("```") {
                fenced = !fenced;
                self.push(raw, normal.dim());
                continue;
            }
            if fenced {
                self.push(raw, normal.cyan());
                continue;
            }
            let mut rest = raw;
            let mut base = normal;
            if let Some(title) = raw.trim_start_matches('#').strip_prefix(' ')
                && raw.starts_with('#')
            {
                rest = title;
                base = normal.bold().underlined();
            } else if let Some(bullet) = raw.strip_prefix("- ").or_else(|| raw.strip_prefix("* ")) {
                self.push("• ", normal.cyan());
                rest = bullet;
            }
            while let Some(at) = rest.find(['*', '`']) {
                self.push(&rest[..at], base);
                rest = &rest[at..];
                let (mark, style) = if rest.starts_with('`') {
                    ("`", normal.cyan())
                } else if rest.starts_with("**") {
                    ("**", base.bold())
                } else {
                    self.push("*", base);
                    rest = &rest[1..];
                    continue;
                };
                let after = &rest[mark.len()..];
                if let Some((inner, tail)) = after.split_once(mark)
                    && !inner.is_empty()
                {
                    self.push(inner, style);
                    rest = tail;
                } else {
                    self.push(mark, base);
                    rest = after;
                }
            }
            self.push(rest, base);
        }
    }

    pub fn conversation(view: &View) -> Self {
        let mut out = Self::default();
        let normal = ContentStyle::new();
        for item in &view.items {
            if !out.text.is_empty() {
                out.text.push_str("\n\n");
            }
            let kind = field(item, "kind");
            let (label, accent) = match kind {
                "request" => ("REQUEST", normal.dim()),
                "proposal" => ("PROPOSAL", normal.bold()),
                "question" => ("QUESTION", normal.bold()),
                "waiting" => ("WAITING", normal.yellow()),
                "conclusion" => ("CONCLUSION", normal.bold().green()),
                _ => ("ANSWER", normal.bold()),
            };
            out.push(label, accent);
            out.text.push_str("  ");
            out.actor(view, field(item, "from"));
            out.push(" → ", normal.dim());
            out.actor(view, field(item, "to"));
            let state = field(item, "status");
            out.push(&format!("  [{state}]"), status(state));
            if let Some(delivery) = item["delivery"].as_str() {
                out.push(&format!(" [{delivery}]"), status(delivery));
            }
            let timestamp = time(&item["time"]);
            let clock = timestamp.get(11..19).unwrap_or("-");
            if let Some(round) = item["round"].as_u64() {
                out.push(&format!("  R{round}"), normal.dim());
            }
            out.push(&format!(" · {clock} UTC"), normal.dim());
            if let Some(text) = item["text"].as_str() {
                out.markdown(&clean(text));
            }
            if state == "missing" {
                out.push("\n[missing from here]", status(state));
            }
        }
        out
    }

    pub fn title(row: &Value, selected: bool) -> Self {
        let mut out = Self::default();
        let normal = ContentStyle::new();
        if selected {
            out.push("▶ ", normal.cyan());
        }
        if let Some(n) = row["round"].as_u64() {
            out.push(&format!("R{n}  "), normal.cyan().bold());
        }
        let subject = clean(field(row, "subject")).replace('\n', " ");
        out.push(
            &subject,
            if selected {
                normal.reverse().bold()
            } else {
                normal.bold()
            },
        );
        let state = field(row, "status");
        out.push(&format!("  {state}"), status(state));
        if let Some(names) = row["participants"].as_array() {
            for name in names.iter().filter_map(Value::as_str) {
                out.push(
                    &format!("  {}", clean(name).replace('\n', " ")),
                    normal.dim(),
                );
            }
        }
        out
    }

    pub fn controls(paused: bool, unread: usize, conclusion: &str) -> Self {
        let mut out = Self::default();
        let state = if paused { "paused" } else { "following" };
        out.push(state, status(state).bold());
        if paused {
            out.push(&format!(" · {unread} new"), status(state));
            out.push("  [End/f] resume", status(state).bold());
        }
        if conclusion != "-" {
            out.text.push_str("  │  conclusion: ");
            out.push(&clean(conclusion), status(conclusion));
        }
        out.push(
            "  │  ↑↓ scroll   Esc list   q quit",
            ContentStyle::new().dim(),
        );
        out
    }

    pub fn detail(text: &str) -> Self {
        let mut out = Self::default();
        out.push(&clean(text).replace('\n', " "), ContentStyle::new().dim());
        out
    }
}
