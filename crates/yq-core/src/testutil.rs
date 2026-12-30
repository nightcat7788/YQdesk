//! Pure-Rust fake platform used by the sender and receiver pipeline tests.
//!
//! Compiled only under `cfg(any(test, feature = "testutil"))`; integration
//! tests reach it through the crate's own `testutil` dev-dependency.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::clock::monotonic_ns;
use crate::input::{InputError, InputStats, run_input};
use crate::platform::{
    Capture, CapturedFrame, Clipboard, ClipboardContent, ClipboardImage, CodedFrame, Decoder,
    EncodedBytes, Encoder, InputInjector, PlatformError, Presenter, VideoTexture,
};
#[cfg(feature = "testutil")]
use crate::protocol::ALPN;
use crate::protocol::{
    Capabilities, Codec, ControlMessage, DisplayInfo, InputKind, our_features, permission,
};
use crate::ticket::{TICKET_TTL, new_ticket};
use crate::transport::Incoming;
use crate::transport::controlled::{
    AcceptOutcome, ControlledSession, HANDSHAKE_TIMEOUT, VideoOffer, accept_controller,
    accept_controller_within,
};
use crate::transport::controller::{
    AUTHORIZE_WAIT, CONNECT_TIMEOUT, ControllerSession, connect_controller,
    connect_controller_within,
};
#[cfg(feature = "testutil")]
use crate::transport::endpoint::transport_config;
#[cfg(feature = "testutil")]
use crate::transport::impair::{ImpairNetwork, ImpairPreset, Profile, link_address};
use crate::transport::{CongestionControl, EndpointConfig, NodeEndpoint, build_endpoint};
#[cfg(feature = "testutil")]
use iroh::{Endpoint, SecretKey, endpoint::presets};

/// The payload carried through the whole fake pipeline; its `marker` makes it
/// possible to follow one frame from capture to presentation.
#[derive(Debug)]
pub struct FakeFrame {
    pub marker: u64,
}

type Pending = Arc<Mutex<VecDeque<CapturedFrame>>>;
type Available = Arc<Condvar>;

/// Fake [`Capture`] that hands out frames pushed by its [`FakeCaptureControl`].
pub struct FakeCapture {
    pending: Pending,
    available: Available,
    polls: Arc<AtomicU64>,
    display: DisplayInfo,
}

/// The control end of a [`FakeCapture`]; kept by the test while the pipeline
/// takes the capture side.
pub struct FakeCaptureControl {
    pending: Pending,
    available: Available,
    polls: Arc<AtomicU64>,
    next_marker: AtomicU64,
    display: DisplayInfo,
}

impl FakeCapture {
    pub fn new(width: u16, height: u16) -> (Self, FakeCaptureControl) {
        let display = DisplayInfo {
            display_id: 0,
            width,
            height,
        };
        let shared = (
            Arc::new(Mutex::new(VecDeque::new())),
            Arc::new(Condvar::new()),
        );
        let polls = Arc::new(AtomicU64::new(0));
        let capture = Self {
            pending: Arc::clone(&shared.0),
            available: Arc::clone(&shared.1),
            polls: Arc::clone(&polls),
            display: display.clone(),
        };
        let control = FakeCaptureControl {
            pending: shared.0,
            available: shared.1,
            polls,
            next_marker: AtomicU64::new(0),
            display,
        };
        (capture, control)
    }
}

impl Capture for FakeCapture {
    fn display(&self) -> DisplayInfo {
        self.display.clone()
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        self.polls.fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now() + timeout;
        let mut queue = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(frame) = queue.pop_front() {
                return Ok(Some(frame));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let (guard, _) = self
                .available
                .wait_timeout(queue, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue = guard;
        }
    }
}

impl FakeCaptureControl {
    /// Push one frame with the next marker (counting up from 1) and the
    /// current monotonic timestamp.
    pub fn push_frame(&self) -> CapturedFrame {
        let marker = self.next_marker.fetch_add(1, Ordering::Relaxed) + 1;
        let frame = CapturedFrame {
            texture: VideoTexture::new(FakeFrame { marker }),
            capture_ns: monotonic_ns(),
            display: self.display.clone(),
        };
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(frame.clone_texture());
        self.available.notify_one();
        frame
    }

