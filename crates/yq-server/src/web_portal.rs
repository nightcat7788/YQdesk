//! Built-in zero-install WebCodecs remote-control gateway and single-page
//! workspace (`GET /`, `GET /s/{share_token}`, `/api/v1/web/sessions/*`).
//!
//! Security & resource invariants:
//! - Hard concurrency ceiling of [`MAX_WEB_SESSIONS`] (`32`) temporary
//!   `iroh::Endpoint` + `ControllerSession` instances across the server.
//! - Idle sessions with no active `/stream` reader or heartbeat for
//!   [`WEB_SESSION_IDLE_TIMEOUT`] (`45 s`) are automatically destroyed.
//! - Every `/api/v1/web/sessions/{sid}/*` endpoint requires
//!   `Authorization: Bearer <session_secret>` verified in constant time against
//!   a per-session 32-byte random secret's SHA-256 digest.
//! - Guest sessions established through `/s/{share_token}` dial with
//!   `permission::VIEW` hard-locked, never open an `InputSender`, immediately
//!   sever active streams when `revoke_tx` fires or TTL expires, and
//!   unconditionally reject all `/action` requests with `403 Forbidden`.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use iroh::{EndpointAddr, PublicKey};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use yq_core::audio::opus::OpusCodec;
use yq_core::audio::recv::{AudioReceiverHandle, run_audio_receiver};
use yq_core::clock::monotonic_ns;
use yq_core::platform::{AudioSink, PlatformError};
use yq_core::protocol::{
    AudioFormat, Capabilities, ClipboardMessage, Codec, ControlMessage, CursorShape, FEATURE_AUDIO,
    FEATURE_AUDIO_RED, FEATURE_CURSOR_SHAPE, FEATURE_MULTI_DISPLAY, FEATURE_QUALITY_TIER,
    FEATURE_TERMINAL, InputEvent, InputKind, MouseButton, QualityTier, ReceiverReport,
    StreamReport, permission,
};
use yq_core::transport::controller::{
    CONNECT_TIMEOUT, ConnectError, ControllerSession, PasswordInput, connect_controller_addr_within,
};
use yq_core::transport::endpoint::{EndpointConfig, build_restricted_endpoint};

use crate::api::{
    ApiState, HEARTBEAT_WINDOW, bad_request, internal, not_found, read_body, too_many_requests,
    unauthorized, unix_ms,
};
use crate::auth::{WrongCodeAttempt, client_ip};
use crate::share_api::ShareEntry;
pub use crate::web_portal_session::{
    FRAME_KIND_AUDIO, FRAME_KIND_CLIPBOARD, FRAME_KIND_CURSOR, FRAME_KIND_META, FRAME_KIND_PING,
    FRAME_KIND_TERMINAL, FRAME_KIND_VIDEO, MAX_CONCURRENT_CONNECTS_PER_SOURCE,
    MAX_STREAMS_PER_SESSION, MAX_STREAMS_PER_SHARE_SESSION, MAX_WEB_SESSIONS,
    WEB_SESSION_IDLE_TIMEOUT, WebPortalRegistry, WebSession, pack_stream_frame,
};
use crate::web_portal_session::{
    SessionMetaState, WebChunkStream, WebDisplayDto, hash_secret, random_b64_token,
};

const INDEX_HTML: &str = include_str!("web/index.html");

/// Maximum retained UTF-8 terminal backlog replayed when a stream attaches (64 KiB).
const TERMINAL_BACKLOG_MAX: usize = 64 * 1024;
/// Maximum bytes per `InputKind::Text` event.
const TEXT_CHUNK_MAX: usize = 1024;
/// Maximum bytes per `ControlMessage::TerminalData` input frame.
const TERM_INPUT_MAX: usize = 16 * 1024;
/// Maximum UTF-8 bytes per web clipboard push/pull frame (64 KiB).
const WEB_CLIPBOARD_MAX: usize = 64 * 1024;
/// Features announced by the Web Portal gateway: deliberately excludes
/// `FEATURE_FEC` and `FEATURE_TRUE_COLOR_444` so controlled peers always send
/// single-stream H.264 frames directly to `next_frame_stream()`.
const WEB_GATEWAY_FEATURES: u64 = FEATURE_AUDIO
    | FEATURE_AUDIO_RED
    | FEATURE_MULTI_DISPLAY
    | FEATURE_QUALITY_TIER
    | FEATURE_TERMINAL
    | FEATURE_CURSOR_SHAPE;

/// Bridges decoded 48 kHz stereo PCM frames from `yq-core::audio::recv` into
/// `FRAME_KIND_AUDIO` chunks streamed to connected browser tabs.
struct WebAudioSink {
    session: Arc<WebSession>,
}

impl AudioSink for WebAudioSink {
    fn write(&mut self, samples: &[i16], format: AudioFormat) -> Result<(), PlatformError> {
        if samples.is_empty() || !self.session.audio_enabled.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut payload = Vec::with_capacity(6 + samples.len() * 2);
        payload.extend_from_slice(&format.sample_rate.to_le_bytes());
        payload.extend_from_slice(&(format.channels as u16).to_le_bytes());
        for &s in samples {
            payload.extend_from_slice(&s.to_le_bytes());
        }
        let ts_ms = (monotonic_ns() / 1_000_000) as u32;
        let frame = pack_stream_frame(FRAME_KIND_AUDIO, 0, ts_ms, &payload);
        self.session.broadcast_frame(frame, false);
        Ok(())
    }
}

/// Request body for `POST /api/v1/web/sessions`.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateWebSessionRequest {
    #[serde(alias = "short_id")]
    pub short_id: String,
    #[serde(default)]
    pub code: String,
    /// `"control"` | `"view"` | `"terminal"`.
    #[serde(default = "default_web_mode")]
    pub mode: String,
}

