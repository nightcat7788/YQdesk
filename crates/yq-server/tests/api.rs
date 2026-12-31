//! End-to-end tests for the directory HTTP API: `run_api` serves in-process
//! on `127.0.0.1:0` and `HttpDirectory` talks to it the way the app will.
//!
//! Every test runs under a timeout, every wrong credential must produce the
//! same constant 401, and the fixed registration code below is a throwaway
//! fixture that never appears in an assertion message.

use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use iroh::{EndpointAddr, SecretKey, TransportAddr};
use reqwest::Client;
use yq_core::directory::{
    ACCOUNT_TOKEN_HEADER, API_PREFIX, AccountBindDeviceRequest, AccountDeviceMetaRequest,
    Directory, DirectoryError, HttpDirectory, REGISTRATION_CODE_HEADER, SignedHeaders,
    sign_headers,
};
use yq_server::{RelayOpts, RunningServer, ServerError, ServerOpts, run_api};

/// The suite's fixed throwaway registration code. It guards a database that
/// lives in a temp dir for the length of one test.
const CODE: &str = "test-registration-code";

/// A wrong code for the negative tests; deliberately not `CODE`.
const WRONG_CODE: &str = "not-the-code";

/// The 31-character table the server generates first-run codes from (no
/// easily confused characters).
const GENERATED_CODE_TABLE: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// Every test must finish inside this much wall-clock time.
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Current wall-clock time in unix milliseconds.
fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Runs `future` under the test timeout; a hang fails the test.
async fn in_timeout<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(TEST_TIMEOUT, future)
        .await
        .expect("the test timed out")
}

/// Starts a server with `code` as its registration code on a fresh database
/// and returns the server handle, the base URL, and the temp dir owning the
/// SQLite file (keep the dir alive while the server runs).
async fn started(code: &str) -> (RunningServer, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let (server, _printed) = run_api(ServerOpts {
        http_bind: "127.0.0.1:0".parse().expect("bind address"),
        db_path: dir.path().join("yq.sqlite"),
        registration_code: Some(code.to_string()),
        relay: None,
        trust_proxy: false,
    })
    .await
    .expect("run_api");
    let base = format!("http://{}", server.http_addr);
    (server, base, dir)
}

/// A plausible published address for the device behind `secret`.
fn sample_addr(secret: &SecretKey) -> EndpointAddr {
    EndpointAddr::from_parts(
        secret.public(),
        [TransportAddr::Ip(
            "127.0.0.1:8720".parse().expect("address"),
        )],
    )
}

/// Registers a device and returns its short ID (the client's stored code
/// applies because the parameter is empty).
async fn registered(directory: &HttpDirectory, secret: &SecretKey) -> String {
    directory
        .register(secret, "desk", "windows", "")
        .await
        .expect("register")
}

/// Sends one challenge attempt with the given key and registration code.
async fn challenge_attempt(client: &Client, url: &str, key: &str, code: &str) -> reqwest::Response {
    client
        .post(url)
        .header(REGISTRATION_CODE_HEADER, code)
        .json(&serde_json::json!({ "public_key": key }))
        .send()
        .await
        .expect("challenge request")
}

/// GETs a path with the four signature headers (empty body, like the client).
async fn get_signed(client: &Client, url: &str, signed: &SignedHeaders) -> reqwest::Response {
    client
        .get(url)
        .header("X-YQ-Id", &signed.id)
        .header("X-YQ-Ts", signed.ts_unix_ms.to_string())
        .header("X-YQ-Nonce", &signed.nonce_b64)
        .header("X-YQ-Sig", &signed.signature_b64)
        .send()
        .await
        .expect("signed get")
}

/// A raw client with the same 10 s timeout `HttpDirectory` uses, so a hung
/// handler fails the request instead of parking the whole test.
fn raw_client() -> Client {
    Client::builder()
        .timeout(TEST_TIMEOUT)
        .build()
        .expect("raw client")
}

#[tokio::test(flavor = "multi_thread")]
async fn register_then_lookup_round_trips() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        let short_id = registered(&directory, &secret).await;
        assert_eq!(short_id.len(), 9, "the short ID must be nine digits");
        assert!(short_id.bytes().all(|b| b.is_ascii_digit()));
        let addr = sample_addr(&secret);
        directory.publish(&secret, &addr).await.expect("publish");
        let reply = directory.lookup(&secret, &short_id).await.expect("lookup");
        assert_eq!(reply.short_id, short_id);
        assert_eq!(reply.public_key, secret.public().to_string());
        assert_eq!(reply.name, "desk");
        assert!(reply.online, "a fresh publish must read online");
        assert_eq!(reply.endpoint_addr.as_ref(), Some(&addr));
        assert!(reply.last_seen_unix_ms.is_some());
        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn register_is_idempotent() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        let first = registered(&directory, &secret).await;
        let second = registered(&directory, &secret).await;
        assert_eq!(first, second, "the same key must keep its short ID");
        server.shutdown().await;
    })
    .await;
}

