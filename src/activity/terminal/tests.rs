use super::watch::Display;
use super::*;

#[test]
fn code_indentation_and_crlf_survive_terminal_sanitizing() {
    assert_eq!(clean("x\r\n\ty\x1b[0m"), "x\n    y�[0m");
}

#[test]
fn watch_refreshes_on_changes_and_periodically_checks_for_lost_leases() {
    let start = std::time::Instant::now();
    let stamp = Some((1, std::time::SystemTime::UNIX_EPOCH));
    let refresh = watch::Refresh::new(start, stamp);
    assert!(!refresh.due(start + std::time::Duration::from_millis(150), stamp));
    assert!(refresh.due(start + std::time::Duration::from_millis(300), None));
    assert!(refresh.due(start + std::time::Duration::from_secs(3), None));
}

#[test]
fn thread_speakers_identify_their_working_directory() {
    let row = json!({"thread":"t","mains":[{"id":"left","cwd":"/one","product":"opencode"},{"id":"right","cwd":"/two","product":"opencode"}]});
    let item =
        json!({"kind":"answer","from":"right","to":"left","status":"delivered","text":"body"});
    let view = View {
        row,
        items: vec![item],
        conclusion: String::new(),
    };
    for body in [
        Text::conversation(&view).text,
        message(&view.row, &view.items[0]),
    ] {
        assert!(
            body.find("/two")
                .zip(body.find("/one"))
                .is_some_and(|(from, to)| from < to)
        );
    }
}

#[test]
fn watch_distinguishes_thread_turns_and_both_locations() {
    let row = json!({"id":"a","thread":"t","cwd":"/one","peer_cwd":"/two","status":"waiting"});
    let rows = list_screen(std::slice::from_ref(&row), 0, 120, 20, false).join("\n");
    assert!(rows.contains("/one") && rows.contains("/two"));
    for kind in ["proposal", "question", "waiting", "answer", "conclusion"] {
        let item = json!({"kind":kind,"message":"m","status":"delivered","text":"body"});
        let view = View {
            row: row.clone(),
            items: vec![item],
            conclusion: String::new(),
        };
        assert!(Text::conversation(&view).text.to_lowercase().contains(kind));
    }
}

#[test]
fn idle_frames_write_nothing_and_shorter_frames_erase_only_stale_rows() -> Result<()> {
    let mut display = Display::default();
    let mut out = Vec::new();
    let rows = vec![
        "unchanged".to_owned(),
        "first answer".to_owned(),
        "tail".to_owned(),
    ];
    display.draw(&mut out, rows.clone(), (80, 24))?;
    out.clear();
    display.draw(&mut out, rows, (80, 24))?;
    assert!(out.is_empty());
    display.draw(&mut out, vec!["unchanged".into(), "next".into()], (80, 24))?;
    let text = String::from_utf8(out)?;
    assert!(text.contains("next"));
    assert!(!text.contains("unchanged") && !text.contains("\x1b[2J"));
    assert!(text.contains("\x1b[3;1H"));
    Ok(())
}

#[test]
fn watch_formats_emphasis_but_preserves_literal_code_and_partial_markdown() {
    let mut reader = Reader::default();
    let item = json!({"kind":"answer","from":"claude","to":"main","round":1,
        "status":"receiving","text":"**結論** `**a**` と **途中\n```\n**code**\n```\n\u{001b}[2J"});
    let view = View {
        row: Value::Null,
        conclusion: String::new(),
        items: vec![item.clone()],
    };
    reader.layout(&view, 80);
    assert!(reader.body.text.contains("結論 **a** と **途中"));
    assert!(reader.body.text.contains("**code**"));
    assert!(!reader.body.text.contains('\x1b'));
    assert!(message(&view.row, &item).contains("**結論**"));
}

#[test]
fn scrolling_at_the_bottom_does_not_hide_the_next_round() {
    for (height, moves) in [(40, &[1][..]), (40, &[-1]), (2, &[-1, 1]), (2, &[-1, 2])] {
        let mut reader = Reader::default();
        let mut view = View {
            row: Value::Null,
            conclusion: "pending".into(),
            items: vec![json!({"text":"first\nsecond\nthird","round":1,"updated":1})],
        };
        reader.layout(&view, 80);
        for delta in moves {
            reader.scroll(*delta, height);
        }
        view.items
            .push(json!({"text":"next round","round":2,"updated":2}));
        reader.layout(&view, 80);
        assert!(
            reader.body.text.ends_with("next round"),
            "{height} rows, {moves:?}"
        );
        assert_eq!(reader.unread, 0);
    }
}

#[test]
fn reading_history_holds_position_until_scrolling_back_to_the_bottom() {
    let mut reader = Reader::default();
    let mut view = View {
        row: Value::Null,
        conclusion: "pending".into(),
        items: vec![json!({"text":"first\nsecond\nthird","round":1,"updated":1})],
    };
    reader.layout(&view, 80);
    reader.scroll(-1, 2);
    view.items
        .push(json!({"text":"next round","round":2,"updated":2}));
    reader.layout(&view, 80);
    assert_eq!(
        reader.lines(false).nth(reader.offset(2)).as_deref(),
        Some("first")
    );
    assert_eq!(reader.unread, 1);
    reader.scroll(1, 2);
    reader.layout(&view, 80);
    assert!(reader.body.text.ends_with("next round"));
    assert_eq!(reader.unread, 0);
}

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
    let narrow = reader.lines(false).collect::<Vec<_>>();
    assert!(narrow[reader.offset(1)].starts_with("先頭"));
    assert!(
        narrow
            .iter()
            .all(|s| unicode_width::UnicodeWidthStr::width(s.as_str()) <= 5)
    );
    assert_eq!(narrow[reader.offset(1)..].concat(), "先頭abcdefgh末尾last");
}