impl std::fmt::Debug for CreateWebSessionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateWebSessionRequest")
            .field("short_id", &self.short_id)
            .field("code", &"<redacted>")
            .field("mode", &self.mode)
            .finish()
    }
}

fn default_web_mode() -> String {
    "control".to_owned()
}

/// JSON reply returned when a Web session is created.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebSessionCreatedReply {
    pub session_id: String,
    pub session_secret: String,
    pub device_name: String,
    pub short_id: String,
    pub width: u16,
    pub height: u16,
    pub codec: String,
    pub read_only: bool,
    pub is_share: bool,
    pub headless_terminal: bool,
    pub expires_unix_ms: Option<u64>,
}

const PREVIEW_ONLY: &str = "网页仅支持本机预览。请在 YQdesk 客户端通过局域网直连或 GNB 跨网连接。";

fn local_preview(listener: bool, peer: SocketAddr, headers: &HeaderMap) -> bool {
    if !listener
        || !peer.ip().to_canonical().is_loopback()
        || headers.keys().any(|name| {
            name == "forwarded"
                || name == "via"
                || name == "x-real-ip"
                || name.as_str().starts_with("x-forwarded-")
        })
    {
        return false;
    }
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]")
        && !host.contains('@')
        && headers
            .get(header::ORIGIN)
            .is_none_or(|origin| origin.as_bytes() == format!("http://{host}").as_bytes())
}

pub(crate) async fn require_local_preview(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: axum::middleware::Next,
) -> Response {
    if !local_preview(state.preview_listener, peer, req.headers()) {
        return json_error(StatusCode::FORBIDDEN, PREVIEW_ONLY);
    }
    next.run(req).await
}

pub(crate) async fn index_html(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    spa_html_response(local_preview(state.preview_listener, peer, &headers))
}

pub(crate) async fn share_html(
    Path(_share_token): Path<String>,
    state: State<ApiState>,
    peer: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    index_html(state, peer, headers).await
}

fn spa_html_response(preview: bool) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
             img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'",
        ),
    );
    if preview {
        (
            StatusCode::OK,
            headers,
            INDEX_HTML.replacen("data-preview=\"off\"", "data-preview=\"local\"", 1),
        )
            .into_response()
    } else {
        (StatusCode::OK, headers, INDEX_HTML).into_response()
    }
}

/// `POST /api/v1/web/sessions` — dials a registered online device by 9-digit ID + code.
pub(crate) async fn create_web_session(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let source = client_ip(&parts, peer.ip(), state.trust_proxy);
    let now_inst = Instant::now();
    if !state.lookup_limiter.check_and_record(source, now_inst) {
        return too_many_requests();
    }

    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let payload: CreateWebSessionRequest = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(_) => return bad_request(),
    };

    let short_id: String = payload
        .short_id
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if short_id.len() != 9 || !short_id.bytes().all(|b| b.is_ascii_digit()) {
        return json_error(StatusCode::BAD_REQUEST, "请输入有效的 9 位数字设备 ID");
    }

    let mode = payload.mode.trim().to_ascii_lowercase();
    let (requested_perm, headless_terminal) = match mode.as_str() {
        "view" => (permission::VIEW, false),
        "control" => (permission::CONTROL, false),
        "terminal" => (permission::CONTROL, true),
        _ => return json_error(StatusCode::BAD_REQUEST, "未知的连接模式"),
    };

    let code_trimmed = payload.code.trim().to_owned();
    if code_trimmed.len() > 128 {
        return bad_request();
    }

    let Some(_connect_guard) = state.web_portal.try_begin_source_connect(source) else {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "同一来源同时建立网页远控会话过多，请稍后重试",
        );
    };
    let Some(wrong_code_attempt) = state.wrong_codes.try_begin(source, now_inst) else {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "验证码尝试次数过多，请稍后再试",
        );
    };

    let db = Arc::clone(&state.db);
    let lookup_id = short_id.clone();
    let now_ms = unix_ms();
    let row =
        match tokio::task::spawn_blocking(move || db.lookup(&lookup_id, now_ms, HEARTBEAT_WINDOW))
            .await
        {
            Ok(Ok(Some(r))) => r,
            Ok(Ok(None)) => return json_error(StatusCode::NOT_FOUND, "未找到该设备 ID"),
            Ok(Err(_)) | Err(_) => return internal(),
        };
    if !row.online {
        return json_error(StatusCode::CONFLICT, "目标设备当前离线，无法建立连接");
    }
    let Some(addr_json) = row.addr_json else {
        return json_error(StatusCode::CONFLICT, "目标设备尚未上报在线连接地址");
    };
    let Ok(addr) = serde_json::from_str::<EndpointAddr>(&addr_json) else {
        return internal();
    };
    let Ok(expected_pk) = PublicKey::from_bytes(&row.public_key) else {
        return internal();
    };
    if addr.id != expected_pk {
        return json_error(StatusCode::CONFLICT, "设备公钥与在线地址不匹配");
    }

    match dial_and_register_web_session(
        &state,
        addr,
        expected_pk,
        short_id,
        row.name,
        if code_trimmed.is_empty() {
            None
        } else {
            Some(code_trimmed)
        },
        requested_perm,
        false,
        None,
        headless_terminal,
        None,
        None,
        Some(wrong_code_attempt),
    )
    .await
    {
        Ok(reply) => Json(reply).into_response(),
        Err(resp) => resp,
    }
}

