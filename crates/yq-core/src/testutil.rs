//! Pure-Rust fake platform used by the sender and receiver pipeline tests.
//!
//! Compiled only under `cfg(any(test, feature = "testutil"))`; integration
//! tests reach it through the crate's own `testutil` dev-dependency.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::clock::monotonic_ns;
use crate::input::{InputError, InputStats, run_input};
use crate::platform::{
    Capture, CapturedFrame, Clipboard, CodedFrame, Decoder, EncodedBytes, Encoder, InputInjector,
    PlatformError, Presenter, VideoTexture,
};
use crate::protocol::{Capabilities, Codec, ControlMessage, DisplayInfo, InputKind, permission};
use crate::ticket::{TICKET_TTL, new_ticket};
use crate::transport::Incoming;
use crate::transport::controlled::{
    AcceptOutcome, ControlledSession, VideoOffer, accept_controller,
};
use crate::transport::controller::{ControllerSession, connect_controller};
use crate::transport::{EndpointConfig, build_endpoint};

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

/// Fake [`Encoder`]: marker as little-endian `u64` plus zero padding.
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
        std::thread::sleep(self.delay);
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
}

/// Fake [`Decoder`]: rebuilds the marker from the first 8 bytes.
pub struct FakeDecoder {
    pub delay: Duration,
}

impl Decoder for FakeDecoder {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        std::thread::sleep(self.delay);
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
        std::thread::sleep(self.render_delay);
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
pub async fn connected_pair_with_permission(
    permission: u8,
) -> (Arc<ControlledSession>, Arc<ControllerSession>) {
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

    let addr = controlled.addr.clone();
    let accept = tokio::spawn(async move {
        match accept_controller(&controlled, PAIR_TOKEN, pair_offer(), false).await {
            Ok(AcceptOutcome::Session(session)) => Arc::new(session),
            Ok(_) => panic!("testutil: the loopback controller was refused"),
            Err(err) => panic!("testutil: the loopback accept failed: {err}"),
        }
    });
    let ticket = new_ticket(addr, PAIR_TOKEN, TICKET_TTL).expect("testutil: creating the ticket");
    let session = connect_controller(&controller, &ticket, pair_caps(), permission, None)
        .await
        .expect("testutil: the loopback connect failed");
    let remote = accept
        .await
        .expect("testutil: the loopback accept task panicked");
    (remote, Arc::new(session))
}

/// [`connected_pair_with_permission`] 以只读权限连接（原 `connected_pair` 的语义）。
pub async fn connected_pair() -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    connected_pair_with_permission(permission::VIEW).await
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

/// 文字、序列号、写入次数和一次性的读失败开关，都在一把 `Mutex` 后面：测试
/// 和同步任务各拿一个句柄看同一份状态。`set_text` 和真实剪贴板一样推进序
/// 列号，同步任务靠这一点认出自己刚写进去的内容，不再发回去。
///
/// 两个文字格子各有用途：[`user_copies`](Self::user_copies) 模拟的用户复制
/// 是本机之外的动作，文字放进 [`Clipboard::text`]（剪贴板读者）读的那一格；
/// [`text`](Self::text) 报告的则是 `new` 和 [`Clipboard::set_text`]（对端发
/// 来、由同步任务写入）放进剪贴板的内容，测试用它盯住"对端的文字落进了本
/// 机剪贴板"。
pub struct FakeClipboard {
    state: Mutex<FakeClipboardState>,
}

struct FakeClipboardState {
    text: Option<String>,
    user_text: Option<String>,
    sequence: u64,
    set_count: u64,
    fail_next_read: bool,
}

impl FakeClipboard {
    pub fn new(text: Option<&str>) -> Self {
        Self {
            state: Mutex::new(FakeClipboardState {
                text: text.map(str::to_string),
                user_text: None,
                sequence: 0,
                set_count: 0,
                fail_next_read: false,
            }),
        }
    }

    /// 模拟用户复制：序列号加一，文字放进 [`Clipboard::text`] 读的那一格
    /// （已在那里的用户复制被顶掉）。不是 `set_text`，不计入
    /// [`set_count`](Self::set_count)。
    pub fn user_copies(&self, text: &str) {
        let mut state = self.lock();
        state.user_text = Some(text.to_string());
        state.sequence += 1;
    }

    /// `new` 和 [`Clipboard::set_text`] 放进剪贴板的文字；用户复制对它不可
    /// 见，读失败开关也只管 [`Clipboard::text`] 的路径。
    pub fn text(&self) -> Option<String> {
        self.lock().text.clone()
    }

    /// [`Clipboard::set_text`] 被调用的次数。
    pub fn set_count(&self) -> u64 {
        self.lock().set_count
    }

    /// 让下一次 [`Clipboard::text`] 读取失败一次：剪贴板被别的程序占着的
    /// 那一轮。`sequence` 和 `set_text` 不受影响。
    pub fn fail_next_read(&self) {
        self.lock().fail_next_read = true;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeClipboardState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Clipboard for FakeClipboard {
    fn sequence(&self) -> Result<u64, PlatformError> {
        Ok(self.lock().sequence)
    }

    fn text(&self) -> Result<Option<String>, PlatformError> {
        let mut state = self.lock();
        if state.fail_next_read {
            state.fail_next_read = false;
            return Err(PlatformError::Other(
                "the fake clipboard's next read fails".into(),
            ));
        }
        // 用户复制优先：读者看到的是最近一次放到剪贴板上的内容。
        Ok(state.user_text.clone().or_else(|| state.text.clone()))
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.text = Some(text.to_string());
        state.sequence += 1;
        state.set_count += 1;
        Ok(())
    }
}