/// Review Focus 7: with a wrong registration code, swapping the public key
/// must not change the answer — same status, byte-for-byte the same body.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_code_and_an_unknown_key_fail_identically() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let client = raw_client();
        let url = format!("{base}{API_PREFIX}/devices/challenge");
        let first = challenge_attempt(
            &client,
            &url,
            &SecretKey::generate().public().to_string(),
            WRONG_CODE,
        )
        .await;
        let second = challenge_attempt(
            &client,
            &url,
            &SecretKey::generate().public().to_string(),
            WRONG_CODE,
        )
        .await;
        assert_eq!(first.status().as_u16(), 401);
        assert_eq!(second.status().as_u16(), 401);
        assert_eq!(
            first.bytes().await.expect("body"),
            second.bytes().await.expect("body"),
            "both wrong-code answers must be identical"
        );
        server.shutdown().await;
    })
    .await;
}

/// Eleven wrong codes from one source lock that source: the correct code is
/// refused for the rest of the counting window too. The window-reset half
/// (an injected window start, so no test waits ten minutes) is pinned by the
/// auth module's unit tests.
#[tokio::test(flavor = "multi_thread")]
async fn too_many_wrong_codes_locks_the_source() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let client = raw_client();
        let url = format!("{base}{API_PREFIX}/devices/challenge");
        let key = SecretKey::generate().public().to_string();
        for _ in 0..11 {
            let response = challenge_attempt(&client, &url, &key, WRONG_CODE).await;
            assert_eq!(response.status().as_u16(), 401);
        }
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        let error = directory
            .register(&secret, "desk", "windows", "")
            .await
            .expect_err("the source must be locked");
        assert!(
            matches!(error, DirectoryError::Status(401)),
            "the locked source must see the same 401, got {error:?}"
        );
        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_signature_is_unauthorized() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let path = format!("{API_PREFIX}/devices");
        let mut signed = sign_headers(
            &SecretKey::generate(),
            "GET",
            &path,
            b"",
            unix_ms(),
            &[1u8; 16],
        );
        // Flip one bit of the signature.
        let mut signature = STANDARD
            .decode(&signed.signature_b64)
            .expect("signature b64");
        let last = signature.len() - 1;
        signature[last] ^= 0x01;
        signed.signature_b64 = STANDARD.encode(&signature);
        let response = get_signed(&raw_client(), &format!("{base}{path}"), &signed).await;
        assert_eq!(response.status().as_u16(), 401);
        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_timestamp_is_unauthorized() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let path = format!("{API_PREFIX}/devices");
        let stale = unix_ms().saturating_sub(5 * 60 * 1000);
        let signed = sign_headers(&SecretKey::generate(), "GET", &path, b"", stale, &[2u8; 16]);
        let response = get_signed(&raw_client(), &format!("{base}{path}"), &signed).await;
        assert_eq!(response.status().as_u16(), 401);
        server.shutdown().await;
    })
    .await;
}

/// The same signed request sent twice: the first goes through, the replay is
/// refused (one-time nonces).
#[tokio::test(flavor = "multi_thread")]
async fn a_replayed_nonce_is_unauthorized() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        registered(&directory, &secret).await;
        let path = format!("{API_PREFIX}/devices");
        let signed = sign_headers(&secret, "GET", &path, b"", unix_ms(), &[3u8; 16]);
        let client = raw_client();
        let url = format!("{base}{path}");
        let first = get_signed(&client, &url, &signed).await;
        assert_eq!(first.status().as_u16(), 200);
        let replay = get_signed(&client, &url, &signed).await;
        assert_eq!(replay.status().as_u16(), 401);
        server.shutdown().await;
    })
    .await;
}

