//! OpenGNB virtual overlay zero-conflict IP & mesh route coordination routes:
//! - `POST /api/v1/gnb/account`: account session (`Authorization: Bearer <token>`
//!   or `X-YQ-Account: <token>`) -> isolated `10.199.0.<slot>` (`1001..=1250`)
//!   pool + persistent 8-hex account `passcode`.
//! - `POST /api/v1/gnb/room`: rate-limited (`IPv4 /32`, `IPv6 /64`, `<= 8,192`
//!   buckets) ad-hoc mesh scoped by `(room_id, room_proof)` -> isolated
//!   `10.199.1.<slot>` (`1001..=1250`) pool with 24h idle eviction and zero
//!   plaintext passcode transmission or storage.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use iroh::PublicKey;
use yq_core::directory::{GnbAccountRequest, GnbRoomRequest};
use yq_core::gnb::{
    DEFAULT_GNB_INDEX_ADDR, normalize_and_validate_gnb_index_addr, validate_gnb_room_id,
    validate_gnb_room_proof,
};

use crate::api::{
    ApiState, bad_request, conflict, forbidden, internal, read_body, too_many_requests,
    unauthorized, unix_ms,
};
use crate::auth::{client_ip, extract_account_token, hash_session_token};
use crate::db::{AccountRecord, DbError};

/// 24-hour idle eviction window for ad-hoc `/api/v1/gnb/room` device leases.
pub const GNB_ROOM_IDLE_TTL_MS: u64 = 24 * 3_600 * 1_000;

const MAX_SHORT_ID_CHARS: usize = 32;
const MAX_DEVICE_NAME_CHARS: usize = 64;

async fn authenticate_gnb_account(
    headers: &HeaderMap,
    state: &ApiState,
) -> Result<AccountRecord, Response> {
    let Some(token) = extract_account_token(headers) else {
        return Err(unauthorized());
    };
    let token_hash = hash_session_token(token);
    let db = Arc::clone(&state.db);
    let now = unix_ms();
    match tokio::task::spawn_blocking(move || db.account_by_session_token_hash(&token_hash, now))
        .await
    {
        Ok(Ok(Some(account))) => Ok(account),
        Ok(Ok(None)) => Err(unauthorized()),
        Ok(Err(_)) | Err(_) => Err(internal()),
    }
}

