use super::{Store, body_path, messages, store, store::Entry, summary};
use crate::{Value, json};
use anyhow::{Context, Result};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    fs,
    io::{self, Read, Write},
    time::Duration,
};
use unicode_width::UnicodeWidthChar;

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() && c != '\n' {
                '�'
            } else {
                c
            }
        })
        .collect()
}

fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("-")
}

fn time(value: &Value) -> String {
    let ms = (value.as_f64().unwrap_or_default() * 1000.) as i64;
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.to_string())
        .unwrap_or_default()
}

fn header(row: &Value) -> String {
    let round = row["round"]
        .as_u64()
        .map(|n| format!(" round {n}"))
        .unwrap_or_default();
    let names = row["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    clean(&format!(
        "{} {}{} | {} | {} | {}",
        field(row, "id"),
        field(row, "status"),
        round,
        field(row, "subject"),
        names,
        time(&row["time"])
    ))
    .replace('\n', " ")
}

fn listing() -> Result<Vec<Value>> {
    let store = Store::open()?.into_view()?;
    let mut rows = vec![];
    for entry in store.local() {
        let (entry, meta) = store.snapshot(entry)?;
        rows.push(summary(&entry, &meta)?);
    }
    rows.sort_by(|a, b| field(a, "cwd").cmp(field(b, "cwd")));
    Ok(rows)
}

pub fn list() -> Result<()> {
    let rows = listing()?;
    let mut last = "";
    for row in &rows {
        let cwd = field(row, "cwd");
        if cwd != last {
            println!("{}", clean(cwd));
            last = cwd
        }
        println!("  {}", header(row));
    }
    Ok(())
}

struct View {
    row: Value,
    conclusion: String,
    items: Vec<Value>,
}

impl View {
    fn read(store: &store::View, entry: &Entry) -> Result<Self> {
        let (ref entry, meta) = store.snapshot(entry)?;
        let row = summary(entry, &meta)?;
        let mut items = messages(entry, &meta)?;
        for item in &mut items {
            if item["kind"] == "conclusion" || item["status"] == "starting" {
                continue;
            }
            let (path, index) = body_path(entry, item)?;
            let exists = path.try_exists()?;
            let job = &meta["jobs"][index];
            let expected = if item["kind"] == "request" {
                &job["request_bytes"]
            } else {
                &job["answer_bytes"]
            };
            if exists {
                // A concurrent append can extend the file past the version
                // advertised by the metadata we just read.
                let bytes = if item["status"] == "receiving" {
                    let Some(size) = expected.as_u64() else {
                        continue;
                    };
                    let mut bytes = Vec::new();
                    fs::File::open(path)?.take(size).read_to_end(&mut bytes)?;
                    bytes
                } else {
                    fs::read(path)?
                };
                if expected.as_u64() != Some(bytes.len() as u64) {
                    item["status"] = json!("missing");
                }
                item["text"] = json!(String::from_utf8_lossy(&bytes));
            } else if expected.is_number() {
                item["status"] = json!("missing");
            }
        }
        Ok(Self {
            row,
            items,
            conclusion: field(&meta, "conclusion").to_owned(),
        })
    }

    fn order_by(&mut self, key: &str) {
        self.items.sort_by(|a, b| {
            a[key]
                .as_f64()
                .unwrap_or_default()
                .total_cmp(&b[key].as_f64().unwrap_or_default())
        });
    }
}

fn message(item: &Value) -> String {
    let mut out = format!(
        "{} round {} | {} → {} | {} [{}]",
        time(&item["time"]),
        item["round"],
        field(item, "from"),
        field(item, "to"),
        field(item, "kind"),
        field(item, "status")
    );
    if let Some(text) = item["text"].as_str() {
        out.push('\n');
        out.push_str(text);
    }
    if item["status"] == "missing" {
        out.push_str("\n[missing from here]")
    }
    clean(&out)
}

pub fn show(id: &str) -> Result<()> {
    let mut view = {
        let store = Store::open()?.into_view()?;
        View::read(&store, store.find(id).context("Activity not found")?)?
    };
    view.order_by("time");
    println!("{}\n{}", clean(field(&view.row, "cwd")), header(&view.row));
    for item in &view.items {
        println!("\n{}", message(item))
    }
    if view.conclusion == "pending" {
        println!("\nmain conclusion: pending")
    }
    Ok(())
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

fn line_starts(text: &str, width: usize) -> Vec<usize> {
    let mut starts = vec![0];
    let mut cols = 0;
    for (i, ch) in text.char_indices() {
        if ch == '\n' {
            starts.push(i + 1);
            cols = 0;
            continue;
        }
        let w = ch.width().unwrap_or(0);
        if cols + w > width {
            starts.push(i);
            cols = 0;
        }
        cols += w;
    }
    starts
}

fn line<'a>(text: &'a str, starts: &[usize], i: usize) -> &'a str {
    text[starts[i]..starts.get(i + 1).copied().unwrap_or(text.len())].trim_end_matches('\n')
}

#[derive(Default)]
struct Reader {
    frozen: Option<usize>,
    text: String,
    starts: Vec<usize>,
    offset: usize,
    latest: f64,
    unread: usize,
}

