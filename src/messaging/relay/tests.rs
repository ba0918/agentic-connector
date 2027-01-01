use super::*;

#[test]
fn unavailable_views_keep_titles_and_paths_off_the_wire() -> anyhow::Result<()> {
    let mut hub = Hub::default();
    let (out, _reader) = UnixStream::pair()?;
    hub.add(1, out);
    hub.input(1, &json!({"product":"opencode"}));
    let args = json!({"service":"tui","session":"s","cwd":"/private-project","title":"private-topic","proof":"view","binding":"signed","undo":true});
    let joined = hub.join(1, &args);
    let mut router = Router::default();
    router.open("other")?;
    let epoch = router.open("here")?.to_owned();
    let mut batch = hub.network(json!({"epoch":epoch,"id":"here","name":"desk"}));
    for available in [false, true, false] {
        let wire = batch.to_string();
        for text in ["private-topic", "/private-project"] {
            assert_eq!(wire.contains(text), available);
        }
        let reply = router.exchange("here", "desk", &batch)?;
        let peers = router.exchange("other", "phone", &json!({"peers":[],"commands":[]}))?;
        assert_eq!(
            peers["peers"].as_array().unwrap().len(),
            usize::from(available)
        );
        if available {
            hub.leave(1, false);
        } else {
            hub.peers.get_mut(string(&joined, "id")).unwrap().undo = false;
        }
        batch = hub.network(reply);
    }
    Ok(())
}

#[test]
fn expired_resume_reports_an_unavailable_destination() -> std::io::Result<()> {
    use std::io::{BufRead, BufReader};
    let mut hub = Hub::default();
    let (socket, reader) = UnixStream::pair()?;
    hub.add(0, socket);
    let since = Instant::now();
    hub.challenges.insert(
        "check".into(),
        Challenge {
            caller: 0,
            pause_generation: Some(1),
            peer: "other".into(),
            screens: HashSet::from([1]),
            request: json!({"tag":"resume"}),
            since,
        },
    );
    hub.expire_at(since + Duration::from_secs(5));
    drop(hub);
    let mut line = String::new();
    BufReader::new(reader).read_line(&mut line)?;
    assert_eq!(
        serde_json::from_str::<Value>(&line)?,
        json!({"tag":"resume","error":"unavailable"})
    );
    Ok(())
}

#[test]
fn expired_view_cannot_reclaim_participation() -> std::io::Result<()> {
    let mut hub = Hub::default();
    let (socket, _reader) = UnixStream::pair()?;
    hub.add(0, socket.try_clone()?);
    hub.input(0, &json!({"product":"dsh"}));
    hub.add(1, socket.try_clone()?);
    hub.input(1, &json!({"product":"dsh"}));
    let view =
        json!({"session":"a","service":"web","proof":"old","cwd":"/work","binding":"private"});
    let before = hub.join(1, &view);
    let other = hub.join(
        0,
        &json!({"session":"b","service":"web","proof":"other","cwd":"/work","binding":"private"}),
    );
    hub.store_thread(Thread {
        subject: "topic".into(),
        turn: Turn::default(),
        record: ThreadRecord {
            receipts: Default::default(),
            id: "discussion".into(),
            parties: [string(&before, "id").into(), string(&other, "id").into()],
            last: "proposal".into(),
            delivery: "delivered",
            reason: "",
            archive: None,
        },
        originals: None,
        pending: None,
        continuation: None,
    });
    hub.remove(1);
    let View::Disconnected(lost) = hub.peers[string(&before, "id")].views["old"] else {
        panic!("expected a disconnected view");
    };
    hub.expire_at(lost + Duration::from_secs(299));
    assert!(hub.peers.contains_key(string(&before, "id")));
    hub.expire_at(lost + Duration::from_secs(300));
    assert_eq!(hub.closed["discussion"].reason, "disconnected");
    hub.add(2, socket);
    hub.input(2, &json!({"product":"dsh"}));
    assert_ne!(hub.join(2, &view)["id"], before["id"]);
    Ok(())
}

#[test]
fn another_codex_screen_confirms_a_resume_after_the_first_one_exits() -> std::io::Result<()> {
    let mut hub = Hub::default();
    let (socket, _reader) = UnixStream::pair()?;
    let mut peers = vec![];
    for (id, session, proof) in [(0, "a", "a"), (1, "b", "first"), (2, "b", "second")] {
        hub.add(id, socket.try_clone()?);
        hub.input(id, &json!({"product":"codex"}));
        let view = json!({"session":session,"service":"daemon","proof":proof,"cwd":"/work","binding":"private"});
        peers.push(string(&hub.join(id, &view), "id").to_owned());
    }
    let mut turn = Turn::default();
    turn.delivered(Kind::Proposal, "proposal");
    turn.state = State::Paused;
    hub.store_thread(Thread {
        subject: "topic".into(),
        turn,
        record: ThreadRecord {
            receipts: Default::default(),
            id: "discussion".into(),
            parties: [peers[0].clone(), peers[1].clone()],
            last: "proposal".into(),
            delivery: "delivered",
            reason: "",
            archive: None,
        },
        originals: None,
        pending: None,
        continuation: Some(Continuation {
            early: vec![],
            token: "token".into(),
            screen: 1,
            caller: 0,
            request: json!({"tag":"resume"}),
            since: Instant::now(),
        }),
    });
    hub.remove(1);
    let report = json!({"thread":"discussion","control":"token","status":"delivered"});
    hub.input(2, &json!({"method":"continued","params":report}));
    assert_eq!(hub.threads["discussion"].turn.label(), "open");
    Ok(())
}