/// Entry point called by `share_api::create_share_session` (`POST /api/v1/share/{token}/session`).
/// Strictly locks `permission::VIEW` and `is_share_guest = true`, reusing a
/// shared read-only `WebSession` per active `share_token` so multiple guests
/// can watch concurrently without hitting `Busy` on the controlled peer.
pub(crate) async fn start_share_guest_session(state: ApiState, share: ShareEntry) -> Response {
    let now_ms = unix_ms();
    if share.expires_unix_ms <= now_ms {
        return json_error(StatusCode::NOT_FOUND, "分享链接已到期");
    }

    let dial_lock = state.web_portal.share_dial_lock(&share.share_token);
    let _dial_guard = dial_lock.lock().await;

    // Fast path: reuse existing live read-only WebSession for this share_token.
    if let Some(existing) = state.web_portal.get_by_share_token(&share.share_token)
        && existing.expires_unix_ms.is_none_or(|exp| exp > unix_ms())
    {
        existing.touch();
        let Ok(guest_secret) = existing.add_guest_secret() else {
            return internal();
        };
        let (width, height) = {
            let m = existing.meta.lock().unwrap_or_else(PoisonError::into_inner);
            (m.width, m.height)
        };
        return Json(WebSessionCreatedReply {
            session_id: existing.session_id.clone(),
            session_secret: guest_secret,
            device_name: existing.device_name.clone(),
            short_id: existing.short_id.clone(),
            width,
            height,
            codec: existing.codec.clone(),
            read_only: true,
            is_share: true,
            headless_terminal: false,
            expires_unix_ms: existing.expires_unix_ms,
        })
        .into_response();
    }

    let db = Arc::clone(&state.db);
    let lookup_id = share.short_id.clone();
    let row =
        match tokio::task::spawn_blocking(move || db.lookup(&lookup_id, now_ms, HEARTBEAT_WINDOW))
            .await
        {
            Ok(Ok(Some(r))) => r,
            Ok(Ok(None)) => return json_error(StatusCode::NOT_FOUND, "被分享的设备不存在"),
            Ok(Err(_)) | Err(_) => return internal(),
        };
    if !row.online {
        return json_error(StatusCode::CONFLICT, "被分享的设备当前不在线");
    }
    let Some(addr_json) = row.addr_json else {
        return json_error(StatusCode::CONFLICT, "被分享的设备未就绪");
    };
    let Ok(addr) = serde_json::from_str::<EndpointAddr>(&addr_json) else {
        return internal();
    };
    let Ok(expected_pk) = PublicKey::from_bytes(&share.owner_public_key) else {
        return internal();
    };
    if addr.id != expected_pk {
        return json_error(StatusCode::CONFLICT, "分享设备公钥校验不通过");
    }

    let revoke_rx = share.subscribe_revoke();
    match dial_and_register_web_session(
        &state,
        addr,
        expected_pk,
        share.short_id,
        share.device_name,
        Some(share.temp_code),
        permission::VIEW, // HARD-LOCKED read-only permission!
        true,
        Some(share.share_token),
        false,
        Some(share.expires_unix_ms),
        Some(revoke_rx),
        None,
    )
    .await
    {
        Ok(reply) => Json(reply).into_response(),
        Err(resp) => resp,
    }
}

