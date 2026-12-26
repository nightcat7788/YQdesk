//! Controller-side `AgentRequest` / `AgentResponseChunk` RPC client and
//! OOM-safe streaming chunk reassembler (`<= 8 MiB` hard cap, `64 KiB`
//! incremental buffer growth).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use crate::protocol::{
    AGENT_CHUNK_MAX_BYTES, AGENT_MAX_RESPONSE_BYTES, AGENT_STREAM_RESERVE_STEP, AgentOp,
    AgentResponse, CONTROL_MAX_LEN, ControlMessage, FEATURE_AGENT_CONTROL, decode_agent_response,
    encode_control, permission,
};
use crate::transport::controller::ControllerSession;

const FEATURE_WAIT_BOUND: Duration = Duration::from_secs(3);
const FEATURE_POLL_STEP: Duration = Duration::from_millis(20);

/// Errors returned by [`AgentReassembler`] and [`agent_call`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentClientError {
    #[error("当前会话仅为只读模式，无权执行 AI Agent 操控")]
    ReadOnlySession,
    #[error("对端版本暂不支持 FEATURE_AGENT_CONTROL 协议")]
    Unsupported,
    #[error("请求参数超出控制帧上限：{0}")]
    InvalidRequest(String),
    #[error("响应总长度 ({0} B) 超出 8 MiB 安全上限")]
    ResponseTooLarge(u32),
    #[error("分块重组协议错误：{0}")]
    Protocol(String),
    #[error("被控端拒绝执行：{0}")]
    RemoteRefused(String),
    #[error("等待被控端响应超时")]
    Timeout,
    #[error("远控连接已关闭")]
    Closed,
}

/// Bounded streaming reassembler for [`ControlMessage::AgentResponseChunk`].
///
/// Security invariants:
/// - Rejects `total_len > 8 MiB` (`AGENT_MAX_RESPONSE_BYTES`) BEFORE allocating.
/// - Never calls `Vec::with_capacity(total_len)` from an untrusted header; grows
///   capacity strictly in `64 KiB` (`AGENT_STREAM_RESERVE_STEP`) increments as
///   verified payload bytes actually arrive.
/// - Enforces contiguous `offset`, consistent `(ok, total_len)`, and `payload <= 32 KiB`.
#[derive(Debug, Default)]
pub struct AgentReassembler {
    expected_total: Option<u32>,
    ok: Option<bool>,
    buf: Vec<u8>,
}

