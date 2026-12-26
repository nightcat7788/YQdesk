//! Ephemeral in-memory 15-minute read-only screen share registry and HTTP
//! endpoints (`POST /api/v1/share`, `POST /api/v1/share/revoke`,
//! `GET /api/v1/share/{share_token}`, `POST /api/v1/share/{share_token}/session`).
//!
//! Security invariants:
//! - `temp_code` resides ONLY in process RAM (`ShareRegistry`, capped at 4,096
//!   entries) and is NEVER persisted to SQLite or printed via `Debug`.
//! - `share_token` carries 24 random bytes (192 bits) encoded as URL-safe base64.
//! - Revocation or TTL expiration immediately signals `revoke_tx.send(true)`,
//!   severing all active guest Web streams watching that share.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use axum::Json;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use tokio::sync::watch;
use yq_core::directory::{CreateShareReply, CreateShareRequest, RevokeShareRequest};

use crate::api::{
    ApiState, HEARTBEAT_WINDOW, bad_request, internal, not_found, too_many_requests, unix_ms,
};
use crate::auth::{Signed, client_ip};
use crate::db::DeviceRecord;
use crate::web_portal;

/// Maximum concurrent active shares held in server RAM.
pub const MAX_ACTIVE_SHARES: usize = 4_096;
/// Default share TTL: 15 minutes (`900 s`).
pub const DEFAULT_SHARE_TTL_SECS: u32 = 900;
/// Maximum allowed share TTL: 60 minutes (`3,600 s`).
pub const MAX_SHARE_TTL_SECS: u32 = 3_600;
/// Maximum character length of a display `device_name` stored in a share entry.
const MAX_SHARE_DEVICE_NAME_CHARS: usize = 64;

/// One live read-only screen share entry stored strictly in memory.
#[derive(Clone)]
pub struct ShareEntry {
    pub share_id: String,
    pub share_token: String,
    pub owner_device_id: i64,
    pub owner_public_key: [u8; 32],
    pub short_id: String,
    pub device_name: String,
    pub(crate) temp_code: String,
    pub created_unix_ms: u64,
    pub expires_unix_ms: u64,
    pub revoke_tx: watch::Sender<bool>,
}

impl std::fmt::Debug for ShareEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShareEntry")
            .field("share_id", &self.share_id)
            .field("short_id", &self.short_id)
            .field("device_name", &self.device_name)
            .field("temp_code", &"<redacted>")
            .field("expires_unix_ms", &self.expires_unix_ms)
            .finish()
    }
}

impl ShareEntry {
    pub fn subscribe_revoke(&self) -> watch::Receiver<bool> {
        self.revoke_tx.subscribe()
    }
}

#[derive(Default)]
struct ShareTables {
    by_id: HashMap<String, ShareEntry>,
    id_by_token: HashMap<String, String>,
}

/// Bounded in-memory registry of active read-only screen share links.
pub struct ShareRegistry {
    max_entries: usize,
    tables: Mutex<ShareTables>,
}

#[derive(Debug)]
pub enum ShareCreateError {
    InvalidInput,
    Random(getrandom::Error),
}

