//! base/parts/storage/node/storage.ts: `SQLiteStorageDatabase` with the `Storage` cache in front of it, the
//! `state.vscdb` files of the global and workspace storage scopes. Writes go to disk on every change, where
//! upstream batches them for 100 ms; the cache is the source of truth and rebuilds a database that broke at runtime.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::{ToSql, ValueRef};
use rusqlite::{Connection, ErrorCode, ffi, params};

pub mod profiles;
pub mod state;

/// Matches upstream `SQLiteStorageDatabase.BUSY_OPEN_TIMEOUT` (2000 ms).
const OPEN_BUSY_TIMEOUT: Duration = Duration::from_millis(2000);

pub struct Storage {
    items: BTreeMap<String, String>,
    /// `None` once dropped.
    connection: Option<Connection>,
    /// The database file; `None` for a storage that lives in memory by request.
    path: Option<PathBuf>,
    /// SQLite busy timeout used only when opening or flushing pending writes on close (never on interactive calls).
    open_busy_timeout: Duration,
    /// The file could not be opened or created and the data lives in memory until close.
    in_memory_fallback: bool,
    /// `in_memory_fallback` was caused by `SQLITE_BUSY`/`SQLITE_LOCKED` on open, so pending writes can replay on close.
    opened_busy: bool,
    /// A non-busy SQLite call failed, so the file is rebuilt from `items` on close.
    erroneous: bool,
    /// A transient `SQLITE_BUSY` / `SQLITE_LOCKED` failure occurred, so disk state may be contended.
    busy_error: bool,
    /// Writes that hit `SQLITE_BUSY`/`SQLITE_LOCKED` (or ran during a busy-open fallback), replayed on a later write or close.
    pending_writes: BTreeMap<String, Option<String>>,
}

impl Storage {
    /// Opens or creates the database at `path`. A corrupt file is replaced by its `.backup`, else by an empty
    /// database; a locked or unwritable path falls back to memory without touching the file on disk.
    pub fn open(path: &Path) -> Storage {
        Self::open_with_busy_timeout(path, OPEN_BUSY_TIMEOUT)
    }

    fn open_with_busy_timeout(path: &Path, open_busy_timeout: Duration) -> Storage {
        let (connection, items, in_memory_fallback, opened_busy) = connect(path, open_busy_timeout);
        Storage {
            items,
            connection: Some(connection),
            path: Some(path.to_owned()),
            open_busy_timeout,
            in_memory_fallback,
            opened_busy,
            erroneous: false,
            busy_error: opened_busy,
            pending_writes: BTreeMap::new(),
        }
    }

