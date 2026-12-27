//! Account registration, login, logout, device binding, unbinding, and cloud
//! metadata HTTP handlers for `/api/v1/account/*`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use yq_core::directory::{
    AccountAuthReply, AccountBindDeviceRequest, AccountDeviceMetaRequest, AccountLoginRequest,
    AccountRegisterRequest, DevicesReply,
};
use yq_core::wol::{format_mac, parse_broadcast_targets, parse_mac};

use crate::api::{
    ApiState, HEARTBEAT_WINDOW, bad_request, conflict, internal, not_found, read_body,
    unauthorized, unix_ms,
};
use crate::auth::{
    self, ACCOUNT_SESSION_TTL, AccountAuth, Signed, client_ip, generate_session_token,
    validate_password, validate_username, verify_registration_guard,
};
use crate::db::DbError;

const MAX_ALIAS_CHARS: usize = 64;

/// POST /api/v1/account/register
/// Validates non-empty username & password (400) BEFORE checking
/// `RegistrationGuard` (`X-YQ-Reg`) so malformed requests never burn
/// `WrongCodeLimiter` budget. Hashes with Argon2id, creates account + 90-day
/// session, returns 200 OK (`AccountAuthReply`), 400 on invalid input, 409 on
/// duplicate username.
pub(crate) async fn account_register(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let request: AccountRegisterRequest = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(_) => return bad_request(),
    };
    let Some(username) = validate_username(&request.username).map(str::to_owned) else {
        return bad_request();
    };
    if !validate_password(&request.password) {
        return bad_request();
    }

    if let Err(resp) = verify_registration_guard(&parts, peer.ip(), &state).await {
        return resp;
    }

    let Ok(permit) = Arc::clone(&state.argon2_permits).acquire_owned().await else {
        return internal();
    };
    let password = request.password;
    let password_hash = match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        auth::hash_registration_code(&password)
    })
    .await
    {
        Ok(Ok(hash)) => hash,
        Ok(Err(_)) | Err(_) => return internal(),
    };

    let Ok((session_token, token_hash)) = generate_session_token() else {
        return internal();
    };
    let now = unix_ms();
    let expires_unix_ms = now.saturating_add(ACCOUNT_SESSION_TTL.as_millis() as u64);
    let db = Arc::clone(&state.db);
    let created = tokio::task::spawn_blocking(move || {
        let acct = db.create_account(&username, &password_hash, now)?;
        db.create_account_session(acct.id, &token_hash, now, expires_unix_ms)?;
        Ok::<_, DbError>(acct)
    })
    .await;

    match created {
        Ok(Ok(acct)) => Json(AccountAuthReply {
            username: acct.username,
            session_token,
            expires_unix_ms,
        })
        .into_response(),
        Ok(Err(DbError::UsernameTaken)) => conflict(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

/// POST /api/v1/account/login
/// Protected by `WrongCodeLimiter` + `argon2_permits`. Runs a dummy Argon2id
/// verification on unknown usernames so timing and response (constant 401)
/// never act as a username existence oracle.
pub(crate) async fn account_login(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let source = client_ip(&parts, peer.ip(), state.trust_proxy);
    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let request: AccountLoginRequest = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(_) => return bad_request(),
    };

    let trimmed_user = request.username.trim().to_owned();
    let password = request.password;
    if trimmed_user.is_empty() || password.is_empty() || password.chars().count() > 128 {
        return bad_request();
    }

    let now_instant = Instant::now();
    let Some(attempt) = state.wrong_codes.try_begin(source, now_instant) else {
        return unauthorized();
    };

    let db_lookup = Arc::clone(&state.db);
    let lookup_user = trimmed_user.clone();
    let found = match tokio::task::spawn_blocking(move || {
        db_lookup.account_by_username(&lookup_user)
    })
    .await
    {
        Ok(Ok(row)) => row,
        Ok(Err(_)) | Err(_) => return internal(),
    };

    let Ok(permit) = Arc::clone(&state.argon2_permits).acquire_owned().await else {
        return internal();
    };
    let dummy_hash = Arc::clone(&state.dummy_password_hash);
    let verified_account = match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match found {
            Some((acct, stored_hash)) => {
                if auth::verify_registration_code(&stored_hash, &password) {
                    attempt.succeed();
                    Some(acct)
                } else {
                    attempt.fail();
                    None
                }
            }
            None => {
                // Constant-work dummy Argon2id verification on unknown username.
                let _ = auth::verify_registration_code(&dummy_hash, &password);
                attempt.fail();
                None
            }
        }
    })
    .await
    {
        Ok(res) => res,
        Err(_) => return internal(),
    };

    let Some(acct) = verified_account else {
        return unauthorized();
    };

    let Ok((session_token, token_hash)) = generate_session_token() else {
        return internal();
    };
    let now = unix_ms();
    let expires_unix_ms = now.saturating_add(ACCOUNT_SESSION_TTL.as_millis() as u64);
    let db_sess = Arc::clone(&state.db);
    let acct_id = acct.id;
    match tokio::task::spawn_blocking(move || {
        db_sess.create_account_session(acct_id, &token_hash, now, expires_unix_ms)
    })
    .await
    {
        Ok(Ok(())) => Json(AccountAuthReply {
            username: acct.username,
            session_token,
            expires_unix_ms,
        })
        .into_response(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

/// POST /api/v1/account/logout
/// Invalidates the current `X-YQ-Account` session token hash (`204 No Content`).
pub(crate) async fn account_logout(State(state): State<ApiState>, auth: AccountAuth) -> Response {
    let db = Arc::clone(&state.db);
    let hash = auth.token_hash;
    match tokio::task::spawn_blocking(move || db.delete_account_session(&hash)).await {
        Ok(Ok(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

/// GET /api/v1/account/devices
/// Lists all devices bound to the authenticated account.
pub(crate) async fn account_devices(State(state): State<ApiState>, auth: AccountAuth) -> Response {
    let db = Arc::clone(&state.db);
    let account_id = auth.account.id;
    let now = unix_ms();
    match tokio::task::spawn_blocking(move || {
        db.devices_for_account(account_id, now, HEARTBEAT_WINDOW)
    })
    .await
    {
        Ok(Ok(devices)) => Json(DevicesReply { devices }).into_response(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

/// POST /api/v1/account/devices/bind
/// Requires BOTH `X-YQ-Account` (`AccountAuth`) and device signature (`Signed`).
pub(crate) async fn account_bind_device(
    State(state): State<ApiState>,
    auth: AccountAuth,
    signed: Signed,
) -> Response {
    let request: AccountBindDeviceRequest = if signed.body.is_empty() {
        AccountBindDeviceRequest::default()
    } else {
        match serde_json::from_slice(&signed.body) {
            Ok(r) => r,
            Err(_) => return bad_request(),
        }
    };
    let (alias, wol_mac, wol_broadcast) = match validate_meta_fields(
        request.alias.as_deref(),
        request.wol_mac.as_deref(),
        request.wol_broadcast.as_deref(),
    ) {
        Ok(vals) => vals,
        Err(resp) => return resp,
    };

    let db = Arc::clone(&state.db);
    let device_id = signed.device.id;
    let account_id = auth.account.id;
    let now = unix_ms();
    match tokio::task::spawn_blocking(move || {
        db.bind_device_to_account(
            device_id,
            account_id,
            alias.as_deref(),
            wol_mac.as_deref(),
            wol_broadcast.as_deref(),
            now,
            HEARTBEAT_WINDOW,
        )
    })
    .await
    {
        Ok(Ok(Some(row))) => Json(row).into_response(),
        Ok(Ok(None)) => not_found(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

/// POST /api/v1/account/devices/{short_id}/unbind
/// Unbinds `short_id` only if owned by the authenticated account; else 404.
pub(crate) async fn account_unbind_device(
    State(state): State<ApiState>,
    auth: AccountAuth,
    Path(short_id): Path<String>,
) -> Response {
    let db = Arc::clone(&state.db);
    let account_id = auth.account.id;
    match tokio::task::spawn_blocking(move || db.unbind_device_from_account(account_id, &short_id))
        .await
    {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => not_found(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

/// POST /api/v1/account/devices/{short_id}/meta
/// Updates cloud `alias`, `wol_mac`, and/or `wol_broadcast` for a device owned
/// by the authenticated account; non-owned or unknown devices return 404.
pub(crate) async fn account_device_meta(
    State(state): State<ApiState>,
    auth: AccountAuth,
    Path(short_id): Path<String>,
    req: Request,
) -> Response {
    let (_, body) = req.into_parts();
    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let request: AccountDeviceMetaRequest = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(_) => return bad_request(),
    };
    let (alias, wol_mac, wol_broadcast) = match validate_meta_fields(
        request.alias.as_deref(),
        request.wol_mac.as_deref(),
        request.wol_broadcast.as_deref(),
    ) {
        Ok(vals) => vals,
        Err(resp) => return resp,
    };

    let db = Arc::clone(&state.db);
    let account_id = auth.account.id;
    let now = unix_ms();
    match tokio::task::spawn_blocking(move || {
        db.update_account_device_meta(
            account_id,
            &short_id,
            alias.as_deref(),
            wol_mac.as_deref(),
            wol_broadcast.as_deref(),
            now,
            HEARTBEAT_WINDOW,
        )
    })
    .await
    {
        Ok(Ok(Some(row))) => Json(row).into_response(),
        Ok(Ok(None)) => not_found(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

#[allow(clippy::type_complexity)]
fn validate_meta_fields(
    raw_alias: Option<&str>,
    raw_mac: Option<&str>,
    raw_broadcast: Option<&str>,
) -> Result<(Option<String>, Option<String>, Option<String>), Response> {
    let alias = match raw_alias {
        Some(a) => {
            let trimmed = a.trim();
            if trimmed.chars().count() > MAX_ALIAS_CHARS {
                return Err(bad_request());
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };

    let wol_mac = match raw_mac {
        Some(m) => {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                Some(String::new())
            } else {
                let parsed = parse_mac(trimmed).map_err(|_| bad_request())?;
                Some(format_mac(parsed))
            }
        }
        None => None,
    };

    let wol_broadcast = match raw_broadcast {
        Some(b) => {
            let trimmed = b.trim();
            if trimmed.is_empty() {
                Some(String::new())
            } else {
                parse_broadcast_targets(Some(trimmed)).map_err(|_| bad_request())?;
                Some(trimmed.to_owned())
            }
        }
        None => None,
    };

    Ok((alias, wol_mac, wol_broadcast))
}
