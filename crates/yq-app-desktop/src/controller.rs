//! 主控端运行逻辑：解析票据 → 连接 → 解码显示，浮层每 200 ms 刷新。
//!
//! `--no-pin` 时完全不碰公钥记录（冒烟测试依赖这一点）；`--exit-after-first-frame`
//! 在第一帧确认渲染后打印 `FIRST_FRAME <毫秒>` 并以 0 退出。
//!
//! 线程与等待纪律与被控端一致（见 [`crate::controlled`]）：界面线程托管共用
//! [`crate::controlled::UiHost`]；接收管线由一个专属任务持有——`join(self)`
//! 按值拿走句柄，`stop()` 无法与竞争中的 join 并发，见 [`drive_receiver`]。

use std::io::Write as _;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::wgpu_30::wgpu;
use tokio::sync::oneshot;
use tokio::sync::watch;
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, ReceiverSnapshot, run_receiver};
use yq_core::pin::PinStore;
use yq_core::protocol::{Capabilities, Codec};
use yq_core::ticket::Ticket;
use yq_core::transport::RelayOpt;
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::controller::{ConnectError, connect_controller};
use yq_core::transport::endpoint::{EndpointConfig, build_endpoint};

use yq_platform_windows::gpu::pick_render_gpu;
use yq_platform_windows::media::controller_decoder;
use yq_platform_windows::present::{SlintPresenter, VideoBridge};
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, VideoView};

use crate::controlled::{NoCleanup, UiHost, lock_shared, with_ui_teardown};
use crate::ui::StreamWindowHandle;
use crate::{AppError, ControllerOpts};

/// 等界面线程起好、等句柄交回的上界（与被控端一致）。
const UI_START_TIMEOUT: Duration = Duration::from_secs(15);
const UI_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);
/// 收尾等待的上界（界面线程、接收管线）。
const TEARDOWN_BOUND: Duration = Duration::from_secs(3);
/// 连接失败后窗口停留的时间，让用户读完状态。
const ERROR_WINDOW_STAY: Duration = Duration::from_secs(3);
/// 浮层刷新间隔。
const STATS_INTERVAL: Duration = Duration::from_millis(200);

/// 界面线程交回所有者的东西：窗口句柄、Slint 渲染所用的 wgpu 设备/队列
/// （presenter 必须建在同一个设备上）、以及必须在界面线程上创建的 [`VideoView`]。
struct UiHandoff {
    window: StreamWindowHandle,
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: Box<dyn VideoBridge>,
}

/// 主控端的中继模式跟着票据走：票据带中继地址就从默认（公共中继）端点拨号；
/// 不带就从禁用中继的端点拨号——被控端 `--relay disabled` 时主控端不触网。
pub fn relay_mode_for(ticket: &Ticket) -> RelayOpt {
    if ticket.addr.relay_urls().next().is_some() {
        RelayOpt::Default
    } else {
        RelayOpt::Disabled
    }
}

/// 主控端入口：解票据、备好 pin、起界面、建运行时、跑主流程。
pub fn run(opts: ControllerOpts) -> Result<(), AppError> {
    // 1. 票据解析错误走 AppError::Connect(Ticket(..))。
    let ticket = Ticket::decode_from_string(&opts.ticket)
        .map_err(|e| AppError::Connect(ConnectError::Ticket(e)))?;
    // 2. pin 标签 = 节点公钥的 JSON 字符串形式（pin 文件里的形式）。
    let label = serde_json::to_string(&ticket.addr.id)
        .map_err(|e| AppError::Startup(format!("序列化节点公钥：{e}")))?;
    let pin_store = if opts.no_pin {
        None
    } else {
        let dir =
            crate::paths::data_dir().map_err(|e| AppError::Startup(format!("数据目录：{e}")))?;
        Some(PinStore::open(&dir).map_err(|e| AppError::Connect(ConnectError::Pin(e)))?)
    };
    let pins = pin_store.as_ref().map(|store| (store, label.as_str()));

    // 4. 窗口先行：渲染 GPU → 界面线程（窗口、VideoView、设备/队列都在线程上建）。
    let gpu = pick_render_gpu()?;
    let (ui_tx, ui_rx) = std::sync::mpsc::channel::<UiHandoff>();
    let host = UiHost::spawn(
        &gpu,
        move |globals: &UiGlobals| build_ui(globals, ui_tx),
        UI_START_TIMEOUT,
    )
    .map_err(|e| AppError::Startup(format!("界面线程：{e}")))?;
    let handoff = ui_rx
        .recv_timeout(UI_HANDOFF_TIMEOUT)
        .map_err(|_| AppError::Startup("界面线程没有交回窗口句柄".into()))?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::Startup(format!("tokio 运行时：{e}")))?;
    // 每条退出路径都以“请求界面退出并限时确认”收尾（with_ui_teardown）。
    runtime.block_on(with_ui_teardown(
        &host,
        TEARDOWN_BOUND,
        flow(opts, ticket, pins, &host, handoff),
    ))
}

