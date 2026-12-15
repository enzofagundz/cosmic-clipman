// SPDX-License-Identifier: Apache-2.0

use std::io::{Cursor, Read};

use cosmic_clipman::domain::Payload;
use cosmic_clipman::store::{Insert, Store};
use cosmic_clipman::watcher::read_offer;
use std::os::unix::fs::PermissionsExt;

fn png() -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==")
        .unwrap()
}

#[test]
fn png_wins_a_mixed_offer_after_secret_checks() {
    let offered = vec!["text/plain".into(), "image/png".into()];
    let payload = read_offer(&offered, |mime| {
        Some(Cursor::new(match mime {
            "text/plain" => b"ordinary text".as_slice(),
            "image/png" => b"original png bytes".as_slice(),
            _ => panic!("unexpected MIME"),
        }))
    })
    .unwrap();
    assert_eq!(
        payload,
        Payload::Image {
            mime: "image/png".into(),
            bytes: b"original png bytes".to_vec(),
        }
    );
    assert!(
        read_offer(&offered, |mime| {
            assert_eq!(mime, "text/plain");
            Some(Cursor::new(b"Authorization: Bearer Abcdefghijk123xyz"))
        })
        .is_none()
    );
    let marked = vec!["image/png".into(), "x-kde-passwordManagerHint".into()];
    assert!(read_offer::<Cursor<Vec<u8>>>(&marked, |_| panic!("must not read")).is_none());
}

#[test]
fn png_round_trip_is_private_deduplicated_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let original = png();
    let mut store = Store::open_in(dir.path()).unwrap();
    let selected = read_offer(&["text/plain".into(), "image/png".into()], |mime| {
        Some(Cursor::new(if mime == "image/png" {
            original.as_slice()
        } else {
            b"ordinary description".as_slice()
        }))
    })
    .unwrap();
    let Payload::Image { mime, bytes } = selected else {
        panic!("expected image");
    };
    assert_eq!(
        store.insert_image(&mime, &bytes, false, 1.0).unwrap(),
        Insert::New(1)
    );
    assert_eq!(
        store
            .insert_image("image/png", &original, false, 2.0)
            .unwrap(),
        Insert::Bumped(1)
    );
    let item = store.get(1).unwrap().unwrap();
    let info = item.image.unwrap();
    assert_eq!((info.width, info.height), (1, 1));
    assert_eq!(info.mime, "image/png");
    let path = dir.path().join("images").join(&info.hash);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(store.search("png", 10).unwrap().is_empty());
    assert!(!store.get(1).unwrap().unwrap().matches("png"));
    let thumbnail = store.thumbnail(1).unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (1, 1));
    assert_eq!(thumbnail.rgba, [255, 0, 0, 255]);
    drop(store);
    let store = Store::open_in(dir.path()).unwrap();
    assert_eq!(store.count().unwrap(), 1);
    assert_eq!(
        store.restore(1).unwrap(),
        Payload::Image {
            mime: "image/png".into(),
            bytes: original
        }
    );
}

#[test]
fn image_files_follow_delete_clear_and_shared_retention() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    let original = png();
    store
        .insert_image("image/png", &original, false, 0.0)
        .unwrap();
    let hash = store.get(1).unwrap().unwrap().image.unwrap().hash;
    let path = dir.path().join("images").join(hash);
    store.set_pin(1, true).unwrap();
    for i in 0..501 {
        store
            .insert_text(&format!("ordinary clip {i}"), false, i as f64 + 1.0)
            .unwrap();
    }
    assert_eq!(store.count().unwrap(), 501);
    assert!(path.exists());
    assert_eq!(store.clear_unpinned().unwrap(), 500);
    assert!(path.exists());
    assert!(store.delete(1).unwrap());
    assert!(!path.exists());
    store
        .insert_image("image/png", &original, false, 0.0)
        .unwrap();
    assert_eq!(store.clear_unpinned().unwrap(), 1);
    assert!(!path.exists());
    store
        .insert_image("image/png", &original, false, 0.0)
        .unwrap();
    for i in 0..500 {
        store
            .insert_text(&format!("new clip {i}"), false, i as f64 + 1.0)
            .unwrap();
    }
    assert_eq!(store.count().unwrap(), 500);
    assert!(!path.exists());
}

fn full_size_png(tag: u8) -> Vec<u8> {
    let mut bytes = png();
    bytes.resize(10 * 1024 * 1024, tag);
    bytes
}

