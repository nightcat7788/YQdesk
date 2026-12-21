//! The `_controlled` child role: publishes a connection ticket, waits for
//! the controller, and runs the real sender pipeline (capture → encode →
//! wire) for `--seconds`. Logs go to stderr only; the role is spawned by
//! `stream` / `first-frame` and never writes a report file.
//!
//! Per run: the ticket file is deleted first (a stale file would let the
//! next controller connect with the previous token and waste the run), a
//! fresh token/ticket is published (`.tmp` first, then renamed), the
//! controlled media (GPU pick + DXGI capture + encoder MFT) starts
//! building on a blocking task **before** the accept loop — so the build
//! overlaps the wait, and the frames can start the moment the controller
//! is accepted — and `accept_controller` is looped — it returns `Timeout`
//! every 30 s, and iroh handshakes only progress while `accept()` is
//! being polled, so the loop stays inside `accept_controller` until the
//! run's deadline. Every early return aborts the build task so no build
//! outlives the role. The endpoint handle stays alive for the whole run
//! (dropping the last one would close everything); at teardown it is
//! closed under a bounded timeout (review A-M3, the app's discipline).

use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::{Codec, DisplayInfo};
use yq_core::ticket::{TICKET_TTL, generate_token, new_ticket};
use yq_core::transport::controlled::{AcceptError, AcceptOutcome, VideoOffer, accept_controller};
use yq_core::transport::{EndpointConfig, NodeEndpoint, RelayOpt, build_endpoint};
use yq_platform_windows::dpi::enable_per_monitor_v2;
use yq_platform_windows::media::controlled_media;

use crate::scene::SceneWindow;
use crate::{ControlledArgs, Source};

/// The scene thread plus the channel its window-creation result comes
/// back on (`Ok(())` once the window exists).
type SceneThread = (
    std::thread::JoinHandle<()>,
    mpsc::Receiver<Result<(), String>>,
);

/// How long each accept wait may total (all runs included) before the
/// role gives up: generous headroom over `runs x (seconds + accept round)`.
fn accept_deadline(args: &ControlledArgs) -> Instant {
    Instant::now() + Duration::from_secs(60 + u64::from(args.runs) * (args.seconds + 10))
}

/// Entry point of the `_controlled` child role.
pub(crate) fn run(args: ControlledArgs) -> Result<(), String> {
    crate::install_child_tracing();
    // DPI 感知必须发生在任何窗口创建之前。
    enable_per_monitor_v2().map_err(|e| format!("enabling per-monitor-v2 DPI: {e}"))?;

    let stop_scene = Arc::new(AtomicBool::new(false));
    let scene = match args.source {
        Source::Scene => Some(spawn_scene_thread(Arc::clone(&stop_scene))?),
        Source::Desktop => None,
    };
    // The scene window must exist before the run is worth starting: a
    // failed creation would leave the capture filming a static desktop.
    if let Some((_, created)) = &scene {
        match created.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("scene window: {e}")),
            Err(_) => return Err("the scene thread never reported its window".to_string()),
        }
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    let result = rt.block_on(accept_and_send(&args));

    stop_scene.store(true, Ordering::Relaxed);
    if let Some((thread, _)) = scene {
        // 有界等待：线程卡住也不能拖住进程退出（进程结束即回收）。
        let deadline = Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !thread.is_finished() {
            tracing::warn!("the scene thread did not stop within 2 s; abandoning it");
        }
    }
    result
}