impl AgentReassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current allocated capacity in bytes (exposed for unit tests proving
    /// forged `total_len = 8 MiB` headers never allocate upfront).
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// Current reassembled byte count.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Feeds one incoming chunk. Returns `Ok(Some((ok, full_bytes)))` once `eof`
    /// completes the payload, `Ok(None)` while more chunks are expected, or
    /// `Err(_)` immediately on any bound/offset violation (clearing internal memory).
    pub fn push_chunk(
        &mut self,
        ok: bool,
        offset: u32,
        total_len: u32,
        eof: bool,
        payload: &[u8],
    ) -> Result<Option<(bool, Vec<u8>)>, AgentClientError> {
        let res = self.push_chunk_inner(ok, offset, total_len, eof, payload);
        if res.is_err() {
            self.buf = Vec::new();
        }
        res
    }

    fn push_chunk_inner(
        &mut self,
        ok: bool,
        offset: u32,
        total_len: u32,
        eof: bool,
        payload: &[u8],
    ) -> Result<Option<(bool, Vec<u8>)>, AgentClientError> {
        let total = total_len as usize;
        if total > AGENT_MAX_RESPONSE_BYTES {
            return Err(AgentClientError::ResponseTooLarge(total_len));
        }
        if payload.len() > AGENT_CHUNK_MAX_BYTES {
            return Err(AgentClientError::Protocol(format!(
                "单分片大小 ({} B) 超出 32 KiB 上限",
                payload.len()
            )));
        }

        match (self.expected_total, self.ok) {
            (None, None) => {
                if offset != 0 {
                    return Err(AgentClientError::Protocol(format!(
                        "首分片偏移量必须为 0，实际为 {offset}"
                    )));
                }
                self.expected_total = Some(total_len);
                self.ok = Some(ok);
            }
            (Some(exp_total), Some(exp_ok)) => {
                if total_len != exp_total || ok != exp_ok {
                    return Err(AgentClientError::Protocol(
                        "后续分片 ok 或 total_len 与首分片不一致".to_owned(),
                    ));
                }
                if (offset as usize) != self.buf.len() {
                    return Err(AgentClientError::Protocol(format!(
                        "分片偏移不连续：期望 {}，实际 {offset}",
                        self.buf.len()
                    )));
                }
            }
            _ => unreachable!(),
        }

        let new_len = self
            .buf
            .len()
            .checked_add(payload.len())
            .ok_or_else(|| AgentClientError::Protocol("分片长度累加溢出".to_owned()))?;
        if new_len > total || new_len > AGENT_MAX_RESPONSE_BYTES {
            return Err(AgentClientError::Protocol(format!(
                "分片累计长度 ({new_len} B) 超出声明总长 ({total} B)"
            )));
        }

        if new_len > self.buf.capacity() {
            let stepped = self
                .buf
                .capacity()
                .saturating_add(AGENT_STREAM_RESERVE_STEP);
            let target_cap = total.min(stepped.max(new_len));
            self.buf
                .reserve_exact(target_cap.saturating_sub(self.buf.len()));
        }
        self.buf.extend_from_slice(payload);

        if eof {
            if self.buf.len() != total {
                return Err(AgentClientError::Protocol(format!(
                    "收到 EOF 时已收字节 ({}) 与 total_len ({total}) 不符",
                    self.buf.len()
                )));
            }
            let full = std::mem::take(&mut self.buf);
            Ok(Some((ok, full)))
        } else {
            if self.buf.len() == total {
                return Err(AgentClientError::Protocol(
                    "已达 total_len 但缺少 EOF 标志".to_owned(),
                ));
            }
            Ok(None)
        }
    }
}

type PendingReplyResult = Result<(bool, Vec<u8>), AgentClientError>;

struct PendingEntry {
    reassembler: AgentReassembler,
    tx: oneshot::Sender<PendingReplyResult>,
}

/// Per-session registry routing incoming [`ControlMessage::AgentResponseChunk`]
/// frames directly inside the control reader task so multi-megabyte (256-chunk)
/// responses never drop chunks on a 64-slot `broadcast` ring.
#[derive(Default)]
pub struct AgentPendingMap {
    next_id: AtomicU64,
    entries: Mutex<HashMap<u64, PendingEntry>>,
}

impl std::fmt::Debug for AgentPendingMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentPendingMap").finish_non_exhaustive()
    }
}

impl AgentPendingMap {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn register(&self) -> (u64, oneshot::Receiver<PendingReplyResult>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        guard.insert(
            id,
            PendingEntry {
                reassembler: AgentReassembler::new(),
                tx,
            },
        );
        (id, rx)
    }

    pub(crate) fn remove(&self, request_id: u64) {
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        guard.remove(&request_id);
    }

    /// Feeds one incoming chunk from the session's control reader loop.
    /// Unknown or already-cancelled `request_id`s are ignored in O(1) with
    /// zero heap allocation.
    pub fn on_chunk(
        &self,
        request_id: u64,
        ok: bool,
        offset: u32,
        total_len: u32,
        eof: bool,
        payload: &[u8],
    ) {
        let outcome = {
            let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = guard.get_mut(&request_id) else {
                return;
            };
            match entry
                .reassembler
                .push_chunk(ok, offset, total_len, eof, payload)
            {
                Ok(None) => None,
                Ok(Some(done)) => guard.remove(&request_id).map(|e| (e.tx, Ok(done))),
                Err(err) => guard.remove(&request_id).map(|e| (e.tx, Err(err))),
            }
        };
        if let Some((tx, res)) = outcome {
            let _ = tx.send(res);
        }
    }
}

struct PendingGuard<'a> {
    map: &'a AgentPendingMap,
    request_id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.map.remove(self.request_id);
    }
}

