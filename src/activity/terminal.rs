use super::{Store, body_file, messages, store, store::Entry, summary};
use crate::{Value, json};
use anyhow::{Context, Result};
use std::{fs, io::Read};
mod watch;
use unicode_width::UnicodeWidthChar;
pub use watch::watch;
mod format;
use format::Text;

fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\r' => (),
            '\t' => out.push_str("    "),
            c if c.is_control() && c != '\n' => out.push('�'),
            c => out.push(c),
        }
    }
    out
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

fn product(main: &Value) -> String {
    let product = field(main, "product");
    main["machine"]
        .as_str()
        .map_or_else(|| product.into(), |machine| format!("{machine}:{product}"))
}

fn header(row: &Value) -> String {
    if row["thread"].is_string() {
        return clean(&format!(
            "{} {} | {} | {} {} ↔ {} {} | {}",
            field(row, "id"),
            field(row, "status"),
            field(row, "subject"),
            product(&row["mains"][0]),
            field(row, "cwd"),
            product(&row["mains"][1]),
            field(row, "peer_cwd"),
            time(&row["time"])
        ))
        .replace('\n', " ");
    }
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
        let Some((entry, meta)) = store.snapshot_if_present(entry)? else {
            continue;
        };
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

#[derive(Clone, Copy)]
enum ReadMode {
    WithBodies,
    UpdatesOnly,
}

struct View {
    row: Value,
    conclusion: String,
    items: Vec<Value>,
}

impl View {
    fn read(store: &store::View, entry: &Entry, mode: ReadMode) -> Result<Self> {
        let (ref entry, mut meta) = store.snapshot(entry)?;
        let row = summary(entry, &meta)?;
        let mut items: Vec<_> = messages(entry, &meta, 0)?.collect();
        if matches!(mode, ReadMode::WithBodies) {
            Self::load_bodies(entry, &mut meta, &mut items)?;
        }
        Ok(Self {
            row,
            items,
            conclusion: field(&meta, "conclusion").to_owned(),
        })
    }

    fn load_bodies(entry: &Entry, meta: &mut Value, items: &mut [Value]) -> Result<()> {
        for item in items {
            if item["kind"] == "conclusion" && meta["thread"].is_null() {
                item["text"] = meta["text"].take();
                continue;
            }
            if item["status"] == "starting" {
                continue;
            }
            let (path, expected) = body_file(entry, meta, item)?;
            if path.try_exists()? {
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
                item["text"] =
                    Value::String(String::from_utf8(bytes).unwrap_or_else(|err| {
                        String::from_utf8_lossy(err.as_bytes()).into_owned()
                    }));
            } else if expected.is_number() {
                item["status"] = json!("missing");
            }
        }
        Ok(())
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

fn speaker(row: &Value, id: &str) -> String {
    let Some(main) = row["mains"]
        .as_array()
        .and_then(|mains| mains.iter().find(|main| main["id"] == id))
    else {
        return id.to_owned();
    };
    format!("{} {} ({id})", product(main), field(main, "cwd")).replace('\n', " ")
}

fn message(row: &Value, item: &Value) -> String {
    let round = item["round"]
        .as_u64()
        .map(|n| format!(" round {n}"))
        .unwrap_or_default();
    let mut out = format!(
        "{}{round} | {} → {} | {} [{}]",
        time(&item["time"]),
        speaker(row, field(item, "from")),
        speaker(row, field(item, "to")),
        field(item, "kind"),
        field(item, "status")
    );
    if let Some(delivery) = item["delivery"].as_str() {
        out.push_str(&format!(" [{delivery}]"));
    }
    if let Some(text) = item["text"].as_str() {
        out.push('\n');
        out.push_str(text);
    }
    if item["status"] == "missing" {
        out.push_str("\n[missing from here]")
    }
    clean(&out)
}

fn locations(row: &Value) -> String {
    let cwd = field(row, "cwd");
    match row["peer_cwd"].as_str() {
        Some(peer) => format!("{cwd} ↔ {peer}"),
        None => cwd.to_owned(),
    }
}

pub fn show(id: &str) -> Result<()> {
    let mut view = {
        let store = Store::open()?.into_view()?;
        View::read(
            &store,
            store.find(id).context("Activity not found")?,
            ReadMode::WithBodies,
        )?
    };
    view.order_by("time");
    println!("{}\n{}", clean(field(&view.row, "cwd")), header(&view.row));
    for item in &view.items {
        println!("\n{}", message(&view.row, item))
    }
    if view.conclusion == "pending" {
        println!("\nmain conclusion: pending")
    }
    Ok(())
}

fn line_breaks(text: &str, width: usize) -> impl Iterator<Item = usize> {
    let mut cols = 0;
    text.char_indices().filter_map(move |(i, ch)| {
        if ch == '\n' {
            cols = 0;
            return Some(i + 1);
        }
        let w = ch.width().unwrap_or(0);
        cols += w;
        if cols > width {
            cols = w;
            return Some(i);
        }
        None
    })
}

fn line_starts(text: &str, width: usize) -> Vec<usize> {
    std::iter::once(0).chain(line_breaks(text, width)).collect()
}

fn line<'a>(text: &'a str, starts: &[usize], i: usize) -> &'a str {
    text[starts[i]..starts.get(i + 1).copied().unwrap_or(text.len())].trim_end_matches('\n')
}

#[derive(Default)]
struct Reader {
    frozen: Option<usize>,
    body: Text,
    starts: Vec<usize>,
    width: usize,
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
            self.body = Text::conversation(view);
        }
        if self.frozen.is_none() || self.width != width {
            self.width = width;
            self.starts = line_starts(&self.body.text, width);
        }
    }

    fn offset(&self, height: usize) -> usize {
        match self.frozen {
            Some(byte) => self
                .starts
                .partition_point(|i| *i <= byte)
                .saturating_sub(1),
            None => self.starts.len().saturating_sub(height),
        }
    }

    fn lines(&self, color: bool) -> impl Iterator<Item = String> + '_ {
        (0..self.starts.len()).map(move |i| {
            let len = line(&self.body.text, &self.starts, i).len();
            self.body.render(self.starts[i], len, color)
        })
    }

    fn scroll(&mut self, delta: isize, height: usize) {
        let end = self.starts.len().saturating_sub(height.max(1));
        let offset = self
            .offset(height.max(1))
            .saturating_add_signed(delta)
            .min(end);
        if offset == end {
            self.frozen = None;
            self.unread = 0;
        } else {
            self.frozen = self.starts.get(offset).copied();
        }
    }
}