    /// How many times the capture side was polled.
    pub fn polls(&self) -> u64 {
        self.polls.load(Ordering::Relaxed)
    }
}

impl CapturedFrame {
    /// The fake pipeline stores frames in the pending queue while also handing
    /// the same frame to the caller; clone the type-erased handle for that.
    fn clone_texture(&self) -> CapturedFrame {
        CapturedFrame {
            texture: VideoTexture(Arc::clone(&self.texture.0)),
            capture_ns: self.capture_ns,
            display: self.display.clone(),
        }
    }
}

/// Fake [`Encoder`]: marker as little-endian `u64` plus zero padding. It
/// follows bitrate requests (`Ok(true)`) and rebuilds without error, so the
/// sender-pipeline tests exercise the controller paths that a real
/// cooperative encoder would take.
pub struct FakeEncoder {
    pub delay: Duration,
    pub frame_bytes: usize,
}

impl Encoder for FakeEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        // Sleep(0) yields on Windows. A zero-delay fake has no work to do.
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        let marker = frame
            .texture
            .downcast_ref::<FakeFrame>()
            .map_or(0, |payload| payload.marker);
        let bytes = marker.to_le_bytes();
        let mut data = vec![0u8; self.frame_bytes];
        let head = self.frame_bytes.min(bytes.len());
        data[..head].copy_from_slice(&bytes[..head]);
        Ok(EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            keyframe: force_keyframe,
            codec: Codec::H264,
            data,
            encode_done_ns: monotonic_ns(),
        })
    }

    fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) -> Result<bool, PlatformError> {
        Ok(true)
    }

    fn rebuild_at(&mut self, _bitrate_kbps: u32) -> Result<(), PlatformError> {
        Ok(())
    }
}

/// Fake [`Decoder`]: rebuilds the marker from the first 8 bytes.
pub struct FakeDecoder {
    pub delay: Duration,
}

impl Decoder for FakeDecoder {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        let mut bytes = [0u8; 8];
        let head = frame.data.len().min(bytes.len());
        bytes[..head].copy_from_slice(&frame.data[..head]);
        Ok(Some(VideoTexture::new(FakeFrame {
            marker: u64::from_le_bytes(bytes),
        })))
    }
}

/// Fake [`Presenter`]: records `(submit_ns, render_done_ns)` pairs after
/// `render_delay`; `take_rendered` yields the oldest pair.
#[derive(Default)]
pub struct FakePresenter {
    pub render_delay: Duration,
    rendered: Mutex<VecDeque<(u64, u64)>>,
}

impl Presenter for FakePresenter {
    fn present(&mut self, _texture: &VideoTexture) -> Result<u64, PlatformError> {
        let submitted = monotonic_ns();
        if !self.render_delay.is_zero() {
            std::thread::sleep(self.render_delay);
        }
        let rendered = monotonic_ns();
        self.rendered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back((submitted, rendered));
        Ok(submitted)
    }

    fn take_rendered(&mut self) -> Option<(u64, u64)> {
        self.rendered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
    }
}

/// The token `connected_pair` uses on both ends of its loopback session.
const PAIR_TOKEN: [u8; 32] = [42; 32];

fn pair_offer() -> VideoOffer {
    VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
        codec: Codec::H264,
        width: 1920,
        height: 1080,
    }
}

fn pair_caps() -> Capabilities {
    Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    }
}

/// 一条跑在回环上的完整会话：两个端点都绑 `127.0.0.1:0`、禁用中继（不触网）。
///
/// iroh 只在有任务轮询 `endpoint.accept()` 时推进入站握手，所以 accept 任务
/// 必须活到连接建立为止：这里先把它 spawn 出去，票据连上后再 await 会话。
/// 返回（被控端, 主控端）两条会话，供发送/接收管线的测试共用。
/// 主控端以 `permission` 请求控制权，被控端照单全收（granted == 请求值）。
/// 两端各宣告本构建的 [`our_features`]（与产品入口相同）。
pub async fn connected_pair_with_permission(
    permission: u8,
) -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    connected_pair_announcing(permission, our_features(), our_features()).await
}

