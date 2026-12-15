// SPDX-License-Identifier: Apache-2.0

use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;

use cosmic_clipman::domain::Payload;
use cosmic_clipman::store::{Insert, Store};
use cosmic_clipman::watcher::read_offer;
use image::ImageFormat;

fn encoded(format: ImageFormat) -> Vec<u8> {
    encoded_color(format, [255, 0, 0])
}

fn encoded_color(format: ImageFormat, color: [u8; 3]) -> Vec<u8> {
    let pixels = image::RgbImage::from_pixel(2, 1, image::Rgb(color));
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(pixels)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

#[test]
fn jpeg_round_trip_keeps_original_mime_bytes_and_private_files() {
    let original = encoded(ImageFormat::Jpeg);
    let payload = read_offer(&["text/plain".into(), "image/jpeg".into()], |mime| {
        Some(Cursor::new(if mime == "image/jpeg" {
            original.as_slice()
        } else {
            b"description"
        }))
    })
    .unwrap();
    assert_eq!(
        payload,
        Payload::Image {
            mime: "image/jpeg".into(),
            bytes: original.clone()
        }
    );
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    assert_eq!(
        store
            .insert_image("image/jpeg", &original, false, 1.0)
            .unwrap(),
        Insert::New(1)
    );
    assert_eq!(
        store
            .insert_image("image/jpeg", &original, false, 2.0)
            .unwrap(),
        Insert::Bumped(1)
    );
    let item = store.get(1).unwrap().unwrap();
    let info = item.image.unwrap();
    assert_eq!((info.width, info.height), (2, 1));
    assert_eq!(info.mime, "image/jpeg");
    assert_eq!(
        std::fs::metadata(dir.path().join("images").join(info.hash))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let thumbnail = store.thumbnail(1).unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (2, 1));
    assert_eq!(thumbnail.rgba.len(), 8);
    assert!(store.search("jpeg", 10).unwrap().is_empty());
    drop(store);
    let store = Store::open_in(dir.path()).unwrap();
    assert_eq!(store.restore(1).unwrap(), payload);
}

#[test]
fn webp_round_trip_restores_originals_and_uses_static_rgba() {
    let original = encoded(ImageFormat::WebP);
    let payload = read_offer(&["image/jpeg".into(), "image/webp".into()], |mime| {
        assert_eq!(mime, "image/webp");
        Some(Cursor::new(original.as_slice()))
    })
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store
        .insert_image("image/webp", payload.bytes(), false, 1.0)
        .unwrap();
    let thumbnail = store.thumbnail(1).unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (2, 1));
    assert_eq!(thumbnail.rgba, [255, 0, 0, 255, 255, 0, 0, 255]);
    drop(store);
    let store = Store::open_in(dir.path()).unwrap();
    assert_eq!(
        store.restore(1).unwrap(),
        Payload::Image {
            mime: "image/webp".into(),
            bytes: original
        }
    );
}

fn animated_gif() -> Vec<u8> {
    let mut output = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut output);
        encoder
            .encode_frames(
                [[255, 0, 0, 255], [0, 0, 255, 255]]
                    .into_iter()
                    .map(|color| {
                        image::Frame::new(image::RgbaImage::from_pixel(2, 1, image::Rgba(color)))
                    }),
            )
            .unwrap();
    }
    output
}

#[test]
fn animated_gif_restores_all_original_bytes_but_thumbnails_only_first_frame() {
    let original = animated_gif();
    let payload = read_offer(&["text/plain".into(), "image/gif".into()], |mime| {
        Some(Cursor::new(if mime == "image/gif" {
            original.as_slice()
        } else {
            b"description"
        }))
    })
    .unwrap();
    assert!(matches!(payload, Payload::Image { .. }));
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store
        .insert_image("image/gif", payload.bytes(), false, 1.0)
        .unwrap();
    let thumbnail = store.thumbnail(1).unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (2, 1));
    assert_eq!(thumbnail.rgba, [255, 0, 0, 255, 255, 0, 0, 255]);
    drop(store);
    let store = Store::open_in(dir.path()).unwrap();
    assert_eq!(
        store.restore(1).unwrap(),
        Payload::Image {
            mime: "image/gif".into(),
            bytes: original
        }
    );
}