/// 主流程：建端点 → 连接 → 解码器和 presenter → 接收管线 → 等离开条件。
async fn flow(
    opts: ControllerOpts,
    ticket: Ticket,
    pins: Option<(&PinStore, &str)>,
    host: &UiHost,
    handoff: UiHandoff,
) -> Result<(), AppError> {
    let UiHandoff {
        window,
        device,
        queue,
        view,
    } = handoff;
    // 3. 中继模式跟着票据走；这一侧不接受入站连接。
    let node = build_endpoint(&EndpointConfig {
        relay: relay_mode_for(&ticket),
        bind: None,
        accept: false,
    })
    .await
    .map_err(|e| AppError::Startup(format!("建立端点：{e}")))?;

    // 5. t0 紧贴 connect_controller——FIRST_FRAME 的起点与基准的 first_frame_ms 一致。
    let t0 = monotonic_ns();
    let capabilities = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    let session = match connect_controller(&node, &ticket, capabilities, 0, pins).await {
        Ok(session) => session,
        // 连接失败：状态行给用户看（IdentityChanged 会写出两个公钥，Busy 亦然），
        // 窗口留 3 s，然后带错误退出。
        Err(error) => {
            window.set_status(error.to_string());
            tracing::warn!(error = %error, "连接被控端失败");
            tokio::time::sleep(ERROR_WINDOW_STAY).await;
            return Err(AppError::Connect(error));
        }
    };
    let session = Arc::new(session);

    // 6. 按协商出的编码尺寸调整窗口，建解码器和 presenter，启动接收管线。
    let welcome = session.welcome();
    let (width, height) = (welcome.width, welcome.height);
    window.set_physical_size(width as u32, height as u32);
    let (decode_gpu, decoder) = controller_decoder(welcome.codec, width, height)?;
    let presenter = SlintPresenter::new(
        &decode_gpu,
        device,
        queue,
        width as u32,
        height as u32,
        view,
    )
    .map_err(AppError::from)?;
    let receiver = run_receiver(
        Arc::clone(&session),
        decoder,
        presenter,
        ReceiverConfig::default(),
    )
    .map_err(|e| AppError::Startup(format!("接收管线：{e}")))?;
    window.set_status("已连接，等待第一帧…".into());

    // 7/8. 驱动接收管线直到离开；join 的结果在这里决定退出码。
    let mut gone = host.gone();
    let end = drive_receiver(
        &session,
        receiver,
        &window,
        &mut gone,
        t0,
        opts.exit_after_first_frame,
    )
    .await;

    // 收尾：`ControllerSession` 没有 close()——关掉本端端点（连带关掉与被控
    // 端的连接），被控端会看到连接结束并走它自己的收尾。
    node.endpoint.close().await;
    match end {
        ReceiverEnd::FirstFrame(past_ms) => {
            // 协议行只走标准输出，立刻刷新（冒烟测试在读它）。
            println!("FIRST_FRAME {past_ms:.3}");
            let _ = std::io::stdout().flush();
            Ok(())
        }
        ReceiverEnd::UiGone => Ok(()),
        ReceiverEnd::ConnectionEnded => {
            window.set_status("连接已断开".into());
            Ok(())
        }
        ReceiverEnd::Failed(reason) => Err(AppError::Stream(reason)),
    }
}

/// 接收管线的四种结束方式。
enum ReceiverEnd {
    /// 首帧已确认渲染，参数是 `(render_done_ns - t0) / 1e6`。
    FirstFrame(f64),
    /// 窗口被关（界面线程退出）。
    UiGone,
    /// 连接结束、管线干净收场。
    ConnectionEnded,
    /// 管线自己放弃：非 0 退出（`AppError::Stream`）。
    Failed(String),
}

