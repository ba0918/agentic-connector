use super::{Reader, field, list_screen, listing};
use anyhow::Result;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    terminal::{
        self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate,
        EnterAlternateScreen, LeaveAlternateScreen,
    },
};
use std::{
    io::{self, Write},
    os::unix::fs::MetadataExt,
    time::{Duration, Instant, SystemTime},
};
struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Default)]
pub(super) struct Display {
    previous: Vec<String>,
    size: (u16, u16),
}

impl Display {
    pub(super) fn draw(
        &mut self,
        out: &mut impl Write,
        mut lines: Vec<String>,
        size: (u16, u16),
    ) -> Result<()> {
        let height = usize::from(size.1);
        lines.truncate(height);
        let resized = self.size != size;
        let count = if resized {
            height
        } else {
            lines.len().max(self.previous.len())
        };
        let mut frame = Vec::new();
        for i in 0..count {
            if !resized && self.previous.get(i) == lines.get(i) {
                continue;
            }
            if frame.is_empty() {
                queue!(frame, BeginSynchronizedUpdate)?;
            }
            queue!(frame, MoveTo(0, i as u16))?;
            if let Some(text) = lines.get(i) {
                frame.extend_from_slice(text.as_bytes());
            }
            queue!(frame, Clear(ClearType::UntilNewLine))?;
        }
        if !frame.is_empty() {
            queue!(frame, EndSynchronizedUpdate)?;
            out.write_all(&frame)?;
            out.flush()?;
        }
        self.size = size;
        self.previous = lines;
        Ok(())
    }
}

type Stamp = Option<(u64, SystemTime)>;

// Reservations, commits and pruning atomically replace the account index.
// A lease can also disappear without a write, so periodically recheck it.
fn stamp(path: &std::path::Path) -> Stamp {
    let meta = path.metadata().ok()?;
    Some((meta.ino(), meta.modified().ok()?))
}

pub(super) struct Refresh {
    start: Instant,
    initial: Stamp,
}

impl Refresh {
    pub(super) fn new(start: Instant, initial: Stamp) -> Self {
        Self { start, initial }
    }

    pub(super) fn due(&self, now: Instant, current: Stamp) -> bool {
        self.initial != current || now.duration_since(self.start) >= Duration::from_secs(2)
    }

    fn key(&self, path: &std::path::Path) -> Result<KeyCode> {
        loop {
            if event::poll(Duration::from_millis(150))? {
                match event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => {
                        if k.modifiers.contains(KeyModifiers::CONTROL)
                            && k.code == KeyCode::Char('c')
                        {
                            return Ok(KeyCode::Char('q'));
                        }
                        return Ok(k.code);
                    }
                    Event::Resize(..) => return Ok(KeyCode::Null),
                    _ => (),
                }
            }
            if self.due(Instant::now(), stamp(path)) {
                return Ok(KeyCode::Null);
            }
        }
    }
}

pub fn watch(mut id: Option<String>) -> Result<()> {
    terminal::enable_raw_mode()?;
    let _screen = Screen;
    execute!(io::stdout(), EnterAlternateScreen, Hide)?;
    let mut selected = 0usize;
    let mut reader = Reader::default();
    let mut display = Display::default();
    let color = std::env::var_os("NO_COLOR").is_none_or(|s| s.is_empty());
    let index = crate::storage::coordinator()?.join(".stores");
    loop {
        let refresh = Refresh::new(Instant::now(), stamp(&index));
        let size @ (cols, rows) = terminal::size()?;
        let width = usize::from(cols.saturating_sub(1)).max(2);
        let height = usize::from(rows);
        if let Some(key_id) = &id {
            let (screen, available) = reader.screen(key_id, width, height, color)?;
            display.draw(&mut io::stdout().lock(), screen, size)?;
            match refresh.key(&index)? {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Esc => {
                    id = None;
                    reader = Reader::default()
                }
                KeyCode::End | KeyCode::Char('f') => reader = Reader::default(),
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
            let screen = list_screen(&rows, selected, width, height, color);
            display.draw(&mut io::stdout().lock(), screen, size)?;
            match refresh.key(&index)? {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Up => selected = selected.saturating_sub(1),
                KeyCode::Down => selected += 1,
                KeyCode::Enter => id = rows.get(selected).map(|r| field(r, "id").to_owned()),
                _ => (),
            }
        }
    }
}
