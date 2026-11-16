// SPDX-License-Identifier: Apache-2.0

//! Checks that need the live COSMIC Wayland session.
//!
//! Run them by hand on a COSMIC session:
//!
//! ```sh
//! cargo test --test live_session -- --ignored --test-threads=1
//! ```

use std::sync::Arc;
use std::time::Duration;

use cosmic_clipman::inject;
use cosmic_clipman::watcher::{self, ClipEvent, Shared};
use futures::StreamExt;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

#[test]
#[ignore = "needs a live COSMIC Wayland session"]
fn clipboard_write_reaches_the_watcher() {
    let shared = Arc::new(Shared::default());
    let (sender, mut events) = futures::channel::mpsc::channel(1);
    watcher::spawn(shared, sender);

    std::thread::sleep(Duration::from_millis(400));
    watcher::set_text("cosmic-clipman live watcher check").expect("write the clipboard");

    let runtime = runtime();
    let text = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.next().await {
                if let ClipEvent::Text(text) = event {
                    return Some(text);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
    });
    assert_eq!(
        text.as_deref(),
        Some("cosmic-clipman live watcher check"),
        "the watcher reported no text event"
    );
}

#[test]
#[ignore = "needs a live COSMIC Wayland session and a focused window"]
fn ctrl_v_injection_does_not_error() {
    inject::press_ctrl_v().expect("virtual-keyboard injection is accepted");
}

#[test]
#[ignore = "requires COSMIC and explicit external pause of the applet's real-history recording"]
fn image_formats_and_secret_marker_reach_only_temporary_history() {
    use cosmic_clipman::{domain::Payload, store::Store};
    let shared = Arc::new(Shared::default());
    let (sender, mut events) = futures::channel::mpsc::channel(1);
    watcher::spawn(shared, sender);
    std::thread::sleep(Duration::from_millis(400));
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    runtime().block_on(async {
        for (mime, format) in [
            ("image/png", image::ImageFormat::Png),
            ("image/jpeg", image::ImageFormat::Jpeg),
            ("image/webp", image::ImageFormat::WebP),
            ("image/gif", image::ImageFormat::Gif),
        ] {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(2, 1)
                .write_to(&mut bytes, format)
                .unwrap();
            let expected = Payload::Image {
                mime: mime.into(),
                bytes: bytes.into_inner(),
            };
            watcher::set_payload(&expected).unwrap();
            let event = tokio::time::timeout(Duration::from_secs(5), events.next())
                .await
                .unwrap()
                .unwrap();
            let ClipEvent::Image {
                mime: received_mime,
                bytes,
            } = event
            else {
                panic!("expected image event");
            };
            assert_eq!(received_mime, mime);
            assert_eq!(bytes, expected.bytes());
            let inserted = store
                .insert_image(&received_mime, &bytes, false, 1.0)
                .unwrap();
            let cosmic_clipman::store::Insert::New(id) = inserted else {
                panic!("expected new image");
            };
            assert_eq!(store.restore(id).unwrap(), expected);
        }
        let before = store.count().unwrap();
        let mut marked = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 1)
            .write_to(&mut marked, image::ImageFormat::Png)
            .unwrap();
        let mut options = wl_clipboard_rs::copy::Options::new();
        options.sensitive(true).foreground(false);
        options
            .copy(
                wl_clipboard_rs::copy::Source::Bytes(marked.into_inner().into_boxed_slice()),
                wl_clipboard_rs::copy::MimeType::Specific("image/png".into()),
            )
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), events.next())
                .await
                .is_err()
        );
        watcher::set_text("controlled non-sensitive fixture").unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), events.next()).await.unwrap(),
            Some(ClipEvent::Text(text)) if text == "controlled non-sensitive fixture"
        ));
        assert_eq!(store.count().unwrap(), before);
    });
}