/// SF-3 / Review Focus 7: a valid signature from a key that never
/// registered is the same constant 401 — telling registered from
/// unregistered needs the private key, and the review's fix makes such a
/// request fail before it can touch the nonce cache at all.
#[tokio::test(flavor = "multi_thread")]
async fn an_unregistered_keys_valid_signature_is_unauthorized() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let path = format!("{API_PREFIX}/devices");
        let signed = sign_headers(
            &SecretKey::generate(),
            "GET",
            &path,
            b"",
            unix_ms(),
            &[4u8; 16],
        );
        let response = get_signed(&raw_client(), &format!("{base}{path}"), &signed).await;
        assert_eq!(response.status().as_u16(), 401);
        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_short_id_is_404() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        registered(&directory, &secret).await;
        let error = directory
            .lookup(&secret, "999999999")
            .await
            .expect_err("an unknown short ID must fail");
        assert!(
            matches!(error, DirectoryError::Status(404)),
            "an unknown short ID must be a 404, got {error:?}"
        );
        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_lists_the_registered_one() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        let short_id = registered(&directory, &secret).await;
        let devices = directory.devices(&secret).await.expect("devices");
        assert_eq!(devices.len(), 1, "exactly one device is registered");
        assert_eq!(devices[0].short_id, short_id);
        assert_eq!(devices[0].name, "desk");
        assert!(!devices[0].online, "nothing published yet");
        server.shutdown().await;
    })
    .await;
}

/// The embedded relay hands its address out through the directory: `relay()`
/// returns an `http` URL that equals the URL the server's own relay handle
/// reports, and its port is the relay's real listener — proven by asking the
/// relay's own health endpoint on exactly that address.
#[tokio::test(flavor = "multi_thread")]
async fn relay_url_is_handed_out_when_enabled() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let (server, _printed) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: dir.path().join("yq.sqlite"),
            registration_code: Some(CODE.to_string()),
            relay: Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().expect("relay bind address")),
                quic_bind: None,
                public_host: Some("127.0.0.1".to_string()),
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .expect("run_api with the relay");
        let base = format!("http://{}", server.http_addr);
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        registered(&directory, &secret).await;
        let url = directory
            .relay(&secret)
            .await
            .expect("relay reply")
            .expect("a relay URL while the relay runs");
        assert!(url.starts_with("http://"), "the scheme must be http: {url}");
        let reported = server
            .relay
            .as_ref()
            .and_then(|relay| relay.relay_url.clone())
            .expect("the running relay reports its URL");
        assert_eq!(url, reported, "the directory hands out the relay's URL");
        // The handed-out port is the relay's real listener: its health
        // endpoint answers there.
        let client = Client::builder()
            .timeout(TEST_TIMEOUT)
            .build()
            .expect("client");
        let health = client
            .get(format!("{url}/healthz"))
            .send()
            .await
            .expect("the relay must listen on the handed-out address");
        assert_eq!(health.status().as_u16(), 200, "relay /healthz must answer");
        server.shutdown().await;
    })
    .await;
}

/// Review SF-4a: a QUIC relay bind without a TLS certificate refuses to
/// start (verification finding B2) — the typed `ServerError::Relay` surfaces
/// from `run_api`, not a panic and not a hang, and the API never serves.
#[tokio::test(flavor = "multi_thread")]
async fn a_quic_relay_without_tls_refuses_to_start() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let error = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: dir.path().join("yq.sqlite"),
            registration_code: Some(CODE.to_string()),
            relay: Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().expect("relay bind address")),
                quic_bind: Some("127.0.0.1:0".parse().expect("quic bind address")),
                public_host: Some("127.0.0.1".to_string()),
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .err()
        .expect("the server must refuse to start without a TLS certificate");
        assert!(
            matches!(error, ServerError::Relay(_)),
            "the failure must be the typed relay error, got {error:?}"
        );
    })
    .await;
}

/// Review SF-4b: with the relay off, the directory hands out no relay
/// address — the route's `(None, None)` arm the replaced test used to query.
#[tokio::test(flavor = "multi_thread")]
async fn relay_is_none_when_disabled() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        registered(&directory, &secret).await;
        assert_eq!(directory.relay(&secret).await.expect("relay"), None);
        server.shutdown().await;
    })
    .await;
}

/// Review SF-4b: with no public host configured, the relay address is built
/// from each request's Host header (host part, request port stripped) and
/// the relay's real port — the port is proven real by the relay's own
/// `/healthz` answering on it. The handle reports no URL in this mode.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_public_host_the_address_follows_the_request_host() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let (server, _printed) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: dir.path().join("yq.sqlite"),
            registration_code: Some(CODE.to_string()),
            relay: Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().expect("relay bind address")),
                quic_bind: None,
                public_host: None,
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .expect("run_api with the relay");
        let base = format!("http://{}", server.http_addr);
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        registered(&directory, &secret).await;
        let url = directory
            .relay(&secret)
            .await
            .expect("relay reply")
            .expect("a relay URL while the relay runs");
        assert!(
            url.starts_with("http://127.0.0.1:"),
            "the loopback request's Host must name the relay: {url}"
        );
        assert_eq!(
            server
                .relay
                .as_ref()
                .and_then(|relay| relay.relay_url.clone()),
            None,
            "no public host: the handle carries no absolute URL"
        );
        let client = Client::builder()
            .timeout(TEST_TIMEOUT)
            .build()
            .expect("client");
        let health = client
            .get(format!("{url}/healthz"))
            .send()
            .await
            .expect("the relay must listen on the handed-out address");
        assert_eq!(health.status().as_u16(), 200, "relay /healthz must answer");
        server.shutdown().await;
    })
    .await;
}