    pub fn in_memory() -> Storage {
        Storage {
            items: BTreeMap::new(),
            connection: None,
            path: None,
            open_busy_timeout: Duration::ZERO,
            in_memory_fallback: false,
            opened_busy: false,
            erroneous: false,
            busy_error: false,
            pending_writes: BTreeMap::new(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.items.get(key).map(String::as_str)
    }

    pub fn items(&self) -> impl Iterator<Item = (&str, &String)> {
        self.items.iter().map(|(key, value)| (key.as_str(), value))
    }

    /// The items whose keys start with `prefix`, in key order, without walking the others.
    pub fn items_with_prefix<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a str, &'a String)> {
        self.items.range::<str, _>((std::ops::Bound::Included(prefix), std::ops::Bound::Unbounded)).take_while(move |(key, _)| key.starts_with(prefix)).map(|(key, value)| (key.as_str(), value))
    }

    pub fn set(&mut self, key: &str, value: String) {
        if self.items.get(key) == Some(&value) {
            return;
        }
        self.items.insert(key.to_owned(), value);
        if self.in_memory_fallback {
            if self.opened_busy {
                self.pending_writes.insert(key.to_owned(), Some(self.items[key].clone()));
            }
            return;
        }
        let Some(connection) = self.connection.as_ref() else { return };
        let value = &self.items[key];
        let result = write_item(connection, key, value);
        if let Err(error) = result {
            if is_busy_error(&error) {
                self.pending_writes.insert(key.to_owned(), Some(value.clone()));
            }
            self.check::<()>(Err(error), "updateItems()");
        } else {
            self.pending_writes.remove(key);
            self.flush_pending_writes();
        }
    }

    pub fn delete(&mut self, key: &str) {
        if self.items.remove(key).is_none() {
            return;
        }
        if self.in_memory_fallback {
            if self.opened_busy {
                self.pending_writes.insert(key.to_owned(), None);
            }
            return;
        }
        let Some(connection) = self.connection.as_ref() else { return };
        let result = delete_item(connection, key);
        if let Err(error) = result {
            if is_busy_error(&error) {
                self.pending_writes.insert(key.to_owned(), None);
            }
            self.check::<()>(Err(error), "updateItems()");
        } else {
            self.pending_writes.remove(key);
            self.flush_pending_writes();
        }
    }

    /// The database file; `None` for a storage in memory.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The cache takes a value that another window's `Storage` of the same file already wrote (storage.ts
    /// `onDidChangeValue` of another window).
    pub fn take_written(&mut self, key: &str, value: String) {
        self.items.insert(key.to_owned(), value);
        self.pending_writes.remove(key);
    }

    /// Rereads the cache from the file, which another process may have written.
    pub fn refresh(&mut self) {
        if self.connection.is_none() || self.in_memory_fallback {
            return;
        }
        if let Some(mut items) = self.read_stored_items() {
            for (key, value) in &self.pending_writes {
                match value {
                    Some(value) => {
                        items.insert(key.clone(), value.clone());
                    }
                    None => {
                        items.remove(key);
                    }
                }
            }
            self.items = items;
        }
    }

    /// `checkIntegrity(full)`: SQLite's verdict, `ok` for a healthy file.
    pub fn check_integrity(&mut self, full: bool) -> String {
        let Some(connection) = self.connection.as_ref() else { return "ok".into() };
        let sql = if full { "PRAGMA integrity_check" } else { "PRAGMA quick_check" };
        let result = connection.query_row(sql, [], |row| row.get::<_, String>(0));
        self.check(result, "checkIntegrity()").unwrap_or_else(|| "error".into())
    }

    fn flush_pending_writes(&mut self) {
        if self.pending_writes.is_empty() || self.in_memory_fallback {
            return;
        }
        let Some(connection) = self.connection.as_mut() else { return };
        if replay_writes(connection, &self.pending_writes).is_ok() {
            self.pending_writes.clear();
        }
    }

    /// `getItems()` read from the database, not the cache.
    fn read_stored_items(&mut self) -> Option<BTreeMap<String, String>> {
        let result = read_items(self.connection());
        self.check(result, "getItems()")
    }

    #[cfg(test)]
    fn stored_items(&mut self) -> BTreeMap<String, String> {
        self.read_stored_items().unwrap_or_default()
    }

    fn connection(&self) -> &Connection {
        self.connection.as_ref().expect("the connection lives until drop")
    }

    /// `handleSQLiteError`: logs the failure and marks a non-busy failure for a rebuild on close.
    fn check<T>(&mut self, result: rusqlite::Result<T>, operation: &str) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!("[storage {}] {operation}: {error}", self.name());
                if is_busy_error(&error) {
                    self.busy_error = true;
                } else {
                    self.erroneous = true;
                }
                None
            }
        }
    }

    fn name(&self) -> String {
        self.path.as_deref().map_or(":memory:".into(), |path| path.display().to_string())
    }
}