impl ShareRegistry {
    pub fn new() -> Self {
        Self::with_max_entries(MAX_ACTIVE_SHARES)
    }

    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            tables: Mutex::new(ShareTables::default()),
        }
    }

    pub fn len(&self) -> usize {
        self.tables
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .by_id
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn prune_expired(tables: &mut ShareTables, now_unix_ms: u64) {
        let expired_ids: Vec<String> = tables
            .by_id
            .iter()
            .filter(|(_, e)| e.expires_unix_ms <= now_unix_ms)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired_ids {
            if let Some(removed) = tables.by_id.remove(&id) {
                tables.id_by_token.remove(&removed.share_token);
                let _ = removed.revoke_tx.send(true);
            }
        }
    }

    /// Creates a new time-limited read-only share entry in memory.
    pub fn create(
        &self,
        device: &DeviceRecord,
        req: &CreateShareRequest,
        now_unix_ms: u64,
    ) -> Result<CreateShareReply, ShareCreateError> {
        let code = req.temp_code.trim();
        if code.is_empty() || code.len() > 128 {
            return Err(ShareCreateError::InvalidInput);
        }
        let ttl_secs = if req.ttl_secs == 0 {
            DEFAULT_SHARE_TTL_SECS
        } else {
            req.ttl_secs.min(MAX_SHARE_TTL_SECS)
        };

        let mut id_raw = [0u8; 16];
        getrandom::getrandom(&mut id_raw).map_err(ShareCreateError::Random)?;
        let share_id = URL_SAFE_NO_PAD.encode(id_raw);

        // 24 random bytes -> 32 URL-safe base64 characters.
        let mut token_raw = [0u8; 24];
        getrandom::getrandom(&mut token_raw).map_err(ShareCreateError::Random)?;
        let share_token = URL_SAFE_NO_PAD.encode(token_raw);
        let share_path = format!("/s/{share_token}");

        let raw_name = if req.device_name.trim().is_empty() {
            device.name.trim()
        } else {
            req.device_name.trim()
        };
        let device_name: String = raw_name
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_SHARE_DEVICE_NAME_CHARS)
            .collect();
        let device_name = if device_name.trim().is_empty() {
            format!("设备 {}", device.short_id)
        } else {
            device_name
        };

        let expires_unix_ms = now_unix_ms.saturating_add(u64::from(ttl_secs) * 1_000);
        let (revoke_tx, _) = watch::channel(false);

        let entry = ShareEntry {
            share_id: share_id.clone(),
            share_token: share_token.clone(),
            owner_device_id: device.id,
            owner_public_key: device.public_key,
            short_id: device.short_id.clone(),
            device_name,
            temp_code: code.to_owned(),
            created_unix_ms: now_unix_ms,
            expires_unix_ms,
            revoke_tx,
        };

        let mut tables = self.tables.lock().unwrap_or_else(PoisonError::into_inner);
        Self::prune_expired(&mut tables, now_unix_ms);

        while tables.by_id.len() >= self.max_entries {
            let Some(oldest_id) = tables
                .by_id
                .iter()
                .min_by_key(|(_, e)| e.expires_unix_ms)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            if let Some(evicted) = tables.by_id.remove(&oldest_id) {
                tables.id_by_token.remove(&evicted.share_token);
                let _ = evicted.revoke_tx.send(true);
            }
        }

        tables
            .id_by_token
            .insert(share_token.clone(), share_id.clone());
        tables.by_id.insert(share_id.clone(), entry);

        Ok(CreateShareReply {
            share_id,
            share_token,
            share_path,
            expires_unix_ms,
        })
    }

    /// Resolves a live, unexpired share entry by its URL token.
    pub fn get_by_token(&self, share_token: &str, now_unix_ms: u64) -> Option<ShareEntry> {
        if share_token.is_empty() || share_token.len() > 96 {
            return None;
        }
        let mut tables = self.tables.lock().unwrap_or_else(PoisonError::into_inner);
        Self::prune_expired(&mut tables, now_unix_ms);
        let id = tables.id_by_token.get(share_token)?;
        tables.by_id.get(id).cloned()
    }

    /// Revokes `share_id` if and only if it belongs to `owner_device_id`,
    /// immediately broadcasting `true` on its `revoke_tx` watch channel.
    pub fn revoke(&self, owner_device_id: i64, share_id: &str, now_unix_ms: u64) -> bool {
        let mut tables = self.tables.lock().unwrap_or_else(PoisonError::into_inner);
        Self::prune_expired(&mut tables, now_unix_ms);
        let owned = tables
            .by_id
            .get(share_id)
            .is_some_and(|e| e.owner_device_id == owner_device_id);
        if !owned {
            return false;
        }
        if let Some(removed) = tables.by_id.remove(share_id) {
            tables.id_by_token.remove(&removed.share_token);
            let _ = removed.revoke_tx.send(true);
            return true;
        }
        false
    }
}