/// A first run without a configured code generates one, returns its
/// plaintext exactly once, stores only the hash (the plaintext is not in the
/// database file), and the generated code really registers. A second run on
/// the same database returns no plaintext.
#[tokio::test(flavor = "multi_thread")]
async fn first_run_without_a_code_prints_one_once() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("yq.sqlite");
        let (server, printed) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: db_path.clone(),
            registration_code: None,
            relay: None,
            trust_proxy: false,
        })
        .await
        .expect("run_api");
        let code = printed.expect("a first run must generate a code");
        assert_eq!(code.len(), 16, "a generated code is 16 characters");
        assert!(
            code.bytes().all(|b| GENERATED_CODE_TABLE.contains(&b)),
            "a generated code uses the unconfusable table"
        );
        let bytes = std::fs::read(&db_path).expect("read the database file");
        assert!(
            !bytes
                .windows(code.len())
                .any(|window| window == code.as_bytes()),
            "the plaintext must not be stored"
        );
        let base = format!("http://{}", server.http_addr);
        let directory = HttpDirectory::new(&base, &code).expect("client");
        let short_id = registered(&directory, &SecretKey::generate()).await;
        assert_eq!(short_id.len(), 9, "the generated code must register");
        server.shutdown().await;
        let (server, printed) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path,
            registration_code: None,
            relay: None,
            trust_proxy: false,
        })
        .await
        .expect("second run_api");
        assert_eq!(printed, None, "the code is shown only once");
        server.shutdown().await;
    })
    .await;
}

/// A blank code — an environment variable or argument set to the empty
/// string — is no code: the first run still generates one, the empty string
/// never registers, and a restart with the blank value leaves the stored
/// code in place instead of replacing it with the hash of the empty string.
#[tokio::test(flavor = "multi_thread")]
async fn a_blank_code_is_no_code() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("yq.sqlite");
        let (server, printed) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: db_path.clone(),
            registration_code: Some(String::new()),
            relay: None,
            trust_proxy: false,
        })
        .await
        .expect("run_api");
        let code = printed.expect("a blank code must leave the first run to generate one");
        assert_eq!(code.len(), 16, "a generated code is 16 characters");
        let base = format!("http://{}", server.http_addr);
        let url = format!("{base}{API_PREFIX}/devices/challenge");
        let key = SecretKey::generate().public().to_string();
        let response = challenge_attempt(&raw_client(), &url, &key, "").await;
        assert_eq!(
            response.status().as_u16(),
            401,
            "the empty string must not be the registration code"
        );
        server.shutdown().await;
        let (server, printed) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path,
            registration_code: Some(String::new()),
            relay: None,
            trust_proxy: false,
        })
        .await
        .expect("second run_api");
        assert_eq!(printed, None, "the stored code stays; nothing new to show");
        let base = format!("http://{}", server.http_addr);
        let directory = HttpDirectory::new(&base, &code).expect("client");
        let short_id = registered(&directory, &SecretKey::generate()).await;
        assert_eq!(short_id.len(), 9, "the generated code must still register");
        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn trust_proxy_isolates_wrong_code_lockout_per_forwarded_client() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let (server, _) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: dir.path().join("yq.sqlite"),
            registration_code: Some(CODE.to_string()),
            relay: None,
            trust_proxy: true,
        })
        .await
        .expect("run_api");
        let url = format!("http://{}{API_PREFIX}/devices/challenge", server.http_addr);
        let key = SecretKey::generate().public().to_string();
        let client = raw_client();
        for _ in 0..10 {
            let resp = client
                .post(&url)
                .header(REGISTRATION_CODE_HEADER, WRONG_CODE)
                .header("x-forwarded-for", "203.0.113.10")
                .json(&serde_json::json!({ "public_key": key }))
                .send()
                .await
                .expect("bad attempt");
            assert_eq!(resp.status().as_u16(), 401);
        }
        // Locked client is rejected even with the right code.
        let locked = client
            .post(&url)
            .header(REGISTRATION_CODE_HEADER, CODE)
            .header("x-forwarded-for", "203.0.113.10")
            .json(&serde_json::json!({ "public_key": key }))
            .send()
            .await
            .expect("locked attempt");
        assert_eq!(locked.status().as_u16(), 401);
        // A different client behind the same loopback proxy still succeeds.
        let other = client
            .post(&url)
            .header(REGISTRATION_CODE_HEADER, CODE)
            .header("x-forwarded-for", "203.0.113.11")
            .json(&serde_json::json!({ "public_key": key }))
            .send()
            .await
            .expect("other client attempt");
        assert_eq!(other.status().as_u16(), 200);
        server.shutdown().await;
    })
    .await;
}

