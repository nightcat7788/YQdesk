//! SQLite storage: devices, presence and the server's configuration table.
//!
//! One connection behind a `Mutex` is enough at this server's scale (a few
//! thousand devices): every method takes the lock, runs its statements and
//! returns a typed error — nothing here panics on bad rows or wrong shapes.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use yq_core::directory::DeviceRow;

use crate::api::{REGISTRATION_HASH_KEY, unix_ms};
use crate::auth;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("a stored value has the wrong shape: {0}")]
    Corrupt(String),
    #[error("random source: {0}")]
    Random(getrandom::Error),
    #[error("could not allocate a unique short id")]
    ShortIdExhausted,
}

// `getrandom::Error` implements only `Display`, so the conversion is manual.
impl From<getrandom::Error> for DbError {
    fn from(error: getrandom::Error) -> Self {
        DbError::Random(error)
    }
}

/// One registered device.
#[derive(Debug, Clone)]
pub struct DeviceRecord {
    pub id: i64,
    pub short_id: String,
    pub public_key: [u8; 32],
    pub name: String,
}

/// One lookup answer: the key and name behind a short ID plus its presence.
#[derive(Debug, Clone)]
pub struct LookupRow {
    pub public_key: [u8; 32],
    pub name: String,
    pub online: bool,
    /// The address exactly as the device published it (JSON); only set while
    /// the device is online.
    pub addr_json: Option<String>,
    pub last_seen_unix_ms: Option<u64>,
}

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    /// Opens (creating if needed) the database and makes sure the three
    /// tables exist.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS devices (
               id INTEGER PRIMARY KEY,
               short_id TEXT NOT NULL UNIQUE,
               public_key BLOB NOT NULL UNIQUE,
               name TEXT NOT NULL DEFAULT '',
               platform TEXT NOT NULL DEFAULT '',
               created_unix_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS presence (
               device_id INTEGER PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
               last_seen_unix_ms INTEGER NOT NULL,
               addr_json TEXT NOT NULL,
               updated_unix_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS server_config (
               key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a public key — idempotent: the same key keeps its short ID —
    /// and returns `(short_id, is_new)`. New short IDs are random
    /// nine-digit numbers; a uniqueness collision retries, at most 20 times.
    pub fn register(
        &self,
        public_key: &[u8; 32],
        name: &str,
        platform: &str,
    ) -> Result<(String, bool), DbError> {
        let conn = self.lock();
        let existing: Option<String> = conn
            .query_row(
                "SELECT short_id FROM devices WHERE public_key = ?1",
                params![public_key.as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(short_id) = existing {
            return Ok((short_id, false));
        }
        let created = unix_ms() as i64;
        for _ in 0..20 {
            let short_id = random_short_id()?;
            let inserted = conn.execute(
                "INSERT INTO devices (short_id, public_key, name, platform, created_unix_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![short_id, public_key.as_slice(), name, platform, created],
            );
            match inserted {
                Ok(_) => return Ok((short_id, true)),
                // The pre-check under the lock rules out the public_key
                // constraint, so a violation here is a short-ID collision.
                Err(e) if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(DbError::ShortIdExhausted)
    }

    /// The device behind a public key, if registered.
    pub fn device_by_key(&self, public_key: &[u8; 32]) -> Result<Option<DeviceRecord>, DbError> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT id, short_id, public_key, name FROM devices WHERE public_key = ?1",
                params![public_key.as_slice()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(id, short_id, blob, name)| {
            Ok(DeviceRecord {
                id,
                short_id,
                public_key: key_from_blob(blob)?,
                name,
            })
        })
        .transpose()
    }

    /// Records a publish: the address JSON and the heartbeat time.
    pub fn upsert_presence(
        &self,
        device_id: i64,
        addr_json: &str,
        now_unix_ms: u64,
    ) -> Result<(), DbError> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO presence (device_id, last_seen_unix_ms, addr_json, updated_unix_ms)
             VALUES (?1, ?2, ?3, ?2)
             ON CONFLICT(device_id) DO UPDATE SET
               last_seen_unix_ms = ?2, addr_json = ?3, updated_unix_ms = ?2",
            params![device_id, now_unix_ms as i64, addr_json],
        )?;
        Ok(())
    }

    /// Looks a short ID up. `online` means a presence beat inside
    /// `online_window` of `now_unix_ms`; a stale device answers offline with
    /// no address.
    pub fn lookup(
        &self,
        short_id: &str,
        now_unix_ms: u64,
        online_window: Duration,
    ) -> Result<Option<LookupRow>, DbError> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT d.public_key, d.name, p.last_seen_unix_ms, p.addr_json
                 FROM devices d LEFT JOIN presence p ON p.device_id = d.id
                 WHERE d.short_id = ?1",
                params![short_id],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((blob, name, last_seen, addr_json)) = row else {
            return Ok(None);
        };
        let last_seen_unix_ms = last_seen.map(|value| value as u64);
        let online = is_online(last_seen_unix_ms, now_unix_ms, online_window);
        Ok(Some(LookupRow {
            public_key: key_from_blob(blob)?,
            name,
            online,
            addr_json: if online { addr_json } else { None },
            last_seen_unix_ms,
        }))
    }

    /// Every registered device with its current online state.
    pub fn devices(
        &self,
        now_unix_ms: u64,
        online_window: Duration,
    ) -> Result<Vec<DeviceRow>, DbError> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT d.short_id, d.name, p.last_seen_unix_ms
             FROM devices d LEFT JOIN presence p ON p.device_id = d.id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })?;
        let mut devices = Vec::new();
        for row in rows {
            let (short_id, name, last_seen) = row?;
            devices.push(DeviceRow {
                short_id,
                name,
                online: is_online(
                    last_seen.map(|value| value as u64),
                    now_unix_ms,
                    online_window,
                ),
            });
        }
        Ok(devices)
    }

    /// Reads one `server_config` value.
    pub fn config_get(&self, key: &str) -> Result<Option<String>, DbError> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT value FROM server_config WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Writes one `server_config` value.
    pub fn config_set(&self, key: &str, value: &str) -> Result<(), DbError> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO server_config (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    /// `true` when the stored registration hash exists and `code` verifies
    /// against it. A missing or unreadable hash answers `false`.
    pub fn registration_hash_matches(&self, code: &str) -> bool {
        match self.config_get(REGISTRATION_HASH_KEY) {
            Ok(Some(hash)) => auth::verify_registration_code(&hash, code),
            _ => false,
        }
    }
}