#[test]
fn gif_checks_later_frame_dimensions_without_decoding_the_animation() {
    let mut bomb = animated_gif();
    let descriptor = bomb
        .windows(9)
        .rposition(|bytes| bytes == [0x2c, 0, 0, 0, 0, 2, 0, 1, 0])
        .unwrap();
    bomb[descriptor + 5..descriptor + 9].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    assert!(cosmic_clipman::images::dimensions(&bomb, "image/gif").is_err());
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store.insert_text("keep", false, 1.0).unwrap();
    assert!(store.insert_image("image/gif", &bomb, false, 2.0).is_err());
    assert_eq!(store.count().unwrap(), 1);
    assert_eq!(
        std::fs::read_dir(dir.path().join("images"))
            .unwrap()
            .count(),
        0
    );
}

fn webp_chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = kind.to_vec();
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        bytes.push(0);
    }
    bytes
}

fn animated_webp() -> Vec<u8> {
    let mut chunks = webp_chunk(b"VP8X", &[2, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
    chunks.extend(webp_chunk(b"ANIM", &[0; 6]));
    for color in [[255, 0, 0], [0, 0, 255]] {
        let mut frame = vec![0; 16];
        frame[6] = 1;
        frame[12] = 10;
        frame[15] = 2;
        frame.extend_from_slice(&encoded_color(ImageFormat::WebP, color)[12..]);
        chunks.extend(webp_chunk(b"ANMF", &frame));
    }
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&(chunks.len() as u32 + 4).to_le_bytes());
    bytes.extend_from_slice(b"WEBP");
    bytes.extend(chunks);
    bytes
}

#[test]
fn webp_checks_later_frame_bounds_before_decoding_any_pixels() {
    let mut bomb = animated_webp();
    let frame = bomb.windows(4).rposition(|bytes| bytes == b"ANMF").unwrap();
    bomb[frame + 14..frame + 20].fill(0xff);
    assert!(cosmic_clipman::images::dimensions(&bomb, "image/webp").is_err());
}

#[test]
fn webp_animation_flag_must_agree_with_frame_chunks() {
    let mut bytes = animated_webp();
    bytes[20] &= !2;
    assert!(cosmic_clipman::images::dimensions(&bytes, "image/webp").is_err());
    assert!(cosmic_clipman::images::validate(bytes, "image/webp".into()).is_err());
}

#[test]
fn a_truncated_jpeg_is_not_accepted_as_a_new_history_item() {
    let mut truncated = encoded(ImageFormat::Jpeg);
    truncated.truncate(truncated.len() - 2);
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    assert!(
        store
            .insert_image("image/jpeg", &truncated, false, 1.0)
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
fn jpeg_and_gif_require_their_end_marker_at_the_last_byte() {
    for (mime, format) in [
        ("image/jpeg", ImageFormat::Jpeg),
        ("image/gif", ImageFormat::Gif),
    ] {
        let mut bytes = encoded(format);
        bytes.push(0);
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_in(dir.path()).unwrap();
        assert!(
            cosmic_clipman::images::dimensions(&bytes, mime).is_err(),
            "{mime} accepted trailing bytes after its terminator"
        );
        assert!(
            store.insert_image(mime, &bytes, false, 1.0).is_err(),
            "{mime} accepted trailing bytes after its terminator"
        );
        assert_eq!(store.count().unwrap(), 0);
        assert_eq!(
            std::fs::read_dir(dir.path().join("images"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn animated_webp_preserves_animation_bytes_and_only_thumbnails_the_first_frame() {
    let original = animated_webp();
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    store
        .insert_image("image/webp", &original, false, 1.0)
        .unwrap();
    let thumbnail = store.thumbnail(1).unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (2, 1));
    assert_eq!(thumbnail.rgba, [255, 0, 0, 255, 255, 0, 0, 255]);
    drop(store);
    let store = Store::open_in(dir.path()).unwrap();
    assert_eq!(
        store.restore(1).unwrap(),
        Payload::Image {
            mime: "image/webp".into(),
            bytes: original
        }
    );
}

#[test]
fn image_precedence_is_independent_of_offer_order_and_always_above_text() {
    let cases: &[(&[&str], &str)] = &[
        (&["text/plain", "image/gif"], "image/gif"),
        (&["image/gif", "image/jpeg", "text/plain"], "image/jpeg"),
        (&["image/jpeg", "text/plain", "image/webp"], "image/webp"),
        (&["image/webp", "image/png", "text/plain"], "image/png"),
        (&["image/gif", "image/png"], "image/png"),
        (&["image/jpeg", "image/png"], "image/png"),
        (&["image/gif", "image/webp"], "image/webp"),
        (
            &[
                "image/gif",
                "image/jpeg",
                "image/webp",
                "text/plain",
                "image/png",
            ],
            "image/png",
        ),
        (&["text/plain", "image/png"], "image/png"),
        (&["text/plain", "image/jpeg"], "image/jpeg"),
        (&["text/plain", "image/webp"], "image/webp"),
    ];
    for (offered, expected) in cases {
        let offered: Vec<String> = offered.iter().map(|mime| (*mime).into()).collect();
        let mut image_reads = 0;
        let payload = read_offer(&offered, |mime| {
            if mime.starts_with("image/") {
                image_reads += 1;
                assert_eq!(mime, *expected);
            }
            Some(Cursor::new(b"ordinary payload"))
        })
        .unwrap();
        assert_eq!(
            payload,
            Payload::Image {
                mime: (*expected).into(),
                bytes: b"ordinary payload".to_vec()
            }
        );
        assert_eq!(image_reads, 1);
    }
}

#[test]
fn every_image_format_rejects_secret_markers_and_sensitive_text_aliases() {
    for mime in ["image/png", "image/webp", "image/jpeg", "image/gif"] {
        assert!(
            read_offer::<Cursor<Vec<u8>>>(
                &[mime.into(), "x-kde-passwordManagerHint".into()],
                |_| panic!("must not receive secret"),
            )
            .is_none()
        );
        let offered = [mime.into(), "UTF8_STRING".into(), "text/plain".into()];
        assert!(
            read_offer(&offered, |received| {
                Some(Cursor::new(match received {
                    "UTF8_STRING" => b"ordinary alias".as_slice(),
                    "text/plain" => b"Authorization: Bearer Abcdefghijk123xyz".as_slice(),
                    _ => panic!("must reject before receiving image"),
                }))
            })
            .is_none()
        );
    }
}

#[test]
fn all_codecs_validate_content_mime_and_reject_corrupt_payloads_without_writes() {
    let formats = [
        ("image/png", ImageFormat::Png),
        ("image/jpeg", ImageFormat::Jpeg),
        ("image/webp", ImageFormat::WebP),
        ("image/gif", ImageFormat::Gif),
    ];
    for (mime, format) in formats {
        let original = encoded(format);
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_in(dir.path()).unwrap();
        for wrong in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
            if wrong != mime {
                assert!(store.insert_image(wrong, &original, false, 1.0).is_err());
            }
        }
        assert!(
            store
                .insert_image(mime, &original[..original.len() / 2], false, 1.0)
                .is_err()
        );
        assert_eq!(store.count().unwrap(), 0);
        assert_eq!(
            std::fs::read_dir(dir.path().join("images"))
                .unwrap()
                .count(),
            0
        );
        store.insert_image(mime, &original, false, 1.0).unwrap();
        assert_eq!(
            store.get(1).unwrap().unwrap().image.unwrap().byte_len,
            original.len() as u64
        );
        assert_eq!(
            store.restore(1).unwrap(),
            Payload::Image {
                mime: mime.into(),
                bytes: original
            }
        );
        assert_eq!(store.clear_unpinned().unwrap(), 1);
        assert_eq!(
            std::fs::read_dir(dir.path().join("images"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn all_codecs_keep_exact_pixel_boundaries_before_pixel_decode() {
    let mut jpeg = encoded(ImageFormat::Jpeg);
    let sof = jpeg
        .windows(2)
        .position(|bytes| bytes == [0xff, 0xc0])
        .unwrap();
    jpeg[sof + 5..sof + 7].copy_from_slice(&5000u16.to_be_bytes());
    jpeg[sof + 7..sof + 9].copy_from_slice(&8000u16.to_be_bytes());
    let mut gif = animated_gif();
    gif[6..8].copy_from_slice(&4000u16.to_le_bytes());
    gif[8..10].copy_from_slice(&5000u16.to_le_bytes());
    let mut webp = animated_webp();
    webp[24..27].copy_from_slice(&3999u32.to_le_bytes()[..3]);
    webp[27..30].copy_from_slice(&4999u32.to_le_bytes()[..3]);
    for (mime, bytes, expected) in [
        ("image/jpeg", &jpeg, (8000, 5000)),
        ("image/gif", &gif, (4000, 5000)),
        ("image/webp", &webp, (4000, 5000)),
    ] {
        assert_eq!(
            cosmic_clipman::images::dimensions(bytes, mime).unwrap(),
            expected
        );
    }
    jpeg[sof + 7..sof + 9].copy_from_slice(&8001u16.to_be_bytes());
    gif[6..8].copy_from_slice(&4001u16.to_le_bytes());
    webp[24..27].copy_from_slice(&4000u32.to_le_bytes()[..3]);
    for (mime, bytes) in [
        ("image/jpeg", &jpeg),
        ("image/gif", &gif),
        ("image/webp", &webp),
    ] {
        assert!(cosmic_clipman::images::dimensions(bytes, mime).is_err());
    }
}

#[test]
fn webp_checks_embedded_bitstream_dimensions_and_complete_container_framing() {
    let mut inconsistent = animated_webp();
    let chunk = inconsistent
        .windows(4)
        .rposition(|bytes| bytes == b"VP8L")
        .unwrap();
    inconsistent[chunk + 9..chunk + 13].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
    assert!(cosmic_clipman::images::dimensions(&inconsistent, "image/webp").is_err());
    let mut truncated = animated_webp();
    truncated.pop();
    assert!(cosmic_clipman::images::dimensions(&truncated, "image/webp").is_err());
    let mut gif = animated_gif();
    gif.pop();
    assert!(cosmic_clipman::images::dimensions(&gif, "image/gif").is_err());
}

fn padded_to_limit(format: ImageFormat) -> Vec<u8> {
    let mut bytes = encoded(format);
    let extra = 10 * 1024 * 1024 - bytes.len();
    match format {
        ImageFormat::Jpeg => {
            let mut padded = bytes[..2].to_vec();
            let mut remaining = extra;
            while remaining > 0 {
                let mut total = remaining.min(65537);
                if (1..4).contains(&(remaining - total)) {
                    total -= 4;
                }
                padded.extend_from_slice(&[0xff, 0xfe]);
                padded.extend_from_slice(&((total - 2) as u16).to_be_bytes());
                padded.resize(padded.len() + total - 4, 0);
                remaining -= total;
            }
            padded.extend_from_slice(&bytes[2..]);
            padded
        }
        ImageFormat::WebP => {
            bytes.extend(webp_chunk(b"JUNK", &vec![0; extra - 8]));
            let size = bytes.len() as u32 - 8;
            bytes[4..8].copy_from_slice(&size.to_le_bytes());
            bytes
        }
        ImageFormat::Gif => {
            bytes.pop();
            bytes.extend_from_slice(&[0x21, 0xfe]);
            let mut remaining = extra - 3;
            while remaining > 0 {
                let mut total = remaining.min(256);
                if remaining - total == 1 {
                    total -= 1;
                }
                bytes.push((total - 1) as u8);
                bytes.resize(bytes.len() + total - 1, 0);
                remaining -= total;
            }
            bytes.extend_from_slice(&[0, 0x3b]);
            bytes
        }
        _ => panic!("unsupported padding fixture"),
    }
}

#[test]
fn additional_formats_accept_exact_file_limit_and_reject_one_byte_above_it() {
    for (mime, format) in [
        ("image/jpeg", ImageFormat::Jpeg),
        ("image/webp", ImageFormat::WebP),
        ("image/gif", ImageFormat::Gif),
    ] {
        let mut bytes = padded_to_limit(format);
        assert_eq!(bytes.len(), 10 * 1024 * 1024);
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_in(dir.path()).unwrap();
        store.insert_image(mime, &bytes, false, 1.0).unwrap();
        assert_eq!(store.restore(1).unwrap().bytes(), bytes);
        bytes.push(0);
        assert!(store.insert_image(mime, &bytes, false, 2.0).is_err());
        assert_eq!(store.count().unwrap(), 1);
        assert_eq!(
            std::fs::read_dir(dir.path().join("images"))
                .unwrap()
                .count(),
            1
        );
    }
}

#[test]
fn additional_formats_share_the_existing_byte_budget_and_preserve_pins() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    for tag in 0..25 {
        let mut bytes = encoded(ImageFormat::Png);
        bytes.resize(10 * 1024 * 1024, tag);
        store
            .insert_image("image/png", &bytes, false, tag as f64)
            .unwrap();
        store.set_pin(tag as i64 + 1, true).unwrap();
    }
    let formats = [
        ("image/jpeg", ImageFormat::Jpeg),
        ("image/webp", ImageFormat::WebP),
        ("image/gif", ImageFormat::Gif),
    ];
    for (mime, format) in formats {
        let error = store
            .insert_image(mime, &encoded(format), false, 30.0)
            .unwrap_err();
        assert_eq!(error.to_string(), "image budget exhausted by pinned items");
    }
    assert_eq!(store.count().unwrap(), 25);
    store.set_pin(1, false).unwrap();
    for (mime, format) in formats {
        store
            .insert_image(mime, &encoded(format), false, 30.0)
            .unwrap();
    }
    assert!(store.get(1).unwrap().is_none());
    let items = store.list(100).unwrap();
    assert_eq!(items.iter().filter(|item| item.pinned).count(), 24);
    assert_eq!(items.len(), 27);
    assert!(
        items
            .iter()
            .map(|item| item.image.as_ref().unwrap().byte_len)
            .sum::<u64>()
            <= 250 * 1024 * 1024
    );
    assert_eq!(
        std::fs::read_dir(dir.path().join("images"))
            .unwrap()
            .count(),
        27
    );
}

#[test]
fn additional_formats_keep_database_and_read_failure_guards() {
    for (mime, format) in [
        ("image/jpeg", ImageFormat::Jpeg),
        ("image/webp", ImageFormat::WebP),
        ("image/gif", ImageFormat::Gif),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_in(dir.path()).unwrap();
        store.insert_text("keep", false, 1.0).unwrap();
        let before = store.list(10).unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER refuse_image BEFORE INSERT ON entries WHEN NEW.content_type = 'image'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
        assert!(
            store
                .insert_image(mime, &encoded(format), false, 2.0)
                .is_err()
        );
        assert_eq!(store.list(10).unwrap(), before);
        assert_eq!(
            std::fs::read_dir(dir.path().join("images"))
                .unwrap()
                .count(),
            0
        );
        conn.execute_batch("DROP TRIGGER refuse_image;").unwrap();
        store
            .insert_image(mime, &encoded(format), false, 2.0)
            .unwrap();
        let item = store.get(2).unwrap().unwrap();
        let path = dir
            .path()
            .join("images")
            .join(&item.image.as_ref().unwrap().hash);
        std::fs::remove_file(path).unwrap();
        assert!(store.restore(2).is_err());
        assert_eq!(store.get(2).unwrap().unwrap(), item);
    }
}

#[test]
fn corrupt_compressed_second_frames_never_reach_history_or_files() {
    let mut gif = animated_gif();
    let frame = gif
        .windows(9)
        .rposition(|part| part == [0x2c, 0, 0, 0, 0, 2, 0, 1, 0])
        .unwrap();
    let palette = if gif[frame + 9] & 0x80 != 0 {
        3 * (1usize << ((gif[frame + 9] & 7) + 1))
    } else {
        0
    };
    let block = frame + 11 + palette;
    let size = gif[block] as usize;
    gif[block + 1..block + 1 + size].fill(0xff);
    let mut webp = animated_webp();
    let chunk = webp.windows(4).rposition(|part| part == b"VP8L").unwrap();
    let size = u32::from_le_bytes(webp[chunk + 4..chunk + 8].try_into().unwrap()) as usize;
    webp[chunk + 13..chunk + 8 + size].fill(0xff);
    for (mime, bytes) in [("image/gif", gif), ("image/webp", webp)] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_in(dir.path()).unwrap();
        assert!(
            store.insert_image(mime, &bytes, false, 1.0).is_err(),
            "{mime}"
        );
        assert_eq!(store.count().unwrap(), 0);
        assert_eq!(
            std::fs::read_dir(dir.path().join("images"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn validated_images_recheck_budget_after_pins_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    for tag in 0..25 {
        let mut bytes = encoded(ImageFormat::Png);
        bytes.resize(10 * 1024 * 1024, tag);
        store
            .insert_image("image/png", &bytes, false, tag as f64)
            .unwrap();
    }
    let input =
        cosmic_clipman::images::inspect(encoded(ImageFormat::Jpeg), "image/jpeg".into()).unwrap();
    store
        .preflight_image(input.hash(), input.byte_len())
        .unwrap();
    let validated = input.validate().unwrap();
    for id in 1..=25 {
        store.set_pin(id, true).unwrap();
    }
    assert!(store.insert_validated_image(&validated, 30.0).is_err());
    assert_eq!(store.count().unwrap(), 25);
    assert_eq!(
        std::fs::read_dir(dir.path().join("images"))
            .unwrap()
            .count(),
        25
    );
}

#[test]
fn animations_validate_exactly_forty_million_cumulative_pixels_and_reject_more() {
    let mut gif = animated_gif();
    gif[6..8].copy_from_slice(&4000u16.to_le_bytes());
    gif[8..10].copy_from_slice(&5000u16.to_le_bytes());
    let mut webp = animated_webp();
    webp[24..27].copy_from_slice(&3999u32.to_le_bytes()[..3]);
    webp[27..30].copy_from_slice(&4999u32.to_le_bytes()[..3]);
    for (mime, mut bytes) in [("image/gif", gif), ("image/webp", webp)] {
        let validated = cosmic_clipman::images::validate(bytes.clone(), mime.into()).unwrap();
        assert_eq!(validated.dimensions(), (4000, 5000));
        assert_eq!(validated.bytes(), bytes);
        assert!(validated.thumbnail().width <= 256 && validated.thumbnail().height <= 256);
        drop(validated);
        if mime == "image/gif" {
            bytes[6..8].copy_from_slice(&4001u16.to_le_bytes());
        } else {
            bytes[24..27].copy_from_slice(&4000u32.to_le_bytes()[..3]);
        }
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_in(dir.path()).unwrap();
        assert!(store.insert_image(mime, &bytes, false, 1.0).is_err());
        assert_eq!(store.count().unwrap(), 0);
        assert_eq!(
            std::fs::read_dir(dir.path().join("images"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn later_gif_frames_require_a_valid_lzw_end_code() {
    let mut bytes = animated_gif();
    let frame = bytes
        .windows(9)
        .rposition(|part| part == [0x2c, 0, 0, 0, 0, 2, 0, 1, 0])
        .unwrap();
    let palette = if bytes[frame + 9] & 0x80 != 0 {
        3 * (1usize << ((bytes[frame + 9] & 7) + 1))
    } else {
        0
    };
    let block = frame + 11 + palette;
    let size = bytes[block] as usize;
    bytes[block + size] = 0;
    assert!(cosmic_clipman::images::validate(bytes, "image/gif".into()).is_err());
}

#[test]
fn strict_gif_validation_keeps_the_first_frame_canvas_offsets() {
    let mut bytes = animated_gif();
    let positions: Vec<usize> = bytes
        .windows(9)
        .enumerate()
        .filter_map(|(offset, part)| (part == [0x2c, 0, 0, 0, 0, 2, 0, 1, 0]).then_some(offset))
        .collect();
    bytes[6..8].copy_from_slice(&3u16.to_le_bytes());
    for offset in positions {
        bytes[offset + 1..offset + 3].copy_from_slice(&1u16.to_le_bytes());
    }
    let validated = cosmic_clipman::images::validate(bytes, "image/gif".into()).unwrap();
    assert_eq!(
        (validated.thumbnail().width, validated.thumbnail().height),
        (3, 1)
    );
    assert_eq!(
        validated.thumbnail().rgba,
        [0, 0, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255]
    );
}

#[test]
fn png_animation_metadata_cannot_bypass_complete_animation_validation() {
    let mut bytes = encoded(ImageFormat::Png);
    let mut control = 8u32.to_be_bytes().to_vec();
    control.extend_from_slice(b"acTL");
    control.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0]);
    let mut crc = !0u32;
    for byte in &control[4..] {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    control.extend_from_slice(&(!crc).to_be_bytes());
    bytes.splice(33..33, control);
    assert!(cosmic_clipman::images::validate(bytes, "image/png".into()).is_err());
}

#[test]
fn capture_acceptance_time_survives_inspection_validation_and_late_commit() {
    use cosmic_clipman::app::Message;
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    let inspected = Message::ImageInspected {
        captured_at: 10.0,
        result: Arc::new(Ok(cosmic_clipman::images::inspect(
            encoded(ImageFormat::Png),
            "image/png".into(),
        )
        .unwrap())),
        permit: Arc::new(
            Arc::new(tokio::sync::Semaphore::new(1))
                .try_acquire_owned()
                .unwrap(),
        ),
    };
    store.insert_text("later text B", false, 20.0).unwrap();
    let Message::ImageInspected {
        captured_at,
        result,
        permit,
    } = inspected
    else {
        unreachable!();
    };
    let validated = Message::ImageValidated {
        captured_at,
        result: Arc::new(Ok(result
            .as_ref()
            .as_ref()
            .unwrap()
            .clone()
            .validate()
            .unwrap())),
        permit,
    };
    let Message::ImageValidated {
        captured_at,
        result,
        ..
    } = validated
    else {
        unreachable!();
    };
    store
        .insert_validated_image(result.as_ref().as_ref().unwrap(), captured_at)
        .unwrap();
    let items = store.list(10).unwrap();
    assert_eq!(items[0].text, "later text B");
    assert!(items[1].image.is_some());
    assert_eq!((items[1].created_at, items[1].accessed_at), (10.0, 10.0));
}

#[test]
fn a_late_capture_duplicate_cannot_undo_a_more_recent_copy_touch() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    let bytes = encoded(ImageFormat::Png);
    store.insert_image("image/png", &bytes, false, 1.0).unwrap();
    let pending = cosmic_clipman::images::inspect(bytes, "image/png".into()).unwrap();
    store.insert_text("later text B", false, 15.0).unwrap();
    store.touch(1, 20.0).unwrap();
    let validated = pending.validate().unwrap();
    assert_eq!(
        store.insert_validated_image(&validated, 10.0).unwrap(),
        Insert::Bumped(1)
    );
    let items = store.list(10).unwrap();
    assert_eq!(items[0].id, 1);
    assert_eq!((items[0].created_at, items[0].accessed_at), (1.0, 20.0));
}
