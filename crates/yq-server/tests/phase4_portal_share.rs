//! Phase 4 end-to-end integration & security tests for `yq-server`:
//! - Built-in zero-install WebCodecs SPA routes (`GET /`, `GET /s/{token}`) & CSP headers
//! - IPv6 `/64` prefix normalization & bounded `<= 8,192` rate limiting on
//!   `WrongCodeLimiter` and `/api/v1/lookup/{id}` (`/api/v1/devices/{id}`)
//! - 15-minute revocable read-only screen share (`POST /api/v1/share`,
//!   `GET /api/v1/share/{token}`, `POST /api/v1/share/{token}/session`,
//!   `POST /api/v1/share/revoke`):
//!     * `temp_code` never touches SQLite or public metadata
//!     * guest QUIC session hard-locks `permission::VIEW`
//!     * guest `/action` returns `403 Forbidden` for every input & terminal command
//!     * `/stream` & `/action` enforce `Authorization: Bearer <session_secret>` (`401`)
//!     * `revoke` immediately severs active guest HTTP chunked streams
//! - Optional `--restrict-relay` (`RelayOpts::restrict_relay = true`) admission

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iroh::{EndpointId, SecretKey};
use reqwest::Client;
use yq_core::auth::{PasswordRecord, verify_proof};
use yq_core::directory::{
    API_PREFIX, CreateShareRequest, Directory, HttpDirectory, REGISTRATION_CODE_HEADER,
    RevokeShareRequest, sign_headers,
};
use yq_core::protocol::{
    Codec, ControlMessage, CursorShape, DisplayInfo, FLAG_KEYFRAME, FrameHeader, our_features,
    permission,
};
use yq_core::transport::controlled::{
    AcceptOutcome, AuthHooks, PasswordAttemptError, PasswordVerifier, TicketTokens, VideoOffer,
    accept_controller_auth,
};
use yq_core::transport::endpoint::{EndpointConfig, RelayOpt, build_endpoint};
use yq_server::web_portal::{FRAME_KIND_CURSOR, FRAME_KIND_META, FRAME_KIND_VIDEO};
use yq_server::{RelayOpts, RunningServer, ServerOpts, run_api};

const REG_CODE: &str = "phase4-reg-code";
const WRONG_REG_CODE: &str = "phase4-wrong-code";
const TEST_TIMEOUT: Duration = Duration::from_secs(20);

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn in_timeout<T>(fut: impl Future<Output = T>) -> T {
    tokio::time::timeout(TEST_TIMEOUT, fut)
        .await
        .expect("phase4 test timed out")
}

async fn start_server(
    trust_proxy: bool,
    relay: Option<RelayOpts>,
) -> (RunningServer, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (server, _) = run_api(ServerOpts {
        http_bind: "127.0.0.1:0".parse().unwrap(),
        db_path: dir.path().join("yq.sqlite"),
        registration_code: Some(REG_CODE.to_owned()),
        relay,
        trust_proxy,
    })
    .await
    .expect("run_api");
    let base = format!("http://{}", server.http_addr);
    (server, base, dir)
}

struct StaticCodeVerifier {
    record: PasswordRecord,
    controlled_id: EndpointId,
}

impl PasswordVerifier for StaticCodeVerifier {
    fn challenge_salt(&self) -> Option<[u8; 16]> {
        Some(self.record.salt)
    }