#[test]
fn image_budget_counts_pins_and_evicts_only_oldest_unpinned_images() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    for tag in 0..25 {
        store
            .insert_image("image/png", &full_size_png(tag), false, tag as f64)
            .unwrap();
        store.set_pin(tag as i64 + 1, true).unwrap();
    }
    assert!(
        store
            .insert_image("image/png", &full_size_png(25), false, 30.0)
            .is_err()
    );
    assert_eq!(store.count().unwrap(), 25);
    assert_eq!(
        std::fs::read_dir(dir.path().join("images"))
            .unwrap()
            .count(),
        25
    );
    store.set_pin(1, false).unwrap();
    store.set_pin(2, false).unwrap();
    store.touch(1, 40.0).unwrap();
    store
        .insert_image("image/png", &full_size_png(25), false, 50.0)
        .unwrap();
    assert!(store.get(2).unwrap().is_none());
    assert!(store.get(1).unwrap().is_some());
    assert_eq!(store.count().unwrap(), 25);
    assert_eq!(
        std::fs::read_dir(dir.path().join("images"))
            .unwrap()
            .count(),
        25
    );
    assert_eq!(
        store
            .list(100)
            .unwrap()
            .iter()
            .filter(|item| item.pinned)
            .count(),
        23
    );
}

#[test]
fn restart_reconciles_interrupted_image_writes_without_removing_live_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store.insert_image("image/png", &png(), false, 1.0).unwrap();
    let hash = store.get(1).unwrap().unwrap().image.unwrap().hash;
    drop(store);
    let images = dir.path().join("images");
    let orphan = images.join("a".repeat(64));
    std::fs::write(&orphan, b"interrupted image write").unwrap();
    let staged = images.join(".image-interrupted");
    std::fs::write(&staged, b"partial write").unwrap();
    let store = Store::open_in(dir.path()).unwrap();
    assert!(!orphan.exists());
    assert!(!staged.exists());
    assert!(images.join(hash).exists());
    assert!(store.restore(1).is_ok());
}

#[test]
fn png_capture_obeys_incognito_self_copy_and_repeat_gates() {
    use cosmic_clipman::watcher::{Gate, Shared, capture_offer};
    use std::time::{Duration, Instant};
    let shared = Shared::default();
    let mut gate = Gate::default();
    let now = Instant::now();
    let offered = ["image/png".into()];
    shared.set_incognito(true);
    assert!(
        capture_offer::<Cursor<Vec<u8>>>(&shared, &mut gate, now, &offered, |_| panic!("paused"))
            .is_none()
    );
    shared.set_incognito(false);
    shared.arm_self_copy(now);
    assert!(
        capture_offer::<Cursor<Vec<u8>>>(&shared, &mut gate, now, &offered, |_| panic!(
            "self-copy"
        ))
        .is_none()
    );
    assert!(
        capture_offer(&shared, &mut gate, now, &offered, |_| Some(Cursor::new(
            png()
        )))
        .is_some()
    );
    assert!(
        capture_offer(
            &shared,
            &mut gate,
            now + Duration::from_millis(50),
            &offered,
            |_| Some(Cursor::new(png()))
        )
        .is_none()
    );
    assert!(
        capture_offer(
            &shared,
            &mut gate,
            now + Duration::from_millis(150),
            &offered,
            |_| Some(Cursor::new(png()))
        )
        .is_some()
    );
}

#[test]
fn mixed_png_checks_every_supported_text_representation() {
    let offered = [
        "image/png".into(),
        "UTF8_STRING".into(),
        "text/plain".into(),
    ];
    let result = read_offer(&offered, |mime| {
        Some(Cursor::new(match mime {
            "UTF8_STRING" => b"ordinary alias".as_slice(),
            "text/plain" => b"Authorization: Bearer Abcdefghijk123xyz".as_slice(),
            "image/png" => panic!("must reject before receiving image"),
            _ => panic!("unexpected MIME"),
        }))
    });
    assert!(result.is_none());
}

struct Unreadable;

impl Read for Unreadable {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("unreadable text offer"))
    }
}

