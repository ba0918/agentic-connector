use super::*;
use std::{future::poll_fn, pin::pin, task::Poll, time::Duration};
use tokio::time::advance;

#[tokio::test(start_paused = true)]
async fn only_due_jobs_cancel_while_the_other_answer_survives() {
    // Prevent automatic time jumps while the external fixture is doing I/O.
    let (guard, release) = tokio::sync::oneshot::channel::<()>();
    let blocker = tokio::task::spawn_blocking(move || release.blocking_recv());
    let dir = tempfile::tempdir_in(".").unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let peer = Path::new("tests/peer.py").canonicalize().unwrap();
    let (_send, rx) = watch::channel(false);
    let worker = |name: &'static str, idle: f64, total: f64, flag: &'static str| {
        let profile = json!({"command":"python3","args":["-B",peer,name,flag]});
        let mut row = json!({"cwd":cwd,"status":"starting"});
        let path = records::RecordPath::fixture(&cwd.join(format!("{name}.json")));
        let receiver = rx.clone();
        async move {
            let mut turn = Turn::new(
                &mut row,
                None,
                false,
                &path,
                &json!({"idle":idle,"total":total}),
            );
            let result = run(
                &mut turn,
                &json!({"model":"m"}),
                &profile,
                &json!({"prompt":"task"}),
                receiver,
            )
            .await;
            assert!(result.is_ok());
            row
        }
    };
    let mut batch = pin!(async {
        tokio::join!(
            worker("a", 10., 30., "wait"),
            worker("b", 20., 12., "wait"),
            worker("c", 30., 40., "normal")
        )
    });
    let saved = |name: &str| records::read(&cwd.join(format!("{name}.json"))).unwrap_or_default();
    poll_fn(|cx| {
        assert!(batch.as_mut().poll(cx).is_pending());
        if saved("a")["progress"]["kind"] == "message"
            && saved("b")["progress"]["kind"] == "message"
            && saved("c")["status"] == "answered"
        {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    advance(Duration::from_millis(10001)).await;
    poll_fn(|cx| {
        assert!(batch.as_mut().poll(cx).is_pending());
        if saved("a")["reason"] == "idle" {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    assert_eq!(saved("b")["status"], "running");
    advance(Duration::from_secs(2)).await;
    let ready = poll_fn(|cx| {
        let result = batch.as_mut().poll(cx);
        if result.is_ready() || saved("b")["status"] != "running" {
            Poll::Ready(result)
        } else {
            Poll::Pending
        }
    })
    .await;
    guard.send(()).unwrap();
    let _ = blocker.await;
    let (a, b, c) = match ready {
        Poll::Ready(rows) => rows,
        Poll::Pending => batch.await,
    };
    assert_eq!(a["status"], "cancelled");
    assert_eq!(a["reason"], "idle");
    assert_eq!(a["stopped"], true);
    assert_eq!(b["status"], "cancelled");
    assert_eq!(b["reason"], "total");
    assert_eq!(b["stopped"], true);
    assert!(a.get("answer").is_none() && b.get("answer").is_none());
    assert_eq!(c["answer"], "c");
    assert!(!cwd.join("cancel-c").exists());
}
#[tokio::test(start_paused = true)]
async fn a_load_permission_extends_idle_but_never_total() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let path = records::RecordPath::fixture(&dir.path().join("saved.json"));
    let old = json!({"session":"original","status":"answered"});
    let mut row = json!({"status":"starting"});
    let mut turn = Turn::new(
        &mut row,
        Some(&old),
        false,
        &path,
        &json!({"idle":10.,"total":14.}),
    );
    advance(Duration::from_secs(5)).await;
    assert!(turn.observe_permission(&json!("request"), false).is_ok());
    let original = records::read(&path).unwrap();
    assert_eq!(original["attempt"]["progress"]["kind"], "permission");
    assert_eq!(original["session"], "original");
    advance(Duration::from_secs(6)).await;
    assert!(turn.deadline().is_ok());
    advance(Duration::from_secs(3)).await;
    assert!(matches!(turn.deadline(), Err(Failure::Expired("total"))));
}
#[tokio::test(start_paused = true)]
async fn history_expired_before_initialization_preserves_unknown_work() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let path = records::RecordPath::fixture(&dir.path().join("saved.json"));
    let old = json!({"session":"original","status":"unknown"});
    records::save(&path, &old).unwrap();
    let mut row = json!({"status":"starting","cwd":dir.path()});
    let mut expired = {
        let limits = json!({"idle":10.,"total":20.});
        let turn = Turn::new(&mut row, Some(&old), true, &path, &limits);
        advance(Duration::from_secs(10)).await;
        turn
    };
    let profile = json!({"command":"python3","args":["-B",Path::new("tests/peer.py").canonicalize().unwrap(),"a","stall-load"]});
    let (_tx, rx) = watch::channel(false);
    assert!(
        run(&mut expired, &json!({}), &profile, &json!({}), rx)
            .await
            .is_ok()
    );
    assert_eq!(row["reason"], "idle");
    assert_eq!(row["stopped"], false);
    assert_eq!(records::read(&path).unwrap(), old);
    assert!(!dir.path().join("cancel-a").exists());
}