#[allow(clippy::too_many_arguments)]
async fn dial_and_register_web_session(
    state: &ApiState,
    mut addr: EndpointAddr,
    expected_pk: PublicKey,
    short_id: String,
    device_name: String,
    code: Option<String>,
    requested_perm: u8,
    is_share_guest: bool,
    share_token: Option<String>,
    headless_terminal: bool,
    expires_unix_ms: Option<u64>,
    share_revoke_rx: Option<watch::Receiver<bool>>,
    wrong_code_attempt: Option<WrongCodeAttempt>,
) -> Result<WebSessionCreatedReply, Response> {
    // A browser-to-gateway HTTP hop is not a verified client LAN or GNB path.
    // Only the all-local diagnostic preview is allowed. Filter before dialing
    // and pin both the authenticated identity and the selected socket.
    addr.addrs.retain(|a| {
        matches!(a,iroh::TransportAddr::Ip(socket)
        if socket.ip().is_loopback() && socket.is_ipv4() && socket.port()!=0)
    });
    if !state.preview_listener || addr.id != expected_pk || addr.addrs.is_empty() {
        return Err(json_error(StatusCode::FORBIDDEN, PREVIEW_ONLY));
    }
    let allowed = addr.clone();
    let effective_perm = if is_share_guest {
        permission::VIEW
    } else {
        requested_perm
    };

    let permit = match Arc::clone(&state.web_portal.slots).try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            state.web_portal.reap_idle_now().await;
            Arc::clone(&state.web_portal.slots)
                .try_acquire_owned()
                .map_err(|_| {
                    json_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "服务器并发网页远控会话已达上限 (32)，请稍后重试",
                    )
                })?
        }
    };

    let node = build_restricted_endpoint(
        &EndpointConfig {
            bind: Some(([127, 0, 0, 1], 0).into()),
            accept: false,
            ..EndpointConfig::default()
        },
        Arc::new(move |id, socket| id == allowed.id && allowed.ip_addrs().any(|a| *a == socket)),
    )
    .await
    .map_err(|e| {
        json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("网关端点初始化失败：{e}"),
        )
    })?;

    let caps = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    let pw = code
        .map(|code| PasswordInput::new(code).with_proof_slots(Arc::clone(&state.argon2_permits)));
    let connect_res = connect_controller_addr_within(
        &node,
        &addr,
        caps,
        effective_perm,
        None,
        pw.as_ref(),
        || {},
        CONNECT_TIMEOUT,
        Duration::from_secs(20),
        WEB_GATEWAY_FEATURES,
    )
    .await;

    let controller = match connect_res {
        Ok(sess) => {
            if let Some(attempt) = wrong_code_attempt {
                attempt.succeed();
            }
            sess
        }
        Err(err) => {
            node.endpoint.close().await;
            if let Some(attempt) = wrong_code_attempt {
                if matches!(
                    err,
                    ConnectError::PasswordRequired
                        | ConnectError::Rejected(_)
                        | ConnectError::Handshake(_)
                ) {
                    attempt.fail();
                } else {
                    attempt.succeed();
                }
            }
            let (status, msg) = map_connect_error(&err);
            return Err(json_error(status, &msg));
        }
    };

    if controller.remote_id() != expected_pk {
        node.endpoint.close().await;
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "远端公钥与目录注册身份不一致，已拒绝连接",
        ));
    }

    let welcome = controller.welcome();
    let read_only = is_share_guest
        || effective_perm != permission::CONTROL
        || controller.permission() != permission::CONTROL;
    let controller = Arc::new(controller);

    let input = if read_only {
        None
    } else {
        controller.open_input().await.ok()
    };

    if headless_terminal && !read_only {
        let _ = controller
            .send_control(ControlMessage::SetVideoPaused { paused: true })
            .await;
    }

    let session_id = random_b64_token::<16>().map_err(|_| internal())?;
    let session_secret = random_b64_token::<32>().map_err(|_| internal())?;
    let (closed_tx, closed_rx) = watch::channel(false);

    let initial_displays: Vec<WebDisplayDto> = controller
        .last_display_list()
        .unwrap_or_default()
        .iter()
        .map(WebDisplayDto::from)
        .collect();

    let codec_name = match welcome.codec {
        Codec::H264 => "h264",
        Codec::Hevc => "hevc",
        Codec::Av1 => "av1",
        Codec::Yuv444 => "yuv444",
    }
    .to_owned();

    let web_session = Arc::new(WebSession {
        session_id: session_id.clone(),
        secret_hashes: Mutex::new(vec![hash_secret(&session_secret)]),
        share_token: share_token.clone(),
        codec: codec_name.clone(),
        read_only,
        is_share_guest,
        device_name: device_name.clone(),
        short_id: short_id.clone(),
        expires_unix_ms,
        node: Some(node),
        controller: Some(Arc::clone(&controller)),
        input,
        input_seq: AtomicU32::new(1),
        active_term_id: AtomicU32::new(0),
        next_term_id: AtomicU32::new(1),
        closed: AtomicBool::new(false),
        audio_enabled: AtomicBool::new(false),
        closed_tx,
        last_activity_ms: AtomicU64::new(unix_ms()),
        active_streams: AtomicUsize::new(0),
        meta: Mutex::new(SessionMetaState {
            width: welcome.width,
            height: welcome.height,
            quality_tier: "hd".to_owned(),
            displays: initial_displays,
        }),
        latest_cursor: Mutex::new("default".to_owned()),
        latest_keyframe: Mutex::new(None),
        terminal_backlog: Mutex::new(String::new()),
        subscribers: Mutex::new(Vec::new()),
        _permit: permit,
    });

    state
        .web_portal
        .sessions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(session_id.clone(), Arc::clone(&web_session));
    if let Some(token) = share_token {
        state
            .web_portal
            .share_sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(token, session_id.clone());
    }

    if !read_only {
        let _ = controller.set_clipboard_sync(true).await;
    }

    spawn_session_pump(
        Arc::clone(&state.web_portal),
        Arc::clone(&web_session),
        controller,
        closed_rx.clone(),
    );
    spawn_lifecycle_watcher(
        Arc::clone(&state.web_portal),
        Arc::clone(&web_session),
        closed_rx,
        share_revoke_rx,
        state.web_portal.idle_timeout,
    );

    if headless_terminal && !read_only {
        let _ = open_session_terminal(&web_session, 120, 32).await;
    }

    Ok(WebSessionCreatedReply {
        session_id,
        session_secret,
        device_name,
        short_id,
        width: welcome.width,
        height: welcome.height,
        codec: codec_name,
        read_only,
        is_share: is_share_guest,
        headless_terminal: headless_terminal && !read_only,
        expires_unix_ms,
    })
}

