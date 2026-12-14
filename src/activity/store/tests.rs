use super::*;
use crate::{
    NAME,
    storage::archive::{identity, read_index},
};
use std::{fs::Permissions, os::unix::fs::PermissionsExt};

#[test]
fn making_room_skips_live_and_protected_entries_and_stops_at_the_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store {
        lock: File::open(root.path())?,
        _roots: vec![],
        index: Index::new(),
        indexed: BTreeMap::new(),
        temporary: 0,
        root: root.path().to_owned(),
        entries: vec![],
        used: LIMIT,
    };
    for name in ["live", "old", "protected", "older", "new"] {
        let dir = root.path().join(name);
        fs::create_dir(&dir)?;
        store.entries.push(Entry {
            dir,
            updated: store.entries.len() as f64,
            running: name == "live",
            size: 10,
        });
    }
    store.room(20, &root.path().join("protected"))?;
    assert_eq!(store.used, LIMIT - 20);
    assert_eq!(
        store.entries.iter().map(Entry::id).collect::<Vec<_>>(),
        ["live", "protected", "new"]
    );
    assert!(!root.path().join("old").exists());
    assert!(!root.path().join("older").exists());
    Ok(())
}

#[test]
fn a_committed_conclusion_survives_failure_to_release_its_reservation() {
    let hub = tempfile::tempdir().unwrap();
    let archive = tempfile::tempdir().unwrap();
    let root = archive.path().join(NAME).join("activity");
    let dir = root.join("discussion");
    fs::create_dir_all(&dir).unwrap();
    let id = identity(&File::open(&root).unwrap()).unwrap();
    let mut store = Store {
        lock: File::open(hub.path()).unwrap(),
        _roots: vec![],
        index: Index::from([(root.clone(), (id, 0, 0))]),
        indexed: BTreeMap::from([(root.clone(), root.clone())]),
        temporary: 0,
        root: root.clone(),
        entries: vec![],
        used: 0,
    };
    let data = br#"{"conclusion":"recorded","text":"done"}"#;
    let size = data.len() as u64;
    store.reserve(&dir, size, size).unwrap();
    fs::set_permissions(hub.path(), Permissions::from_mode(0o500)).unwrap();
    let result = store.commit_reserved(&dir.join("meta"), data, 0);
    fs::set_permissions(hub.path(), Permissions::from_mode(0o700)).unwrap();
    assert_eq!(super::super::load(&dir).unwrap()["text"], "done");
    assert_eq!(
        read_index(&hub.path().join(".stores")).unwrap()[&root],
        (id, size, size)
    );
    result.unwrap();
}

#[test]
fn resume_between_listing_and_reading_does_not_report_a_gap() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("discussion");
    fs::create_dir(&dir).unwrap();
    let metadata = dir.join("meta");
    atomic(&metadata, br#"{"round":1,"jobs":[]}"#).unwrap();
    let entry = Entry::inspect(dir.clone()).unwrap();
    let lock = File::open(root.path()).unwrap();
    lock.lock().unwrap();
    let view = Store {
        lock,
        _roots: vec![],
        index: Index::new(),
        indexed: BTreeMap::new(),
        temporary: 0,
        root: root.path().to_owned(),
        entries: vec![entry],
        used: 0,
    }
    .into_view()
    .unwrap();
    let lease = File::open(&dir).unwrap();
    lease.lock().unwrap();
    atomic(
        &metadata,
        br#"{"round":2,"jobs":[{"round":2,"status":"starting"}]}"#,
    )
    .unwrap();
    let entry = view.local().next().unwrap();
    let (entry, meta) = view.snapshot(entry).unwrap();
    let items = super::super::messages(&entry, &meta, 0)
        .unwrap()
        .collect::<Vec<_>>();
    assert_eq!(items[0]["status"], "starting");
    drop(lease);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        view.snapshot_if_present(view.local().next().unwrap())
            .unwrap()
            .is_none()
    );
}

#[test]
fn keeping_a_view_open_does_not_hold_the_writers_lock() {
    let root = tempfile::tempdir().unwrap();
    let lock = File::open(root.path()).unwrap();
    lock.lock().unwrap();
    let current = File::open(root.path()).unwrap();
    let store = Store {
        lock,
        root: pinned(&current),
        _roots: vec![current],
        index: Index::new(),
        indexed: BTreeMap::new(),
        temporary: 0,
        entries: vec![],
        used: 0,
    };
    let view = store.into_view().unwrap();
    let writer = File::open(root.path()).unwrap();
    assert!(writer.try_lock().is_ok());
    drop(view);
}

#[test]
fn an_index_cannot_grant_cleanup_authority_for_arbitrary_directories() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("unrelated");
    fs::create_dir(&target).unwrap();
    let id = identity(&File::open(&target).unwrap()).unwrap();
    let index = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    for data in [json!([target]), json!({target.to_str().unwrap(): id})] {
        fs::write(index.path(), data.to_string()).unwrap();
        assert!(read_index(index.path()).is_err());
    }
}

#[test]
fn linked_or_publicly_writable_index_is_not_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    fs::write(file.path(), "{}").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(file.path(), &link).unwrap();
    assert!(read_index(&link).is_err());
    fs::set_permissions(file.path(), Permissions::from_mode(0o666)).unwrap();
    assert!(read_index(file.path()).is_err());
}

#[test]
fn suspended_observer_cannot_hold_up_delegation_past_the_lock_budget() {
    let dir = tempfile::tempdir().unwrap();
    let observer = File::open(dir.path()).unwrap();
    observer.lock().unwrap();
    let writer = File::open(dir.path()).unwrap();
    assert!(acquire(&writer, std::time::Duration::ZERO).is_err());
    drop(observer);
    assert!(acquire(&writer, std::time::Duration::ZERO).is_ok());
}

#[test]
fn expiry_includes_the_boundary_but_skips_live_work() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store {
        lock: File::open(root.path()).unwrap(),
        _roots: vec![],
        index: Index::new(),
        indexed: BTreeMap::new(),
        temporary: 0,
        root: root.path().to_owned(),
        entries: vec![],
        used: 0,
    };
    for (name, updated) in [("running", 1.), ("pending", 2.), ("newer", 3.)] {
        let dir = root.path().join(name);
        fs::create_dir(&dir).unwrap();
        store.entries.push(Entry {
            dir,
            updated,
            running: name == "running",
            size: 0,
        });
    }
    store.expire((DAYS * 86400) as f64 + 2.).unwrap();
    assert!(root.path().join("running").exists());
    assert!(!root.path().join("pending").exists());
    assert!(root.path().join("newer").exists());
}
