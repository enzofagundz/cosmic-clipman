// SPDX-License-Identifier: Apache-2.0

use cosmic_clipman::image_work::{AdmissionError, Executor, QUEUE_CAPACITY, RESTORE_QUEUE_RESERVE};

#[tokio::test]
async fn captures_and_thumbnails_share_one_worker_and_bounded_admission() {
    use futures::FutureExt;
    let worker = Executor::shared();
    let permit = worker.admit_capture().await.unwrap();
    assert_eq!(worker.stats().captures, 1);
    assert!(worker.admit_capture().now_or_never().is_none());
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let capture = worker
        .try_execute(move || {
            entered.send(()).unwrap();
            wait.recv().unwrap();
            "capture"
        })
        .unwrap();
    started.await.unwrap();
    let mut thumbnails = Vec::new();
    for index in 0..(QUEUE_CAPACITY - RESTORE_QUEUE_RESERVE) {
        thumbnails.push(worker.try_execute_thumbnail(move || index).unwrap());
    }
    assert_eq!(
        worker
            .try_execute_thumbnail(|| "thumbnail overflow")
            .unwrap_err(),
        AdmissionError::Full
    );
    let restore = worker.try_execute(|| "restore").unwrap();
    assert_eq!(
        worker.try_execute(|| "overflow").unwrap_err(),
        AdmissionError::Full
    );
    assert_eq!(worker.stats().active, 1);
    assert_eq!(worker.stats().queued, QUEUE_CAPACITY);
    release.send(()).unwrap();
    assert_eq!(capture.await.unwrap(), "capture");
    for (index, result) in thumbnails.into_iter().enumerate() {
        assert_eq!(result.await.unwrap(), index);
    }
    assert_eq!(restore.await.unwrap(), "restore");

    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let active = worker
        .try_execute(move || {
            entered.send(()).unwrap();
            wait.recv().unwrap();
            "active"
        })
        .unwrap();
    started.await.unwrap();
    // A watcher hash occupies one queue slot; thumbnails need both explicit
    // free slots atomically, leaving the last slot for restoration.
    let watcher = worker.execute(|| "watcher").await.unwrap();
    assert_eq!(
        worker
            .try_execute_thumbnail(|| "thumbnail with one slot free")
            .unwrap_err(),
        AdmissionError::Full
    );
    let reserved = worker.try_execute(|| "reserved restore").unwrap();
    assert_eq!(
        worker.try_execute(|| "overflow").unwrap_err(),
        AdmissionError::Full
    );
    release.send(()).unwrap();
    assert_eq!(active.await.unwrap(), "active");
    assert_eq!(watcher.await.unwrap(), "watcher");
    assert_eq!(reserved.await.unwrap(), "reserved restore");

    worker.execute(|| ()).await.unwrap().await.unwrap();
    assert_eq!(worker.stats().peak_active, 1);
    assert!(worker.stats().completed > QUEUE_CAPACITY);
    drop(permit);
    assert_eq!(worker.stats().captures, 0);
    let failed = worker
        .try_execute::<()>(|| panic!("controlled image job failure"))
        .unwrap();
    assert!(failed.await.is_err());
    worker
        .execute(|| "still running")
        .await
        .unwrap()
        .await
        .unwrap();
    assert_eq!(worker.stats().peak_active, 1);
}

#[test]
fn thumbnail_descriptors_reject_deleted_or_replaced_history_items() {
    use cosmic_clipman::store::Store;
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open_in(dir.path()).unwrap();
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    store
        .insert_image("image/png", png.get_ref(), false, 1.0)
        .unwrap();
    let descriptor = store.image_descriptor(1).unwrap();
    let thumbnail = descriptor.thumbnail().unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (1, 1));
    assert!(descriptor.is_current(&store.list(10).unwrap()));
    let mut replaced = store.list(10).unwrap();
    replaced[0].image.as_mut().unwrap().hash = "0".repeat(64);
    assert!(!descriptor.is_current(&replaced));
    store.delete(1).unwrap();
    assert!(!descriptor.is_current(&store.list(10).unwrap()));
    assert!(descriptor.thumbnail().is_err());
}