/// Sends one [`AgentOp`] over `session` and reassembles its chunked reply
/// within `timeout`.
pub async fn agent_call(
    session: &ControllerSession,
    op: AgentOp,
    timeout: Duration,
) -> Result<AgentResponse, AgentClientError> {
    if session.permission() != permission::CONTROL {
        return Err(AgentClientError::ReadOnlySession);
    }

    let deadline = Instant::now() + timeout;
    let wait_feat_until = Instant::now() + FEATURE_WAIT_BOUND.min(timeout);
    while !session.peer_features().has(FEATURE_AGENT_CONTROL) {
        if !session.peer_features().is_empty() || Instant::now() >= wait_feat_until {
            return Err(AgentClientError::Unsupported);
        }
        tokio::select! {
            _ = session.wait_closed() => return Err(AgentClientError::Closed),
            _ = tokio::time::sleep(FEATURE_POLL_STEP) => {}
        }
    }

    let pending = session.agent_pending();
    let (request_id, rx) = pending.register();
    let _guard = PendingGuard {
        map: pending.as_ref(),
        request_id,
    };

    let req_msg = ControlMessage::AgentRequest { request_id, op };
    let encoded = encode_control(&req_msg)
        .map_err(|e| AgentClientError::InvalidRequest(format!("编码失败：{e}")))?;
    if encoded.len().saturating_sub(4) > CONTROL_MAX_LEN {
        return Err(AgentClientError::InvalidRequest(format!(
            "单次请求体 ({} B) 超过 64 KiB 控制帧限制",
            encoded.len().saturating_sub(4)
        )));
    }

    session
        .send_control(req_msg)
        .await
        .map_err(|_| AgentClientError::Closed)?;

    let remaining = deadline.saturating_duration_since(Instant::now());
    let (ok, bytes) = tokio::select! {
        res = rx => match res {
            Ok(inner) => inner?,
            Err(_) => return Err(AgentClientError::Closed),
        },
        _ = session.wait_closed() => return Err(AgentClientError::Closed),
        _ = tokio::time::sleep(remaining) => return Err(AgentClientError::Timeout),
    };

    if !ok {
        let reason = String::from_utf8_lossy(&bytes).trim().to_owned();
        return Err(AgentClientError::RemoteRefused(if reason.is_empty() {
            "未知错误".to_owned()
        } else {
            reason
        }));
    }

    decode_agent_response(&bytes).map_err(AgentClientError::Protocol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        AGENT_MAX_RESPONSE_BYTES, Capabilities, Codec, DisplayInfo, ExecResponse,
        FEATURE_AGENT_CONTROL, ScreenshotResponse, ScreenshotTarget, chunk_agent_payload,
        encode_agent_response,
    };
    use crate::ticket::{TICKET_TTL, new_ticket};
    use crate::transport::controlled::{AcceptOutcome, VideoOffer, accept_controller_within};
    use crate::transport::controller::connect_controller_within;
    use crate::transport::endpoint::{CongestionControl, EndpointConfig, RelayOpt, build_endpoint};

    #[test]
    fn reassembler_rejects_total_len_above_8_mib_before_allocating() {
        let mut r = AgentReassembler::new();
        let err = r
            .push_chunk(
                true,
                0,
                (AGENT_MAX_RESPONSE_BYTES as u32) + 1,
                false,
                &[1, 2, 3],
            )
            .unwrap_err();
        assert!(matches!(err, AgentClientError::ResponseTooLarge(_)));
        assert_eq!(r.capacity(), 0, "must not allocate on >8 MiB forged header");
    }

    #[test]
    fn reassembler_streams_in_64_kib_steps_against_forged_8_mib_header() {
        let mut r = AgentReassembler::new();
        let res = r
            .push_chunk(
                true,
                0,
                AGENT_MAX_RESPONSE_BYTES as u32,
                false,
                &[0xAB; 128],
            )
            .expect("first small chunk accepted");
        assert!(res.is_none());
        assert!(
            r.capacity() <= AGENT_STREAM_RESERVE_STEP,
            "capacity {} exceeded 64 KiB streaming step",
            r.capacity()
        );
    }

    #[test]
    fn reassembler_rejects_discontiguous_offsets_and_premature_eof() {
        let mut r = AgentReassembler::new();
        assert!(
            r.push_chunk(true, 0, 100, false, &[1; 40])
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            r.push_chunk(true, 50, 100, false, &[1; 10]),
            Err(AgentClientError::Protocol(_))
        ));

        let mut r2 = AgentReassembler::new();
        assert!(matches!(
            r2.push_chunk(true, 0, 100, true, &[1; 40]),
            Err(AgentClientError::Protocol(_))
        ));
    }

    #[tokio::test]
    async fn agent_call_reassembles_multi_chunk_payload_over_64_kib_and_blocks_view_only() {
        let ep_a = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: None,
            accept: true,
            secret_key: None,
            cc: CongestionControl::Bbr3,
        })
        .await
        .unwrap();
        let ep_b = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: None,
            accept: false,
            secret_key: None,
            cc: CongestionControl::Bbr3,
        })
        .await
        .unwrap();

        let token = [0x33u8; 32];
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
        let addr = ep_a.addr.clone();
        let ep_a_close = ep_a.endpoint.clone();
        let accept_task = tokio::spawn(async move {
            accept_controller_within(
                &ep_a,
                token,
                offer,
                false,
                Duration::from_secs(5),
                FEATURE_AGENT_CONTROL,
            )
            .await
            .unwrap()
        });

        let ticket = new_ticket(addr, token, TICKET_TTL).unwrap();
        let caps = Capabilities {
            codecs: vec![Codec::H264 as u8],
            max_width: 1920,
            max_height: 1080,
        };
        let controller = connect_controller_within(
            &ep_b,
            &ticket,
            caps,
            permission::CONTROL,
            None,
            Duration::from_secs(5),
            Duration::from_secs(5),
            || {},
            FEATURE_AGENT_CONTROL,
        )
        .await
        .unwrap();

        let AcceptOutcome::Session(controlled) = accept_task.await.unwrap() else {
            panic!("expected accepted session");
        };

        // Controlled mock responder returning a ~220 KiB (> 64 KiB CONTROL_MAX_LEN) PNG payload
        // across 7 chunks of <= 32 KiB each.
        let expected_png: Vec<u8> = (0..(220 * 1024 + 19)).map(|i| (i % 251) as u8).collect();
        let expected_png_clone = expected_png.clone();
        let mut ctrl_rx = controlled.subscribe_control();
        let responder = tokio::spawn(async move {
            while let Ok(msg) = ctrl_rx.recv().await {
                if let ControlMessage::AgentRequest { request_id, op } = msg {
                    match op {
                        AgentOp::Screenshot { .. } => {
                            let bytes = encode_agent_response(&AgentResponse::Screenshot(
                                ScreenshotResponse {
                                    width: 800,
                                    height: 600,
                                    png: expected_png_clone.clone(),
                                },
                            ))
                            .unwrap();
                            for chunk in chunk_agent_payload(request_id, true, &bytes).unwrap() {
                                controlled.send_control(chunk).await.unwrap();
                            }
                        }
                        AgentOp::Exec { .. } => {
                            for chunk in
                                chunk_agent_payload(request_id, false, "远程终端已关闭".as_bytes())
                                    .unwrap()
                            {
                                controlled.send_control(chunk).await.unwrap();
                            }
                        }
                        _ => {}
                    }
                }
            }
            controlled
        });

        let got = agent_call(
            &controller,
            AgentOp::Screenshot {
                target: ScreenshotTarget::Primary,
            },
            Duration::from_secs(5),
        )
        .await
        .expect("multi-chunk >64 KiB screenshot reassembled");
        match got {
            AgentResponse::Screenshot(s) => {
                assert_eq!(s.width, 800);
                assert_eq!(s.height, 600);
                assert_eq!(s.png, expected_png);
            }
            other => panic!("unexpected response: {other:?}"),
        }

        let refused = agent_call(
            &controller,
            AgentOp::Exec {
                command: "whoami".into(),
                timeout_secs: 5,
                cwd: None,
            },
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(
            refused,
            AgentClientError::RemoteRefused("远程终端已关闭".into())
        );

        let _ = ExecResponse::default();
        responder.abort();
        ep_b.endpoint.close().await;
        ep_a_close.close().await;
    }
}
