//! SQLite storage: devices, presence and the server's configuration table.
//!
//! One connection behind a `Mutex` is enough at this server's scale (a few
//! thousand devices): every method takes the lock, runs its statements and
//! returns a typed error — nothing here panics on bad rows or wrong shapes.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use iroh::PublicKey;
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use yq_core::directory::DeviceRow;
use yq_core::gnb::{DEFAULT_GNB_NETMASK, GnbMeshLease, GnbMeshPeer};

use crate::api::{REGISTRATION_HASH_KEY, unix_ms};
use crate::auth;

/// Hard global ceiling on total active rows kept in `gnb_room_leases` across
/// all rooms so distributed `/64` prefix churn can never bloat the SQLite file.
pub const GNB_ROOM_GLOBAL_MAX_LEASES: i64 = 16_384;

/// Maximum number of concurrent active sessions retained per user account.
pub const MAX_ACCOUNT_SESSIONS_PER_ACCOUNT: i64 = 32;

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
    #[error("username already exists")]
    UsernameTaken,
    #[error("gnb virtual subnet pool is full (max 250 nodes)")]
    GnbPoolFull,
    #[error("device is not bound to this account")]
    GnbDeviceNotOwned,
    #[error("too many new gnb rooms created from this source")]
    GnbNewRoomRateLimited,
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
    pub account_id: Option<i64>,
}

/// One registered user account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRecord {
    pub id: i64,
    pub username: String,
}