fn spawn_session_pump(
    registry: Arc<WebPortalRegistry>,
    session: Arc<WebSession>,
    controller: Arc<ControllerSession>,
    mut closed_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let mut ctrl_rx = controller.subscribe_control();
        let mut ctrl_open = true;
        let mut report_tick = tokio::time::interval(Duration::from_millis(250));
        let mut received_frames = 0u64;
        let mut completed_bytes = 0u64;
        let mut last_seq = 0u64;
        let mut last_kf_seq = 0u64;
        let mut needs_keyframe = false;
        let mut last_kf_req_at: Option<Instant> = None;
        let mut audio_handle: Option<(AudioReceiverHandle, watch::Sender<bool>)> = None;
        let (frame_tx, mut frame_rx) =
            tokio::sync::mpsc::channel::<Result<(yq_core::protocol::FrameHeader, Vec<u8>), ()>>(2);
        let reader_ctrl = Arc::clone(&controller);
        let frame_reader = tokio::spawn(async move {
            loop {
                let Ok(Some(stream)) = reader_ctrl.next_frame_stream().await else {
                    break;
                };
                let header = stream.header.clone();
                let budget = if header.is_keyframe() {
                    Duration::from_secs(2)
                } else {
                    Duration::from_millis(120)
                };
                let item = match stream.read_payload(Instant::now() + budget).await {
                    Ok(data) => Ok((header, data)),
                    Err(_) => Err(()),
                };
                if frame_tx.send(item).await.is_err() {
                    break;
                }
            }
        });

        loop {
            if *closed_rx.borrow() {
                break;
            }
            if !session.audio_enabled.load(Ordering::Acquire)
                && let Some((handle, _tx)) = audio_handle.take()
            {
                handle.stop();
            }
            tokio::select! {
                _ = closed_rx.changed() => break,
                _ = controller.wait_closed() => {
                    let _ = registry.remove(&session.session_id);
                    session.shutdown_transport("远端被控设备已断开连接").await;
                    break;
                }
                _ = report_tick.tick() => {
                    let _ = controller.send_control(ControlMessage::ReceiverReport(ReceiverReport {
                        received: received_frames,
                        decoded: received_frames,
                        dropped_stale: 0,
                        late: 0,
                        last_decoded_seq: last_seq,
                    })).await;
                    let _ = controller.send_control(ControlMessage::StreamReport(StreamReport {
                        completed_bytes,
                        late_holed: 0,
                        late_starved: 0,
                        last_keyframe_seq: last_kf_seq,
                        fec_recovered: 0,
                        parity_bytes: 0,
                    })).await;
                    if needs_keyframe && last_kf_req_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                        last_kf_req_at = Some(Instant::now());
                        let _ = controller.send_control(ControlMessage::KeyframeRequest { after_seq: last_seq }).await;
                    }
                    if let Some(rtt_ms) = controller.connection_info().rtt_ms {
                        let stats = serde_json::json!({
                            "type": "stats",
                            "rttMs": (rtt_ms.round() as u32),
                        }).to_string();
                        session.broadcast_frame(pack_stream_frame(FRAME_KIND_META, 0, 0, stats.as_bytes()), false);
                    }
                }
                ctrl_msg = ctrl_rx.recv(), if ctrl_open => {
                    match ctrl_msg {
                        Ok(ControlMessage::Features { .. }) => {
                            let audio_ok = controller.peer_features().has(FEATURE_AUDIO);
                            let cap_json = serde_json::json!({
                                "type": "capabilities",
                                "audioSupported": audio_ok,
                            }).to_string();
                            session.broadcast_frame(pack_stream_frame(FRAME_KIND_META, 0, 0, cap_json.as_bytes()), false);
                        }
                        Ok(ControlMessage::AudioStarted { format }) => {
                            if session.audio_enabled.load(Ordering::Acquire) {
                                if let Some((old, _)) = audio_handle.take() {
                                    old.stop();
                                }
                                let (en_tx, en_rx) = watch::channel(true);
                                let (_lat_tx, lat_rx) = watch::channel::<Option<u64>>(None);
                                if let Ok(codec) = OpusCodec::new(format, 64_000)
                                    && let Ok(handle) = run_audio_receiver(
                                        Arc::clone(&controller),
                                        codec,
                                        Box::new(WebAudioSink {
                                            session: Arc::clone(&session),
                                        }),
                                        en_rx,
                                        lat_rx,
                                        monotonic_ns,
                                    )
                                {
                                    audio_handle = Some((handle, en_tx));
                                    let audio_json = serde_json::json!({
                                        "type": "audio",
                                        "enabled": true,
                                        "sampleRate": format.sample_rate,
                                        "channels": format.channels,
                                    }).to_string();
                                    session.broadcast_frame(pack_stream_frame(FRAME_KIND_META, 0, 0, audio_json.as_bytes()), false);
                                } else {
                                    session.audio_enabled.store(false, Ordering::Release);
                                }
                            }
                        }
                        Ok(ControlMessage::AudioRefused { reason }) => {
                            session.audio_enabled.store(false, Ordering::Release);
                            if let Some((old, _)) = audio_handle.take() {
                                old.stop();
                            }
                            let audio_json = serde_json::json!({
                                "type": "audio",
                                "enabled": false,
                                "reason": reason,
                            }).to_string();
                            session.broadcast_frame(pack_stream_frame(FRAME_KIND_META, 0, 0, audio_json.as_bytes()), false);
                        }
                        Ok(msg) => handle_incoming_control(&session, msg),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => ctrl_open = false,
                    }
                }
                clip_msg = controller.next_clipboard(), if !session.read_only => {
                    if let Some(ClipboardMessage::Text(text)) = clip_msg
                        && !text.is_empty()
                        && text.len() <= WEB_CLIPBOARD_MAX
                    {
                        session.broadcast_frame(
                            pack_stream_frame(FRAME_KIND_CLIPBOARD, 0, 0, text.as_bytes()),
                            false,
                        );
                    }
                }
                frame_res = frame_rx.recv() => {
                    let Some(outcome) = frame_res else {
                        let _ = registry.remove(&session.session_id);
                        session.shutdown_transport("视频传输连接已结束").await;
                        break;
                    };
                    match outcome {
                        Ok((header, data)) => {
                            received_frames += 1;
                            completed_bytes += data.len() as u64;
                            last_seq = header.seq;
                            let is_kf = header.is_keyframe();
                            let ts_ms = (header.capture_ns / 1_000_000) as u32;
                            if header.width > 0 && header.height > 0 {
                                let mut meta = session.meta.lock().unwrap_or_else(PoisonError::into_inner);
                                if meta.width != header.width || meta.height != header.height {
                                    meta.width = header.width;
                                    meta.height = header.height;
                                    drop(meta);
                                    let res_json = serde_json::json!({
                                        "type": "resolution",
                                        "displayId": header.display_id,
                                        "width": header.width,
                                        "height": header.height,
                                    }).to_string();
                                    session.broadcast_frame(pack_stream_frame(FRAME_KIND_META, 0, ts_ms, res_json.as_bytes()), false);
                                }
                            }
                            let flags = if is_kf { 1u8 } else { 0u8 };
                            let chunk = pack_stream_frame(FRAME_KIND_VIDEO, flags, ts_ms, &data);
                            if is_kf {
                                last_kf_seq = header.seq;
                                needs_keyframe = false;
                                *session.latest_keyframe.lock().unwrap_or_else(PoisonError::into_inner) =
                                    Some(chunk.clone());
                            } else if needs_keyframe {
                                continue;
                            }
                            if session.broadcast_frame(chunk, !is_kf) {
                                needs_keyframe = true;
                            }
                        }
                        Err(()) => {
                            needs_keyframe = true;
                        }
                    }
                }
            }
        }
        frame_reader.abort();
        if let Some((handle, _tx)) = audio_handle.take() {
            handle.stop();
        }
    });
}

