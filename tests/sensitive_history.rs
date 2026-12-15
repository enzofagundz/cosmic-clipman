// SPDX-License-Identifier: Apache-2.0

use cosmic_clipman::store::DB_FILE_NAME;
use cosmic_clipman::store::Store;

fn legacy_store(dir: &std::path::Path) -> Store {
    let mut store = Store::open_in(dir).unwrap();
    store.insert_text("legacy secret", false, 1.0).unwrap();
    store
        .insert_text("pinned legacy secret", false, 1.0)
        .unwrap();
    store.set_pin(2, true).unwrap();
    rusqlite::Connection::open(dir.join(DB_FILE_NAME))
        .unwrap()
        .execute("UPDATE entries SET sensitive = 1", [])
        .unwrap();
    store
}

#[test]
fn new_sensitive_text_is_not_persisted_even_without_a_caller_flag() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store
        .insert_text("Authorization: Bearer Abcdefghijk123xyz", false, 1.0)
        .unwrap();
    assert_eq!(store.count().unwrap(), 0);
    drop(store);
    assert_eq!(Store::open_in(dir.path()).unwrap().count().unwrap(), 0);
}

#[test]
fn recapturing_a_legacy_sensitive_clip_does_not_refresh_or_reclassify_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = legacy_store(dir.path());
    let before = store.list(10).unwrap();
    store.insert_text("legacy secret", false, 20.0).unwrap();
    store
        .insert_text("pinned legacy secret", true, 20.0)
        .unwrap();
    assert_eq!(store.list(10).unwrap(), before);
    drop(store);
    let mut store = Store::open_in(dir.path()).unwrap();
    assert_eq!(store.list(10).unwrap(), before);
    assert_eq!(store.purge_expired_sensitive(31.0, 30).unwrap(), 0);
    assert_eq!(store.purge_expired_sensitive(32.0, 30).unwrap(), 1);
    assert!(store.get(2).unwrap().unwrap().pinned);
}

#[test]
fn legacy_sensitive_content_is_not_searchable_but_remains_readable() {
    let dir = tempfile::tempdir().unwrap();
    let store = legacy_store(dir.path());
    assert!(store.search("legacy", 10).unwrap().is_empty());
    for item in store.list(10).unwrap() {
        assert!(!item.matches("legacy"));
        assert!(item.matches(""));
        assert!(item.matches("  "));
        assert_eq!(store.get(item.id).unwrap().unwrap().text, item.text);
    }
}

#[test]
fn legacy_sensitive_pins_cannot_be_added_but_can_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = legacy_store(dir.path());
    store.set_pin(1, true).unwrap();
    assert!(!store.get(1).unwrap().unwrap().pinned);
    assert!(store.get(2).unwrap().unwrap().pinned);
    store.set_pin(2, false).unwrap();
    assert!(!store.get(2).unwrap().unwrap().pinned);
    assert!(store.delete(2).unwrap());
    assert!(store.get(2).unwrap().is_none());
    assert_eq!(store.clear_unpinned().unwrap(), 1);
}

#[test]
fn a_secret_marked_mixed_offer_is_rejected_without_receiving_payloads() {
    let offered = [
        "image/png".into(),
        "text/plain".into(),
        "x-kde-passwordManagerHint".into(),
    ];
    let mut received = false;
    let text = cosmic_clipman::watcher::read_text_offer(&offered, |_| {
        received = true;
        Some(std::io::Cursor::new(b"ordinary text"))
    });
    assert_eq!(text, None);
    assert!(!received);
}

#[test]
fn heuristic_sensitive_text_rejects_a_mixed_offer_before_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    let offered = ["image/png".into(), "text/plain".into()];
    let original = b"Authorization: Bearer Abcdefghijk123xyz";
    let text = cosmic_clipman::watcher::read_text_offer(&offered, |mime| {
        assert_eq!(mime, "text/plain");
        Some(std::io::Cursor::new(original))
    });
    assert_eq!(text, None);
    if let Some(text) = text {
        store.insert_text(&text, false, 1.0).unwrap();
    }
    assert!(store.list(10).unwrap().is_empty());
    assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
        let entry = entry.unwrap();
        let name = entry.file_name();
        name.to_string_lossy().starts_with("history.db")
            || (name == "images" && std::fs::read_dir(entry.path()).unwrap().next().is_none())
    }));
}

#[test]
fn caller_marked_secrets_are_skipped_without_changing_existing_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store.insert_text("ordinary text", false, 1.0).unwrap();
    let before = store.list(10).unwrap();
    store.insert_text("ordinary text", true, 2.0).unwrap();
    store.insert_text("new marked secret", true, 3.0).unwrap();
    assert_eq!(store.list(10).unwrap(), before);
}

#[test]
fn ordinary_mixed_offer_keeps_the_existing_text_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    let offered = [
        "image/png".into(),
        "text/plain".into(),
        "UTF8_STRING".into(),
    ];
    let text = cosmic_clipman::watcher::read_text_offer(&offered, |mime| {
        assert_eq!(mime, "UTF8_STRING");
        Some(std::io::Cursor::new(b"ordinary text"))
    })
    .unwrap();
    assert_eq!(text, "ordinary text");
    store.insert_text(&text, false, 1.0).unwrap();
    store.insert_text(&text, false, 2.0).unwrap();
    drop(store);
    let store = Store::open_in(dir.path()).unwrap();
    assert_eq!(store.count().unwrap(), 1);
    let item = store.get(1).unwrap().unwrap();
    assert_eq!(item.text.as_bytes(), b"ordinary text");
    assert_eq!(item.accessed_at, 2.0);
    assert!(!item.sensitive);
    assert!(item.matches("ordinary"));
}
