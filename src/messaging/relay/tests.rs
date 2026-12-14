use super::*;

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