impl Default for ShareRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Public metadata returned by `GET /api/v1/share/{share_token}` (never contains `temp_code`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharePublicInfo {
    pub share_id: String,
    pub device_name: String,
    pub short_id: String,
    pub online: bool,
    pub expires_unix_ms: u64,
    pub remaining_secs: u64,
    pub read_only: bool,
}

/// `POST /api/v1/share` — signed by the controlled device's Ed25519 key.
pub(crate) async fn create_share(State(state): State<ApiState>, signed: Signed) -> Response {
    let req: CreateShareRequest = match serde_json::from_slice(&signed.body) {
        Ok(r) => r,
        Err(_) => return bad_request(),
    };
    let now = unix_ms();
    match state.shares.create(&signed.device, &req, now) {
        Ok(reply) => Json(reply).into_response(),
        Err(ShareCreateError::InvalidInput) => bad_request(),
        Err(ShareCreateError::Random(_)) => internal(),
    }
}

/// `POST /api/v1/share/revoke` — signed by the controlled device's Ed25519 key.
pub(crate) async fn revoke_share(State(state): State<ApiState>, signed: Signed) -> Response {
    let req: RevokeShareRequest = match serde_json::from_slice(&signed.body) {
        Ok(r) => r,
        Err(_) => return bad_request(),
    };
    let now = unix_ms();
    if state
        .shares
        .revoke(signed.device.id, req.share_id.trim(), now)
    {
        StatusCode::NO_CONTENT.into_response()
    } else {
        not_found()
    }
}

/// `GET /api/v1/share/{share_token}` — public metadata for the `/s/{token}` viewer SPA.
pub(crate) async fn get_share_info(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(share_token): Path<String>,
    req: Request,
) -> Response {
    let (parts, _) = req.into_parts();
    let source = client_ip(&parts, peer.ip(), state.trust_proxy);
    if !state
        .lookup_limiter
        .check_and_record(source, Instant::now())
    {
        return too_many_requests();
    }
    let now = unix_ms();
    let Some(entry) = state.shares.get_by_token(share_token.trim(), now) else {
        return not_found();
    };
    let db = Arc::clone(&state.db);
    let sid = entry.short_id.clone();
    let online = tokio::task::spawn_blocking(move || db.lookup(&sid, now, HEARTBEAT_WINDOW))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .is_some_and(|row| row.online);

    let remaining_secs = entry.expires_unix_ms.saturating_sub(now) / 1_000;
    Json(SharePublicInfo {
        share_id: entry.share_id,
        device_name: entry.device_name,
        short_id: entry.short_id,
        online,
        expires_unix_ms: entry.expires_unix_ms,
        remaining_secs,
        read_only: true,
    })
    .into_response()
}

/// `POST /api/v1/share/{share_token}/session` — opens a strictly `permission::VIEW`
/// read-only Web gateway session tied to the share's revoke signal and expiry.
pub(crate) async fn create_share_session(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(share_token): Path<String>,
    req: Request,
) -> Response {
    let (parts, _) = req.into_parts();
    let source = client_ip(&parts, peer.ip(), state.trust_proxy);
    if !state
        .lookup_limiter
        .check_and_record(source, Instant::now())
    {
        return too_many_requests();
    }
    let now = unix_ms();
    let Some(entry) = state.shares.get_by_token(share_token.trim(), now) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "分享链接不存在、已过期或已被撤回" })),
        )
            .into_response();
    };
    web_portal::start_share_guest_session(state, entry).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_device(id: i64) -> DeviceRecord {
        DeviceRecord {
            id,
            short_id: format!("{:09}", 100_000_000 + id),
            public_key: [id as u8; 32],
            name: "Studio-Workstation".into(),
            account_id: None,
        }
    }

    #[test]
    fn share_registry_redacts_secret_enforces_cap_and_fires_revoke_watch() {
        let reg = ShareRegistry::with_max_entries(2);
        let dev1 = sample_device(1);
        let dev2 = sample_device(2);
        let now = 1_000_000u64;

        let r1 = reg
            .create(
                &dev1,
                &CreateShareRequest {
                    ttl_secs: 900,
                    temp_code: "CODE1111".into(),
                    device_name: "Host-1".into(),
                },
                now,
            )
            .unwrap();
        // 24 bytes URL-safe base64 without padding = 32 chars.
        assert_eq!(r1.share_token.len(), 32);
        let e1 = reg.get_by_token(&r1.share_token, now).unwrap();
        assert!(!format!("{e1:?}").contains("CODE1111"));
        let rx1 = e1.subscribe_revoke();
        assert!(!*rx1.borrow());

        // Non-owner cannot revoke dev1's share.
        assert!(!reg.revoke(dev2.id, &r1.share_id, now));
        assert!(!*rx1.borrow());

        // Second share fills cap (2); third share evicts earliest-expiring (r1) and fires rx1!
        let _r2 = reg
            .create(
                &dev1,
                &CreateShareRequest {
                    ttl_secs: 1200,
                    temp_code: "CODE2222".into(),
                    device_name: "Host-2".into(),
                },
                now,
            )
            .unwrap();
        let r3 = reg
            .create(
                &dev2,
                &CreateShareRequest {
                    ttl_secs: 1500,
                    temp_code: "CODE3333".into(),
                    device_name: "Host-3".into(),
                },
                now,
            )
            .unwrap();
        assert_eq!(reg.len(), 2);
        assert!(*rx1.borrow(), "evicted share must signal revoke_tx");
        assert!(reg.get_by_token(&r1.share_token, now).is_none());

        // Explicit owner revoke signals revoke_tx immediately.
        let e3 = reg.get_by_token(&r3.share_token, now).unwrap();
        let rx3 = e3.subscribe_revoke();
        assert!(reg.revoke(dev2.id, &r3.share_id, now));
        assert!(*rx3.borrow());
        assert!(reg.get_by_token(&r3.share_token, now).is_none());
    }
}