impl Reader {
    fn screen(
        &mut self,
        key_id: &str,
        width: usize,
        height: usize,
        color: bool,
    ) -> Result<(Vec<String>, usize)> {
        let mode = if self.frozen.is_some() {
            ReadMode::UpdatesOnly
        } else {
            ReadMode::WithBodies
        };
        let view = {
            let store = Store::open()?.into_view()?;
            store
                .find(key_id)
                .map(|e| store::if_present(View::read(&store, e, mode)))
                .transpose()?
                .flatten()
        };
        let Some(mut view) = view else {
            let notice = Text::detail("Activity not found | Esc list q quit").clipped(width, color);
            return Ok((vec![notice], height.saturating_sub(1)));
        };
        view.order_by("updated");
        self.layout(&view, width.min(112));
        let mut screen = vec![
            Text::title(&view.row, false).clipped(width, color),
            Text::detail(&format!("{}  ·  {}", locations(&view.row), key_id)).clipped(width, color),
            Text::controls(self.frozen.is_some(), self.unread, &view.conclusion)
                .clipped(width, color),
        ];
        let available = height.saturating_sub(screen.len());
        screen.extend(
            self.lines(color)
                .skip(self.offset(available))
                .take(available),
        );
        Ok((screen, available))
    }
}

fn list_screen(
    rows: &[Value],
    selected: usize,
    width: usize,
    height: usize,
    color: bool,
) -> Vec<String> {
    let mut screen =
        vec![Text::detail("Activities  │  ↑↓ select   Enter open   q quit").clipped(width, color)];
    let count = (height.saturating_sub(1) / 3).max(1);
    for (i, row) in rows
        .iter()
        .enumerate()
        .skip((selected + 1).saturating_sub(count))
        .take(count)
    {
        screen.push(Text::title(row, i == selected).clipped(width, color));
        screen.push(Text::detail(&locations(row)).clipped(width, color));
        screen.push(
            Text::detail(&format!("{}  ·  {}", field(row, "id"), time(&row["time"])))
                .clipped(width, color),
        );
    }
    screen
}

#[cfg(test)]
mod tests;