/// A random short ID in 100000000..=999999999, as text.
fn random_short_id() -> Result<String, DbError> {
    let mut bytes = [0u8; 4];
    getrandom::getrandom(&mut bytes)?;
    let value = 100_000_000 + (u32::from_le_bytes(bytes) % 900_000_000);
    Ok(value.to_string())
}

/// A public key blob from the database; the column is written by this crate
/// only, but a wrong shape is a reported error, not a panic.
fn key_from_blob(blob: Vec<u8>) -> Result<[u8; 32], DbError> {
    let bytes: [u8; 32] = blob
        .try_into()
        .map_err(|_| DbError::Corrupt("public_key is not 32 bytes".to_string()))?;
    Ok(bytes)
}

/// `true` when the last beat sits inside the window (and is not in the
/// future).
fn is_online(last_seen_unix_ms: Option<u64>, now_unix_ms: u64, online_window: Duration) -> bool {
    match last_seen_unix_ms {
        Some(last) => last <= now_unix_ms && now_unix_ms - last <= online_window.as_millis() as u64,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn open_db(dir: &TempDir) -> Db {
        Db::open(&dir.path().join("yq.sqlite")).expect("open db")
    }

    #[test]
    fn register_is_idempotent_and_ids_are_nine_unique_digits() {
        let dir = TempDir::new().expect("temp dir");
        let db = open_db(&dir);
        let key = [1u8; 32];
        let (first, is_new) = db.register(&key, "desk", "windows").expect("register");
        assert!(is_new);
        let (second, is_new) = db.register(&key, "renamed", "linux").expect("re-register");
        assert!(!is_new, "the same key must not register twice");
        assert_eq!(first, second, "the same key must keep its short ID");
        assert_eq!(first.len(), 9);
        assert!(first.bytes().all(|b| b.is_ascii_digit()));
        let (other, _) = db.register(&[2u8; 32], "x", "y").expect("register other");
        assert_ne!(first, other, "different keys must get different short IDs");
        // The name of the first registration wins.
        let device = db.device_by_key(&key).expect("by key").expect("device");
        assert_eq!(device.name, "desk");
        assert_eq!(device.short_id, first);
    }

    #[test]
    fn presence_reads_online_inside_the_window_and_offline_outside() {
        let dir = TempDir::new().expect("temp dir");
        let db = open_db(&dir);
        let (short_id, _) = db
            .register(&[3u8; 32], "desk", "windows")
            .expect("register");
        let device = db
            .device_by_key(&[3u8; 32])
            .expect("by key")
            .expect("device");
        let now = 10_000_000u64;
        let window = Duration::from_secs(90);
        db.upsert_presence(device.id, "{\"id\":\"a\"}", now)
            .expect("publish");
        let fresh = db
            .lookup(&short_id, now + 1_000, window)
            .expect("lookup")
            .expect("found");
        assert!(fresh.online);
        assert_eq!(fresh.addr_json.as_deref(), Some("{\"id\":\"a\"}"));
        assert_eq!(fresh.last_seen_unix_ms, Some(now));
        assert_eq!(fresh.public_key, [3u8; 32]);
        let stale = db
            .lookup(&short_id, now + 91_000, window)
            .expect("lookup")
            .expect("found");
        assert!(!stale.online, "outside the window the device is offline");
        assert_eq!(stale.addr_json, None, "a stale device carries no address");
        assert!(
            db.lookup("999999999", now, window)
                .expect("lookup")
                .is_none()
        );
        let rows = db.devices(now + 1_000, window).expect("devices");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].online);
        let rows = db.devices(now + 91_000, window).expect("devices");
        assert!(!rows[0].online);
    }

    #[test]
    fn config_round_trip_and_registration_hash() {
        let dir = TempDir::new().expect("temp dir");
        let db = open_db(&dir);
        assert_eq!(
            db.config_get(REGISTRATION_HASH_KEY).expect("get"),
            None,
            "a fresh database stores no registration hash"
        );
        assert!(!db.registration_hash_matches("whatever"));
        let hash = auth::hash_registration_code("a-code").expect("hash");
        db.config_set(REGISTRATION_HASH_KEY, &hash).expect("set");
        assert!(db.registration_hash_matches("a-code"));
        assert!(!db.registration_hash_matches("other"));
    }
}