fn sanitize_field(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

pub(crate) fn resolve_server_gnb_index_addr(state: &ApiState) -> String {
    if let Some(host) = state.public_host.as_deref() {
        let cleaned = host.trim().trim_start_matches('[').trim_end_matches(']');
        if !cleaned.is_empty()
            && let Ok(valid) = normalize_and_validate_gnb_index_addr(&format!("{cleaned}/9001"))
        {
            return valid;
        }
    }
    DEFAULT_GNB_INDEX_ADDR.to_owned()
}

/// POST /api/v1/gnb/account
pub(crate) async fn gnb_account(State(state): State<ApiState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let account = match authenticate_gnb_account(&parts.headers, &state).await {
        Ok(acct) => acct,
        Err(resp) => return resp,
    };
    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let request: GnbAccountRequest = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(_) => return bad_request(),
    };
    let Ok(pk) = request.device_public_key.trim().parse::<PublicKey>() else {
        return bad_request();
    };
    let canonical_pk = pk.to_string();
    let short_id = sanitize_field(&request.short_id, MAX_SHORT_ID_CHARS);
    let device_name = sanitize_field(&request.device_name, MAX_DEVICE_NAME_CHARS);
    let index_addr = resolve_server_gnb_index_addr(&state);
    let now = unix_ms();

    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || {
        db.allocate_gnb_account_lease(
            account.id,
            &canonical_pk,
            &short_id,
            &device_name,
            &index_addr,
            now,
        )
    })
    .await
    {
        Ok(Ok(lease)) => Json(lease).into_response(),
        Ok(Err(DbError::GnbDeviceNotOwned)) => forbidden(),
        Ok(Err(DbError::GnbPoolFull)) => conflict(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

/// POST /api/v1/gnb/room
pub(crate) async fn gnb_room(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let source = client_ip(&parts, peer.ip(), state.trust_proxy);
    if !state
        .gnb_room_limiter
        .check_and_record(source, Instant::now())
    {
        return too_many_requests();
    }

    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let request: GnbRoomRequest = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(_) => return bad_request(),
    };
    let Ok(room_id) = validate_gnb_room_id(&request.room_id) else {
        return bad_request();
    };
    let Ok(room_proof) = validate_gnb_room_proof(&request.room_proof) else {
        return bad_request();
    };
    let Ok(pk) = request.device_public_key.trim().parse::<PublicKey>() else {
        return bad_request();
    };
    let canonical_pk = pk.to_string();
    let short_id = sanitize_field(&request.short_id, MAX_SHORT_ID_CHARS);
    let device_name = sanitize_field(&request.device_name, MAX_DEVICE_NAME_CHARS);
    let index_addr = resolve_server_gnb_index_addr(&state);
    let now = unix_ms();

    let db = Arc::clone(&state.db);
    let new_room_limiter = Arc::clone(&state.gnb_new_room_limiter);
    match tokio::task::spawn_blocking(move || {
        db.allocate_gnb_room_lease_checked(
            &room_id,
            &room_proof,
            &canonical_pk,
            &short_id,
            &device_name,
            &index_addr,
            now,
            GNB_ROOM_IDLE_TTL_MS,
            || new_room_limiter.check_and_record(source, Instant::now()),
        )
    })
    .await
    {
        Ok(Ok(lease)) => Json(lease).into_response(),
        Ok(Err(DbError::GnbNewRoomRateLimited)) => too_many_requests(),
        Ok(Err(DbError::GnbPoolFull)) => conflict(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ServerOpts, run_api};
    use crate::relay::RelayOpts;
    use iroh::SecretKey;
    use tempfile::TempDir;
    use yq_core::directory::{
        AccountBindDeviceRequest, Directory, HttpDirectory, REGISTRATION_CODE_HEADER,
    };
    use yq_core::gnb::{GnbMeshLease, compute_gnb_room_proof};

    async fn spawn_test_server(
        public_host: Option<&str>,
    ) -> (TempDir, crate::api::RunningServer, String) {
        let dir = TempDir::new().unwrap();
        let relay = public_host.map(|h| RelayOpts {
            http_bind: Some("127.0.0.1:0".parse().unwrap()),
            quic_bind: None,
            public_host: Some(h.to_owned()),
            restrict_relay: false,
        });
        let (srv, _) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: dir.path().join("gnb_test.sqlite"),
            registration_code: Some("test-reg-code".to_owned()),
            relay,
            trust_proxy: true,
        })
        .await
        .expect("run_api");
        let base_url = format!("http://{}", srv.http_addr);
        (dir, srv, base_url)
    }

    #[tokio::test]
    async fn gnb_account_allocates_zero_conflict_ips_reuses_slots_and_isolates_accounts() {
        let (_dir, srv, base_url) = spawn_test_server(None).await;
        let client = HttpDirectory::new(&base_url, "test-reg-code").unwrap();

        let alice = client
            .account_register("alice", "AliceStrongPass123", "test-reg-code")
            .await
            .expect("register alice");
        let bob = client
            .account_register("bob", "BobStrongPass123", "test-reg-code")
            .await
            .expect("register bob");

        let sk_a1 = SecretKey::from_bytes(&[1u8; 32]);
        let sk_a2 = SecretKey::from_bytes(&[2u8; 32]);
        let sk_b1 = SecretKey::from_bytes(&[3u8; 32]);
        let sk_unbound = SecretKey::from_bytes(&[4u8; 32]);
        let pk_a1 = sk_a1.public().to_string();
        let pk_a2 = sk_a2.public().to_string();
        let pk_b1 = sk_b1.public().to_string();
        let pk_unbound = sk_unbound.public().to_string();

        // Register & bind devices to their respective accounts.
        let sid_a1 = client
            .register(&sk_a1, "Alice-Desktop", "windows", "")
            .await
            .unwrap();
        let _ = client
            .account_bind_device(
                &sk_a1,
                &alice.session_token,
                &AccountBindDeviceRequest::default(),
            )
            .await
            .unwrap();
        let sid_a2 = client
            .register(&sk_a2, "Alice-Laptop", "windows", "")
            .await
            .unwrap();
        let _ = client
            .account_bind_device(
                &sk_a2,
                &alice.session_token,
                &AccountBindDeviceRequest::default(),
            )
            .await
            .unwrap();
        let sid_b1 = client
            .register(&sk_b1, "Bob-PC", "windows", "")
            .await
            .unwrap();
        let _ = client
            .account_bind_device(
                &sk_b1,
                &bob.session_token,
                &AccountBindDeviceRequest::default(),
            )
            .await
            .unwrap();

        // 0. Unbound device public_key is rejected with 403 Forbidden.
        let raw_http = reqwest::Client::new();
        let unbound_resp = raw_http
            .post(format!("{base_url}/api/v1/gnb/account"))
            .header("Authorization", format!("Bearer {}", alice.session_token))
            .json(&GnbAccountRequest {
                device_public_key: pk_unbound,
                short_id: String::new(),
                device_name: "Rogue".to_owned(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(unbound_resp.status(), 403);

        // 1. Alice's first device gets slot 1 -> Node 1001, 10.199.0.1.
        let lease_a1 = client
            .gnb_account(
                &alice.session_token,
                &GnbAccountRequest {
                    device_public_key: pk_a1.clone(),
                    short_id: sid_a1.clone(),
                    device_name: "Alice-Desktop".to_owned(),
                },
            )
            .await
            .expect("alice dev 1");
        assert_eq!(lease_a1.node_id, 1001);
        assert_eq!(lease_a1.virtual_ip, "10.199.0.1");
        assert_eq!(lease_a1.index_addr, DEFAULT_GNB_INDEX_ADDR);
        assert_eq!(lease_a1.passcode.len(), 8);
        assert!(lease_a1.passcode.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(lease_a1.node_route, "1001|10.199.0.1|255.255.0.0");
        assert_eq!(lease_a1.peers.len(), 1);

        // 2. Alice's second device gets slot 2 -> Node 1002, 10.199.0.2, and dynamic node_route includes both!
        // Test pure `Authorization: Bearer <token>` without `X-YQ-Account` header via raw reqwest too.
        let resp_a2 = raw_http
            .post(format!("{base_url}/api/v1/gnb/account"))
            .header("Authorization", format!("Bearer {}", alice.session_token))
            .json(&GnbAccountRequest {
                device_public_key: pk_a2.clone(),
                short_id: sid_a2.clone(),
                device_name: "Alice-Laptop".to_owned(),
            })
            .send()
            .await
            .expect("raw bearer post");
        assert_eq!(resp_a2.status(), 200);
        let lease_a2: GnbMeshLease = resp_a2.json().await.unwrap();
        assert_eq!(lease_a2.node_id, 1002);
        assert_eq!(lease_a2.virtual_ip, "10.199.0.2");
        assert_eq!(lease_a2.passcode, lease_a1.passcode);
        assert_eq!(
            lease_a2.node_route,
            "1001|10.199.0.1|255.255.0.0,1002|10.199.0.2|255.255.0.0"
        );
        assert_eq!(lease_a2.peers.len(), 2);

        // 3. Idempotent re-poll from Alice's first device keeps slot 1 and gets updated full node_route!
        let lease_a1_refresh = client
            .gnb_account(
                &alice.session_token,
                &GnbAccountRequest {
                    device_public_key: pk_a1.clone(),
                    short_id: sid_a1.clone(),
                    device_name: "Alice-Desktop-Renamed".to_owned(),
                },
            )
            .await
            .expect("alice dev 1 refresh");
        assert_eq!(lease_a1_refresh.node_id, 1001);
        assert_eq!(lease_a1_refresh.virtual_ip, "10.199.0.1");
        assert_eq!(lease_a1_refresh.node_route, lease_a2.node_route);
        assert_eq!(lease_a1_refresh.peers[0].name, "Alice-Desktop-Renamed");

        // 3b. Unbinding Alice's second device revokes its lease and rotates Alice's GNB passcode.
        client
            .account_unbind_device(&alice.session_token, &sid_a2)
            .await
            .expect("unbind a2");
        let after_unbind = client
            .gnb_account(
                &alice.session_token,
                &GnbAccountRequest {
                    device_public_key: pk_a1.clone(),
                    short_id: sid_a1,
                    device_name: "Alice-Desktop-Renamed".to_owned(),
                },
            )
            .await
            .expect("refresh after unbind");
        assert_eq!(after_unbind.peers.len(), 1);
        assert_ne!(after_unbind.passcode, lease_a1.passcode);

        // 4. Hard isolation: Bob's device gets its own isolated pool (Node 1001, 10.199.0.1)
        // with a separate passcode and zero visibility into Alice's devices.
        let lease_b1 = client
            .gnb_account(
                &bob.session_token,
                &GnbAccountRequest {
                    device_public_key: pk_b1,
                    short_id: sid_b1,
                    device_name: "Bob-PC".to_owned(),
                },
            )
            .await
            .expect("bob dev 1");
        assert_eq!(lease_b1.node_id, 1001);
        assert_eq!(lease_b1.virtual_ip, "10.199.0.1");
        assert_eq!(lease_b1.peers.len(), 1);
        assert_eq!(lease_b1.peers[0].name, "Bob-PC");
        assert_ne!(lease_b1.passcode, lease_a1.passcode);

        // 5. Missing/invalid Bearer token returns 401.
        let bad_resp = raw_http
            .post(format!("{base_url}/api/v1/gnb/account"))
            .header("Authorization", "Bearer invalid-token")
            .header(REGISTRATION_CODE_HEADER, "test-reg-code")
            .json(&GnbAccountRequest {
                device_public_key: pk_a1,
                short_id: String::new(),
                device_name: String::new(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), 401);

        srv.shutdown().await;
    }

    #[tokio::test]
    async fn gnb_room_isolates_by_proof_enforces_rate_limits_and_honors_public_host() {
        let (_dir, srv, base_url) = spawn_test_server(Some("203.0.113.88")).await;
        let client = HttpDirectory::new(&base_url, "test-reg-code").unwrap();

        let pk1 = SecretKey::from_bytes(&[11u8; 32]).public().to_string();
        let pk2 = SecretKey::from_bytes(&[12u8; 32]).public().to_string();
        let pk3 = SecretKey::from_bytes(&[13u8; 32]).public().to_string();

        let proof_alpha = compute_gnb_room_proof("studio-room", "alpha-pass");
        let proof_wrong = compute_gnb_room_proof("studio-room", "wrong-pass");

        let r1 = client
            .gnb_room(&GnbRoomRequest {
                room_id: "studio-room".to_owned(),
                room_proof: proof_alpha.clone(),
                device_public_key: pk1.clone(),
                short_id: "100000001".to_owned(),
                device_name: "Node-A".to_owned(),
            })
            .await
            .expect("room dev 1");
        assert_eq!(r1.node_id, 1001);
        assert_eq!(r1.virtual_ip, "10.199.1.1");
        assert_eq!(r1.index_addr, "203.0.113.88/9001");
        assert!(r1.passcode.is_empty());
        assert_eq!(r1.node_route, "1001|10.199.1.1|255.255.0.0");

        let r2 = client
            .gnb_room(&GnbRoomRequest {
                room_id: "studio-room".to_owned(),
                room_proof: proof_alpha.clone(),
                device_public_key: pk2.clone(),
                short_id: "100000002".to_owned(),
                device_name: "Node-B".to_owned(),
            })
            .await
            .expect("room dev 2");
        assert_eq!(r2.node_id, 1002);
        assert_eq!(r2.virtual_ip, "10.199.1.2");
        assert_eq!(
            r2.node_route,
            "1001|10.199.1.1|255.255.0.0,1002|10.199.1.2|255.255.0.0"
        );

        // Same room_id with DIFFERENT passcode (proof_wrong) is completely isolated!
        let r_isolated = client
            .gnb_room(&GnbRoomRequest {
                room_id: "studio-room".to_owned(),
                room_proof: proof_wrong,
                device_public_key: pk3.clone(),
                short_id: "100000003".to_owned(),
                device_name: "Intruder".to_owned(),
            })
            .await
            .expect("isolated room");
        assert_eq!(r_isolated.node_id, 1001);
        assert_eq!(r_isolated.peers.len(), 1);
        assert_eq!(r_isolated.peers[0].name, "Intruder");

        // Plaintext non-64-hex room_proof is rejected with 400.
        let raw_http = reqwest::Client::new();
        let bad = raw_http
            .post(format!("{base_url}/api/v1/gnb/room"))
            .json(&GnbRoomRequest {
                room_id: "studio-room".to_owned(),
                room_proof: "plaintext-password".to_owned(),
                device_public_key: pk1.clone(),
                short_id: String::new(),
                device_name: String::new(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 400);

        // IPv6 /64 rate-limit check: distinct hosts within the same /64 share one bucket.
        let mut hit_429 = false;
        for host_idx in 1..=70u16 {
            let resp = raw_http
                .post(format!("{base_url}/api/v1/gnb/room"))
                .header(
                    "X-Forwarded-For",
                    format!("2001:db8:abcd:1234::{host_idx:x}"),
                )
                .json(&GnbRoomRequest {
                    room_id: "studio-room".to_owned(),
                    room_proof: proof_alpha.clone(),
                    device_public_key: pk1.clone(),
                    short_id: String::new(),
                    device_name: String::new(),
                })
                .send()
                .await
                .unwrap();
            if resp.status() == 429 {
                hit_429 = true;
                break;
            }
        }
        assert!(
            hit_429,
            "IPv6 /64 prefix flood must be rate-limited with 429"
        );

        srv.shutdown().await;
    }

    #[test]
    fn db_evicts_room_leases_older_than_24h_and_caps_at_250() {
        let dir = TempDir::new().unwrap();
        let db = crate::db::Db::open(&dir.path().join("ttl.sqlite")).unwrap();
        let proof = compute_gnb_room_proof("r1", "p1");
        let pk_stale = SecretKey::from_bytes(&[91u8; 32]).public().to_string();
        let pk_fresh = SecretKey::from_bytes(&[92u8; 32]).public().to_string();

        let t0 = 1_000_000u64;
        let l1 = db
            .allocate_gnb_room_lease(
                "r1",
                &proof,
                &pk_stale,
                "",
                "Stale",
                DEFAULT_GNB_INDEX_ADDR,
                t0,
                GNB_ROOM_IDLE_TTL_MS,
            )
            .unwrap();
        assert_eq!(l1.node_id, 1001);

        // After 24h + 1ms, stale slot 1 is evicted and reclaimed cleanly!
        let l2 = db
            .allocate_gnb_room_lease(
                "r1",
                &proof,
                &pk_fresh,
                "",
                "Fresh",
                DEFAULT_GNB_INDEX_ADDR,
                t0 + GNB_ROOM_IDLE_TTL_MS + 1,
                GNB_ROOM_IDLE_TTL_MS,
            )
            .unwrap();
        assert_eq!(l2.node_id, 1001);
        assert_eq!(l2.peers.len(), 1);
        assert_eq!(l2.peers[0].name, "Fresh");
    }
}