#[test]
fn mixed_offer_fails_closed_on_unreadable_or_oversized_text() {
    for image_mime in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
        let offered = [image_mime.into(), "text/plain".into()];
        assert!(
            read_offer::<Unreadable>(&offered, |mime| {
                assert_eq!(mime, "text/plain");
                Some(Unreadable)
            })
            .is_none(),
            "{image_mime} accepted an unreadable text representation"
        );
        assert!(
            read_offer::<Cursor<Vec<u8>>>(&offered, |mime| {
                assert_eq!(mime, "text/plain");
                None
            })
            .is_none(),
            "{image_mime} accepted a missing text representation"
        );
    }
    let offered = ["image/png".into(), "text/plain".into()];
    let oversized = vec![b'x'; cosmic_clipman::domain::MAX_PAYLOAD_BYTES + 1];
    assert!(
        read_offer(&offered, |mime| {
            assert_eq!(mime, "text/plain");
            Some(Cursor::new(oversized.clone()))
        })
        .is_none(),
        "image accepted an oversized text representation"
    );
}

#[test]
fn invalid_corrupt_and_oversized_images_do_not_change_history_or_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store.insert_text("keep existing text", false, 1.0).unwrap();
    let before = store.list(10).unwrap();
    assert!(
        store
            .insert_image("image/jpeg", &png(), false, 2.0)
            .is_err()
    );
    assert!(
        store
            .insert_image("image/png", b"not a png", false, 2.0)
            .is_err()
    );
    let mut corrupt = png();
    corrupt.truncate(corrupt.len() - 20);
    assert!(
        store
            .insert_image("image/png", &corrupt, false, 2.0)
            .is_err()
    );
    let mut oversized = full_size_png(0);
    oversized.push(0);
    assert!(
        store
            .insert_image("image/png", &oversized, false, 2.0)
            .is_err()
    );
    assert_eq!(store.list(10).unwrap(), before);
    assert_eq!(
        std::fs::read_dir(dir.path().join("images"))
            .unwrap()
            .count(),
        0
    );
    assert!(
        store
            .insert_image("image/png", &full_size_png(1), false, 2.0)
            .is_ok()
    );
}

fn dimensions_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = png();
    bytes[16..20].copy_from_slice(&width.to_be_bytes());
    bytes[20..24].copy_from_slice(&height.to_be_bytes());
    let mut crc = !0u32;
    for byte in &bytes[12..29] {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    bytes[29..33].copy_from_slice(&(!crc).to_be_bytes());
    bytes
}

#[test]
fn decoded_pixel_limit_is_checked_from_dimensions_before_inflation() {
    assert_eq!(
        cosmic_clipman::images::dimensions(&dimensions_header(8000, 5000), "image/png").unwrap(),
        (8000, 5000)
    );
    assert!(
        cosmic_clipman::images::dimensions(&dimensions_header(8001, 5000), "image/png").is_err()
    );
    assert!(
        cosmic_clipman::images::dimensions(&dimensions_header(u32::MAX, u32::MAX), "image/png")
            .is_err()
    );
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    assert!(
        store
            .insert_image("image/png", &dimensions_header(8001, 5000), false, 1.0)
            .is_err()
    );
    assert_eq!(store.count().unwrap(), 0);
    assert_eq!(
        std::fs::read_dir(dir.path().join("images"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn write_and_database_failures_keep_prior_history_without_partial_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store.insert_text("keep", false, 1.0).unwrap();
    let before = store.list(10).unwrap();
    let images = dir.path().join("images");
    let saved = dir.path().join("saved-images");
    std::fs::rename(&images, &saved).unwrap();
    std::fs::write(&images, b"not a directory").unwrap();
    assert!(store.insert_image("image/png", &png(), false, 2.0).is_err());
    assert_eq!(store.list(10).unwrap(), before);
    std::fs::remove_file(&images).unwrap();
    std::fs::rename(&saved, &images).unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER refuse_image BEFORE INSERT ON entries
         WHEN NEW.content_type = 'image' BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    assert!(store.insert_image("image/png", &png(), false, 2.0).is_err());
    assert_eq!(store.list(10).unwrap(), before);
    assert_eq!(std::fs::read_dir(images).unwrap().count(), 0);
}

#[test]
fn missing_or_changed_images_fail_restoration_without_changing_the_item() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store.insert_image("image/png", &png(), false, 1.0).unwrap();
    let item = store.get(1).unwrap().unwrap();
    let path = dir
        .path()
        .join("images")
        .join(&item.image.as_ref().unwrap().hash);
    std::fs::write(&path, b"changed").unwrap();
    assert!(store.restore(1).is_err());
    assert!(store.thumbnail(1).is_err());
    assert_eq!(store.get(1).unwrap().unwrap(), item);
    std::fs::remove_file(path).unwrap();
    assert!(store.restore(1).is_err());
    assert_eq!(store.get(1).unwrap().unwrap(), item);
}

#[test]
fn deletion_errors_are_reported_and_pending_cleanup_recovers_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store.insert_image("image/png", &png(), false, 1.0).unwrap();
    let hash = store.get(1).unwrap().unwrap().image.unwrap().hash;
    let path = dir.path().join("images").join(hash);
    let conn = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER refuse_delete BEFORE DELETE ON entries
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    assert!(store.delete(1).is_err());
    assert!(path.exists());
    assert!(store.get(1).unwrap().is_some());
    conn.execute_batch("DROP TRIGGER refuse_delete;").unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(store.delete(1).is_err());
    assert!(store.get(1).unwrap().is_none());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, b"remaining original").unwrap();
    drop(store);
    let store = Store::open_in(dir.path()).unwrap();
    assert!(!path.exists());
    assert_eq!(store.count().unwrap(), 0);
}