/// [`connected_pair_with_permission`] 带两端手工指定的特性宣告。产品入口
/// （[`connected_pair_with_permission`]）宣告的是本构建的
/// [`our_features`]，所以"对端什么都不宣告"（旧构建）的会话只能在这里组：
/// 两端都传 0。
pub async fn connected_pair_announcing(
    permission: u8,
    controller_flags: u64,
    controlled_flags: u64,
) -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    let (remote, local, _) =
        connected_pair_announcing_with_endpoints(permission, controller_flags, controlled_flags)
            .await;
    (remote, local)
}

/// Like [`connected_pair_announcing`], also returning the two endpoint
/// handles so long-lived integration tests can explicitly close both after
/// draining their worker tasks and before dropping the test runtime.
pub async fn connected_pair_announcing_with_endpoints(
    permission: u8,
    controller_flags: u64,
    controlled_flags: u64,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    [iroh::Endpoint; 2],
) {
    let controlled = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        accept: true,
        ..Default::default()
    })
    .await
    .expect("testutil: binding the controlled endpoint");
    let controller = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    })
    .await
    .expect("testutil: binding the controller endpoint");

    let controlled_endpoint = controlled.endpoint.clone();
    let addr = controlled.addr.clone();
    let accept = tokio::spawn(async move {
        match accept_controller_within(
            &controlled,
            PAIR_TOKEN,
            pair_offer(),
            false,
            HANDSHAKE_TIMEOUT,
            controlled_flags,
        )
        .await
        {
            Ok(AcceptOutcome::Session(session)) => Arc::new(session),
            Ok(_) => panic!("testutil: the loopback controller was refused"),
            Err(err) => panic!("testutil: the loopback accept failed: {err}"),
        }
    });
    let ticket = new_ticket(addr, PAIR_TOKEN, TICKET_TTL).expect("testutil: creating the ticket");
    let session = connect_controller_within(
        &controller,
        &ticket,
        pair_caps(),
        permission,
        None,
        CONNECT_TIMEOUT,
        AUTHORIZE_WAIT,
        || {},
        controller_flags,
    )
    .await
    .expect("testutil: the loopback connect failed");
    let remote = accept
        .await
        .expect("testutil: the loopback accept task panicked");
    (
        remote,
        Arc::new(session),
        [controlled_endpoint, controller.endpoint],
    )
}

/// [`connected_pair_with_permission`] 以只读权限连接（原 `connected_pair` 的语义）。
pub async fn connected_pair() -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    connected_pair_with_permission(permission::VIEW).await
}

/// [`connected_pair_with_permission`] with each end's announced feature flags
/// chosen: the controller announces `controller_flags`, the controlled end
/// `controlled_flags`. The feature-gate tests need peers that announce (or
/// deliberately announce zero on) a given flag — the plain pairs always
/// announce [`our_features`](crate::protocol::our_features), which carries
/// both of this plan's optional bits now that their plans have turned them
/// on. A pure addition: it goes through
/// the foundation's `accept_controller_within` / `connect_controller_within`
/// and changes nothing about the existing pairs.
pub async fn connected_pair_with_permission_with_features(
    permission: u8,
    controller_flags: u64,
    controlled_flags: u64,
) -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    connected_pair_announcing(permission, controller_flags, controlled_flags).await
}

/// 一个只挂在损伤链路上的端点：不绑地址、不走中继、不查地址，包不进
/// socket。`NodeEndpoint.addr` 是拼出来的"端点 id + 链路地址"，票据靠它——
/// 只挂自定义传输的端点自己不报地址。拥塞控制用默认（CUBIC）。
#[cfg(feature = "testutil")]
pub async fn endpoint_on(
    network: &Arc<ImpairNetwork>,
    key: SecretKey,
    accept: bool,
) -> NodeEndpoint {
    endpoint_on_with(network, key, accept, CongestionControl::default()).await
}