/// 驱动接收管线：统计浮层每 200 ms 刷新；等“界面关闭 / 会话断开 / 首帧 /
/// 管线结束”里最早的一件。收尾时请求管线停下并限时等待 join 完成。
///
/// 所有权说明：[`ReceiverHandle::join`] 按值拿走句柄，`stop(&self)` 无法与
/// 一次正在竞争中的 join 并发存在——所以句柄放进共享单元格，由一个专属任务
/// 独占取用：它竞争“管线自然结束”（对端断开、管线自己放弃）与“外部停机
/// 请求”；前者直接 join，后者先 `stop()` 再有界 join（与收尾顺序一致）。
async fn drive_receiver(
    session: &Arc<ControllerSession>,
    receiver: ReceiverHandle,
    window: &StreamWindowHandle,
    gone: &mut watch::Receiver<bool>,
    t0: u64,
    exit_after_first_frame: bool,
) -> ReceiverEnd {
    // 快照和 first_frame 是 watch，先克隆出来给本函数用；句柄本体交给管线任务。
    let mut snapshot = receiver.snapshot.clone();
    let mut first = receiver.first_frame.clone();
    let receiver = Arc::new(Mutex::new(Some(receiver)));
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let (ended_tx, mut ended_rx) = oneshot::channel::<Result<(), String>>();
    tokio::spawn(async move {
        let result = tokio::select! {
            // 变更或发送端消失（本函数已放弃）都按停机处理。
            _ = stop_rx.changed() => {
                // 锁卫先落回局部变量：不能横跨 await（MutexGuard 不是 Send）。
                let taken = lock_shared(&receiver).take();
                if let Some(receiver) = taken {
                    receiver.stop();
                    match tokio::time::timeout(TEARDOWN_BOUND, receiver.join()).await {
                        Ok(result) => result,
                        Err(_) => Err("接收管线没有在 3 s 内停下".into()),
                    }
                } else {
                    // 另一个分支已经取走句柄去 join 了；等它交回结果。
                    Err("接收管线句柄已被 join 分支取走".into())
                }
            }
            result = join_when_present(&receiver) => result,
        };
        let _ = ended_tx.send(result);
    });

    let mut stats_ticker = tokio::time::interval(STATS_INTERVAL);
    // 首帧可能在循环开始前就已确认过：watch 的 changed() 只报之后的变化，先查一次。
    if exit_after_first_frame && let Some(past_ms) = first_frame_ms(&mut first, t0) {
        request_stop(&stop_tx);
        let _ = wait_ended(&mut ended_rx).await;
        return ReceiverEnd::FirstFrame(past_ms);
    }

    enum Leaving {
        FirstFrame(f64),
        UiGone,
        ConnectionClosed,
        Ended(Result<(), String>),
    }
    let leaving = loop {
        tokio::select! {
            _ = gone.changed() => break Leaving::UiGone,
            _ = session.wait_closed() => break Leaving::ConnectionClosed,
            // oneshot 对 &mut 实现 Future：select 打断后仍可再次等待。
            result = &mut ended_rx => break Leaving::Ended(
                result.unwrap_or_else(|_| Err("接收管线任务消失".into())),
            ),
            _ = stats_ticker.tick() => {
                let snap = snapshot.borrow_and_update().clone();
                window.set_stats(format_stats(&snap));
            }
            // watch API 等首帧，不轮询；只在冒烟模式下参与竞争。
            _ = first.changed(), if exit_after_first_frame => {
                if let Some(past_ms) = first_frame_ms(&mut first, t0) {
                    break Leaving::FirstFrame(past_ms);
                }
            }
        }
    };

    // 收尾：除“管线自己已结束”外，都请求停机（幂等）并限时等 join 的结果。
    let join_result = match &leaving {
        Leaving::Ended(result) => result.clone(),
        _ => {
            request_stop(&stop_tx);
            wait_ended(&mut ended_rx).await
        }
    };
    match leaving {
        Leaving::Ended(Err(reason)) => ReceiverEnd::Failed(reason),
        Leaving::UiGone => ReceiverEnd::UiGone,
        Leaving::FirstFrame(past_ms) => ReceiverEnd::FirstFrame(past_ms),
        Leaving::ConnectionClosed | Leaving::Ended(Ok(())) => match join_result {
            Ok(()) => ReceiverEnd::ConnectionEnded,
            Err(reason) => ReceiverEnd::Failed(reason),
        },
    }
}