fn handle_incoming_control(session: &WebSession, msg: ControlMessage) {
    match msg {
        ControlMessage::CursorState { shape, locked } => {
            let css = if locked {
                "none"
            } else {
                cursor_shape_to_css(shape)
            };
            *session
                .latest_cursor
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = css.to_owned();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_CURSOR, 0, 0, css.as_bytes()),
                false,
            );
        }
        ControlMessage::DisplayList { displays } => {
            let dtos: Vec<WebDisplayDto> = displays.iter().map(WebDisplayDto::from).collect();
            session
                .meta
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .displays = dtos.clone();
            let payload = serde_json::json!({
                "type": "displays",
                "displays": dtos,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_META, 0, 0, payload.as_bytes()),
                false,
            );
        }
        ControlMessage::DisplaySwitched {
            display_id,
            width,
            height,
        } => {
            {
                let mut m = session.meta.lock().unwrap_or_else(PoisonError::into_inner);
                m.width = width;
                m.height = height;
            }
            *session
                .latest_keyframe
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            let payload = serde_json::json!({
                "type": "resolution",
                "displayId": display_id,
                "width": width,
                "height": height,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_META, 0, 0, payload.as_bytes()),
                false,
            );
        }
        ControlMessage::QualityTierApplied {
            tier,
            target_bitrate_kbps,
        } => {
            session
                .meta
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .quality_tier = tier.as_str().to_owned();
            let payload = serde_json::json!({
                "type": "quality",
                "tier": tier.as_str(),
                "bitrateKbps": target_bitrate_kbps,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_META, 0, 0, payload.as_bytes()),
                false,
            );
        }
        ControlMessage::TerminalOpened { term_id, shell } => {
            if session.active_term_id.load(Ordering::Acquire) == term_id {
                let payload = serde_json::json!({
                    "event": "opened",
                    "termId": term_id,
                    "shell": shell,
                })
                .to_string();
                session.broadcast_frame(
                    pack_stream_frame(FRAME_KIND_TERMINAL, 1, 0, payload.as_bytes()),
                    false,
                );
            }
        }
        ControlMessage::TerminalRefused { term_id, reason } => {
            let _ = session.active_term_id.compare_exchange(
                term_id,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            let payload = serde_json::json!({
                "event": "refused",
                "termId": term_id,
                "reason": reason,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_TERMINAL, 1, 0, payload.as_bytes()),
                false,
            );
        }
        ControlMessage::TerminalData { term_id, data } => {
            if session.active_term_id.load(Ordering::Acquire) == term_id && !data.is_empty() {
                let text = String::from_utf8_lossy(&data);
                {
                    let mut backlog = session
                        .terminal_backlog
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    backlog.push_str(&text);
                    if backlog.len() > TERMINAL_BACKLOG_MAX {
                        let mut cut = backlog.len() - TERMINAL_BACKLOG_MAX;
                        while cut < backlog.len() && !backlog.is_char_boundary(cut) {
                            cut += 1;
                        }
                        backlog.drain(..cut);
                    }
                }
                session.broadcast_frame(
                    pack_stream_frame(FRAME_KIND_TERMINAL, 0, 0, text.as_bytes()),
                    false,
                );
            }
        }
        ControlMessage::TerminalExited { term_id, exit_code } => {
            let _ = session.active_term_id.compare_exchange(
                term_id,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            let payload = serde_json::json!({
                "event": "exited",
                "termId": term_id,
                "exitCode": exit_code,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_TERMINAL, 1, 0, payload.as_bytes()),
                false,
            );
        }
        _ => {}
    }
}

pub(crate) fn spawn_lifecycle_watcher(
    registry: Arc<WebPortalRegistry>,
    session: Arc<WebSession>,
    mut closed_rx: watch::Receiver<bool>,
    mut share_revoke_rx: Option<watch::Receiver<bool>>,
    idle_timeout: Duration,
) {
    let hard_deadline = session.expires_unix_ms.map(|exp| {
        let now = unix_ms();
        tokio::time::Instant::now() + Duration::from_millis(exp.saturating_sub(now))
    });

    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        loop {
            if *closed_rx.borrow() {
                break;
            }
            if share_revoke_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
                let _ = registry.remove(&session.session_id);
                session.shutdown_transport("主持人已撤回该分享链接").await;
                break;
            }
            tokio::select! {
                _ = closed_rx.changed() => break,
                () = async {
                    match &mut share_revoke_rx {
                        Some(rx) => {
                            while rx.changed().await.is_ok() {
                                if *rx.borrow() {
                                    return;
                                }
                            }
                            std::future::pending::<()>().await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let _ = registry.remove(&session.session_id);
                    session.shutdown_transport("主持人已撤回该分享链接").await;
                    break;
                }
                () = async {
                    match hard_deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let _ = registry.remove(&session.session_id);
                    session.shutdown_transport("15 分钟限时分享已到期").await;
                    break;
                }
                _ = ticker.tick() => {
                    let now = unix_ms();
                    if session.is_idle_expired(now, idle_timeout) {
                        let _ = registry.remove(&session.session_id);
                        session.shutdown_transport("会话超过 45 秒无活跃连接，已自动回收").await;
                        break;
                    }
                    if session.active_streams.load(Ordering::Acquire) > 0 {
                        session.broadcast_frame(pack_stream_frame(FRAME_KIND_PING, 0, 0, &[]), false);
                    }
                }
            }
        }
    });
}