/// One lookup answer: the key and name behind a short ID plus its presence.
#[derive(Debug, Clone)]
pub struct LookupRow {
    pub device_id: i64,
    pub account_id: Option<i64>,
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
    /// Opens (creating if needed) the database, ensures all tables exist, and
    /// applies idempotent column/index migrations for the account schema.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS accounts (
               id INTEGER PRIMARY KEY,
               username TEXT NOT NULL COLLATE NOCASE UNIQUE,
               password_hash TEXT NOT NULL,
               created_unix_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS account_sessions (
               id INTEGER PRIMARY KEY,
               account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
               token_hash BLOB NOT NULL UNIQUE,
               created_unix_ms INTEGER NOT NULL,
               expires_unix_ms INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_account_sessions_account_id
               ON account_sessions(account_id);
             CREATE INDEX IF NOT EXISTS idx_account_sessions_expires
               ON account_sessions(expires_unix_ms);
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
               key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS gnb_account_pools (
               account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
               passcode TEXT NOT NULL,
               created_unix_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS gnb_account_leases (
               account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
               slot INTEGER NOT NULL CHECK(slot >= 1 AND slot <= 250),
               public_key TEXT NOT NULL,
               short_id TEXT NOT NULL DEFAULT '',
               device_name TEXT NOT NULL DEFAULT '',
               updated_unix_ms INTEGER NOT NULL,
               PRIMARY KEY (account_id, slot),
               UNIQUE (account_id, public_key));
             CREATE TABLE IF NOT EXISTS gnb_room_leases (
               room_id TEXT NOT NULL,
               room_proof TEXT NOT NULL,
               slot INTEGER NOT NULL CHECK(slot >= 1 AND slot <= 250),
               public_key TEXT NOT NULL,
               short_id TEXT NOT NULL DEFAULT '',
               device_name TEXT NOT NULL DEFAULT '',
               updated_unix_ms INTEGER NOT NULL,
               PRIMARY KEY (room_id, room_proof, slot),
               UNIQUE (room_id, room_proof, public_key));
             CREATE INDEX IF NOT EXISTS idx_gnb_room_leases_updated
               ON gnb_room_leases(updated_unix_ms);",
        )?;
        migrate_devices_table(&conn)?;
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
            // Refresh only the Mac desktop capability hint on upgrade or
            // rollback. The first name, account, alias and ID remain stable.
            // This hint never authorizes desktop access.
            if matches!(platform, "macos" | "macos-desktop") {
                conn.execute(
                    "UPDATE devices SET platform = ?1 WHERE public_key = ?2
                     AND platform IN ('macos', 'macos-desktop') AND platform != ?1",
                    params![platform, public_key.as_slice()],
                )?;
            }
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
                "SELECT id, short_id, public_key, name, account_id FROM devices WHERE public_key = ?1",
                params![public_key.as_slice()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(id, short_id, blob, name, account_id)| {
            Ok(DeviceRecord {
                id,
                short_id,
                public_key: key_from_blob(blob)?,
                name,
                account_id,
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
                "SELECT d.id, d.account_id, d.public_key, d.name, d.alias,
                        p.last_seen_unix_ms, p.addr_json
                 FROM devices d LEFT JOIN presence p ON p.device_id = d.id
                 WHERE d.short_id = ?1",
                params![short_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((device_id, account_id, blob, name, alias, last_seen, addr_json)) = row else {
            return Ok(None);
        };
        let last_seen_unix_ms = last_seen.map(|value| value as u64);
        let online = is_online(last_seen_unix_ms, now_unix_ms, online_window);
        let effective_name = if alias.trim().is_empty() { name } else { alias };
        Ok(Some(LookupRow {
            device_id,
            account_id,
            public_key: key_from_blob(blob)?,
            name: effective_name,
            online,
            addr_json: if online { addr_json } else { None },
            last_seen_unix_ms,
        }))
    }

    /// Every registered device with its current online state (legacy single-tenant
    /// view used only when no accounts exist on the server).
    pub fn devices(
        &self,
        now_unix_ms: u64,
        online_window: Duration,
    ) -> Result<Vec<DeviceRow>, DbError> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT d.short_id, d.name, d.platform, d.public_key, d.alias,
                    d.wol_mac, d.wol_broadcast, d.account_id, p.last_seen_unix_ms
             FROM devices d LEFT JOIN presence p ON p.device_id = d.id
             ORDER BY d.short_id ASC",
        )?;
        let rows = stmt.query_map([], read_raw_device_row)?;
        let mut devices = Vec::new();
        for row in rows {
            devices.push(build_device_row(row?, now_unix_ms, online_window)?);
        }
        Ok(devices)
    }

    /// Lists only the devices bound to `account_id`.
    pub fn devices_for_account(
        &self,
        account_id: i64,
        now_unix_ms: u64,
        online_window: Duration,
    ) -> Result<Vec<DeviceRow>, DbError> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT d.short_id, d.name, d.platform, d.public_key, d.alias,
                    d.wol_mac, d.wol_broadcast, d.account_id, p.last_seen_unix_ms
             FROM devices d LEFT JOIN presence p ON p.device_id = d.id
             WHERE d.account_id = ?1
             ORDER BY d.short_id ASC",
        )?;
        let rows = stmt.query_map(params![account_id], read_raw_device_row)?;
        let mut devices = Vec::new();
        for row in rows {
            devices.push(build_device_row(row?, now_unix_ms, online_window)?);
        }
        Ok(devices)
    }

    /// Returns a single device row by database `id` (used when accounts exist
    /// and an unbound caller without `X-YQ-Account` queries `/devices`).
    pub fn device_row_by_id(
        &self,
        device_id: i64,
        now_unix_ms: u64,
        online_window: Duration,
    ) -> Result<Option<DeviceRow>, DbError> {
        let conn = self.lock();
        let raw = conn
            .query_row(
                "SELECT d.short_id, d.name, d.platform, d.public_key, d.alias,
                        d.wol_mac, d.wol_broadcast, d.account_id, p.last_seen_unix_ms
                 FROM devices d LEFT JOIN presence p ON p.device_id = d.id
                 WHERE d.id = ?1",
                params![device_id],
                read_raw_device_row,
            )
            .optional()?;
        raw.map(|r| build_device_row(r, now_unix_ms, online_window))
            .transpose()
    }

    /// `true` once at least one account exists in the `accounts` table.
    pub fn has_any_account(&self) -> Result<bool, DbError> {
        let conn = self.lock();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))?;
        Ok(count > 0)
    }

    /// Creates a new user account with an Argon2id PHC password hash.
    pub fn create_account(
        &self,
        username: &str,
        password_hash: &str,
        now_unix_ms: u64,
    ) -> Result<AccountRecord, DbError> {
        let conn = self.lock();
        let inserted = conn.execute(
            "INSERT INTO accounts (username, password_hash, created_unix_ms)
             VALUES (?1, ?2, ?3)",
            params![username, password_hash, now_unix_ms as i64],
        );
        match inserted {
            Ok(_) => Ok(AccountRecord {
                id: conn.last_insert_rowid(),
                username: username.to_string(),
            }),
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) => {
                Err(DbError::UsernameTaken)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Creates an account and its first session in one transaction. A failed
    /// session insert rolls the account back instead of leaving a partial
    /// registration that returns 500 on the first attempt and 409 on retry.
    pub fn create_account_with_session(
        &self,
        username: &str,
        password_hash: &str,
        token_hash: &[u8; 32],
        now_unix_ms: u64,
        expires_unix_ms: u64,
    ) -> Result<AccountRecord, DbError> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let inserted = tx.execute(
            "INSERT INTO accounts (username, password_hash, created_unix_ms)
             VALUES (?1, ?2, ?3)",
            params![username, password_hash, now_unix_ms as i64],
        );
        if let Err(e) = inserted {
            return if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) {
                Err(DbError::UsernameTaken)
            } else {
                Err(e.into())
            };
        }
        let account_id = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM account_sessions WHERE expires_unix_ms <= ?1",
            params![now_unix_ms as i64],
        )?;
        tx.execute(
            "INSERT INTO account_sessions (account_id, token_hash, created_unix_ms, expires_unix_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                account_id,
                token_hash.as_slice(),
                now_unix_ms as i64,
                expires_unix_ms as i64
            ],
        )?;
        tx.execute(
            "DELETE FROM account_sessions
             WHERE account_id = ?1
               AND id NOT IN (
                 SELECT id FROM account_sessions
                 WHERE account_id = ?1
                 ORDER BY created_unix_ms DESC, id DESC
                 LIMIT ?2
               )",
            params![account_id, MAX_ACCOUNT_SESSIONS_PER_ACCOUNT],
        )?;
        tx.commit()?;
        Ok(AccountRecord {
            id: account_id,
            username: username.to_owned(),
        })
    }

    /// Looks up an account by username (`COLLATE NOCASE`), returning the record
    /// and its stored Argon2id PHC password hash.
    pub fn account_by_username(
        &self,
        username: &str,
    ) -> Result<Option<(AccountRecord, String)>, DbError> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT id, username, password_hash FROM accounts WHERE username = ?1",
                params![username],
                |row| {
                    Ok((
                        AccountRecord {
                            id: row.get(0)?,
                            username: row.get(1)?,
                        },
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Stores a new account session's SHA-256 token hash (never the raw token),
    /// prunes expired sessions, and caps each account to at most the most
    /// recent [`MAX_ACCOUNT_SESSIONS_PER_ACCOUNT`] active sessions.
    pub fn create_account_session(
        &self,
        account_id: i64,
        token_hash: &[u8; 32],
        now_unix_ms: u64,
        expires_unix_ms: u64,
    ) -> Result<(), DbError> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let _ = tx.execute(
            "DELETE FROM account_sessions WHERE expires_unix_ms <= ?1",
            params![now_unix_ms as i64],
        );
        tx.execute(
            "INSERT INTO account_sessions (account_id, token_hash, created_unix_ms, expires_unix_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                account_id,
                token_hash.as_slice(),
                now_unix_ms as i64,
                expires_unix_ms as i64
            ],
        )?;
        tx.execute(
            "DELETE FROM account_sessions
             WHERE account_id = ?1
               AND id NOT IN (
                 SELECT id FROM account_sessions
                 WHERE account_id = ?1
                 ORDER BY created_unix_ms DESC, id DESC
                 LIMIT ?2
               )",
            params![account_id, MAX_ACCOUNT_SESSIONS_PER_ACCOUNT],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Resolves a live (unexpired) session by its SHA-256 token hash.
    pub fn account_by_session_token_hash(
        &self,
        token_hash: &[u8; 32],
        now_unix_ms: u64,
    ) -> Result<Option<AccountRecord>, DbError> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT a.id, a.username
                 FROM account_sessions s
                 JOIN accounts a ON a.id = s.account_id
                 WHERE s.token_hash = ?1 AND s.expires_unix_ms > ?2",
                params![token_hash.as_slice(), now_unix_ms as i64],
                |row| {
                    Ok(AccountRecord {
                        id: row.get(0)?,
                        username: row.get(1)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Destroys a session by its SHA-256 token hash.
    pub fn delete_account_session(&self, token_hash: &[u8; 32]) -> Result<bool, DbError> {
        let conn = self.lock();
        let removed = conn.execute(
            "DELETE FROM account_sessions WHERE token_hash = ?1",
            params![token_hash.as_slice()],
        )?;
        Ok(removed > 0)
    }

    /// Binds `device_id` to `account_id`, optionally updating its cloud alias
    /// and Wake-on-LAN metadata, and returns the updated `DeviceRow`.
    #[allow(clippy::too_many_arguments)]
    fn revoke_account_gnb_lease_in_tx(
        tx: &rusqlite::Transaction<'_>,
        account_id: i64,
        pk_blob: Vec<u8>,
    ) -> Result<(), DbError> {
        let pk_bytes = key_from_blob(pk_blob)?;
        let canonical_pk = PublicKey::from_bytes(&pk_bytes)
            .map_err(|_| DbError::Corrupt("invalid Ed25519 public_key bytes".to_string()))?
            .to_string();
        tx.execute(
            "DELETE FROM gnb_account_leases
             WHERE account_id = ?1 AND lower(public_key) = lower(?2)",
            params![account_id, canonical_pk],
        )?;
        let existing_passcode: Option<String> = tx
            .query_row(
                "SELECT passcode FROM gnb_account_pools WHERE account_id = ?1",
                params![account_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(old_passcode) = existing_passcode {
            let mut new_passcode = random_gnb_passcode_hex()?;
            while new_passcode == old_passcode {
                new_passcode = random_gnb_passcode_hex()?;
            }
            tx.execute(
                "UPDATE gnb_account_pools SET passcode = ?1 WHERE account_id = ?2",
                params![new_passcode, account_id],
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bind_device_to_account(
        &self,
        device_id: i64,
        account_id: i64,
        alias: Option<&str>,
        wol_mac: Option<&str>,
        wol_broadcast: Option<&str>,
        now_unix_ms: u64,
        online_window: Duration,
    ) -> Result<Option<DeviceRow>, DbError> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let prev: Option<(Option<i64>, Vec<u8>)> = tx
            .query_row(
                "SELECT account_id, public_key FROM devices WHERE id = ?1",
                params![device_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((prev_account_id, prev_pk_blob)) = prev else {
            return Ok(None);
        };
        let changed = tx.execute(
            "UPDATE devices
             SET account_id = ?1,
                 bound_unix_ms = ?2,
                 alias = COALESCE(?3, alias),
                 wol_mac = COALESCE(?4, wol_mac),
                 wol_broadcast = COALESCE(?5, wol_broadcast)
             WHERE id = ?6",
            params![
                account_id,
                now_unix_ms as i64,
                alias,
                wol_mac,
                wol_broadcast,
                device_id
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        if let Some(old_acct) = prev_account_id
            && old_acct != account_id
        {
            Self::revoke_account_gnb_lease_in_tx(&tx, old_acct, prev_pk_blob)?;
        }
        let raw = tx
            .query_row(
                "SELECT d.short_id, d.name, d.platform, d.public_key, d.alias,
                        d.wol_mac, d.wol_broadcast, d.account_id, p.last_seen_unix_ms
                 FROM devices d LEFT JOIN presence p ON p.device_id = d.id
                 WHERE d.id = ?1",
                params![device_id],
                read_raw_device_row,
            )
            .optional()?;
        tx.commit()?;
        raw.map(|r| build_device_row(r, now_unix_ms, online_window))
            .transpose()
    }

    /// Unbinds `short_id` only if it belongs to `account_id`, revoking that
    /// device's `gnb_account_leases` entry and rotating `gnb_account_pools.passcode`
    /// atomically in one SQLite transaction. Returns `false` when not found or
    /// owned by another account.
    pub fn unbind_device_from_account(
        &self,
        account_id: i64,
        short_id: &str,
    ) -> Result<bool, DbError> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let pk_blob: Option<Vec<u8>> = tx
            .query_row(
                "SELECT public_key FROM devices WHERE short_id = ?1 AND account_id = ?2",
                params![short_id, account_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(pk_blob) = pk_blob else {
            return Ok(false);
        };
        let changed = tx.execute(
            "UPDATE devices SET account_id = NULL, bound_unix_ms = NULL
             WHERE short_id = ?1 AND account_id = ?2",
            params![short_id, account_id],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        Self::revoke_account_gnb_lease_in_tx(&tx, account_id, pk_blob)?;
        tx.commit()?;
        Ok(true)
    }

    /// Updates cloud metadata (`alias`, `wol_mac`, `wol_broadcast`) for
    /// `short_id` only if it belongs to `account_id`. Returns `None` when not
    /// found or owned by another account.
    #[allow(clippy::too_many_arguments)]
    pub fn update_account_device_meta(
        &self,
        account_id: i64,
        short_id: &str,
        alias: Option<&str>,
        wol_mac: Option<&str>,
        wol_broadcast: Option<&str>,
        now_unix_ms: u64,
        online_window: Duration,
    ) -> Result<Option<DeviceRow>, DbError> {
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE devices
             SET alias = COALESCE(?1, alias),
                 wol_mac = COALESCE(?2, wol_mac),
                 wol_broadcast = COALESCE(?3, wol_broadcast)
             WHERE short_id = ?4 AND account_id = ?5",
            params![alias, wol_mac, wol_broadcast, short_id, account_id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let raw = conn
            .query_row(
                "SELECT d.short_id, d.name, d.platform, d.public_key, d.alias,
                        d.wol_mac, d.wol_broadcast, d.account_id, p.last_seen_unix_ms
                 FROM devices d LEFT JOIN presence p ON p.device_id = d.id
                 WHERE d.short_id = ?1 AND d.account_id = ?2",
                params![short_id, account_id],
                read_raw_device_row,
            )
            .optional()?;
        raw.map(|r| build_device_row(r, now_unix_ms, online_window))
            .transpose()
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

    /// Idempotently allocates or refreshes a unique GNB virtual node lease
    /// (`slot` `1..=250` -> `node_id = 1000 + slot`, `10.199.0.<slot>`) for
    /// `public_key` inside `account_id`'s isolated mesh pool, generating a
    /// persistent random 8-hex account `passcode` on first use.
    ///
    /// Runs in a single SQLite transaction:
    /// - Verifies that `public_key` is registered in `devices` and bound to
    ///   `account_id` (returning [`DbError::GnbDeviceNotOwned`] otherwise).
    /// - When all 250 slots are occupied, evicts the stalest (`updated_unix_ms`)
    ///   lease so an account pool never deadlocks permanently.
    pub fn allocate_gnb_account_lease(
        &self,
        account_id: i64,
        public_key: &str,
        short_id: &str,
        device_name: &str,
        index_addr: &str,
        now_unix_ms: u64,
    ) -> Result<GnbMeshLease, DbError> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let now_i64 = now_unix_ms as i64;
        let pk_bytes = decode_hex_32(public_key).ok_or(DbError::GnbDeviceNotOwned)?;
        let pk_lower = public_key.to_ascii_lowercase();

        let owned: Option<i64> = tx
            .query_row(
                "SELECT id FROM devices
                 WHERE public_key = ?1 AND account_id = ?2",
                params![&pk_bytes[..], account_id],
                |row| row.get(0),
            )
            .optional()?;
        if owned.is_none() {
            return Err(DbError::GnbDeviceNotOwned);
        }

        let passcode = match tx
            .query_row(
                "SELECT passcode FROM gnb_account_pools WHERE account_id = ?1",
                params![account_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            Some(existing) => existing,
            None => {
                let generated = random_gnb_passcode_hex()?;
                tx.execute(
                    "INSERT INTO gnb_account_pools (account_id, passcode, created_unix_ms)
                     VALUES (?1, ?2, ?3)",
                    params![account_id, generated, now_i64],
                )?;
                generated
            }
        };

        let existing_slot: Option<u8> = tx
            .query_row(
                "SELECT slot FROM gnb_account_leases
                 WHERE account_id = ?1 AND public_key = ?2",
                params![account_id, pk_lower],
                |row| row.get::<_, u8>(0),
            )
            .optional()?;

        let slot = match existing_slot {
            Some(s) => {
                tx.execute(
                    "UPDATE gnb_account_leases
                     SET short_id = CASE WHEN ?1 != '' THEN ?1 ELSE short_id END,
                         device_name = CASE WHEN ?2 != '' THEN ?2 ELSE device_name END,
                         updated_unix_ms = ?3
                     WHERE account_id = ?4 AND slot = ?5",
                    params![short_id, device_name, now_i64, account_id, s],
                )?;
                s
            }
            None => {
                let mut stmt = tx.prepare(
                    "SELECT slot FROM gnb_account_leases WHERE account_id = ?1 ORDER BY slot ASC",
                )?;
                let used: HashSet<u8> = stmt
                    .query_map(params![account_id], |row| row.get::<_, u8>(0))?
                    .collect::<Result<_, _>>()?;
                drop(stmt);
                let next_slot = match (1u8..=250u8).find(|s| !used.contains(s)) {
                    Some(free) => free,
                    None => {
                        let oldest_slot: u8 = tx.query_row(
                            "SELECT slot FROM gnb_account_leases
                             WHERE account_id = ?1
                             ORDER BY updated_unix_ms ASC, slot ASC
                             LIMIT 1",
                            params![account_id],
                            |row| row.get(0),
                        )?;
                        tx.execute(
                            "DELETE FROM gnb_account_leases WHERE account_id = ?1 AND slot = ?2",
                            params![account_id, oldest_slot],
                        )?;
                        oldest_slot
                    }
                };
                tx.execute(
                    "INSERT INTO gnb_account_leases
                     (account_id, slot, public_key, short_id, device_name, updated_unix_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        account_id,
                        next_slot,
                        pk_lower,
                        short_id,
                        device_name,
                        now_i64
                    ],
                )?;
                next_slot
            }
        };

        let mut stmt = tx.prepare(
            "SELECT slot, public_key, short_id, device_name
             FROM gnb_account_leases
             WHERE account_id = ?1
             ORDER BY slot ASC",
        )?;
        let peers: Vec<GnbMeshPeer> = stmt
            .query_map(params![account_id], |row| {
                let s: u8 = row.get(0)?;
                Ok(GnbMeshPeer {
                    node_id: 1000 + u64::from(s),
                    virtual_ip: format!("10.199.0.{s}"),
                    public_key: row.get(1)?,
                    short_id: row.get(2)?,
                    name: row.get(3)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        tx.commit()?;

        let node_route = peers
            .iter()
            .map(|p| format!("{}|{}|{DEFAULT_GNB_NETMASK}", p.node_id, p.virtual_ip))
            .collect::<Vec<_>>()
            .join(",");

        Ok(GnbMeshLease {
            node_id: 1000 + u64::from(slot),
            virtual_ip: format!("10.199.0.{slot}"),
            netmask: DEFAULT_GNB_NETMASK.to_owned(),
            node_route,
            index_addr: index_addr.to_owned(),
            passcode,
            peers,
        })
    }

    /// Idempotently allocates or refreshes a unique GNB virtual node lease
    /// (`slot` `1..=250` -> `node_id = 1000 + slot`, `10.199.1.<slot>`) for
    /// `public_key` inside the `(room_id, room_proof)` isolated pool after
    /// evicting expired room leases (`updated_unix_ms + idle_ttl_ms <= now`).
    #[allow(clippy::too_many_arguments)]
    pub fn allocate_gnb_room_lease(
        &self,
        room_id: &str,
        room_proof: &str,
        public_key: &str,
        short_id: &str,
        device_name: &str,
        index_addr: &str,
        now_unix_ms: u64,
        idle_ttl_ms: u64,
    ) -> Result<GnbMeshLease, DbError> {
        self.allocate_gnb_room_lease_inner(
            room_id,
            room_proof,
            public_key,
            short_id,
            device_name,
            index_addr,
            now_unix_ms,
            idle_ttl_ms,
            GNB_ROOM_GLOBAL_MAX_LEASES,
            || true,
        )
    }

    /// Like [`Self::allocate_gnb_room_lease`], additionally checking
    /// `allow_new_room` inside the SQLite transaction whenever this request
    /// would create a brand-new `(room_id, room_proof)` room.
    #[allow(clippy::too_many_arguments)]
    pub fn allocate_gnb_room_lease_checked<F>(
        &self,
        room_id: &str,
        room_proof: &str,
        public_key: &str,
        short_id: &str,
        device_name: &str,
        index_addr: &str,
        now_unix_ms: u64,
        idle_ttl_ms: u64,
        allow_new_room: F,
    ) -> Result<GnbMeshLease, DbError>
    where
        F: FnOnce() -> bool,
    {
        self.allocate_gnb_room_lease_inner(
            room_id,
            room_proof,
            public_key,
            short_id,
            device_name,
            index_addr,
            now_unix_ms,
            idle_ttl_ms,
            GNB_ROOM_GLOBAL_MAX_LEASES,
            allow_new_room,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn allocate_gnb_room_lease_inner<F>(
        &self,
        room_id: &str,
        room_proof: &str,
        public_key: &str,
        short_id: &str,
        device_name: &str,
        index_addr: &str,
        now_unix_ms: u64,
        idle_ttl_ms: u64,
        global_max_leases: i64,
        allow_new_room: F,
    ) -> Result<GnbMeshLease, DbError>
    where
        F: FnOnce() -> bool,
    {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let cutoff = now_unix_ms.saturating_sub(idle_ttl_ms) as i64;
        tx.execute(
            "DELETE FROM gnb_room_leases WHERE updated_unix_ms <= ?1",
            params![cutoff],
        )?;

        let now_i64 = now_unix_ms as i64;
        let existing_slot: Option<u8> = tx
            .query_row(
                "SELECT slot FROM gnb_room_leases
                 WHERE room_id = ?1 AND room_proof = ?2 AND public_key = ?3",
                params![room_id, room_proof, public_key],
                |row| row.get::<_, u8>(0),
            )
            .optional()?;

        let slot = match existing_slot {
            Some(s) => {
                tx.execute(
                    "UPDATE gnb_room_leases
                     SET short_id = CASE WHEN ?1 != '' THEN ?1 ELSE short_id END,
                         device_name = CASE WHEN ?2 != '' THEN ?2 ELSE device_name END,
                         updated_unix_ms = ?3
                     WHERE room_id = ?4 AND room_proof = ?5 AND slot = ?6",
                    params![short_id, device_name, now_i64, room_id, room_proof, s],
                )?;
                s
            }
            None => {
                let mut stmt = tx.prepare(
                    "SELECT slot FROM gnb_room_leases
                     WHERE room_id = ?1 AND room_proof = ?2
                     ORDER BY slot ASC",
                )?;
                let used: HashSet<u8> = stmt
                    .query_map(params![room_id, room_proof], |row| row.get::<_, u8>(0))?
                    .collect::<Result<_, _>>()?;
                drop(stmt);
                if used.is_empty() && !allow_new_room() {
                    return Err(DbError::GnbNewRoomRateLimited);
                }
                let next_slot = (1u8..=250u8)
                    .find(|s| !used.contains(s))
                    .ok_or(DbError::GnbPoolFull)?;
                // Expired rows (`updated_unix_ms + idle_ttl_ms <= now`) were
                // already pruned above; never evict an active room lease when
                // the global ceiling is reached.
                let total_rows: i64 =
                    tx.query_row("SELECT COUNT(*) FROM gnb_room_leases", [], |row| row.get(0))?;
                if total_rows >= global_max_leases {
                    return Err(DbError::GnbPoolFull);
                }
                tx.execute(
                    "INSERT INTO gnb_room_leases
                     (room_id, room_proof, slot, public_key, short_id, device_name, updated_unix_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        room_id,
                        room_proof,
                        next_slot,
                        public_key,
                        short_id,
                        device_name,
                        now_i64
                    ],
                )?;
                next_slot
            }
        };

        let mut stmt = tx.prepare(
            "SELECT slot, public_key, short_id, device_name
             FROM gnb_room_leases
             WHERE room_id = ?1 AND room_proof = ?2
             ORDER BY slot ASC",
        )?;
        let peers: Vec<GnbMeshPeer> = stmt
            .query_map(params![room_id, room_proof], |row| {
                let s: u8 = row.get(0)?;
                Ok(GnbMeshPeer {
                    node_id: 1000 + u64::from(s),
                    virtual_ip: format!("10.199.1.{s}"),
                    public_key: row.get(1)?,
                    short_id: row.get(2)?,
                    name: row.get(3)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        tx.commit()?;

        let node_route = peers
            .iter()
            .map(|p| format!("{}|{}|{DEFAULT_GNB_NETMASK}", p.node_id, p.virtual_ip))
            .collect::<Vec<_>>()
            .join(",");

        Ok(GnbMeshLease {
            node_id: 1000 + u64::from(slot),
            virtual_ip: format!("10.199.1.{slot}"),
            netmask: DEFAULT_GNB_NETMASK.to_owned(),
            node_route,
            index_addr: index_addr.to_owned(),
            passcode: String::new(),
            peers,
        })
    }
}

/// Adds the account & cloud metadata columns and index to an existing
/// `devices` table idempotently.
fn migrate_devices_table(conn: &Connection) -> Result<(), DbError> {
    let mut stmt = conn.prepare("PRAGMA table_info(devices)")?;
    let cols: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<_, _>>()?;
    drop(stmt);

    let migrations: &[(&str, &str)] = &[
        (
            "account_id",
            "ALTER TABLE devices ADD COLUMN account_id INTEGER REFERENCES accounts(id) ON DELETE SET NULL",
        ),
        (
            "alias",
            "ALTER TABLE devices ADD COLUMN alias TEXT NOT NULL DEFAULT ''",
        ),
        (
            "wol_mac",
            "ALTER TABLE devices ADD COLUMN wol_mac TEXT NOT NULL DEFAULT ''",
        ),
        (
            "wol_broadcast",
            "ALTER TABLE devices ADD COLUMN wol_broadcast TEXT NOT NULL DEFAULT ''",
        ),
        (
            "bound_unix_ms",
            "ALTER TABLE devices ADD COLUMN bound_unix_ms INTEGER",
        ),
    ];
    for &(col, sql) in migrations {
        if !cols.contains(col) {
            conn.execute_batch(sql)?;
        }
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_devices_account_id ON devices(account_id);",
    )?;
    Ok(())
}

type RawDeviceRow = (
    String,
    String,
    String,
    Vec<u8>,
    String,
    String,
    String,
    Option<i64>,
    Option<i64>,
);

fn read_raw_device_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawDeviceRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
    ))
}

fn build_device_row(
    raw: RawDeviceRow,
    now_unix_ms: u64,
    online_window: Duration,
) -> Result<DeviceRow, DbError> {
    let (
        short_id,
        raw_name,
        platform,
        pk_blob,
        alias,
        wol_mac,
        wol_broadcast,
        account_id,
        last_seen,
    ) = raw;
    let key_bytes = key_from_blob(pk_blob)?;
    let public_key = PublicKey::from_bytes(&key_bytes)
        .map_err(|_| DbError::Corrupt("invalid Ed25519 public_key bytes".to_string()))?
        .to_string();
    let last_seen_unix_ms = last_seen.map(|v| v as u64);
    let effective_name = if alias.trim().is_empty() {
        raw_name.clone()
    } else {
        alias.clone()
    };
    Ok(DeviceRow {
        short_id,
        name: effective_name,
        online: is_online(last_seen_unix_ms, now_unix_ms, online_window),
        platform,
        public_key,
        alias,
        hostname: raw_name,
        wol_mac,
        wol_broadcast,
        last_seen_unix_ms,
        account_bound: account_id.is_some(),
    })
}

/// Decodes a 64-character hex string into a 32-byte public key so queries hit
/// SQLite `BLOB UNIQUE` indexes directly instead of `lower(hex(...))`.
fn decode_hex_32(hex_str: &str) -> Option<[u8; 32]> {
    let bytes = hex_str.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = match pair[0] {
            b'0'..=b'9' => pair[0] - b'0',
            b'a'..=b'f' => pair[0] - b'a' + 10,
            b'A'..=b'F' => pair[0] - b'A' + 10,
            _ => return None,
        };
        let lo = match pair[1] {
            b'0'..=b'9' => pair[1] - b'0',
            b'a'..=b'f' => pair[1] - b'a' + 10,
            b'A'..=b'F' => pair[1] - b'A' + 10,
            _ => return None,
        };
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

/// A random non-zero 32-bit passcode encoded as 8 lowercase hex characters.
fn random_gnb_passcode_hex() -> Result<String, DbError> {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 4];
    loop {
        getrandom::getrandom(&mut bytes)?;
        if bytes != [0, 0, 0, 0] {
            break;
        }
    }
    let mut out = String::with_capacity(8);
    for b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    Ok(out)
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
    fn mac_host_upgrade_and_rollback_keep_registered_identity() {
        let dir = TempDir::new().unwrap();
        let db = open_db(&dir);
        let key = [4u8; 32];
        let (id, _) = db.register(&key, "Office", "macos").unwrap();
        for (reported, expected) in [
            ("macos-desktop", "macos-desktop"),
            ("linux", "macos-desktop"),
            ("macos", "macos"),
        ] {
            assert_eq!(
                db.register(&key, "Guest", reported).unwrap(),
                (id.clone(), false)
            );
            let platform: String = db
                .lock()
                .query_row(
                    "SELECT platform FROM devices WHERE short_id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(platform, expected);
            assert_eq!(db.device_by_key(&key).unwrap().unwrap().name, "Office");
        }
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

    #[test]
    fn idempotent_migration_upgrades_legacy_devices_table() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("legacy.sqlite");
        {
            let conn = Connection::open(&path).expect("raw sqlite");
            conn.execute_batch(
                "CREATE TABLE devices (
                   id INTEGER PRIMARY KEY,
                   short_id TEXT NOT NULL UNIQUE,
                   public_key BLOB NOT NULL UNIQUE,
                   name TEXT NOT NULL DEFAULT '',
                   platform TEXT NOT NULL DEFAULT '',
                   created_unix_ms INTEGER NOT NULL);
                 INSERT INTO devices (short_id, public_key, name, platform, created_unix_ms)
                 VALUES ('111222333', X'0101010101010101010101010101010101010101010101010101010101010101', 'LegacyPC', 'windows', 1000);",
            )
            .expect("seed legacy table");
        }
        // Opening twice proves idempotency.
        let _db1 = Db::open(&path).expect("first open migrates");
        let db2 = Db::open(&path).expect("second open is idempotent");
        assert!(!db2.has_any_account().expect("has_any_account"));
        let rows = db2
            .devices(2_000, Duration::from_secs(90))
            .expect("list migrated devices");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].short_id, "111222333");
        assert_eq!(rows[0].name, "LegacyPC");
        assert_eq!(rows[0].hostname, "LegacyPC");
        assert!(!rows[0].account_bound);
    }

    #[test]
    fn account_with_session_rolls_back_when_session_insert_fails() {
        let dir = TempDir::new().expect("temp dir");
        let db = open_db(&dir);
        let token = [0x5A; 32];
        db.create_account_with_session("first_user", "$argon2id$stub", &token, 1_000, 9_000)
            .expect("first account and session");
        let error = db
            .create_account_with_session("second_user", "$argon2id$stub", &token, 1_100, 9_000)
            .expect_err("duplicate session token must fail");
        assert!(!matches!(error, DbError::UsernameTaken));
        assert!(
            db.account_by_username("second_user")
                .expect("lookup rolled-back account")
                .is_none(),
            "the failed session insert must roll back the account"
        );
    }

    #[test]
    fn account_sessions_capped_at_32_per_account() {
        let dir = TempDir::new().expect("temp dir");
        let db = open_db(&dir);
        let acct = db
            .create_account("sess_user", "$argon2id$stub", 1_000)
            .expect("create account");
        for i in 0..40u64 {
            let mut hash = [0u8; 32];
            hash[0..8].copy_from_slice(&i.to_le_bytes());
            db.create_account_session(acct.id, &hash, 1_000 + i, 9_000_000)
                .expect("create session");
        }
        // Oldest 8 sessions (0..8) were evicted; newest 32 (8..40) remain valid.
        let mut old_hash = [0u8; 32];
        old_hash[0..8].copy_from_slice(&0u64.to_le_bytes());
        assert!(
            db.account_by_session_token_hash(&old_hash, 2_000)
                .unwrap()
                .is_none()
        );
        let mut kept_hash = [0u8; 32];
        kept_hash[0..8].copy_from_slice(&39u64.to_le_bytes());
        assert!(
            db.account_by_session_token_hash(&kept_hash, 2_000)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn gnb_account_enforces_ownership_evicts_oldest_at_250_and_revokes_on_unbind() {
        let dir = TempDir::new().expect("temp dir");
        let db = open_db(&dir);
        let acct = db
            .create_account("gnb_owner", "$argon2id$stub", 1_000)
            .expect("account");
        let other_acct = db
            .create_account("gnb_other", "$argon2id$stub", 1_000)
            .expect("other account");

        // Unbound key is refused with GnbDeviceNotOwned.
        let unbound_sk = iroh::SecretKey::from_bytes(&[0xAA; 32]);
        let unbound_pk = unbound_sk.public().to_string();
        assert!(matches!(
            db.allocate_gnb_account_lease(
                acct.id,
                &unbound_pk,
                "100000001",
                "Rogue",
                "107.172.127.175/9001",
                1_000
            ),
            Err(DbError::GnbDeviceNotOwned)
        ));

        // Register and bind 251 distinct devices to acct, allocating 250 slots first.
        let mut first_short = String::new();
        let mut first_pk = String::new();
        let mut second_short = String::new();
        let mut first_passcode = String::new();
        for idx in 1u16..=251u16 {
            let mut seed = [0u8; 32];
            seed[0..2].copy_from_slice(&idx.to_le_bytes());
            let sk = iroh::SecretKey::from_bytes(&seed);
            let pk_bytes = *sk.public().as_bytes();
            let pk_str = sk.public().to_string();
            let (short_id, _) = db
                .register(&pk_bytes, &format!("Dev-{idx}"), "windows")
                .expect("register");
            let dev = db.device_by_key(&pk_bytes).unwrap().unwrap();
            db.bind_device_to_account(
                dev.id,
                acct.id,
                None,
                None,
                None,
                10_000 + u64::from(idx),
                Duration::from_secs(90),
            )
            .expect("bind");
            if idx == 1 {
                first_short = short_id.clone();
                first_pk = pk_str.clone();
            } else if idx == 2 {
                second_short = short_id.clone();
            }
            if idx <= 250 {
                let lease = db
                    .allocate_gnb_account_lease(
                        acct.id,
                        &pk_str,
                        &short_id,
                        &format!("Dev-{idx}"),
                        "107.172.127.175/9001",
                        20_000 + u64::from(idx),
                    )
                    .expect("allocate within 250");
                assert_eq!(lease.node_id, 1000 + u64::from(idx));
                if idx == 1 {
                    first_passcode = lease.passcode;
                }
            } else {
                // 251st device MUST evict oldest lease (slot 1, updated_unix_ms = 20_001)
                // instead of failing with GnbPoolFull!
                let lease = db
                    .allocate_gnb_account_lease(
                        acct.id,
                        &pk_str,
                        &short_id,
                        "Dev-251",
                        "107.172.127.175/9001",
                        30_000,
                    )
                    .expect("251st device evicts oldest slot 1");
                assert_eq!(lease.node_id, 1001);
                assert_eq!(lease.virtual_ip, "10.199.0.1");
                assert_eq!(lease.peers.len(), 250);
                assert!(
                    !lease.peers.iter().any(|p| p.public_key == first_pk),
                    "evicted device must be gone from peers"
                );
            }
        }

        // Another account cannot lease acct's device.
        assert!(matches!(
            db.allocate_gnb_account_lease(
                other_acct.id,
                &first_pk,
                &first_short,
                "Stolen",
                "107.172.127.175/9001",
                31_000
            ),
            Err(DbError::GnbDeviceNotOwned)
        ));

        // Unbinding Dev-2 removes its GNB lease AND rotates the account passcode!
        assert!(
            db.unbind_device_from_account(acct.id, &second_short)
                .unwrap()
        );
        let seed3 = {
            let mut s = [0u8; 32];
            s[0..2].copy_from_slice(&3u16.to_le_bytes());
            s
        };
        let pk3 = iroh::SecretKey::from_bytes(&seed3).public().to_string();
        let refreshed = db
            .allocate_gnb_account_lease(acct.id, &pk3, "", "", "107.172.127.175/9001", 32_000)
            .expect("refresh remaining bound device");
        assert_ne!(
            refreshed.passcode, first_passcode,
            "unbinding a device must rotate gnb_account_pools.passcode"
        );
        assert_eq!(
            refreshed.peers.len(),
            249,
            "unbound device lease must be deleted immediately"
        );
    }

    #[test]
    fn gnb_room_global_cap_only_evicts_expired_leases_never_active() {
        let dir = TempDir::new().expect("temp dir");
        let db = open_db(&dir);
        let ttl = 60_000u64;
        let t0 = 1_000_000u64;
        let proof_a = yq_core::gnb::compute_gnb_room_proof("room-a", "p");
        let proof_b = yq_core::gnb::compute_gnb_room_proof("room-b", "p");
        let proof_c = yq_core::gnb::compute_gnb_room_proof("room-c", "p");
        let pk1 = iroh::SecretKey::from_bytes(&[1u8; 32]).public().to_string();
        let pk2 = iroh::SecretKey::from_bytes(&[2u8; 32]).public().to_string();
        let pk3 = iroh::SecretKey::from_bytes(&[3u8; 32]).public().to_string();

        // Fill global cap = 2 with two active rooms.
        db.allocate_gnb_room_lease_inner(
            "room-a",
            &proof_a,
            &pk1,
            "",
            "A",
            "107.172.127.175/9001",
            t0,
            ttl,
            2,
            || true,
        )
        .unwrap();
        db.allocate_gnb_room_lease_inner(
            "room-b",
            &proof_b,
            &pk2,
            "",
            "B",
            "107.172.127.175/9001",
            t0 + 10_000,
            ttl,
            2,
            || true,
        )
        .unwrap();

        // While both are active (t0 + 20_000 < t0 + ttl), room-c MUST be rejected
        // instead of evicting active room-a!
        assert!(matches!(
            db.allocate_gnb_room_lease_inner(
                "room-c",
                &proof_c,
                &pk3,
                "",
                "C",
                "107.172.127.175/9001",
                t0 + 20_000,
                ttl,
                2,
                || true,
            ),
            Err(DbError::GnbPoolFull)
        ));

        // Once room-a expires (t0 + ttl), room-a is pruned and room-c succeeds while room-b stays intact.
        let lc = db
            .allocate_gnb_room_lease_inner(
                "room-c",
                &proof_c,
                &pk3,
                "",
                "C",
                "107.172.127.175/9001",
                t0 + ttl,
                ttl,
                2,
                || true,
            )
            .unwrap();
        assert_eq!(lc.node_id, 1001);
    }

    #[test]
    fn rebinding_device_to_new_account_revokes_old_gnb_lease_and_rotates_passcode() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("rebind.sqlite")).unwrap();
        let now = 1_700_000_000_000u64;
        let acct1 = db.create_account("alice", "hash1", now).unwrap();
        let acct2 = db.create_account("bob", "hash2", now).unwrap();
        let key_a = iroh::SecretKey::from_bytes(&[71u8; 32]).public();
        let key_b = iroh::SecretKey::from_bytes(&[72u8; 32]).public();
        let (sid_a, _) = db.register(key_a.as_bytes(), "HostA", "windows").unwrap();
        let (sid_b, _) = db.register(key_b.as_bytes(), "HostB", "windows").unwrap();
        let dev_a = db.device_by_key(key_a.as_bytes()).unwrap().unwrap();
        let dev_b = db.device_by_key(key_b.as_bytes()).unwrap().unwrap();

        db.bind_device_to_account(
            dev_a.id,
            acct1.id,
            None,
            None,
            None,
            now,
            Duration::from_secs(60),
        )
        .unwrap();
        db.bind_device_to_account(
            dev_b.id,
            acct1.id,
            None,
            None,
            None,
            now,
            Duration::from_secs(60),
        )
        .unwrap();

        let l1 = db
            .allocate_gnb_account_lease(
                acct1.id,
                &key_a.to_string(),
                &sid_a,
                "HostA",
                "107.172.127.175/9001",
                now,
            )
            .unwrap();
        let _ = db
            .allocate_gnb_account_lease(
                acct1.id,
                &key_b.to_string(),
                &sid_b,
                "HostB",
                "107.172.127.175/9001",
                now,
            )
            .unwrap();
        let old_pass = l1.passcode.clone();

        // Rebind HostA directly to acct2 without explicit unbind first.
        db.bind_device_to_account(
            dev_a.id,
            acct2.id,
            None,
            None,
            None,
            now + 1000,
            Duration::from_secs(60),
        )
        .unwrap();

        let l1_after = db
            .allocate_gnb_account_lease(
                acct1.id,
                &key_b.to_string(),
                &sid_b,
                "HostB",
                "107.172.127.175/9001",
                now + 2000,
            )
            .unwrap();
        assert_ne!(
            l1_after.passcode, old_pass,
            "old account GNB passcode must rotate on rebind"
        );
        assert!(
            l1_after
                .peers
                .iter()
                .all(|p| p.public_key != key_a.to_string()),
            "rebound device must be removed from old account GNB mesh"
        );
    }
}