    fn verify(
        &self,
        remote: &EndpointId,
        server_nonce: &[u8; 32],
        client_nonce: &[u8; 16],
        proof: &[u8; 32],
    ) -> Result<(), PasswordAttemptError> {
        if verify_proof(
            &self.record.hash,
            &self.record.salt,
            server_nonce,
            client_nonce,
            remote,
            &self.controlled_id,
            proof,
        ) {
            Ok(())
        } else {
            Err(PasswordAttemptError::Wrong)
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn web_portal_html_routes_serve_webcodecs_spa_with_hardened_headers() {
    in_timeout(async {
        let (server, base, _dir) = start_server(false, None).await;
        let client = Client::new();

        for path in ["/", "/s/yq_sample_share_token_24b"] {
            let resp = client
                .get(format!("{base}{path}"))
                .send()
                .await
                .expect("GET html");
            assert_eq!(resp.status().as_u16(), 200, "path={path}");
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert!(ct.starts_with("text/html"), "unexpected content-type: {ct}");
            assert_eq!(
                resp.headers()
                    .get("x-frame-options")
                    .and_then(|v| v.to_str().ok()),
                Some("DENY")
            );
            assert!(resp.headers().get("content-security-policy").is_some());

            let body = resp.text().await.expect("html text");
            assert!(body.contains("VideoDecoder"));
            assert!(body.contains("仅观看演示"));
            assert!(body.contains("requestAnimationFrame"));
            assert!(
                !body.contains(".innerHTML"),
                "SPA must avoid innerHTML sinks to prevent XSS"
            );
            let script_start = body.find("<script>").expect("SPA must contain <script>");
            let script_end = body[script_start..]
                .find("</script>")
                .expect("SPA must close </script>");
            let script = &body[script_start + "<script>".len()..script_start + script_end];
            assert!(
                !script.contains("JSON.parse(utf8Dec.decode(payload));\n            } else if"),
                "SPA script must not contain broken `}} else if` inside try block"
            );
            // Parse the embedded SPA JavaScript via Node.js whenever available so
            // any SyntaxError breaks tests before deployment.
            if let Ok(mut child) = std::process::Command::new("node")
                .args([
                    "-e",
                    "const fs=require('fs'); new Function(fs.readFileSync(0,'utf8'));",
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
            {
                use std::io::Write;
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(script.as_bytes());
                }
                let out = child.wait_with_output().expect("wait node syntax check");
                assert!(
                    out.status.success(),
                    "SPA embedded <script> JS SyntaxError: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }

        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ipv6_slash64_normalization_throttles_challenge_and_lookup_enumeration() {
    in_timeout(async {
        let (server, base, _dir) = start_server(true, None).await;
        let client = Client::new();

        // 1. WrongCodeLimiter: rotating 10 /128 suffixes inside 2001:db8:100:200::/64
        // locks the entire /64 while leaving 2001:db8:100:201::/64 open.
        let challenge_url = format!("{base}{API_PREFIX}/devices/challenge");
        let dummy_pk = SecretKey::generate().public().to_string();
        for i in 1..=10u16 {
            let resp = client
                .post(&challenge_url)
                .header(REGISTRATION_CODE_HEADER, WRONG_REG_CODE)
                .header("x-forwarded-for", format!("2001:db8:100:200::{i:x}"))
                .json(&serde_json::json!({ "public_key": dummy_pk }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 401);
        }
        // Brand-new /128 inside the locked /64 is rejected even with valid REG_CODE!
        let locked_v6 = client
            .post(&challenge_url)
            .header(REGISTRATION_CODE_HEADER, REG_CODE)
            .header("x-forwarded-for", "2001:db8:100:200:dead:beef:cafe:9999")
            .json(&serde_json::json!({ "public_key": dummy_pk }))
            .send()
            .await
            .unwrap();
        assert_eq!(locked_v6.status().as_u16(), 401);

        // Neighboring /64 (2001:db8:100:201::1) succeeds.
        let neighbor_v6 = client
            .post(&challenge_url)
            .header(REGISTRATION_CODE_HEADER, REG_CODE)
            .header("x-forwarded-for", "2001:db8:100:201::1")
            .json(&serde_json::json!({ "public_key": dummy_pk }))
            .send()
            .await
            .unwrap();
        assert_eq!(neighbor_v6.status().as_u16(), 200);

        // 2. Lookup enumeration rate limit (60 req/min per IPv6 /64) on `/api/v1/devices/{id}` & `/lookup/{id}`.
        let dir_client = HttpDirectory::new(&base, REG_CODE).unwrap();
        let caller = SecretKey::generate();
        let short_id = dir_client
            .register(&caller, "Lookup-Peer", "windows", "")
            .await
            .unwrap();

        for i in 0..60u16 {
            let path = if i % 2 == 0 {
                format!("{API_PREFIX}/lookup/{short_id}")
            } else {
                format!("{API_PREFIX}/devices/{short_id}")
            };
            let mut nonce = [0u8; 16];
            nonce[0..2].copy_from_slice(&i.to_le_bytes());
            nonce[2] = 0x77;
            let signed = sign_headers(&caller, "GET", &path, b"", unix_ms(), &nonce);
            let resp = client
                .get(format!("{base}{path}"))
                .header("x-forwarded-for", format!("2001:db8:999:888::{i:x}"))
                .header("X-YQ-Id", &signed.id)
                .header("X-YQ-Ts", signed.ts_unix_ms.to_string())
                .header("X-YQ-Nonce", &signed.nonce_b64)
                .header("X-YQ-Sig", &signed.signature_b64)
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200, "iteration={i}");
        }

        // 61st lookup from another /128 inside the same /64 -> 429 Too Many Requests!
        let path61 = format!("{API_PREFIX}/devices/{short_id}");
        let signed61 = sign_headers(&caller, "GET", &path61, b"", unix_ms(), &[0xEE; 16]);
        let throttled = client
            .get(format!("{base}{path61}"))
            .header("x-forwarded-for", "2001:db8:999:888:aaaa:bbbb:cccc:dddd")
            .header("X-YQ-Id", &signed61.id)
            .header("X-YQ-Ts", signed61.ts_unix_ms.to_string())
            .header("X-YQ-Nonce", &signed61.nonce_b64)
            .header("X-YQ-Sig", &signed61.signature_b64)
            .send()
            .await
            .unwrap();
        assert_eq!(throttled.status().as_u16(), 429);

        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn share_guest_session_enforces_view_only_403_no_sqlite_leak_and_instant_revoke_cutoff() {
    in_timeout(async {
        let (server, base, dir) = start_server(false, None).await;
        let db_path = dir.path().join("yq.sqlite");
        let client = Client::new();

        // Spin up a real controlled QUIC endpoint accepting password challenges.
        let controlled_key = SecretKey::generate();
        let controlled_node = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            secret_key: Some(controlled_key.clone()),
            ..EndpointConfig::default()
        })
        .await
        .expect("build controlled endpoint");

        let temp_secret_code = "SHARECODE9988";
        let pw_record = PasswordRecord::new(temp_secret_code).unwrap();
        let verifier = Arc::new(StaticCodeVerifier {
            record: pw_record,
            controlled_id: controlled_node.endpoint.id(),
        });

        let directory = HttpDirectory::new(&base, REG_CODE).unwrap();
        let _short_id = directory
            .register(&controlled_key, "Demo-Host-PC", "windows", "")
            .await
            .unwrap();
        directory
            .publish(&controlled_key, &controlled_node.addr)
            .await
            .unwrap();

        // 1. Controlled host creates a 15-minute read-only share link.
        let share = directory
            .create_share(
                &controlled_key,
                &CreateShareRequest {
                    ttl_secs: 900,
                    temp_code: temp_secret_code.to_owned(),
                    device_name: "Demo-Host-PC".to_owned(),
                },
            )
            .await
            .expect("create_share");
        assert_eq!(share.share_token.len(), 32);
        assert_eq!(share.share_path, format!("/s/{}", share.share_token));

        // Plaintext `temp_code` MUST NEVER be written into SQLite (main DB or WAL).
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let p = entry.unwrap().path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("yq.sqlite"))
            {
                let bytes = std::fs::read(&p).unwrap();
                assert!(
                    !bytes
                        .windows(temp_secret_code.len())
                        .any(|w| w == temp_secret_code.as_bytes()),
                    "temp_code leaked into SQLite file {:?}",
                    p
                );
            }
        }
        assert!(db_path.exists());

        // 2. Public share metadata works without login and never leaks `temp_code`.
        let info_resp = client
            .get(format!("{base}{API_PREFIX}/share/{}", share.share_token))
            .send()
            .await
            .unwrap();
        assert_eq!(info_resp.status().as_u16(), 200);
        let info_text = info_resp.text().await.unwrap();
        assert!(!info_text.contains(temp_secret_code));
        let info_json: serde_json::Value = serde_json::from_str(&info_text).unwrap();
        assert_eq!(info_json["deviceName"], "Demo-Host-PC");
        assert_eq!(info_json["online"], true);
        assert_eq!(info_json["readOnly"], true);

        // Spawn controlled accept task verifying the gateway dials with `permission::VIEW`!
        let accept_node = controlled_node.clone();
        let accept_task = tokio::spawn(async move {
            let offer = VideoOffer {
                display: DisplayInfo {
                    display_id: 0,
                    width: 1280,
                    height: 720,
                },
                codec: Codec::H264,
                width: 1280,
                height: 720,
            };
            let hooks = AuthHooks {
                trusted: Arc::new(|_| None),
                password: Some(verifier),
                prompt: None,
            };
            match accept_controller_auth(
                &accept_node,
                offer,
                false,
                TicketTokens::default(),
                hooks,
                our_features(),
            )
            .await
            .expect("accept_controller_auth")
            {
                AcceptOutcome::Session(sess) => sess,
                other => panic!("expected accepted session, got {other:?}"),
            }
        });

        // 3. Guest creates read-only Web viewer session via `/api/v1/share/{token}/session`.
        let sess_resp = client
            .post(format!(
                "{base}{API_PREFIX}/share/{}/session",
                share.share_token
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(sess_resp.status().as_u16(), 200);
        let sess_json: serde_json::Value = sess_resp.json().await.unwrap();
        assert_eq!(sess_json["readOnly"], true);
        assert_eq!(sess_json["isShare"], true);
        let sid = sess_json["sessionId"].as_str().unwrap().to_owned();
        let secret = sess_json["sessionSecret"].as_str().unwrap().to_owned();

        let controlled_session = accept_task.await.unwrap();
        assert_eq!(
            controlled_session.granted(),
            permission::VIEW,
            "share gateway MUST dial controlled peer with hard-locked permission::VIEW"
        );

        // 3b. Second guest joining the SAME active share_token reuses the shared
        // read-only WebSession (same sessionId, distinct guest bearer secret)
        // without needing a second QUIC connection to the controlled peer!
        let guest2_resp = client
            .post(format!(
                "{base}{API_PREFIX}/share/{}/session",
                share.share_token
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(guest2_resp.status().as_u16(), 200);
        let guest2_json: serde_json::Value = guest2_resp.json().await.unwrap();
        assert_eq!(guest2_json["sessionId"].as_str().unwrap(), sid);
        let secret2 = guest2_json["sessionSecret"].as_str().unwrap().to_owned();
        assert_ne!(secret2, secret);
        let guest2_stream = client
            .get(format!("{base}{API_PREFIX}/web/sessions/{sid}/stream"))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {secret2}"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(guest2_stream.status().as_u16(), 200);
        drop(guest2_stream);

        // 4. Bearer token isolation: missing or forged Bearer token -> 401 Unauthorized.
        let no_auth_stream = client
            .get(format!("{base}{API_PREFIX}/web/sessions/{sid}/stream"))
            .send()
            .await
            .unwrap();
        assert_eq!(no_auth_stream.status().as_u16(), 401);

        let bad_auth_action = client
            .post(format!("{base}{API_PREFIX}/web/sessions/{sid}/action"))
            .header(reqwest::header::AUTHORIZATION, "Bearer wrong_secret_token")
            .json(&serde_json::json!({ "type": "release_all" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_auth_action.status().as_u16(), 401);

        // 5. Red-team escalation check: guest WITH valid Bearer token sending ANY
        // mouse, keyboard, shortcut, or terminal action MUST receive `403 Forbidden`!
        for forbidden_action in [
            serde_json::json!({ "type": "mouse_button", "button": 1, "down": true, "nx": 0.5, "ny": 0.5 }),
            serde_json::json!({ "type": "key", "scancode": 30, "extended": false, "down": true }),
            serde_json::json!({ "type": "text", "text": "rm -rf /" }),
            serde_json::json!({ "type": "terminal_open", "cols": 80, "rows": 24 }),
            serde_json::json!({ "type": "terminal_input", "data": "whoami\n" }),
        ] {
            let act_resp = client
                .post(format!("{base}{API_PREFIX}/web/sessions/{sid}/action"))
                .header(
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {secret}"),
                )
                .json(&forbidden_action)
                .send()
                .await
                .unwrap();
            assert_eq!(
                act_resp.status().as_u16(),
                403,
                "share guest action must be 403 Forbidden: {forbidden_action}"
            );
        }

        // 6. Open live binary stream, receive welcome + cursor + H.264 frame, then
        // revoke the share and verify the in-flight stream closes immediately!
        let mut stream_resp = client
            .get(format!("{base}{API_PREFIX}/web/sessions/{sid}/stream"))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {secret}"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(stream_resp.status().as_u16(), 200);

        controlled_session
            .send_control(ControlMessage::CursorState {
                shape: CursorShape::Pointer,
                locked: false,
            })
            .await
            .unwrap();
        let fake_h264 = b"\x00\x00\x00\x01\x67\x64\x00\x28\x00\x00\x00\x01\x65IDR";
        let mut vstream = controlled_session
            .open_video(&FrameHeader {
                seq: 1,
                capture_ns: 42_000_000,
                codec: Codec::H264.as_u8(),
                flags: FLAG_KEYFRAME,
                display_id: 0,
                width: 1280,
                height: 720,
                payload_len: fake_h264.len() as u32,
            })
            .await
            .unwrap();
        vstream.write_payload(fake_h264).await.unwrap();
        vstream.finish().unwrap();

        // Read binary chunks until we see META, CURSOR ("pointer"), and VIDEO (fake_h264).
        let mut raw_buf = Vec::new();
        let mut saw_meta = false;
        let mut saw_pointer_cursor = false;
        let mut saw_video = false;
        while !(saw_meta && saw_pointer_cursor && saw_video) {
            let chunk = stream_resp
                .chunk()
                .await
                .unwrap()
                .expect("stream still open before revoke");
            raw_buf.extend_from_slice(&chunk);
            while raw_buf.len() >= 10 {
                let kind = raw_buf[0];
                let len = u32::from_le_bytes(raw_buf[6..10].try_into().unwrap()) as usize;
                if raw_buf.len() < 10 + len {
                    break;
                }
                let payload = &raw_buf[10..10 + len];
                match kind {
                    FRAME_KIND_META => saw_meta = true,
                    FRAME_KIND_CURSOR if payload == b"pointer" => saw_pointer_cursor = true,
                    FRAME_KIND_VIDEO if payload == fake_h264 => saw_video = true,
                    _ => {}
                }
                raw_buf.drain(..10 + len);
            }
        }

        // 7. Controlled host revokes the share while the guest stream is open!
        directory
            .revoke_share(
                &controlled_key,
                &RevokeShareRequest {
                    share_id: share.share_id.clone(),
                },
            )
            .await
            .expect("revoke_share");

        // Active guest HTTP stream MUST terminate promptly (EOF).
        tokio::time::timeout(Duration::from_secs(2), async {
            while (stream_resp.chunk().await.unwrap()).is_some() {}
        })
        .await
        .expect("revoking share must immediately sever active guest HTTP stream");

        // Token is immediately dead (404).
        let after_info = client
            .get(format!("{base}{API_PREFIX}/share/{}", share.share_token))
            .send()
            .await
            .unwrap();
        assert_eq!(after_info.status().as_u16(), 404);
        let after_sess = client
            .post(format!(
                "{base}{API_PREFIX}/share/{}/session",
                share.share_token
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(after_sess.status().as_u16(), 404);

        controlled_node.endpoint.close().await;
        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restrict_relay_admits_registered_devices_and_denies_unknown_endpoints() {
    in_timeout(async {
        let (server, base, _dir) = start_server(
            false,
            Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().unwrap()),
                quic_bind: None,
                public_host: Some("127.0.0.1".to_owned()),
                restrict_relay: true,
            }),
        )
        .await;

        let directory = HttpDirectory::new(&base, REG_CODE).unwrap();
        let registered_key = SecretKey::generate();
        directory
            .register(&registered_key, "Admitted-Device", "windows", "")
            .await
            .unwrap();
        let relay_url = directory
            .relay(&registered_key)
            .await
            .unwrap()
            .expect("relay url");

        // Registered device connects to the restricted relay and comes online cleanly.
        let admitted_ep = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Custom(relay_url.clone()),
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: false,
            secret_key: Some(registered_key),
            ..EndpointConfig::default()
        })
        .await
        .expect("registered device must be admitted to restricted relay");
        admitted_ep.endpoint.close().await;

        // Unregistered random key is denied by `RestrictedRelayAccess` and does not come online.
        let rogue_key = SecretKey::generate();
        let rogue_attempt = tokio::time::timeout(
            Duration::from_millis(800),
            build_endpoint(&EndpointConfig {
                relay: RelayOpt::Custom(relay_url),
                bind: Some("127.0.0.1:0".parse().unwrap()),
                accept: false,
                secret_key: Some(rogue_key),
                ..EndpointConfig::default()
            }),
        )
        .await;
        assert!(
            rogue_attempt.is_err() || rogue_attempt.unwrap().is_err(),
            "unregistered endpoint must not be admitted to restricted relay"
        );

        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn account_login_and_register_reject_empty_credentials_400_without_burning_rate_limit() {
    in_timeout(async {
        let (server, base, _dir) = start_server(false, None).await;
        let client = Client::new();
        let login_url = format!("{base}{API_PREFIX}/account/login");
        let reg_url = format!("{base}{API_PREFIX}/account/register");

        // Send 15 empty login + 15 empty register requests (> WRONG_CODE_MAX_FAILURES = 10).
        // All must return 400 and NEVER lock out the source IP.
        for _ in 0..15 {
            let r_login = client
                .post(&login_url)
                .json(&serde_json::json!({ "username": "", "password": "" }))
                .send()
                .await
                .unwrap();
            assert_eq!(r_login.status().as_u16(), 400);

            let r_reg = client
                .post(&reg_url)
                .header(REGISTRATION_CODE_HEADER, WRONG_REG_CODE)
                .json(&serde_json::json!({ "username": "", "password": "" }))
                .send()
                .await
                .unwrap();
            assert_eq!(r_reg.status().as_u16(), 400);
        }

        // Source IP must STILL be unlocked and able to register cleanly with valid REG_CODE!
        let ok_reg = client
            .post(&reg_url)
            .header(REGISTRATION_CODE_HEADER, REG_CODE)
            .json(&serde_json::json!({ "username": "valid_user", "password": "StrongPassword123" }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_reg.status().as_u16(), 200);
        let auth_json: serde_json::Value = ok_reg.json().await.unwrap();
        let token = auth_json["session_token"].as_str().unwrap();

        // AccountAuth must accept Authorization: Bearer <token> as well as X-YQ-Account.
        let bearer_devices = client
            .get(format!("{base}{API_PREFIX}/account/devices"))
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(bearer_devices.status().as_u16(), 200);

        server.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn forwarded_or_public_portal_cannot_create_or_control_sessions() {
    in_timeout(async {
        let (server, base, _dir) = start_server(false, None).await;
        let client = Client::new();
        let page = client
            .get(format!("{base}/"))
            .header("host", "directory.example")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(page.contains("data-preview=\"off\""));
        assert!(!page.contains("RTCPeerConnection") && !page.contains("P2P 加速"));
        assert!(page.contains("GNB 跨网") && page.contains("同一局域网优先直连"));
        for path in [
            "web/sessions",
            "web/sessions/old/action",
            "share",
            "share/guest/session",
        ] {
            for (header, value) in [
                ("host", "directory.example"),
                ("x-forwarded-for", "192.0.2.1"),
                ("origin", "https://directory.example"),
            ] {
                let response = client
                    .post(format!("{base}{API_PREFIX}/{path}"))
                    .header(header, value)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status().as_u16(), 403);
                assert!(response.text().await.unwrap().contains("客户端"));
            }
        }
        server.shutdown().await;
    })
    .await;
}