/// `GET /api/v1/web/sessions/{sid}/stream` — binary chunked media & telemetry stream.
pub(crate) async fn stream_web_session(
    State(state): State<ApiState>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(session) = state.web_portal.get(sid.trim()) else {
        return not_found();
    };
    if !session.verify_bearer(&headers) {
        return unauthorized();
    }
    if session.closed.load(Ordering::Acquire) {
        return not_found();
    }
    if !session.try_acquire_stream_slot() {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "当前会话并发观看流数量已达上限",
        );
    }
    let rx = session.subscribe_stream();
    let stream = WebChunkStream::from_acquired(Arc::clone(&session), rx);
    if let Some(ctrl) = &session.controller {
        let _ = ctrl
            .send_control(ControlMessage::KeyframeRequest { after_seq: 0 })
            .await;
    }
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp_headers.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WebAction {
    MouseMove {
        nx: f32,
        ny: f32,
    },
    MouseButton {
        button: u8,
        down: bool,
        nx: f32,
        ny: f32,
    },
    Wheel {
        dx: i32,
        dy: i32,
        nx: f32,
        ny: f32,
    },
    Key {
        scancode: u16,
        #[serde(default)]
        extended: bool,
        down: bool,
    },
    ReleaseAll,
    Text {
        text: String,
    },
    Shortcut {
        combo: String,
    },
    Quality {
        tier: String,
    },
    SelectDisplay {
        #[serde(alias = "displayId")]
        display_id: u8,
    },
    Keyframe,
    SetVideoPaused {
        paused: bool,
    },
    TerminalOpen {
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    TerminalInput {
        data: String,
    },
    TerminalResize {
        cols: u16,
        rows: u16,
    },
    TerminalClose,
    Audio {
        enabled: bool,
    },
    Clipboard {
        text: String,
    },
}

fn default_cols() -> u16 {
    120
}

fn default_rows() -> u16 {
    32
}

/// `POST /api/v1/web/sessions/{sid}/action` — dispatches mouse/keyboard/terminal/display
/// commands; **strictly returns `403 Forbidden` for read-only / share guest sessions**.
pub(crate) async fn web_session_action(
    State(state): State<ApiState>,
    Path(sid): Path<String>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    let Some(session) = state.web_portal.get(sid.trim()) else {
        return not_found();
    };
    if !session.verify_bearer(&headers) {
        return unauthorized();
    }
    session.touch();

    // Hard security isolation: guest share sessions and view-only sessions are
    // strictly forbidden from sending ANY input, terminal, or control action!
    if session.is_share_guest || session.read_only {
        return json_error(
            StatusCode::FORBIDDEN,
            "仅观看会话禁止发送任何键鼠控制或终端指令",
        );
    }

    let (_, body) = req.into_parts();
    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let action: WebAction = match serde_json::from_slice(&bytes) {
        Ok(a) => a,
        Err(_) => return bad_request(),
    };

    if let Err(resp) = execute_web_action(&session, action).await {
        return resp;
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/v1/web/sessions/{sid}/ping` — lightweight keepalive for active tabs.
pub(crate) async fn ping_web_session(
    State(state): State<ApiState>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(session) = state.web_portal.get(sid.trim()) else {
        return not_found();
    };
    if !session.verify_bearer(&headers) {
        return unauthorized();
    }
    session.touch();
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/v1/web/sessions/{sid}/close` — explicitly closes a Web session.
/// For shared guest sessions with other active viewers, only revokes the
/// caller's guest bearer token so other visitors keep watching uninterrupted.
pub(crate) async fn close_web_session(
    State(state): State<ApiState>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(session) = state.web_portal.get(sid.trim()) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    if !session.verify_bearer(&headers) {
        return unauthorized();
    }
    if session.is_share_guest {
        let remaining_tokens = session.revoke_bearer_hash(&headers);
        if remaining_tokens > 0 || session.active_streams.load(Ordering::Acquire) > 0 {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
    let _ = state.web_portal.remove(sid.trim());
    session
        .shutdown_transport("用户已主动结束网页远控会话")
        .await;
    StatusCode::NO_CONTENT.into_response()
}

async fn open_session_terminal(session: &WebSession, cols: u16, rows: u16) -> Result<(), Response> {
    let Some(ctrl) = &session.controller else {
        return Ok(());
    };
    let prev = session.active_term_id.swap(0, Ordering::AcqRel);
    if prev != 0 {
        let _ = ctrl
            .send_control(ControlMessage::TerminalClose { term_id: prev })
            .await;
    }
    session
        .terminal_backlog
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    let term_id = session.next_term_id.fetch_add(1, Ordering::Relaxed).max(1);
    session.active_term_id.store(term_id, Ordering::Release);
    ctrl.send_control(ControlMessage::TerminalOpen {
        term_id,
        cols: cols.clamp(20, 400),
        rows: rows.clamp(5, 200),
    })
    .await
    .map_err(|_| json_error(StatusCode::GONE, "远控会话已关闭"))
}

async fn execute_web_action(session: &WebSession, action: WebAction) -> Result<(), Response> {
    let send_input = |kind: InputKind| {
        if let Some(input) = &session.input {
            let seq = session.input_seq.fetch_add(1, Ordering::Relaxed);
            let _ = input.send(InputEvent {
                seq,
                t_ns: monotonic_ns(),
                kind,
            });
        }
    };

    match action {
        WebAction::MouseMove { nx, ny } => {
            send_input(InputKind::MouseMove {
                x: norm_u16(nx),
                y: norm_u16(ny),
            });
        }
        WebAction::MouseButton {
            button,
            down,
            nx,
            ny,
        } => {
            let Some(btn) = map_button(button) else {
                return Err(bad_request());
            };
            send_input(InputKind::MouseButton {
                button: btn,
                down,
                x: norm_u16(nx),
                y: norm_u16(ny),
            });
        }
        WebAction::Wheel { dx, dy, nx, ny } => {
            send_input(InputKind::Wheel {
                dx: dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                dy: dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                x: norm_u16(nx),
                y: norm_u16(ny),
            });
        }
        WebAction::Key {
            scancode,
            extended,
            down,
        } => {
            send_input(if down {
                InputKind::KeyDown {
                    scan: scancode,
                    extended,
                }
            } else {
                InputKind::KeyUp {
                    scan: scancode,
                    extended,
                }
            });
        }
        WebAction::ReleaseAll => {
            send_input(InputKind::ReleaseAll);
        }
        WebAction::Text { text } => {
            let cleaned: String = text.chars().filter(|&c| c != '\0').collect();
            let mut start = 0usize;
            while start < cleaned.len() {
                let mut end = (start + TEXT_CHUNK_MAX).min(cleaned.len());
                while end > start && !cleaned.is_char_boundary(end) {
                    end -= 1;
                }
                if end == start {
                    break;
                }
                send_input(InputKind::Text(cleaned[start..end].to_owned()));
                start = end;
            }
        }
        WebAction::Shortcut { combo } => {
            let Some(keys) = shortcut_scancodes(combo.trim()) else {
                return Err(bad_request());
            };
            for &(scan, extended) in keys {
                send_input(InputKind::KeyDown { scan, extended });
            }
            for &(scan, extended) in keys.iter().rev() {
                send_input(InputKind::KeyUp { scan, extended });
            }
        }
        WebAction::Quality { tier } => {
            let Some(parsed) = QualityTier::from_name(tier.trim()) else {
                return Err(bad_request());
            };
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::SetQualityTier { tier: parsed })
                    .await;
            }
        }
        WebAction::SelectDisplay { display_id } => {
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::SelectDisplay { display_id })
                    .await;
            }
        }
        WebAction::Keyframe => {
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::KeyframeRequest { after_seq: 0 })
                    .await;
            }
        }
        WebAction::SetVideoPaused { paused } => {
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::SetVideoPaused { paused })
                    .await;
            }
        }
        WebAction::TerminalOpen { cols, rows } => {
            open_session_terminal(session, cols, rows).await?;
        }
        WebAction::TerminalInput { data } => {
            if data.len() > TERM_INPUT_MAX {
                return Err(bad_request());
            }
            let term_id = session.active_term_id.load(Ordering::Acquire);
            if term_id != 0
                && !data.is_empty()
                && let Some(ctrl) = &session.controller
            {
                let _ = ctrl
                    .send_control(ControlMessage::TerminalData {
                        term_id,
                        data: data.into_bytes(),
                    })
                    .await;
            }
        }
        WebAction::TerminalResize { cols, rows } => {
            let term_id = session.active_term_id.load(Ordering::Acquire);
            if term_id != 0
                && let Some(ctrl) = &session.controller
            {
                let _ = ctrl
                    .send_control(ControlMessage::TerminalResize {
                        term_id,
                        cols: cols.clamp(20, 400),
                        rows: rows.clamp(5, 200),
                    })
                    .await;
            }
        }
        WebAction::TerminalClose => {
            let term_id = session.active_term_id.swap(0, Ordering::AcqRel);
            if term_id != 0
                && let Some(ctrl) = &session.controller
            {
                let _ = ctrl
                    .send_control(ControlMessage::TerminalClose { term_id })
                    .await;
            }
        }
        WebAction::Audio { enabled } => {
            session.audio_enabled.store(enabled, Ordering::Release);
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::AudioRequest { on: enabled })
                    .await;
            }
            if !enabled {
                let body = serde_json::json!({
                    "type": "audio",
                    "enabled": false,
                })
                .to_string();
                session.broadcast_frame(
                    pack_stream_frame(FRAME_KIND_META, 0, 0, body.as_bytes()),
                    false,
                );
            }
        }
        WebAction::Clipboard { text } => {
            if text.len() > WEB_CLIPBOARD_MAX {
                return Err(bad_request());
            }
            if !text.is_empty()
                && let Some(ctrl) = &session.controller
            {
                let _ = ctrl.send_clipboard(&ClipboardMessage::Text(text)).await;
            }
        }
    }
    Ok(())
}

