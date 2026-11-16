// SPDX-License-Identifier: Apache-2.0

//! The SQLite store.
//!
//! Ported from Clipman's `clipman/database.py` (Apache-2.0, see NOTICE): the
//! same deduplication by content hash, the same retention rule (pinned items
//! exempt), the same timed purge of sensitive clips, and the same permissions
//! on the data directory and its files.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

use crate::domain::{
    IMAGE_BUDGET_BYTES, ImageInfo, Item, MAX_PAYLOAD_BYTES, Payload, RETENTION_LIMIT,
};

pub const DATA_DIR_NAME: &str = "cosmic-clipman";
pub const DB_FILE_NAME: &str = "history.db";

const SCHEMA_VERSION: i64 = 2;

#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    NoDataDir,
    InvalidImage(&'static str),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sqlite(err) => write!(f, "database error: {err}"),
            StoreError::Io(err) => write!(f, "data directory error: {err}"),
            StoreError::NoDataDir => write!(f, "no usable data directory"),
            StoreError::InvalidImage(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        StoreError::Sqlite(err)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(err: std::io::Error) -> Self {
        StoreError::Io(err)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What an insert did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Insert {
    Skipped,
    /// A new row.
    New(i64),
    /// The same content was already stored; its `accessed_at` moved.
    Bumped(i64),
}

pub struct Store {
    conn: Connection,
    dir: Option<PathBuf>,
    _lock: Option<fs::File>,
}

#[derive(Debug, Clone)]
pub struct ImageDescriptor {
    id: i64,
    hash: String,
    mime: String,
    path: PathBuf,
}

impl ImageDescriptor {
    pub fn id(&self) -> i64 {
        self.id
    }
    pub fn hash(&self) -> &str {
        &self.hash
    }
    pub fn is_current(&self, items: &[Item]) -> bool {
        items.iter().any(|item| {
            item.id == self.id
                && item
                    .image
                    .as_ref()
                    .is_some_and(|image| image.hash == self.hash)
        })
    }
    pub fn load(&self) -> Result<Payload> {
        if !fs::symlink_metadata(&self.path)?.file_type().is_file() {
            return Err(StoreError::InvalidImage("image file unavailable"));
        }
        let mut bytes = Vec::new();
        fs::File::open(&self.path)?
            .take(MAX_PAYLOAD_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_PAYLOAD_BYTES || crate::domain::content_hash(&bytes) != self.hash {
            return Err(StoreError::InvalidImage("image file changed"));
        }
        Ok(Payload::Image {
            mime: self.mime.clone(),
            bytes,
        })
    }
    pub fn thumbnail(&self) -> Result<crate::images::Thumbnail> {
        let Payload::Image { mime, bytes } = self.load()? else {
            unreachable!();
        };
        Ok(crate::images::validate(bytes, mime)?.thumbnail().clone())
    }
}

impl Store {
    /// Open (creating if needed) the database inside `dir`, tightening the
    /// directory and file permissions.
    pub fn open_in(dir: &Path) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(dir.join("history.db.lock"))?;
        lock.set_permissions(fs::Permissions::from_mode(0o600))?;
        lock.try_lock()
            .map_err(|_| std::io::Error::other("history is already open"))?;
        let path = dir.join(DB_FILE_NAME);
        let database = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        database.set_permissions(fs::Permissions::from_mode(0o600))?;
        let conn = Connection::open(&path)?;
        let images = dir.join("images");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&images)?;
        fs::set_permissions(&images, fs::Permissions::from_mode(0o700))?;
        let store = Store {
            conn,
            dir: Some(images),
            _lock: Some(lock),
        };
        store.conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        tighten(&path);
        for sidecar in ["-wal", "-shm"] {
            tighten(&path.with_file_name(format!("{DB_FILE_NAME}{sidecar}")));
        }
        store.migrate()?;
        store.flush_pending_files()?;
        store.recover_image_files()?;
        Ok(store)
    }

    /// Open the database in the user's data directory
    /// (`$XDG_DATA_HOME/cosmic-clipman`, `~/.local/share` by default).
    pub fn open_default() -> Result<Self> {
        let dir = data_dir().ok_or(StoreError::NoDataDir)?;
        Store::open_in(&dir)
    }

    /// An in-memory database, for tests and for a degraded start.
    pub fn open_in_memory() -> Result<Self> {
        let store = Store {
            conn: Connection::open_in_memory()?,
            dir: None,
            _lock: None,
        };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version >= SCHEMA_VERSION {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS entries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content_type TEXT NOT NULL,
                content_text TEXT,
                content_hash TEXT NOT NULL UNIQUE,
                pinned INTEGER NOT NULL DEFAULT 0,
                sensitive INTEGER NOT NULL DEFAULT 0,
                created_at REAL NOT NULL,
                accessed_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_entries_accessed_at
                ON entries(accessed_at DESC);
            CREATE INDEX IF NOT EXISTS idx_entries_content_hash
                ON entries(content_hash);
            ",
        )?;
        if version < 2 {
            tx.execute_batch(
                "ALTER TABLE entries ADD COLUMN image_mime TEXT;
                 ALTER TABLE entries ADD COLUMN image_width INTEGER;
                 ALTER TABLE entries ADD COLUMN image_height INTEGER;
                 ALTER TABLE entries ADD COLUMN image_bytes INTEGER;
                 CREATE TABLE pending_files (content_hash TEXT PRIMARY KEY);",
            )?;
        }
        tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
        tx.commit()?;
        Ok(())
    }

    pub fn insert_text(&mut self, text: &str, sensitive: bool, now: f64) -> Result<Insert> {
        if sensitive || crate::sensitive::is_sensitive(text) {
            return Ok(Insert::Skipped);
        }
        let hash = crate::domain::content_hash(text.as_bytes());
        let existing: Option<(i64, bool)> = self
            .conn
            .query_row(
                "SELECT id, sensitive FROM entries WHERE content_hash = ?1",
                params![hash],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((id, was_sensitive)) = existing {
            if was_sensitive {
                return Ok(Insert::Skipped);
            }
            self.conn.execute(
                "UPDATE entries SET accessed_at = ?1 WHERE id = ?2",
                params![now, id],
            )?;
            return Ok(Insert::Bumped(id));
        }
        self.flush_pending_files()?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO entries
             (content_type, content_text, content_hash, pinned, sensitive, created_at, accessed_at)
             VALUES ('text', ?1, ?2, 0, ?3, ?4, ?4)",
            params![text, hash, i64::from(sensitive), now],
        )?;
        let id = tx.last_insert_rowid();
        queue_delete(&tx, &retention_victims(&tx, RETENTION_LIMIT)?)?;
        tx.commit()?;
        self.flush_pending_files()?;
        Ok(Insert::New(id))
    }

    pub fn insert_image(
        &mut self,
        mime: &str,
        bytes: &[u8],
        sensitive: bool,
        now: f64,
    ) -> Result<Insert> {
        if sensitive {
            return Ok(Insert::Skipped);
        }
        let input = crate::images::inspect(bytes.to_vec(), mime.to_owned())?;
        self.preflight_image(input.hash(), input.byte_len())?;
        let validated = input.validate()?;
        self.insert_validated_image(&validated, now)
    }

    pub fn preflight_image(&self, hash: &str, byte_len: u64) -> Result<()> {
        if byte_len > MAX_PAYLOAD_BYTES as u64 {
            return Err(StoreError::InvalidImage("oversized image"));
        }
        if self.dir.is_none() {
            return Err(StoreError::NoDataDir);
        }
        let existing: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE content_hash = ?1 AND content_type = 'image')",
            params![hash], |row| row.get(0),
        )?;
        if !existing {
            self.budget_victims(byte_len)?;
        }
        Ok(())
    }

    pub fn insert_validated_image(
        &mut self,
        validated: &crate::images::ValidatedImage,
        now: f64,
    ) -> Result<Insert> {
        let (width, height) = validated.dimensions();
        let bytes = validated.bytes();
        let mime = validated.mime();
        let hash = validated.hash();
        self.flush_pending_files()?;
        let existing: Option<(i64, bool)> = self
            .conn
            .query_row(
                "SELECT id, sensitive FROM entries WHERE content_hash = ?1 AND content_type = 'image'",
                params![hash],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if existing.is_some_and(|(_, sensitive)| sensitive) {
            return Ok(Insert::Skipped);
        }
        let victims = if existing.is_none() {
            self.budget_victims(bytes.len() as u64)?
        } else {
            Vec::new()
        };
        let dir = self.dir.as_ref().ok_or(StoreError::NoDataDir)?;
        let mut file = tempfile::Builder::new()
            .prefix(".image-")
            .tempfile_in(dir)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        let path = dir.join(hash);
        if let Some((id, _)) = existing {
            file.persist(&path)
                .map_err(|err| StoreError::Io(err.error))?;
            self.touch(id, now)?;
            return Ok(Insert::Bumped(id));
        }
        file.persist_noclobber(&path)
            .map_err(|err| StoreError::Io(err.error))?;
        let result = (|| -> Result<i64> {
            let tx = self.conn.transaction()?;
            tx.execute(
                "INSERT INTO entries
                 (content_type, content_hash, created_at, accessed_at, image_mime,
                  image_width, image_height, image_bytes)
                 VALUES ('image', ?1, ?2, ?2, ?3, ?4, ?5, ?6)",
                params![hash, now, mime, width, height, bytes.len() as i64],
            )?;
            let id = tx.last_insert_rowid();
            queue_delete(&tx, &victims)?;
            queue_delete(&tx, &retention_victims(&tx, RETENTION_LIMIT)?)?;
            tx.commit()?;
            Ok(id)
        })();
        let id = match result {
            Ok(id) => id,
            Err(err) => {
                fs::remove_file(path)?;
                return Err(err);
            }
        };
        self.flush_pending_files()?;
        Ok(Insert::New(id))
    }

    fn budget_victims(&self, bytes: u64) -> Result<Vec<i64>> {
        let total: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(image_bytes), 0) FROM entries WHERE content_type = 'image'",
            [],
            |row| row.get(0),
        )?;
        let mut required = (total as u64 + bytes).saturating_sub(IMAGE_BUDGET_BYTES);
        let mut victims = Vec::new();
        let mut stmt = self.conn.prepare(
            "SELECT id, image_bytes FROM entries WHERE content_type = 'image' AND pinned = 0
             ORDER BY accessed_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?;
        for row in rows {
            if required == 0 {
                break;
            }
            let (id, size) = row?;
            required = required.saturating_sub(size as u64);
            victims.push(id);
        }
        if required > 0 {
            return Err(StoreError::InvalidImage(
                "image budget exhausted by pinned items",
            ));
        }
        Ok(victims)
    }

    pub fn restore(&self, id: i64) -> Result<Payload> {
        let item = self
            .get(id)?
            .ok_or(StoreError::InvalidImage("history item unavailable"))?;
        let Some(image) = item.image else {
            return Ok(Payload::Text(item.text));
        };
        self.descriptor(id, image)?.load()
    }

    fn descriptor(&self, id: i64, image: ImageInfo) -> Result<ImageDescriptor> {
        let path = image_path(self.dir.as_deref(), &image.hash)?;
        Ok(ImageDescriptor {
            id,
            hash: image.hash,
            mime: image.mime,
            path,
        })
    }

    pub fn image_descriptor(&self, id: i64) -> Result<ImageDescriptor> {
        let image = self
            .get(id)?
            .and_then(|item| item.image)
            .ok_or(StoreError::InvalidImage("image history item unavailable"))?;
        self.descriptor(id, image)
    }

    pub fn thumbnail(&self, id: i64) -> Result<crate::images::Thumbnail> {
        self.image_descriptor(id)?.thumbnail()
    }

    pub fn list(&self, limit: i64) -> Result<Vec<Item>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, content_text, pinned, sensitive, created_at, accessed_at,
                    content_hash, image_mime, image_width, image_height, image_bytes
             FROM entries
             ORDER BY pinned DESC, accessed_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], row_to_item)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn search(&self, query: &str, limit: i64) -> Result<Vec<Item>> {
        // Escape LIKE wildcards so user input is treated literally.
        let escaped = query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let mut stmt = self.conn.prepare(
            "SELECT id, content_text, pinned, sensitive, created_at, accessed_at,
                    content_hash, image_mime, image_width, image_height, image_bytes
             FROM entries
             WHERE content_type = 'text' AND sensitive = 0 AND content_text LIKE ?1 ESCAPE '\\'
             ORDER BY pinned DESC, accessed_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![format!("%{escaped}%"), limit], row_to_item)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get(&self, id: i64) -> Result<Option<Item>> {
        let item = self
            .conn
            .query_row(
                "SELECT id, content_text, pinned, sensitive, created_at, accessed_at,
                        content_hash, image_mime, image_width, image_height, image_bytes
                 FROM entries WHERE id = ?1",
                params![id],
                row_to_item,
            )
            .optional()?;
        Ok(item)
    }

    pub fn set_pin(&mut self, id: i64, pinned: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE entries SET pinned = ?1 WHERE id = ?2 AND (?1 = 0 OR sensitive = 0)",
            params![i64::from(pinned), id],
        )?;
        Ok(())
    }

    pub fn touch(&mut self, id: i64, now: f64) -> Result<()> {
        self.conn.execute(
            "UPDATE entries SET accessed_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        Ok(())
    }

    pub fn delete(&mut self, id: i64) -> Result<bool> {
        Ok(self.delete_ids(&[id])? > 0)
    }

    pub fn clear_unpinned(&mut self) -> Result<usize> {
        let ids = self
            .conn
            .prepare("SELECT id FROM entries WHERE pinned = 0")?
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<Vec<i64>, _>>()?;
        self.delete_ids(&ids)
    }

    /// Delete sensitive clips older than the timeout. Pinned items are kept,
    /// because a pin means "keep this" — often a clip the detector got wrong.
    pub fn purge_expired_sensitive(&mut self, now: f64, timeout_secs: i64) -> Result<usize> {
        let cutoff = now - timeout_secs as f64;
        let ids = self
            .conn
            .prepare(
                "SELECT id FROM entries WHERE sensitive = 1 AND pinned = 0 AND created_at < ?1",
            )?
            .query_map(params![cutoff], |row| row.get(0))?
            .collect::<std::result::Result<Vec<i64>, _>>()?;
        self.delete_ids(&ids)
    }

    pub fn count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0))?)
    }

    /// Keep the newest `limit` unpinned items, deleting older ones.
    pub fn prune(&mut self, limit: i64) -> Result<usize> {
        let ids = retention_victims(&self.conn, limit)?;
        self.delete_ids(&ids)
    }

    fn delete_ids(&mut self, ids: &[i64]) -> Result<usize> {
        self.flush_pending_files()?;
        let tx = self.conn.transaction()?;
        let removed = queue_delete(&tx, ids)?;
        tx.commit()?;
        self.flush_pending_files()?;
        Ok(removed)
    }

    fn flush_pending_files(&self) -> Result<()> {
        let hashes = self
            .conn
            .prepare("SELECT content_hash FROM pending_files")?
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<Vec<String>, _>>()?;
        for hash in hashes {
            let path = image_path(self.dir.as_deref(), &hash)?;
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
            self.conn.execute(
                "DELETE FROM pending_files WHERE content_hash = ?1",
                params![hash],
            )?;
        }
        Ok(())
    }

    fn recover_image_files(&self) -> Result<()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let hash = name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit());
            if !hash && !name.starts_with(".image-") {
                continue;
            }
            let live: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM entries WHERE content_type = 'image' AND content_hash = ?1)",
                params![name], |row| row.get(0),
            )?;
            if !live {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

fn retention_victims(conn: &Connection, limit: i64) -> Result<Vec<i64>> {
    let total: i64 =
        conn.query_row("SELECT COUNT(*) FROM entries WHERE pinned = 0", [], |row| {
            row.get(0)
        })?;
    let ids = conn
        .prepare(
            "SELECT id FROM entries WHERE pinned = 0 ORDER BY accessed_at ASC, id ASC LIMIT ?1",
        )?
        .query_map(params![(total - limit).max(0)], |row| row.get(0))?
        .collect::<std::result::Result<Vec<i64>, _>>()?;
    Ok(ids)
}

fn queue_delete(conn: &Connection, ids: &[i64]) -> Result<usize> {
    let mut removed = 0;
    for id in ids {
        conn.execute(
            "INSERT OR IGNORE INTO pending_files SELECT content_hash FROM entries
             WHERE id = ?1 AND content_type = 'image'",
            params![id],
        )?;
        removed += conn.execute("DELETE FROM entries WHERE id = ?1", params![id])?;
    }
    Ok(removed)
}

fn image_path(dir: Option<&Path>, hash: &str) -> Result<PathBuf> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StoreError::InvalidImage("invalid image hash"));
    }
    Ok(dir.ok_or(StoreError::NoDataDir)?.join(hash))
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    let image = row
        .get::<_, Option<String>>(7)?
        .map(|mime| {
            Ok::<_, rusqlite::Error>(ImageInfo {
                hash: row.get(6)?,
                mime,
                width: row.get(8)?,
                height: row.get(9)?,
                byte_len: row.get::<_, i64>(10)? as u64,
            })
        })
        .transpose()?;
    Ok(Item {
        id: row.get(0)?,
        text: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        image,
        pinned: row.get::<_, i64>(2)? != 0,
        sensitive: row.get::<_, i64>(3)? != 0,
        created_at: row.get(4)?,
        accessed_at: row.get(5)?,
    })
}