/// Multi-header `X-Forwarded-For` spoofing and unparseable rightmost tokens
/// must never let a client evade lockout by prepending forged headers or IPs.
#[tokio::test(flavor = "multi_thread")]
async fn trust_proxy_rejects_multi_header_spoofing_and_parses_rightmost_port() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let (server, _) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: dir.path().join("yq.sqlite"),
            registration_code: Some(CODE.to_string()),
            relay: None,
            trust_proxy: true,
        })
        .await
        .expect("run_api");
        let url = format!("http://{}{API_PREFIX}/devices/challenge", server.http_addr);
        let key = SecretKey::generate().public().to_string();
        let client = raw_client();

        // Attacker varies a forged first X-Forwarded-For header on every
        // attempt while the proxy appends the real client IP (with port) in a
        // second X-Forwarded-For header. All 10 failures must count against
        // 203.0.113.88.
        for i in 0..10u8 {
            let resp = client
                .post(&url)
                .header(REGISTRATION_CODE_HEADER, WRONG_CODE)
                .header("x-forwarded-for", format!("198.51.100.{i}"))
                .header("x-forwarded-for", "203.0.113.88:54321")
                .json(&serde_json::json!({ "public_key": key }))
                .send()
                .await
                .expect("bad attempt");
            assert_eq!(resp.status().as_u16(), 401);
        }
        // Now locked even with the right code and a brand-new forged first header.
        let locked = client
            .post(&url)
            .header(REGISTRATION_CODE_HEADER, CODE)
            .header("x-forwarded-for", "198.51.100.250")
            .header("x-forwarded-for", "203.0.113.88")
            .json(&serde_json::json!({ "public_key": key }))
            .send()
            .await
            .expect("locked attempt");
        assert_eq!(locked.status().as_u16(), 401);

        // Oversized X-YQ-Reg (> 256 bytes) is rejected immediately and counts
        // toward lockout for a fresh client IP.
        let huge_code = "A".repeat(300);
        for _ in 0..10 {
            let resp = client
                .post(&url)
                .header(REGISTRATION_CODE_HEADER, &huge_code)
                .header("x-forwarded-for", "203.0.113.99")
                .json(&serde_json::json!({ "public_key": key }))
                .send()
                .await
                .expect("oversized attempt");
            assert_eq!(resp.status().as_u16(), 401);
        }
        let locked_huge = client
            .post(&url)
            .header(REGISTRATION_CODE_HEADER, CODE)
            .header("x-forwarded-for", "203.0.113.99")
            .json(&serde_json::json!({ "public_key": key }))
            .send()
            .await
            .expect("locked after oversized");
        assert_eq!(locked_huge.status().as_u16(), 401);
        server.shutdown().await;
    })
    .await;
}

/// A concurrent burst of wrong-code requests from a single source must lock the
/// source after the limit without letting the burst bypass the rate limiter.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_wrong_code_burst_locks_source() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let url = format!("{base}{API_PREFIX}/devices/challenge");
        let key = SecretKey::generate().public().to_string();
        let client = raw_client();

        let mut tasks = Vec::new();
        for _ in 0..32 {
            let client = client.clone();
            let url = url.clone();
            let key = key.clone();
            tasks.push(tokio::spawn(async move {
                challenge_attempt(&client, &url, &key, WRONG_CODE)
                    .await
                    .status()
                    .as_u16()
            }));
        }
        for task in tasks {
            assert_eq!(task.await.expect("join"), 401);
        }
        // Source is locked even for the valid registration code.
        let after = challenge_attempt(&client, &url, &key, CODE).await;
        assert_eq!(after.status().as_u16(), 401);
        server.shutdown().await;
    })
    .await;
}