impl Reader {
    fn layout(&mut self, view: &View, width: usize) {
        for item in &view.items {
            let updated = item["updated"].as_f64().unwrap_or_default();
            if updated > self.latest {
                if self.frozen.is_some() {
                    self.unread += 1
                }
                self.latest = updated;
            }
        }
        if self.frozen.is_none() {
            self.text = view
                .items
                .iter()
                .map(message)
                .collect::<Vec<_>>()
                .join("\n");
        }
        self.starts = line_starts(&self.text, width);
        if let Some(byte) = self.frozen {
            self.offset = self
                .starts
                .partition_point(|i| *i <= byte)
                .saturating_sub(1);
        }
    }

    fn lines(&self) -> impl Iterator<Item = &str> {
        (0..self.starts.len()).map(|i| line(&self.text, &self.starts, i))
    }

    fn scroll(&mut self, delta: isize, height: usize) {
        let end = self.starts.len().saturating_sub(height.max(1));
        let start = if self.frozen.is_none() {
            end
        } else {
            self.offset
        };
        self.offset = start.saturating_add_signed(delta).min(end);
        self.frozen = self.starts.get(self.offset).copied();
    }
}

fn draw(lines: &[String], width: usize, height: usize) -> Result<()> {
    let mut out = io::stdout().lock();
    queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
    for (i, text) in lines.iter().take(height).enumerate() {
        queue!(out, MoveTo(0, i as u16))?;
        write!(out, "{}", line(text, &line_starts(text, width), 0))?;
    }
    out.flush()?;
    Ok(())
}

fn key() -> Result<KeyCode> {
    if event::poll(Duration::from_millis(150))?
        && let Event::Key(k) = event::read()?
        && k.kind != KeyEventKind::Release
    {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return Ok(KeyCode::Char('q'));
        }
        return Ok(k.code);
    }
    Ok(KeyCode::Null)
}

pub fn watch(mut id: Option<String>) -> Result<()> {
    terminal::enable_raw_mode()?;
    let _screen = Screen;
    execute!(io::stdout(), EnterAlternateScreen, Hide)?;
    let mut selected = 0usize;
    let mut reader = Reader::default();
    loop {
        let (cols, rows) = terminal::size()?;
        let width = usize::from(cols.saturating_sub(1)).max(2);
        let height = usize::from(rows);
        if let Some(key_id) = &id {
            let mut view = {
                let store = Store::open()?.into_view()?;
                store
                    .find(key_id)
                    .map(|e| View::read(&store, e))
                    .transpose()?
            };
            let mut screen = vec![];
            if let Some(view) = &mut view {
                view.order_by("updated");
                reader.layout(view, width);
                let state = if reader.frozen.is_some() {
                    format!("paused | {} new", reader.unread)
                } else {
                    "following".into()
                };
                screen.push(format!(
                    "{state} | conclusion: {} | ↑↓ PgUp/Dn f follow Esc list q quit",
                    view.conclusion
                ));
                screen.push(clean(field(&view.row, "cwd")).replace('\n', " "));
                screen.push(header(&view.row));
            } else {
                screen.push("Activity not found | Esc list q quit".into())
            }
            let available = height.saturating_sub(screen.len());
            let start = if reader.frozen.is_none() {
                reader.starts.len().saturating_sub(available)
            } else {
                reader.offset
            };
            if view.is_some() {
                screen.extend(
                    reader
                        .lines()
                        .skip(start)
                        .take(available)
                        .map(str::to_owned),
                );
            }
            draw(&screen, width, height)?;
            match key()? {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Esc => {
                    id = None;
                    reader = Reader::default()
                }
                KeyCode::Char('f') => reader = Reader::default(),
                KeyCode::Up => reader.scroll(-1, available),
                KeyCode::Down => reader.scroll(1, available),
                KeyCode::PageUp => reader.scroll(-(available as isize), available),
                KeyCode::PageDown => reader.scroll(available as isize, available),
                KeyCode::Home => reader.scroll(isize::MIN, available),
                _ => (),
            }
        } else {
            let rows = listing()?;
            selected = selected.min(rows.len().saturating_sub(1));
            let mut screen = vec!["Activities | ↑↓ select Enter open q quit".into()];
            let count = (height.saturating_sub(1) / 2).max(1);
            for (i, row) in rows
                .iter()
                .enumerate()
                .skip((selected + 1).saturating_sub(count))
                .take(count)
            {
                screen.push(clean(field(row, "cwd")).replace('\n', " "));
                screen.push(format!(
                    "{} {}",
                    if i == selected { ">" } else { " " },
                    header(row)
                ));
            }
            draw(&screen, width, height)?;
            match key()? {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Up => selected = selected.saturating_sub(1),
                KeyCode::Down => selected += 1,
                KeyCode::Enter => id = rows.get(selected).map(|r| field(r, "id").to_owned()),
                _ => (),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrowing_a_paused_screen_keeps_the_anchor_and_all_text() {
        let mut reader = Reader::default();
        let view = View {
            row: Value::Null,
            conclusion: String::new(),
            items: vec![json!({"text":"before\n先頭abcdefgh末尾\nlast","updated":1})],
        };
        reader.layout(&view, 40);
        reader.scroll(-1, 1);
        reader.layout(&view, 5);
        let narrow = reader.lines().collect::<Vec<_>>();
        assert!(narrow[reader.offset].starts_with("先頭"));
        assert!(
            narrow
                .iter()
                .all(|s| unicode_width::UnicodeWidthStr::width(*s) <= 5)
        );
        assert_eq!(narrow[reader.offset..].concat(), "先頭abcdefgh末尾last");
    }
}