/// 请求接收管线停机（幂等；看护任务消失时静默）。
fn request_stop(stop_tx: &watch::Sender<bool>) {
    let _ = stop_tx.send(true);
}

/// 限时等待管线任务的 join 结果；超时只记日志，返回一个说明性 Err。
async fn wait_ended(ended_rx: &mut oneshot::Receiver<Result<(), String>>) -> Result<(), String> {
    match tokio::time::timeout(TEARDOWN_BOUND, ended_rx).await {
        Ok(Ok(result)) => {
            if let Err(reason) = &result {
                tracing::warn!(reason = %reason, "接收管线以错误结束");
            }
            result
        }
        Ok(Err(_)) => {
            tracing::warn!("接收管线任务消失，无法确认 join 结果");
            Err("接收管线任务消失".into())
        }
        Err(_) => {
            tracing::warn!("接收管线没有在 {} s 内停下", TEARDOWN_BOUND.as_secs());
            Err(format!(
                "接收管线没有在 {} s 内停下",
                TEARDOWN_BOUND.as_secs()
            ))
        }
    }
}

/// 竞争“管线自然结束”：单元格里有句柄就取走并 join（对端断开或管线放弃后
/// join 很快返回）；没有就稍后再看。这里轮询的是句柄的有无（10 Hz），不是
/// 任何业务状态；首帧走的是 watch。
async fn join_when_present(receiver: &Mutex<Option<ReceiverHandle>>) -> Result<(), String> {
    loop {
        let taken = lock_shared(receiver).take();
        if let Some(receiver) = taken {
            return receiver.join().await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// 读 first_frame 并换算成毫秒；还没有首帧时返回 None。
fn first_frame_ms(first: &mut tokio::sync::watch::Receiver<Option<u64>>, t0: u64) -> Option<f64> {
    let render_done_ns = (*first.borrow_and_update())?;
    // 单调时钟上首帧不会早于 t0；防御性饱和减法避免意外回绕。
    Some((render_done_ns.saturating_sub(t0) as f64) / 1e6)
}

/// 浮层文本：`{fps} fps  g2g {ms} ms  seq {last}`，等待关键帧时加提示。
/// g2g 在时钟估计建立之前不存在，用“—”占位。
fn format_stats(snapshot: &ReceiverSnapshot) -> String {
    let mut text = match snapshot.glass_to_glass_p50_ns {
        Some(ns) => format!(
            "{:.0} fps  g2g {:.1} ms  seq {}",
            snapshot.fps,
            ns as f64 / 1e6,
            snapshot.last_seq
        ),
        None => format!(
            "{:.0} fps  g2g — ms  seq {}",
            snapshot.fps, snapshot.last_seq
        ),
    };
    if snapshot.awaiting_keyframe {
        text.push_str("  等待关键帧…");
    }
    text
}

/// 界面线程上建串流窗口：640×360、“连接中…”、显示，然后在窗口上创建
/// [`VideoView`]（渲染通知每窗口只能注册一次，`slint::Window` 只在界面线程
/// 有效），把设备/队列克隆和视图一起交回所有者线程。
fn build_ui(
    globals: &UiGlobals,
    ui_tx: std::sync::mpsc::Sender<UiHandoff>,
) -> Result<Box<dyn UiHandle>, String> {
    let window = StreamWindowHandle::new().map_err(|e| format!("创建串流窗口失败：{e}"))?;
    window.set_physical_size(640, 360);
    window.set_status("连接中…".into());
    window
        .show()
        .map_err(|e| format!("显示串流窗口失败：{e}"))?;

    let weak = window.component();
    let show_frame = move |img: slint::Image| {
        if let Some(ui) = weak.upgrade() {
            ui.set_frame(img);
            ui.window().request_redraw();
        }
    };
    let weak = window.component();
    let set_stats = move |text: String| {
        if let Some(ui) = weak.upgrade() {
            ui.set_stats(text.into());
        }
    };
    let component = window
        .component()
        .upgrade()
        .ok_or_else(|| "串流窗口组件已被丢弃".to_string())?;
    let view = VideoView::new(component.window(), show_frame, set_stats);

    let _ = ui_tx.send(UiHandoff {
        window,
        device: globals.device.clone(),
        queue: globals.queue.clone(),
        view: Box::new(view),
    });
    Ok(Box::new(NoCleanup))
}