/// An unbracketed IPv6 `Host` header (`2001:db8::1`) must be formatted with
/// brackets in `/api/v1/relay` rather than truncating `:1` as a port.
#[tokio::test(flavor = "multi_thread")]
async fn relay_formats_bare_ipv6_host_with_brackets() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let (server, _printed) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: dir.path().join("yq.sqlite"),
            registration_code: Some(CODE.to_string()),
            relay: Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().expect("relay bind address")),
                quic_bind: None,
                public_host: None,
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .expect("run_api with relay");
        let base = format!("http://{}", server.http_addr);
        let directory = HttpDirectory::new(&base, CODE).expect("client");
        let secret = SecretKey::generate();
        registered(&directory, &secret).await;
        let loopback_url = directory
            .relay(&secret)
            .await
            .expect("relay reply")
            .expect("relay url");
        let port = loopback_url
            .strip_prefix("http://127.0.0.1:")
            .expect("loopback relay url");

        let path = format!("{API_PREFIX}/relay");
        let signed = sign_headers(&secret, "GET", &path, b"", unix_ms(), &[9u8; 16]);
        let resp = raw_client()
            .get(format!("{base}{path}"))
            .header(reqwest::header::HOST, "2001:db8::1")
            .header("X-YQ-Id", &signed.id)
            .header("X-YQ-Ts", signed.ts_unix_ms.to_string())
            .header("X-YQ-Nonce", &signed.nonce_b64)
            .header("X-YQ-Sig", &signed.signature_b64)
            .send()
            .await
            .expect("relay request");
        assert_eq!(resp.status().as_u16(), 200);
        let reply: yq_core::directory::RelayReply = resp.json().await.expect("relay json");
        assert_eq!(
            reply.relay_url.as_deref(),
            Some(format!("http://[2001:db8::1]:{port}").as_str())
        );
        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn account_register_login_logout_validation_and_hashed_sessions() {
    in_timeout(async {
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("yq.sqlite");
        let (server, _printed) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().expect("bind address"),
            db_path: db_path.clone(),
            registration_code: Some(CODE.to_string()),
            relay: None,
            trust_proxy: false,
        })
        .await
        .expect("run_api");
        let base = format!("http://{}", server.http_addr);

        // Wrong registration code on account register -> 401.
        let bad_dir = HttpDirectory::new(&base, WRONG_CODE).expect("client");
        assert!(matches!(
            bad_dir.account_register("alice", "password123", "").await,
            Err(DirectoryError::Status(401))
        ));

        let directory = HttpDirectory::new(&base, CODE).expect("client");
        // Bad username / short password -> 400.
        assert!(matches!(
            directory.account_register("ab", "password123", "").await,
            Err(DirectoryError::Status(400))
        ));
        assert!(matches!(
            directory
                .account_register("bad user!", "password123", "")
                .await,
            Err(DirectoryError::Status(400))
        ));
        assert!(matches!(
            directory.account_register("alice", "short", "").await,
            Err(DirectoryError::Status(400))
        ));

        // Valid register succeeds.
        let reg = directory
            .account_register("Alice_01", "strong-pass-123", "")
            .await
            .expect("account register");
        assert_eq!(reg.username, "Alice_01");
        assert!(!reg.session_token.is_empty());
        assert!(reg.expires_unix_ms > unix_ms());

        // Duplicate username (case-insensitive) -> 409.
        assert!(matches!(
            directory
                .account_register("alice_01", "another-pass-456", "")
                .await,
            Err(DirectoryError::Status(409))
        ));

        // Plaintext session token and password MUST NOT appear in SQLite file.
        let db_bytes = std::fs::read(&db_path).expect("read sqlite file");
        assert!(
            !db_bytes
                .windows(reg.session_token.len())
                .any(|w| w == reg.session_token.as_bytes()),
            "session token must only be stored as SHA-256 hash"
        );
        assert!(
            !db_bytes
                .windows("strong-pass-123".len())
                .any(|w| w == b"strong-pass-123"),
            "password must only be stored as Argon2id hash"
        );

        // Constant-401 on unknown username vs wrong password.
        let client = raw_client();
        let login_url = format!("{base}{API_PREFIX}/account/login");
        let unknown_resp = client
            .post(&login_url)
            .json(&serde_json::json!({ "username": "nobody", "password": "wrong-password" }))
            .send()
            .await
            .expect("unknown user login");
        let wrong_pw_resp = client
            .post(&login_url)
            .json(&serde_json::json!({ "username": "alice_01", "password": "wrong-password" }))
            .send()
            .await
            .expect("wrong password login");
        assert_eq!(unknown_resp.status().as_u16(), 401);
        assert_eq!(wrong_pw_resp.status().as_u16(), 401);
        assert_eq!(
            unknown_resp.bytes().await.expect("body"),
            wrong_pw_resp.bytes().await.expect("body"),
            "unknown user and wrong password must return identical 401"
        );

        // Login works case-insensitively and returns canonical stored username.
        let logged_in = directory
            .account_login("alice_01", "strong-pass-123")
            .await
            .expect("account login");
        assert_eq!(logged_in.username, "Alice_01");
        assert_ne!(logged_in.session_token, reg.session_token);

        // Logout destroys only that session token.
        directory
            .account_logout(&logged_in.session_token)
            .await
            .expect("logout");
        assert!(matches!(
            directory.account_devices(&logged_in.session_token).await,
            Err(DirectoryError::Status(401))
        ));
        // Original registration session still works until logged out.
        let devs = directory
            .account_devices(&reg.session_token)
            .await
            .expect("original session still live");
        assert!(devs.is_empty());

        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn account_device_enrolment_without_reg_code_binding_meta_and_isolation() {
    in_timeout(async {
        let (server, base, _dir) = started(CODE).await;
        let admin_dir = HttpDirectory::new(&base, CODE).expect("admin client");

        let alice = admin_dir
            .account_register("alice", "alice-password-1", "")
            .await
            .expect("register alice");
        let bob = admin_dir
            .account_register("bob", "bob-password-123", "")
            .await
            .expect("register bob");

        // New device registers using ONLY X-YQ-Account (empty registration code!).
        let alice_dir = HttpDirectory::new(&base, "")
            .expect("alice client")
            .with_account_token(alice.session_token.clone());
        let dev_a1 = SecretKey::generate();
        let id_a1 = alice_dir
            .register(&dev_a1, "Workstation-A1", "windows", "")
            .await
            .expect("register via X-YQ-Account without X-YQ-Reg");
        alice_dir
            .publish(&dev_a1, &sample_addr(&dev_a1))
            .await
            .expect("publish a1");

        let bound_a1 = alice_dir
            .account_bind_device(
                &dev_a1,
                &alice.session_token,
                &AccountBindDeviceRequest {
                    alias: Some("Office Desk".into()),
                    wol_mac: Some("aa-bb-cc-dd-ee-01".into()),
                    wol_broadcast: Some("192.168.1.255".into()),
                },
            )
            .await
            .expect("bind a1");
        assert_eq!(bound_a1.short_id, id_a1);
        assert_eq!(bound_a1.name, "Office Desk");
        assert_eq!(bound_a1.alias, "Office Desk");
        assert_eq!(bound_a1.hostname, "Workstation-A1");
        assert_eq!(bound_a1.wol_mac, "AA:BB:CC:DD:EE:01");
        assert_eq!(bound_a1.wol_broadcast, "192.168.1.255");
        assert_eq!(bound_a1.public_key, dev_a1.public().to_string());
        assert!(bound_a1.account_bound);
        assert!(bound_a1.online);

        // Second device for Alice.
        let dev_a2 = SecretKey::generate();
        let id_a2 = alice_dir
            .register(&dev_a2, "Laptop-A2", "macos", "")
            .await
            .expect("register a2");
        alice_dir
            .account_bind_device(
                &dev_a2,
                &alice.session_token,
                &AccountBindDeviceRequest::default(),
            )
            .await
            .expect("bind a2");

        // Bob's device.
        let bob_dir = HttpDirectory::new(&base, "")
            .expect("bob client")
            .with_account_token(bob.session_token.clone());
        let dev_b1 = SecretKey::generate();
        let id_b1 = bob_dir
            .register(&dev_b1, "Bob-PC", "linux", "")
            .await
            .expect("register b1");
        bob_dir
            .account_bind_device(
                &dev_b1,
                &bob.session_token,
                &AccountBindDeviceRequest::default(),
            )
            .await
            .expect("bind b1");

        // Unbound device U1 (registered via reg code, not bound to any account).
        let dev_u1 = SecretKey::generate();
        let id_u1 = admin_dir
            .register(&dev_u1, "Unbound-PC", "windows", "")
            .await
            .expect("register u1");

        // Tenant isolation on GET /api/v1/devices:
        // 1. Alice with X-YQ-Account sees ONLY A1 and A2.
        let alice_list = alice_dir.devices(&dev_a1).await.expect("alice devices");
        let alice_ids: Vec<&str> = alice_list.iter().map(|d| d.short_id.as_str()).collect();
        assert_eq!(alice_ids.len(), 2);
        assert!(alice_ids.contains(&id_a1.as_str()));
        assert!(alice_ids.contains(&id_a2.as_str()));

        // 2. Alice's bound device WITHOUT X-YQ-Account (like YQdeskService) also sees ONLY A1 & A2!
        let headless_dir = HttpDirectory::new(&base, "").expect("no-token client");
        let service_list = headless_dir
            .devices(&dev_a1)
            .await
            .expect("bound device without token sees own account");
        assert_eq!(service_list.len(), 2);
        assert!(service_list.iter().all(|d| d.account_bound));

        // 3. Bob sees ONLY B1.
        let bob_list = bob_dir.devices(&dev_b1).await.expect("bob devices");
        assert_eq!(bob_list.len(), 1);
        assert_eq!(bob_list[0].short_id, id_b1);

        // 4. Unbound device U1 without token sees ONLY itself (zero cross-tenant leakage!).
        let unbound_list = headless_dir
            .devices(&dev_u1)
            .await
            .expect("unbound device devices");
        assert_eq!(unbound_list.len(), 1);
        assert_eq!(unbound_list[0].short_id, id_u1);
        assert!(!unbound_list[0].account_bound);

        // Direct lookups follow the same tenant boundary and use 404 for
        // cross-tenant IDs so they do not become an existence oracle.
        let same_account = headless_dir
            .lookup(&dev_a2, &id_a1)
            .await
            .expect("same-account lookup");
        assert_eq!(same_account.public_key, dev_a1.public().to_string());
        assert!(matches!(
            headless_dir.lookup(&dev_a1, &id_b1).await,
            Err(DirectoryError::Status(404))
        ));
        assert!(matches!(
            headless_dir.lookup(&dev_u1, &id_a1).await,
            Err(DirectoryError::Status(404))
        ));
        let unbound_self = headless_dir
            .lookup(&dev_u1, &id_u1)
            .await
            .expect("unbound self lookup");
        assert_eq!(unbound_self.public_key, dev_u1.public().to_string());

        // 5. Invalid X-YQ-Account header on GET /api/v1/devices -> 401.
        let bad_token_dir = HttpDirectory::new(&base, "")
            .expect("bad token client")
            .with_account_token("invalid-token");
        assert!(matches!(
            bad_token_dir.devices(&dev_a1).await,
            Err(DirectoryError::Status(401))
        ));

        // Cross-account unbind & meta MUST return 404.
        assert!(matches!(
            bob_dir
                .account_unbind_device(&bob.session_token, &id_a1)
                .await,
            Err(DirectoryError::Status(404))
        ));
        assert!(matches!(
            bob_dir
                .account_update_device_meta(
                    &bob.session_token,
                    &id_a1,
                    &AccountDeviceMetaRequest {
                        alias: Some("Hijacked".into()),
                        ..Default::default()
                    },
                )
                .await,
            Err(DirectoryError::Status(404))
        ));

        // Invalid WOL MAC on meta -> 400.
        assert!(matches!(
            alice_dir
                .account_update_device_meta(
                    &alice.session_token,
                    &id_a1,
                    &AccountDeviceMetaRequest {
                        wol_mac: Some("not-a-mac".into()),
                        ..Default::default()
                    },
                )
                .await,
            Err(DirectoryError::Status(400))
        ));

        // Clearing alias falls back to hostname while keeping WOL MAC intact.
        let updated = alice_dir
            .account_update_device_meta(
                &alice.session_token,
                &id_a1,
                &AccountDeviceMetaRequest {
                    alias: Some(String::new()),
                    wol_mac: None,
                    wol_broadcast: None,
                },
            )
            .await
            .expect("clear alias");
        assert_eq!(updated.alias, "");
        assert_eq!(updated.name, "Workstation-A1");
        assert_eq!(updated.wol_mac, "AA:BB:CC:DD:EE:01");

        // Unbind A2 -> 204; second unbind -> 404; Alice now has only A1.
        alice_dir
            .account_unbind_device(&alice.session_token, &id_a2)
            .await
            .expect("unbind a2");
        assert!(matches!(
            alice_dir
                .account_unbind_device(&alice.session_token, &id_a2)
                .await,
            Err(DirectoryError::Status(404))
        ));
        let remaining = alice_dir
            .account_devices(&alice.session_token)
            .await
            .expect("remaining devices");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].short_id, id_a1);

        // Verify raw X-YQ-Account header constant matches wire protocol.
        assert_eq!(ACCOUNT_TOKEN_HEADER, "X-YQ-Account");

        server.shutdown().await;
    })
    .await;
}