/// Spawns the thread that owns the scene window: it creates the window,
/// then loops `tick(frame)` + `pump_events()` every 16 ms for the whole
/// run (only the creating thread may drive the window). The creation
/// result travels back through `created`.
fn spawn_scene_thread(stop: Arc<AtomicBool>) -> Result<SceneThread, String> {
    let (created_tx, created_rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("yq-bench-scene".to_string())
        .spawn(move || {
            match SceneWindow::new(960, 540) {
                Ok(mut window) => {
                    let _ = created_tx.send(Ok(()));
                    let mut frame = 0u32;
                    while !stop.load(Ordering::Relaxed) {
                        window.tick(frame);
                        frame = frame.wrapping_add(1);
                        if !window.pump_events() {
                            // 窗口被外部关掉：不再有画面可拍。
                            tracing::warn!(
                                "the scene window was closed; the run loses its subject"
                            );
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(16));
                    }
                }
                Err(e) => {
                    let _ = created_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| format!("spawning the scene thread: {e}"))?;
    Ok((thread, created_rx))
}

/// One endpoint for the whole run; per run: publish a ticket, accept,
/// send for `--seconds`, stop and join.
async fn accept_and_send(args: &ControlledArgs) -> Result<(), String> {
    let bind = "127.0.0.1:0"
        .parse()
        .map_err(|e| format!("parsing the loopback bind address: {e}"))?;
    let node = build_endpoint(&EndpointConfig {
        relay: RelayOpt::Disabled,
        bind: Some(bind),
        accept: true,
        secret_key: None,
    })
    .await
    .map_err(|e| format!("building the endpoint: {e}"))?;
    // 评审 A-M3：无论哪条路径退出，收尾都有界关闭端点——先算出结果，再关
    // 端点，最后交回（作用域级 finally）。
    #[allow(clippy::let_and_return)] // 有意的“先收尾、后交回”结构
    let outcome = run_rounds(&node, args).await;
    crate::close_endpoint(&node).await;
    outcome
}

/// 每一轮：发布票据 → 接受连接 → 发送 `--seconds` → 停发并 join。
async fn run_rounds(node: &NodeEndpoint, args: &ControlledArgs) -> Result<(), String> {
    let offer = VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: args.width,
            height: args.height,
        },
        codec: Codec::H264,
        width: args.width,
        height: args.height,
    };
    let deadline = accept_deadline(args);

    for run in 1..=args.runs {
        // 清掉旧票据再发布新的：下一个控制器不会拿着上一轮的令牌去连。
        let token = publish_ticket(node, &args.ticket_file)?;
        tracing::info!(
            run,
            total = args.runs,
            "waiting for a controller to connect"
        );

        // 媒体在等待连接时就开始建（GPU 选择 + DXGI 捕获 + 编码器 MFT，
        // 400–800 ms）：与控制器的拨号/握手重叠，连接一被接受就能发帧。
        // 捕获会话与编码器因此在等待期间就存在——DxgiCapture 本就会重建
        // 被桌面收走的会话。任何提前返回（超时/Busy/拒绝/accept 错误）都
        // 中止构建任务，不让它活过这一轮。
        let (width, height, bitrate_kbps) = (args.width, args.height, args.bitrate_kbps);
        let media_task = tokio::task::spawn_blocking(move || {
            controlled_media(Codec::H264, width, height, bitrate_kbps, 120, 0, false)
        });
        let session = loop {
            if Instant::now() >= deadline {
                media_task.abort();
                return Err(format!(
                    "no controller connected for run {run} before the deadline"
                ));
            }
            match accept_controller(node, token, offer.clone(), false).await {
                Ok(AcceptOutcome::Session(session)) => break session,
                Ok(AcceptOutcome::Busy) => {
                    media_task.abort();
                    return Err("the controller was told the bench is busy".to_string());
                }
                Ok(AcceptOutcome::Rejected(reason)) => {
                    media_task.abort();
                    return Err(format!("the controller was rejected: {reason:?}"));
                }
                // 30 秒没人来：回到 accept 循环里继续等（iroh 的握手只在
                // accept() 被轮询时才有进展）。
                Err(AcceptError::Timeout) => continue,
                Err(e) => {
                    media_task.abort();
                    return Err(format!("accepting the controller: {e}"));
                }
            }
        };
        // 票据的使命已结束：立刻删掉，后续运行的控制器绝无可能读到它。
        delete_quiet(&args.ticket_file);

        tracing::info!(run, "controller connected; starting the sender");
        let session = Arc::new(session);
        // 连接已接受：现在收下建好的媒体（等待期间构建早已完成或完成在即）。
        let media = media_task
            .await
            .map_err(|e| format!("the controlled media build task failed: {e}"))?
            .map_err(|e| format!("building the controlled media: {e}"))?;
        let mut sender = run_sender(
            Arc::clone(&session),
            media.capture,
            media.encoder,
            SenderConfig {
                codec: Codec::H264,
                bitrate_kbps: args.bitrate_kbps,
                keyframe_interval: 120,
            },
        )
        .map_err(|_| "run_sender must be called inside a runtime".to_string())?;

        // 跑满 --seconds；控制器提前关连接或发送端放弃时提前结束。
        let end = tokio::time::Instant::now() + Duration::from_secs(args.seconds);
        loop {
            tokio::select! {
                _ = session.wait_closed() => {
                    tracing::info!(run, "the controller closed the session");
                    break;
                }
                changed = sender.snapshot.changed() => {
                    let stopped = changed.is_err() || !sender.snapshot.borrow_and_update().running;
                    if stopped {
                        tracing::warn!(run, "the sender pipeline stopped early");
                        break;
                    }
                }
                _ = tokio::time::sleep_until(end) => break,
            }
        }
        sender.stop();
        tokio::time::timeout(Duration::from_secs(45), sender.join())
            .await
            .map_err(|_| format!("the sender join timed out after 45 s (run {run})"))?
            .map_err(|e| format!("the sender gave up (run {run}): {e}"))?;
        tracing::info!(run, "sender finished");
    }
    Ok(())
}

/// Publishes the run's ticket: delete the old file, mint a fresh token,
/// write the ticket text to `<ticket-file>.tmp` and rename it into place
/// (a reader never sees a half-written file). Returns the token the
/// accept side compares against.
fn publish_ticket(node: &NodeEndpoint, path: &Path) -> Result<[u8; 32], String> {
    delete_quiet(path);
    let token = generate_token().map_err(|e| format!("generating the token: {e}"))?;
    let ticket = new_ticket(node.addr.clone(), token, TICKET_TTL)
        .map_err(|e| format!("creating the ticket: {e}"))?;
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp = Path::new(&tmp_name);
    std::fs::write(tmp, ticket.encode_to_string())
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(tmp, path)
        .map_err(|e| format!("renaming the ticket into place at {}: {e}", path.display()))?;
    Ok(token)
}

fn delete_quiet(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "removing an old ticket failed")
        }
    }
}