/// [`endpoint_on`] 带拥塞控制的选择：损伤场景要在同一条链路上对比 CUBIC
/// 与 BBR3（探针的对比表），其余配置逐字节相同。
#[cfg(feature = "testutil")]
pub async fn endpoint_on_with(
    network: &Arc<ImpairNetwork>,
    key: SecretKey,
    accept: bool,
    cc: CongestionControl,
) -> NodeEndpoint {
    let transport = network
        .create_transport(key.public())
        .expect("testutil: the endpoint id is already on the link");
    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(key)
        .transport_config(
            transport_config(&EndpointConfig {
                cc,
                ..EndpointConfig::default()
            })
            .expect("testutil: 30 s is a valid idle timeout"),
        )
        .preset(ImpairPreset(transport))
        .clear_ip_transports()
        .clear_relay_transports()
        .clear_address_lookup();
    if accept {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    let endpoint = builder
        .bind()
        .await
        .expect("testutil: binding an endpoint on the link");
    let addr = link_address(&endpoint);
    NodeEndpoint { endpoint, addr }
}

/// 一条跑在进程内损伤链路上的完整会话，规则见
/// `transport::impair::Profile`。拥塞控制用默认（CUBIC）。返回（被控端,
/// 主控端, 链路）；链路留着是为了读它的统计、让它断流。
#[cfg(feature = "testutil")]
pub async fn connected_pair_on(
    profile: Profile,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    connected_pair_on_with(profile, CongestionControl::default()).await
}

/// [`connected_pair_on`] 带拥塞控制的选择：两端用同一个控制器，其余与
/// [`connected_pair_on`] 逐字节相同。主控端以 VIEW 请求（不需要授权的
/// 损伤链路用例的默认）；要真实授权的用例走
/// [`connected_pair_on_with_grant`]。
#[cfg(feature = "testutil")]
pub async fn connected_pair_on_with(
    profile: Profile,
    cc: CongestionControl,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    connected_pair_on_with_grant(profile, cc, permission::VIEW).await
}

/// [`connected_pair_on_with`] 带授权的选择：主控端以 `permission` 请求，
/// 被控端照单全收（granted == 请求值，与回环的
/// [`connected_pair_with_permission`] 同一约定），其余逐字节相同。文件等
/// 要真实授权的用例在它上面测：`FileEngineConfig.granted_control` 由用例
/// 镜像会话的真实授予，与产品的推导
/// （`cfg.granted_control = granted == CONTROL`）一致，而不是把 VIEW 会话
/// 强行开门。
#[cfg(feature = "testutil")]
pub async fn connected_pair_on_with_grant(
    profile: Profile,
    cc: CongestionControl,
    permission: u8,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    let network = ImpairNetwork::new(profile);
    network.start();
    let controlled = endpoint_on_with(&network, SecretKey::from([1u8; 32]), true, cc).await;
    let controller = endpoint_on_with(&network, SecretKey::from([2u8; 32]), false, cc).await;
    let addr = controlled.addr.clone();
    let accept = tokio::spawn(async move {
        match accept_controller(&controlled, PAIR_TOKEN, pair_offer(), false).await {
            Ok(AcceptOutcome::Session(session)) => Arc::new(session),
            Ok(_) => panic!("testutil: the controller on the link was refused"),
            Err(err) => panic!("testutil: the accept on the link failed: {err}"),
        }
    });
    let ticket = new_ticket(addr, PAIR_TOKEN, TICKET_TTL).expect("testutil: creating the ticket");
    let session = connect_controller(&controller, &ticket, pair_caps(), permission, None)
        .await
        .expect("testutil: the connect on the link failed");
    let remote = accept
        .await
        .expect("testutil: the accept task on the link panicked");
    (remote, Arc::new(session), network)
}

/// [`connected_pair_on_with`] with each end's announced feature flags chosen:
/// the controller announces `controller_flags`, the controlled end
/// `controlled_flags`. Otherwise byte-identical to
/// [`connected_pair_on_with`] — and, like
/// [`connected_pair_with_permission_with_features`], a pure addition over the
/// foundation's `accept_controller_within` / `connect_controller_within`.
#[cfg(feature = "testutil")]
pub async fn connected_pair_on_with_features(
    profile: Profile,
    cc: CongestionControl,
    controller_flags: u64,
    controlled_flags: u64,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    let network = ImpairNetwork::new(profile);
    network.start();
    let controlled = endpoint_on_with(&network, SecretKey::from([1u8; 32]), true, cc).await;
    let controller = endpoint_on_with(&network, SecretKey::from([2u8; 32]), false, cc).await;
    let addr = controlled.addr.clone();
    let accept = tokio::spawn(async move {
        match accept_controller_within(
            &controlled,
            PAIR_TOKEN,
            pair_offer(),
            false,
            HANDSHAKE_TIMEOUT,
            controlled_flags,
        )
        .await
        {
            Ok(AcceptOutcome::Session(session)) => Arc::new(session),
            Ok(_) => panic!("testutil: the controller on the link was refused"),
            Err(err) => panic!("testutil: the accept on the link failed: {err}"),
        }
    });
    let ticket = new_ticket(addr, PAIR_TOKEN, TICKET_TTL).expect("testutil: creating the ticket");
    let session = connect_controller_within(
        &controller,
        &ticket,
        pair_caps(),
        permission::VIEW,
        None,
        CONNECT_TIMEOUT,
        AUTHORIZE_WAIT,
        || {},
        controller_flags,
    )
    .await
    .expect("testutil: the connect on the link failed");
    let remote = accept
        .await
        .expect("testutil: the accept task on the link panicked");
    (remote, Arc::new(session), network)
}

/// 连发 20 个 Ping（间隔 20ms）再等 50ms，让时钟同步（最近 8 个样本的中位数）
/// 在半秒内建立起来，而不是靠睡等后台每秒一次的 Ping。
pub async fn settle_clock(session: &ControllerSession) {
    for _ in 0..20 {
        let _ = session
            .send_control(ControlMessage::Ping { t1: monotonic_ns() })
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// Fake [`InputInjector`]: records every injected event so tests can assert
/// on them. Sharing is the fake's own business — the record sits behind a
/// mutex and the failure switch behind an atomic, so the input loop can hold
/// the injector as `Box<dyn InputInjector>` around an `Arc` while the test
/// keeps reading the same record through its own `Arc` handle.
#[derive(Default)]
pub struct FakeInjector {
    record: Mutex<Vec<InputKind>>,
    fail: AtomicBool,
}

impl FakeInjector {
    pub fn new() -> Self {
        Self {
            record: Mutex::new(Vec::new()),
            fail: AtomicBool::new(false),
        }
    }

    /// Everything injected so far, in injection order.
    pub fn events(&self) -> Vec<InputKind> {
        self.record
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// From now on every `inject` fails (recording nothing) and every
    /// `release_all` records first, then fails — mirroring a machine whose
    /// `SendInput` is being blocked.
    pub fn fail_everything(&self) {
        self.fail.store(true, Ordering::Relaxed);
    }

    fn failing(&self) -> bool {
        self.fail.load(Ordering::Relaxed)
    }

    fn inject_inner(&self, event: &InputKind) -> Result<(), PlatformError> {
        if self.failing() {
            return Err(PlatformError::Other(
                "the fake injector fails everything".into(),
            ));
        }
        self.record
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event.clone());
        Ok(())
    }

    fn release_all_inner(&self) -> Result<(), PlatformError> {
        let failing = self.failing();
        self.record
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(InputKind::ReleaseAll);
        if failing {
            return Err(PlatformError::Other(
                "the fake injector fails everything".into(),
            ));
        }
        Ok(())
    }
}

impl InputInjector for FakeInjector {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        self.inject_inner(event)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        self.release_all_inner()
    }
}

/// Lets `start_fake_input` hand `run_input` a `Box<dyn InputInjector>` built
/// from the same `Arc` the test holds; the trait methods forward to the
/// inherent `&self` bodies above. Deliberately only for `Arc<FakeInjector>`:
/// a generic `impl<T> InputInjector for Arc<T>` would need shared mutability
/// an `Arc` cannot provide.
impl InputInjector for Arc<FakeInjector> {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        (**self).inject_inner(event)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        (**self).release_all_inner()
    }
}

/// `start_fake_input` 返回的输入通道任务；结果就是 [`run_input`] 的返回值。
pub type InputRun = tokio::task::JoinHandle<Result<InputStats, InputError>>;

/// 取来会话的输入流，用假注入器跑 [`run_input`]，返回（注入器, 任务）。
/// 输入流取不到（连接先结束，或先来的是别的流）就在任务里 panic。
pub fn start_fake_input(session: &Arc<ControlledSession>) -> (Arc<FakeInjector>, InputRun) {
    let injector = Arc::new(FakeInjector::new());
    let session = Arc::clone(session);
    let shared = Arc::clone(&injector);
    let task = tokio::spawn(async move {
        let recv = match session.next_incoming().await {
            Ok(Some(Incoming::Input(recv))) => recv,
            Ok(Some(_)) => panic!("testutil: the session's first stream was not the input stream"),
            Ok(None) => panic!("testutil: no input stream arrived before the connection ended"),
            Err(e) => panic!("testutil: waiting for the input stream failed: {e}"),
        };
        // Box 出来的 Arc<FakeInjector> 走上面的转发实现；测试手里那个
        // Arc<FakeInjector> 仍能读同一条记录。
        run_input(session, recv, Box::new(shared)).await
    });
    (injector, task)
}

/// 等注入器的记录达到 `count` 条：每 5 ms 看一次，最多 2 秒，到时不够就带
/// 两条数 panic。
pub async fn wait_events(injector: &FakeInjector, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let have = injector.events().len();
        if have >= count {
            return;
        }
        if Instant::now() >= deadline {
            panic!("wait_events: only {have} of {count} events arrived within 2s");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 一把 `Mutex` 后面的文字、序列号、写入次数和一次性的读失败开关：测试和
/// 同步任务各拿一个句柄看同一份剪贴板。`new`、[`user_copies`](Self::user_copies)
/// 和 [`Clipboard::set_text`] 写的都是同一个文字格；`set_text` 和真实剪贴板
/// 一样推进序列号，同步任务靠这一点认出自己刚写进去的内容，不再发回去。
///
/// 注意空文字的语义：这里存的是 `Some("")`，而真实剪贴板的
/// [`Clipboard::text`] 对空串回 `Ok(None)`——断言“剪贴板是空的”时两边
/// 不能照搬。
pub struct FakeClipboard {
    state: Mutex<FakeClipboardState>,
}

struct FakeClipboardState {
    content: Option<ClipboardContent>,
    sequence: u64,
    set_count: u64,
    fail_next_read: bool,
    fail_reads: bool,
    fail_sequence: bool,
}

impl FakeClipboard {
    pub fn new(text: Option<&str>) -> Self {
        Self {
            state: Mutex::new(FakeClipboardState {
                content: text.map(|s| ClipboardContent::Text(s.to_string())),
                sequence: 0,
                set_count: 0,
                fail_next_read: false,
                fail_reads: false,
                fail_sequence: false,
            }),
        }
    }

    /// 模拟用户复制：写入文字并把序列号加一。不是 `set_text`，不计入
    /// [`set_count`](Self::set_count)。
    pub fn user_copies(&self, text: &str) {
        let mut state = self.lock();
        state.content = Some(ClipboardContent::Text(text.to_string()));
        state.sequence += 1;
    }

    /// 模拟用户复制图片（PNG 字节 + 尺寸），序列号加一，不计入 `set_count`。
    pub fn user_copies_image(&self, width: u32, height: u32, png: Vec<u8>) {
        let mut state = self.lock();
        state.content = Some(ClipboardContent::Image(ClipboardImage {
            width,
            height,
            png,
        }));
        state.sequence += 1;
    }

    /// 模拟用户复制文件列表，序列号加一，不计入 `set_count`。
    pub fn user_copies_files(&self, paths: Vec<PathBuf>) {
        let mut state = self.lock();
        state.content = Some(ClipboardContent::Files(paths));
        state.sequence += 1;
    }

    /// 当前文字；读失败开关对它无效——那是 [`Clipboard::text`] 的路径。
    pub fn text(&self) -> Option<String> {
        match &self.lock().content {
            Some(ClipboardContent::Text(s)) => Some(s.clone()),
            _ => None,
        }
    }

    /// 当前图片（不受读失败开关影响）。
    pub fn image(&self) -> Option<ClipboardImage> {
        match &self.lock().content {
            Some(ClipboardContent::Image(img)) => Some(img.clone()),
            _ => None,
        }
    }

    /// 当前文件列表（不受读失败开关影响）。
    pub fn files(&self) -> Option<Vec<PathBuf>> {
        match &self.lock().content {
            Some(ClipboardContent::Files(paths)) => Some(paths.clone()),
            _ => None,
        }
    }

    /// 当前完整剪贴板内容（不受读失败开关影响）。
    pub fn content(&self) -> Option<ClipboardContent> {
        self.lock().content.clone()
    }

    /// `set_text` / `set_image` / `set_files` 被调用的总次数。
    pub fn set_count(&self) -> u64 {
        self.lock().set_count
    }

    /// 让下一次 [`Clipboard::text`] / [`Clipboard::read_content`] 读取失败一次：
    /// 剪贴板被别的程序占着的那一轮。`sequence` 和 `set_*` 不受影响。
    pub fn fail_next_read(&self) {
        self.lock().fail_next_read = true;
    }

    /// 让每一次读取都失败：剪贴板被别的程序一直占着的那种情况。
    pub fn fail_all_reads(&self) {
        self.lock().fail_reads = true;
    }

    /// 让每一次 [`Clipboard::sequence`] 读取都失败：启动基线读不到的那种
    /// 平台。`text`、`set_*` 和内部序列号不受影响。
    pub fn fail_all_sequence_reads(&self) {
        self.lock().fail_sequence = true;
    }

    /// 让被 [`fail_all_reads`](Self::fail_all_reads) 和
    /// [`fail_all_sequence_reads`](Self::fail_all_sequence_reads) 拦住的读取
    /// 全部恢复成功。
    pub fn let_reads_succeed_again(&self) {
        let mut state = self.lock();
        state.fail_reads = false;
        state.fail_sequence = false;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeClipboardState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Clipboard for FakeClipboard {
    fn sequence(&self) -> Result<u64, PlatformError> {
        let state = self.lock();
        if state.fail_sequence {
            return Err(PlatformError::Other(
                "the fake clipboard's sequence read fails".into(),
            ));
        }
        Ok(state.sequence)
    }

    fn text(&self) -> Result<Option<String>, PlatformError> {
        let mut state = self.lock();
        if state.fail_next_read {
            state.fail_next_read = false;
            return Err(PlatformError::Other(
                "the fake clipboard's next read fails".into(),
            ));
        }
        if state.fail_reads {
            return Err(PlatformError::Other(
                "the fake clipboard's reads all fail".into(),
            ));
        }
        Ok(match &state.content {
            Some(ClipboardContent::Text(s)) => Some(s.clone()),
            _ => None,
        })
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.content = Some(ClipboardContent::Text(text.to_string()));
        state.sequence += 1;
        state.set_count += 1;
        Ok(())
    }

    fn read_content(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        let mut state = self.lock();
        if state.fail_next_read {
            state.fail_next_read = false;
            return Err(PlatformError::Other(
                "the fake clipboard's next read fails".into(),
            ));
        }
        if state.fail_reads {
            return Err(PlatformError::Other(
                "the fake clipboard's reads all fail".into(),
            ));
        }
        Ok(state.content.clone())
    }

    fn set_image(&self, image: &ClipboardImage) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.content = Some(ClipboardContent::Image(image.clone()));
        state.sequence += 1;
        state.set_count += 1;
        Ok(())
    }

    fn set_files(&self, paths: &[PathBuf]) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.content = Some(ClipboardContent::Files(paths.to_vec()));
        state.sequence += 1;
        state.set_count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fake_encoder_follows_bitrate_requests_and_rebuilds() {
        let mut enc = FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 64,
        };
        assert!(
            enc.set_bitrate_kbps(2000).unwrap(),
            "the fake encoder must follow bitrate requests"
        );
        enc.rebuild_at(2000).unwrap();
    }
}