fn tighten(path: &Path) {
    if path.exists() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir).join(DATA_DIR_NAME));
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local/share").join(DATA_DIR_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = Store::open_in(dir.path()).expect("store opens");
        (dir, store)
    }

    #[test]
    fn inserts_and_dedupes_by_content_hash() {
        let (_dir, mut store) = temp_store();
        assert_eq!(
            store.insert_text("hello", false, 1.0).unwrap(),
            Insert::New(1)
        );
        assert_eq!(
            store.insert_text("hello", false, 2.0).unwrap(),
            Insert::Bumped(1)
        );
        assert_eq!(store.count().unwrap(), 1);
        assert_eq!(store.list(10).unwrap()[0].accessed_at, 2.0);
        assert_eq!(
            store.insert_text("other", false, 3.0).unwrap(),
            Insert::New(2)
        );
        assert_eq!(store.count().unwrap(), 2);
    }

    #[test]
    fn pins_survive_the_retention_limit() {
        let (_dir, mut store) = temp_store();
        for i in 0..10 {
            store
                .insert_text(&format!("clip {i}"), false, i as f64)
                .unwrap();
        }
        store.set_pin(1, true).unwrap();
        store.prune(3).unwrap();
        let items = store.list(100).unwrap();
        assert!(items.iter().any(|item| item.id == 1 && item.pinned));
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn clear_unpinned_keeps_pinned_items() {
        let (_dir, mut store) = temp_store();
        store.insert_text("keep", false, 1.0).unwrap();
        store.insert_text("drop", false, 2.0).unwrap();
        store.set_pin(1, true).unwrap();
        assert_eq!(store.clear_unpinned().unwrap(), 1);
        let items = store.list(10).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "keep");
    }

    #[test]
    fn sensitive_purge_respects_the_timeout_and_pins() {
        let (_dir, mut store) = temp_store();
        store.insert_text("secret", false, 0.0).unwrap();
        store.insert_text("pinned secret", false, 0.0).unwrap();
        store.set_pin(2, true).unwrap();
        store
            .conn
            .execute("UPDATE entries SET sensitive = 1", [])
            .unwrap();
        assert_eq!(store.purge_expired_sensitive(10.0, 30).unwrap(), 0);
        assert_eq!(store.purge_expired_sensitive(40.0, 30).unwrap(), 1);
        let items = store.list(10).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].pinned);
    }

    #[test]
    fn search_escapes_like_wildcards() {
        let (_dir, mut store) = temp_store();
        store.insert_text("100% done", false, 1.0).unwrap();
        store.insert_text("nothing here", false, 2.0).unwrap();
        assert_eq!(store.search("%", 10).unwrap().len(), 1);
        assert_eq!(store.search("_", 10).unwrap().len(), 0);
    }

    #[test]
    fn data_directory_and_files_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("data");
        let store = Store::open_in(&nested).unwrap();
        assert_eq!(
            fs::metadata(&nested).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(nested.join(DB_FILE_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(store);
    }
}