/// `close(recovery)`: a healthy file is copied to `.backup`; a file that failed with a non-busy error is rebuilt from
/// the cache. Writes that hit `SQLITE_BUSY` are replayed before closing; a still-locked database is left untouched.
impl Drop for Storage {
    fn drop(&mut self) {
        let Some(mut connection) = self.connection.take() else { return };
        let Some(path) = self.path.clone() else {
            let _ = connection.close();
            return;
        };
        if !self.in_memory_fallback && !self.erroneous && !self.pending_writes.is_empty() {
            let replayed = connection.busy_timeout(self.open_busy_timeout).and_then(|()| replay_writes(&mut connection, &self.pending_writes));
            match replayed {
                Ok(()) => {
                    self.pending_writes.clear();
                    self.busy_error = false;
                }
                Err(error) => {
                    eprintln!("[storage {}] close(): {error}", path.display());
                    if is_busy_error(&error) {
                        self.busy_error = true;
                    } else {
                        self.erroneous = true;
                    }
                }
            }
        }
        let closed = connection.close();
        if let Err((_, error)) = closed {
            eprintln!("[storage {}] close(): {error}", path.display());
            if is_busy_error(&error) {
                self.busy_error = true;
            } else {
                self.erroneous = true;
            }
        }
        if self.in_memory_fallback {
            if self.opened_busy && !self.pending_writes.is_empty() {
                let replayed = do_connect(&path, self.open_busy_timeout).and_then(|(mut conn, _)| {
                    conn.busy_timeout(self.open_busy_timeout)?;
                    replay_writes(&mut conn, &self.pending_writes)?;
                    conn.close().map_err(|(_, error)| error)
                });
                match replayed {
                    Ok(()) => {
                        if let Err(error) = fs::copy(&path, backup_path(&path)) {
                            eprintln!("[storage {}] close(): {error}", path.display());
                        }
                    }
                    Err(error) => eprintln!("[storage {}] close(): {error}", path.display()),
                }
            }
            return;
        }
        let result = if self.erroneous {
            recover(&path, &self.items, self.open_busy_timeout)
        } else if self.busy_error {
            Ok(())
        } else {
            fs::copy(&path, backup_path(&path)).map(drop).map_err(Box::from)
        };
        if let Err(error) = result {
            eprintln!("[storage {}] close(): {error}", path.display());
        }
    }
}

/// One item of a database another app owns (an import): opened read-only, so neither the file nor its journal
/// changes; `None` when the file or the key is missing or the database is locked.
pub fn read_item(path: &Path, key: &str) -> Option<String> {
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    connection.query_row("SELECT value FROM ItemTable WHERE key = ?1", params![key], |row| row.get_ref(0).map(text)).ok()
}

fn connect(path: &Path, open_busy_timeout: Duration) -> (Connection, BTreeMap<String, String>, bool, bool) {
    let error = match do_connect(path, open_busy_timeout) {
        Ok((connection, items)) => return (connection, items, false, false),
        Err(error) => error,
    };
    eprintln!("[storage {}] open(): {error}", path.display());
    if !is_corrupt_error(&error) {
        return (in_memory_connection(), BTreeMap::new(), true, is_busy_error(&error));
    }
    match recover_from_backup(path, open_busy_timeout) {
        Ok((connection, items)) => (connection, items, false, false),
        Err(error) => {
            eprintln!("[storage {}] open(): Unable to use backup due to {error}", path.display());
            (in_memory_connection(), BTreeMap::new(), true, false)
        }
    }
}

fn recover_from_backup(path: &Path, open_busy_timeout: Duration) -> Result<(Connection, BTreeMap<String, String>), Box<dyn Error>> {
    fs::remove_file(path)?;
    let restored_backup = fs::rename(backup_path(path), path).is_ok();
    match do_connect(path, open_busy_timeout) {
        Ok(connected) => Ok(connected),
        Err(error) if restored_backup && is_corrupt_error(&error) => {
            eprintln!("[storage {}] open(): Unable to use backup due to {error}", path.display());
            fs::remove_file(path)?;
            Ok(do_connect(path, open_busy_timeout)?)
        }
        Err(error) => Err(Box::from(error)),
    }
}

fn in_memory_connection() -> Connection {
    do_connect(Path::new(":memory:"), Duration::ZERO).expect("SQLite opens an in-memory database").0
}

/// Opens the file, creates the table, reads all items to verify the table pages are intact, then clears
/// `busy_timeout` so interactive main-thread statements never block the UI thread.
fn do_connect(path: &Path, open_busy_timeout: Duration) -> rusqlite::Result<(Connection, BTreeMap<String, String>)> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(open_busy_timeout)?;
    connection.execute_batch("PRAGMA user_version = 1;CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);")?;
    let items = read_items(&connection)?;
    connection.busy_timeout(Duration::ZERO)?;
    Ok((connection, items))
}

fn write_item(connection: &Connection, key: &str, value: &str) -> rusqlite::Result<usize> {
    let sql = "INSERT INTO ItemTable VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value WHERE value != excluded.value";
    connection.execute(sql, params![key, value])
}

fn delete_item(connection: &Connection, key: &str) -> rusqlite::Result<usize> {
    connection.execute("DELETE FROM ItemTable WHERE key = ?1", params![key])
}