fn norm_u16(v: f32) -> u16 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}

fn map_button(button: u8) -> Option<MouseButton> {
    match button {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Right),
        3 => Some(MouseButton::Middle),
        4 => Some(MouseButton::X1),
        5 => Some(MouseButton::X2),
        _ => None,
    }
}

fn shortcut_scancodes(combo: &str) -> Option<&'static [(u16, bool)]> {
    match combo {
        "ctrl_alt_del" => Some(&[(0x1D, false), (0x38, false), (0x53, true)]),
        "win_d" => Some(&[(0x5B, true), (0x20, false)]),
        "win_l" => Some(&[(0x5B, true), (0x26, false)]),
        "alt_tab" => Some(&[(0x38, false), (0x0F, false)]),
        "alt_f4" => Some(&[(0x38, false), (0x3E, false)]),
        "task_mgr" => Some(&[(0x1D, false), (0x2A, false), (0x01, false)]),
        _ => None,
    }
}

fn cursor_shape_to_css(shape: CursorShape) -> &'static str {
    match shape {
        CursorShape::Default => "default",
        CursorShape::Text => "text",
        CursorShape::Pointer => "pointer",
        CursorShape::Wait => "wait",
        CursorShape::Progress => "progress",
        CursorShape::Crosshair => "crosshair",
        CursorShape::ResizeNwSe => "nwse-resize",
        CursorShape::ResizeNeSw => "nesw-resize",
        CursorShape::ResizeEw => "ew-resize",
        CursorShape::ResizeNs => "ns-resize",
        CursorShape::Move => "move",
        CursorShape::NotAllowed => "not-allowed",
        CursorShape::Help => "help",
        CursorShape::Hidden => "none",
    }
}

fn map_connect_error(err: &ConnectError) -> (StatusCode, String) {
    match err {
        ConnectError::PasswordRequired => (
            StatusCode::UNAUTHORIZED,
            "目标设备需要输入连接验证码".into(),
        ),
        ConnectError::Rejected(_) => (
            StatusCode::UNAUTHORIZED,
            "验证码错误或被控端拒绝了连接".into(),
        ),
        ConnectError::Busy => (
            StatusCode::CONFLICT,
            "目标设备当前正处于另一场远控会话中".into(),
        ),
        ConnectError::Timeout | ConnectError::AuthorizeTimeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "连接目标设备超时，请检查网络或等待对方确认".into(),
        ),
        other => (
            StatusCode::BAD_GATEWAY,
            format!("无法建立 QUIC 远控会话：{other}"),
        ),
    }
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}