#[test]
fn explicitly_sensitive_image_payloads_are_rejected_before_any_file_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    assert_eq!(
        store
            .insert_image("image/png", b"marked secret image", true, 1.0)
            .unwrap(),
        Insert::Skipped
    );
    assert_eq!(store.count().unwrap(), 0);
    assert_eq!(
        std::fs::read_dir(dir.path().join("images"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn a_failed_retention_transaction_keeps_the_previous_mixed_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store.insert_image("image/png", &png(), false, 0.0).unwrap();
    for index in 0..499 {
        store
            .insert_text(&format!("clip {index}"), false, index as f64 + 1.0)
            .unwrap();
    }
    let before = store.list(1000).unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER refuse_delete BEFORE DELETE ON entries
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    assert!(store.insert_text("new clip", false, 1000.0).is_err());
    assert_eq!(store.count().unwrap(), 500);
    assert_eq!(store.list(1000).unwrap(), before);
    assert!(store.restore(1).is_ok());
}

#[test]
fn thumbnails_are_static_rgba_with_a_bounded_edge() {
    let pixels = image::RgbaImage::from_pixel(512, 128, image::Rgba([255, 0, 0, 255]));
    let mut encoded = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(pixels)
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
    let thumbnail = cosmic_clipman::images::thumbnail(encoded.get_ref(), "image/png").unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (256, 64));
    assert_eq!(thumbnail.rgba.len(), 256 * 64 * 4);
    assert!(
        thumbnail
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == [255, 0, 0, 255])
    );
}

#[test]
fn upgrading_text_history_preserves_legacy_sensitive_rows_and_pins() {
    let dir = tempfile::tempdir().unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE entries (
            id INTEGER PRIMARY KEY AUTOINCREMENT, content_type TEXT NOT NULL,
            content_text TEXT, content_hash TEXT NOT NULL UNIQUE,
            pinned INTEGER NOT NULL DEFAULT 0, sensitive INTEGER NOT NULL DEFAULT 0,
            created_at REAL NOT NULL, accessed_at REAL NOT NULL);
         INSERT INTO entries VALUES (1, 'text', 'legacy sensitive', 'old-hash', 1, 1, 1.0, 2.0);
         PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(conn);
    let mut store = Store::open_in(dir.path()).unwrap();
    let old = store.get(1).unwrap().unwrap();
    assert_eq!(old.text, "legacy sensitive");
    assert!(old.pinned && old.sensitive && old.image.is_none());
    assert_eq!((old.created_at, old.accessed_at), (1.0, 2.0));
    assert_eq!(store.purge_expired_sensitive(100.0, 30).unwrap(), 0);
    store.insert_image("image/png", &png(), false, 3.0).unwrap();
    assert_eq!(store.get(1).unwrap().unwrap(), old);
    assert!(Store::open_in(dir.path()).is_err());
}

#[test]
fn an_empty_text_representation_does_not_hide_a_valid_png() {
    let original = png();
    let payload = read_offer(&["image/png".into(), "text/plain".into()], |mime| {
        Some(Cursor::new(if mime == "image/png" {
            original.as_slice()
        } else {
            b""
        }))
    });
    assert_eq!(
        payload,
        Some(Payload::Image {
            mime: "image/png".into(),
            bytes: original
        })
    );
}