fn replay_writes(connection: &mut Connection, pending: &BTreeMap<String, Option<String>>) -> rusqlite::Result<()> {
    let transaction = connection.transaction()?;
    for (key, value) in pending {
        match value {
            Some(value) => {
                write_item(&transaction, key, value)?;
            }
            None => {
                delete_item(&transaction, key)?;
            }
        }
    }
    transaction.commit()
}

fn is_busy_error(error: &rusqlite::Error) -> bool {
    matches!(error.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

fn is_corrupt_error(error: &rusqlite::Error) -> bool {
    matches!(error.sqlite_error_code(), Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase))
        || matches!(error.sqlite_error().map(|err| err.extended_code.get()), Some(ffi::SQLITE_IOERR_SHORT_READ))
}

fn read_items(connection: &Connection) -> rusqlite::Result<BTreeMap<String, String>> {
    let mut statement = connection.prepare("SELECT * FROM ItemTable")?;
    let rows = statement.query_map([], |row| Ok((text(row.get_ref(0)?), text(row.get_ref(1)?))))?;
    rows.collect()
}

/// Upstream writes strings, which SQLite stores as TEXT; a BLOB written by another tool is read as UTF-8.
fn text(value: ValueRef) -> String {
    match value {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Null => String::new(),
    }
}

/// Recreates the file from `items` and backs it up, as upstream's recovery connection does on its own close.
fn recover(path: &Path, items: &BTreeMap<String, String>, open_busy_timeout: Duration) -> Result<(), Box<dyn Error>> {
    fs::remove_file(path)?;
    let (mut connection, _) = do_connect(path, open_busy_timeout)?;
    connection.busy_timeout(open_busy_timeout)?;
    let transaction = connection.transaction()?;
    for (key, value) in items {
        let row: [&dyn ToSql; 2] = [key, value];
        transaction.execute("INSERT INTO ItemTable VALUES (?1, ?2)", row.as_slice())?;
    }
    transaction.commit()?;
    connection.close().map_err(|(_, error)| error)?;
    fs::copy(path, backup_path(path))?;
    Ok(())
}

fn backup_path(path: &Path) -> PathBuf {
    let mut backup = path.as_os_str().to_owned();
    backup.push(".backup");
    PathBuf::from(backup)
}

/// The SQLiteStorageDatabase and Storage cases of base/parts/storage/test/node/storage.integrationTest.ts.
/// Left out: event, flush-timing and concurrency cases (writes here are synchronous) and `optimize`.
#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("code-gpui-storage-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_items() -> Vec<(String, String)> {
        vec![("foo".into(), "bar".into()), ("some/foo/path".into(), "some/bar/path".into()), (r#"{"foo":"bar"}"#.into(), r#"{"bar":"foo"}"#.into())]
    }

    fn insert(storage: &mut Storage, items: &[(String, String)]) {
        for (key, value) in items {
            storage.set(key, value.clone());
        }
    }

    /// `testDBBasics`, checked against the file rather than the cache.
    fn db_basics(path: &Path) -> bool {
        let mut storage = Storage::open(path);
        let opened_erroneous = storage.erroneous || storage.in_memory_fallback;
        assert_eq!(storage.stored_items().len(), 0);
        let items = sample_items();
        insert(&mut storage, &items);
        let stored = storage.stored_items();
        assert_eq!(stored.len(), 3);
        assert_eq!(stored["foo"], "bar");
        assert_eq!(stored["some/foo/path"], "some/bar/path");
        assert_eq!(stored[r#"{"foo":"bar"}"#], r#"{"bar":"foo"}"#);

        storage.delete("foo");
        let stored = storage.stored_items();
        assert_eq!(stored.len(), 2);
        assert!(!stored.contains_key("foo"));

        insert(&mut storage, &items);
        storage.set("foo", "otherbar".into());
        assert_eq!(storage.stored_items()["foo"], "otherbar");

        for key in ["foo", "bar", "some/foo/path", r#"{"foo":"bar"}"#] {
            storage.delete(key);
        }
        assert_eq!(storage.stored_items().len(), 0);
        assert!(!storage.erroneous);
        opened_erroneous
    }

    #[test]
    fn basics() {
        let dir = test_dir("basics");
        assert!(!db_basics(&dir.join("storage.db")));
        assert!(!db_basics(&dir.join("storage.db")), "open multiple times");
    }

    #[test]
    fn corrupt_db_falls_back_to_empty_db() {
        let dir = test_dir("corrupt");
        let path = dir.join("broken.db");
        fs::write(&path, "This is a broken DB").unwrap();
        let mut storage = Storage::open(&path);
        assert!(!storage.in_memory_fallback);
        assert_eq!(storage.stored_items().len(), 0);
        drop(storage);
        db_basics(&path);
    }

    #[test]
    fn corrupt_db_restores_from_previous_backup() {
        let dir = test_dir("backup");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());
        fs::write(&path, "This is now a broken DB").unwrap();
        let mut storage = Storage::open(&path);
        let stored = storage.stored_items();
        assert_eq!(stored.len(), 3);
        assert_eq!(stored["some/foo/path"], "some/bar/path");
        assert!(!storage.erroneous);
    }

    #[test]
    fn corrupt_db_falls_back_to_empty_db_if_backup_is_corrupt() {
        let dir = test_dir("backup-corrupt");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());
        fs::write(&path, "This is now a broken DB").unwrap();
        fs::write(backup_path(&path), "This is now also a broken DB").unwrap();
        assert_eq!(Storage::open(&path).stored_items().len(), 0);
        db_basics(&path);
    }

    #[test]
    fn db_that_becomes_corrupt_during_runtime_stores_all_state_from_cache_on_close() {
        let dir = test_dir("runtime-corrupt");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());
        assert!(backup_path(&path).exists());

        let mut storage = Storage::open(&path);
        fs::write(&path, "This is now a broken DB").unwrap();
        assert_ne!(storage.check_integrity(true), "ok");
        assert!(storage.erroneous);
        fs::remove_file(backup_path(&path)).unwrap();
        drop(storage);
        assert!(backup_path(&path).exists());

        let mut storage = Storage::open(&path);
        let stored = storage.stored_items();
        assert_eq!(stored.len(), 3);
        assert_eq!(stored["foo"], "bar");
        assert_eq!(stored[r#"{"foo":"bar"}"#], r#"{"bar":"foo"}"#);
        assert!(!storage.erroneous);
    }

    #[test]
    fn values_survive_reopen_and_pass_integrity_checks() {
        let dir = test_dir("reopen");
        let path = dir.join("storage.db");
        let mut storage = Storage::open(&path);
        storage.set("workbench.panel.height", "419".into());
        storage.set(&"very.long.key.".repeat(40), "is long".into());
        assert_eq!(storage.check_integrity(true), "ok");
        assert_eq!(storage.check_integrity(false), "ok");
        drop(storage);
        let storage = Storage::open(&path);
        assert_eq!(storage.get("workbench.panel.height"), Some("419"));
        assert_eq!(storage.get(&"very.long.key.".repeat(40)), Some("is long"));
    }

    #[test]
    fn very_large_item_value() {
        let dir = test_dir("large");
        let mut storage = Storage::open(&dir.join("storage.db"));
        let large: String = (0..3_600_000u32).map(|index| char::from(b'a' + (index % 26) as u8)).collect();
        storage.set("super.large.string", large.clone());
        storage.set("colorthemedata", "{}".into());
        assert_eq!(storage.stored_items()["super.large.string"], large);
        storage.delete("super.large.string");
        let stored = storage.stored_items();
        assert!(!stored.contains_key("super.large.string"));
        assert_eq!(stored["colorthemedata"], "{}");
    }

    #[test]
    fn lots_of_insert_and_delete() {
        let dir = test_dir("many");
        let mut storage = Storage::open(&dir.join("storage.db"));
        for index in 0..400 {
            storage.set(&format!("key{index}"), format!("value{index}"));
        }
        assert_eq!(storage.stored_items().len(), 400);
        for index in 0..400 {
            storage.delete(&format!("key{index}"));
        }
        assert_eq!(storage.stored_items().len(), 0);
    }

    #[test]
    fn invalid_path_falls_back_to_memory() {
        let dir = test_dir("invalid");
        let mut storage = Storage::open(&dir.join("nonexist/storage.db"));
        assert!(storage.in_memory_fallback);
        storage.set("foo", "bar".into());
        assert_eq!(storage.get("foo"), Some("bar"));
    }

    fn read_file_items(path: &Path) -> BTreeMap<String, String> {
        let connection = Connection::open(path).unwrap();
        read_items(&connection).unwrap()
    }

    fn expected_sample_map() -> BTreeMap<String, String> {
        sample_items().into_iter().collect()
    }

    fn hold_exclusive_lock(path: &Path, hold: Duration, insert_row: Option<(&'static str, &'static str)>) -> std::thread::JoinHandle<()> {
        let path = path.to_owned();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let connection = Connection::open(&path).unwrap();
            connection.execute_batch("BEGIN EXCLUSIVE").unwrap();
            locked_tx.send(()).unwrap();
            std::thread::sleep(hold);
            if let Some((key, value)) = insert_row {
                connection.execute("INSERT INTO ItemTable VALUES (?1, ?2)", params![key, value]).unwrap();
            }
            connection.execute_batch("COMMIT").unwrap();
        });
        locked_rx.recv().unwrap();
        handle
    }

    #[test]
    fn busy_refresh_preserves_cache_live_db_and_backup() {
        let dir = test_dir("busy-refresh");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());
        assert_eq!(read_file_items(&backup_path(&path)), expected_sample_map());

        let mut storage = Storage::open_with_busy_timeout(&path, Duration::from_millis(20));
        let blocker = Connection::open(&path).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();

        storage.refresh();
        assert!(!storage.erroneous);
        assert!(storage.busy_error);
        assert_eq!(storage.get("foo"), Some("bar"));
        assert_eq!(storage.get("some/foo/path"), Some("some/bar/path"));
        assert_eq!(storage.get(r#"{"foo":"bar"}"#), Some(r#"{"bar":"foo"}"#));

        drop(storage);
        blocker.execute_batch("ROLLBACK").unwrap();
        drop(blocker);

        assert_eq!(read_file_items(&path), expected_sample_map());
        assert_eq!(read_file_items(&backup_path(&path)), expected_sample_map());
    }

    #[test]
    fn busy_set_and_delete_replay_on_drop_preserving_concurrent_writes() {
        let dir = test_dir("busy-write-replay");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());

        let mut storage = Storage::open_with_busy_timeout(&path, Duration::from_millis(50));
        let blocker = Connection::open(&path).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        blocker.execute("INSERT INTO ItemTable VALUES (?1, ?2)", params!["concurrent", "kept"]).unwrap();

        storage.set("blocked", "value".into());
        storage.delete("foo");
        assert!(!storage.erroneous);
        assert!(storage.busy_error);
        assert_eq!(storage.pending_writes.len(), 2);

        blocker.execute_batch("COMMIT").unwrap();
        drop(blocker);
        drop(storage);

        let mut expected = expected_sample_map();
        expected.insert("concurrent".into(), "kept".into());
        expected.insert("blocked".into(), "value".into());
        expected.remove("foo");
        assert_eq!(read_file_items(&path), expected);
        assert_eq!(read_file_items(&backup_path(&path)), expected);
    }

    #[test]
    fn busy_write_held_through_drop_does_not_wipe_live_db_or_backup() {
        let dir = test_dir("busy-write-drop");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());

        let mut storage = Storage::open_with_busy_timeout(&path, Duration::from_millis(20));
        let blocker = Connection::open(&path).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();

        storage.set("blocked", "value".into());
        storage.delete("foo");
        assert!(!storage.erroneous);
        assert!(storage.busy_error);

        drop(storage);
        blocker.execute_batch("ROLLBACK").unwrap();
        drop(blocker);

        assert_eq!(read_file_items(&path), expected_sample_map());
        assert_eq!(read_file_items(&backup_path(&path)), expected_sample_map());
    }

    #[test]
    fn busy_open_does_not_unlink_live_db_and_replays_writes_on_drop() {
        let dir = test_dir("busy-open");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());
        assert_eq!(read_file_items(&backup_path(&path)), expected_sample_map());

        let blocker = Connection::open(&path).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        blocker.execute("INSERT INTO ItemTable VALUES (?1, ?2)", params!["during_lock", "kept"]).unwrap();

        let mut storage = Storage::open_with_busy_timeout(&path, Duration::from_millis(20));
        assert!(storage.in_memory_fallback);
        assert!(storage.opened_busy);
        assert!(!storage.erroneous);
        storage.set("fallback", "in-memory".into());
        assert_eq!(storage.get("fallback"), Some("in-memory"));

        blocker.execute_batch("COMMIT").unwrap();
        drop(blocker);
        drop(storage);

        let mut expected_live = expected_sample_map();
        expected_live.insert("during_lock".into(), "kept".into());
        expected_live.insert("fallback".into(), "in-memory".into());
        assert_eq!(read_file_items(&path), expected_live);
        assert_eq!(read_file_items(&backup_path(&path)), expected_live);
    }

    #[test]
    fn corrupt_item_table_page_recovers_from_backup_on_open() {
        let dir = test_dir("corrupt-table-page");
        let path = dir.join("storage.db");
        {
            let mut storage = Storage::open(&path);
            for i in 0..80 {
                storage.set(&format!("key-{i:03}"), "v".repeat(200));
            }
        }
        let expected = read_file_items(&backup_path(&path));
        assert_eq!(expected.len(), 80);

        // Corrupt the last data page while keeping the SQLite header and schema (page 1) valid.
        let mut bytes = fs::read(&path).unwrap();
        assert!(bytes.len() >= 8192, "expected multi-page database, got {} bytes", bytes.len());
        let last_page_start = bytes.len() - 4096;
        for byte in &mut bytes[last_page_start..] {
            *byte = 0xFF;
        }
        fs::write(&path, bytes).unwrap();

        // Confirm schema pragma still succeeds while SELECT fails with corruption.
        let probe = Connection::open(&path).unwrap();
        probe.execute_batch("PRAGMA user_version = 1; CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);").unwrap();
        assert!(is_corrupt_error(&read_items(&probe).unwrap_err()));
        drop(probe);

        let storage = Storage::open(&path);
        assert!(!storage.in_memory_fallback);
        assert!(!storage.erroneous);
        assert_eq!(storage.items, expected);
        drop(storage);
        assert_eq!(read_file_items(&path), expected);
    }

    #[test]
    fn brief_lock_succeeds_on_open_and_interactive_calls_do_not_block() {
        let dir = test_dir("brief-lock");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());

        let handle = hold_exclusive_lock(&path, Duration::from_millis(25), Some(("from_open_lock", "1")));
        let mut storage = Storage::open_with_busy_timeout(&path, Duration::from_millis(1000));
        handle.join().unwrap();
        assert!(!storage.in_memory_fallback);
        assert!(!storage.erroneous);
        assert!(!storage.busy_error);
        assert_eq!(storage.get("foo"), Some("bar"));
        assert_eq!(storage.get("from_open_lock"), Some("1"));

        // Interactive set/refresh must return promptly instead of blocking for open_busy_timeout (1000 ms).
        let blocker = Connection::open(&path).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let started = std::time::Instant::now();
        storage.refresh();
        storage.set("queued", "val".into());
        assert!(started.elapsed() < Duration::from_millis(200), "interactive call blocked for {:?}", started.elapsed());
        assert!(storage.busy_error);
        blocker.execute_batch("ROLLBACK").unwrap();
        drop(blocker);

        // Next successful write opportunistically flushes pending writes too.
        storage.set("flush_trigger", "ok".into());
        assert!(storage.pending_writes.is_empty());
        assert_eq!(read_file_items(&path).get("queued").map(String::as_str), Some("val"));
        assert_eq!(read_file_items(&path).get("flush_trigger").map(String::as_str), Some("ok"));
    }

    #[test]
    fn runtime_corruption_on_refresh_preserves_cache_and_rebuilds_on_drop() {
        let dir = test_dir("runtime-corrupt-refresh");
        let path = dir.join("storage.db");
        insert(&mut Storage::open(&path), &sample_items());

        let mut storage = Storage::open(&path);
        fs::write(&path, "This is now a broken DB").unwrap();
        storage.refresh();
        assert!(storage.erroneous);
        assert!(!storage.busy_error);
        assert_eq!(storage.get("foo"), Some("bar"));

        fs::remove_file(backup_path(&path)).unwrap();
        drop(storage);

        assert_eq!(read_file_items(&path), expected_sample_map());
        assert_eq!(read_file_items(&backup_path(&path)), expected_sample_map());
    }
}
