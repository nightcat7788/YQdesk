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
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::{Codec, DisplayInfo};
use yq_core::ticket::{TICKET_TTL, generate_token, new_ticket};
use yq_core::transport::controlled::{
    AcceptError, AcceptOutcome, Decision, Incoming, VideoOffer, accept_controller,
    accept_controller_with,
};
use yq_core::transport::{EndpointConfig, NodeEndpoint, RelayOpt, build_endpoint};
use yq_platform_windows::dpi::enable_per_monitor_v2;
use yq_platform_windows::input::SendInputInjector;
use yq_platform_windows::media::{controlled_media, controlled_media_synth};
use yq_platform_windows::synth_capture::SynthDetail;

use crate::click_pad::ClickPad;
use crate::scene::SceneWindow;
use crate::{ControlledArgs, Source};

/// The synthetic source's cadence: the design's 60 fps baseline (M7).
const SYNTH_FPS: u32 = 60;

/// The scene thread plus the channel its window-creation result comes
/// back on (`Ok(())` once the window exists). `pub(crate)` so the
/// in-process weak-net scenario can run `--source scene` too.
pub(crate) type SceneThread = (
    std::thread::JoinHandle<()>,
    mpsc::Receiver<Result<(), String>>,
);

/// The click pad thread plus the channel its window-creation result comes
/// back on, and the stamp list the pad pushes every landing onto (the
/// caller keeps a handle to write the log after the run).
type ClickPadThread = (
    std::thread::JoinHandle<()>,
    mpsc::Receiver<Result<(), String>>,
    Arc<Mutex<Vec<u64>>>,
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
        // `desktop` films the real desktop; `synth` draws its frames on
        // the GPU: neither has a window to keep alive.
        Source::Desktop | Source::Synth => None,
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

    // --click-pad 时：点击板线程在端点起来之前就位——窗口必须先存在，控制
    // 器的点击才有落点。创建结果经通道交回，失败即整轮失败。
    let stop_pad = Arc::new(AtomicBool::new(false));
    let pad = if args.click_pad {
        let rect = parse_click_rect(args.click_rect.as_deref())?;
        if args.click_log.is_none() {
            return Err("--click-pad needs --click-log".to_string());
        }
        let painted = Arc::new(Mutex::new(Vec::new()));
        Some(spawn_click_pad_thread(
            Arc::clone(&stop_pad),
            rect,
            Arc::clone(&painted),
        )?)
    } else {
        None
    };
    if let Some((_, created, _)) = &pad {
        match created.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("click pad window: {e}")),
            Err(_) => return Err("the click pad thread never reported its window".to_string()),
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
    // 点击板线程同样有界停住；run_rounds 已返回，落板时刻不会再增加，把
    // 它们写进 --click-log（先 .tmp 再改名，和票据同一个写法）。
    stop_pad.store(true, Ordering::Relaxed);
    let painted = if let Some((thread, _, painted)) = &pad {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !thread.is_finished() {
            tracing::warn!("the click pad thread did not stop within 2 s; abandoning it");
        }
        Some(painted)
    } else {
        None
    };
    let logged = if let (Some(painted), Some(log)) = (painted, args.click_log.as_deref()) {
        write_click_log(log, painted)
    } else {
        Ok(())
    };
    // 运行自身的错误优先：日志和运行都失败时报运行的那个——日志写不出，
    // 多半也是运行失败惹的。
    result.and(logged)
}

/// Spawns the thread that owns the click pad window: it creates the pad
/// over the given screen rectangle, then pumps its messages every 1 ms
/// until `stop` is set (only the creating thread may drive the window).
/// The creation result travels back through `created`; the stamps land in
/// `painted_ns` (which the caller keeps a clone of for the log).
///
/// The 1 ms poll (was 10 ms): the button-down waits on this loop, so the
/// sleep sits whole on every click's input path (`click_to_pad_ms`). A
/// blocking `GetMessageW` would be lower-latency still, but the loop must
/// keep seeing `stop` without a message arriving — idle at the run's tail
/// it would block past the 2 s join and the thread would be abandoned; the
/// poll cannot hang and keeps the pad's behaviour unchanged (one repaint
/// per landed click, the stamp taken after `UpdateWindow` returns).
fn spawn_click_pad_thread(
    stop: Arc<AtomicBool>,
    rect: (i32, i32, i32, i32),
    painted_ns: Arc<Mutex<Vec<u64>>>,
) -> Result<ClickPadThread, String> {
    let (created_tx, created_rx) = mpsc::channel();
    let painted_for_pad = Arc::clone(&painted_ns);
    let thread = std::thread::Builder::new()
        .name("yq-bench-click-pad".to_string())
        .spawn(move || {
            match ClickPad::new(rect, painted_for_pad) {
                Ok(mut pad) => {
                    let _ = created_tx.send(Ok(()));
                    while !stop.load(Ordering::Relaxed) {
                        if !pad.pump_events() {
                            // 窗口被外部关掉：点击不再有落点，整轮落空。
                            tracing::warn!(
                                "the click pad window was closed; clicks now land nowhere"
                            );
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    // `pad` 在此 drop：销毁窗口（`ClickPad` 的 Drop）。
                }
                Err(e) => {
                    let _ = created_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| format!("spawning the click pad thread: {e}"))?;
    Ok((thread, created_rx, painted_ns))
}

/// Parses the click pad's screen rectangle `x,y,w,h` (screen pixels).
fn parse_click_rect(text: Option<&str>) -> Result<(i32, i32, i32, i32), String> {
    let Some(text) = text else {
        return Err("--click-pad needs --click-rect x,y,w,h".to_string());
    };
    let parts: Vec<&str> = text.split(',').collect();
    if parts.len() != 4 {
        return Err(format!("--click-rect {text:?} is not x,y,w,h"));
    }
    let number = |what: &str, raw: &str| -> Result<i32, String> {
        raw.trim()
            .parse::<i32>()
            .map_err(|e| format!("--click-rect {what}: {e}"))
    };
    Ok((
        number("x", parts[0])?,
        number("y", parts[1])?,
        number("w", parts[2])?,
        number("h", parts[3])?,
    ))
}

/// Writes the pad's landing stamps as JSON (one object, key `painted_ns`,
/// the stamps in landing order) to `path`: `.tmp` first, then renamed into
/// place — the same discipline as the ticket, so a reader never sees a
/// half-written file.
fn write_click_log(path: &Path, painted: &Mutex<Vec<u64>>) -> Result<(), String> {
    let stamps = painted.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let value = serde_json::json!({ "painted_ns": stamps });
    let text =
        serde_json::to_string(&value).map_err(|e| format!("serializing the click log: {e}"))?;
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp = Path::new(&tmp_name);
    std::fs::write(tmp, text).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(tmp, path).map_err(|e| {
        format!(
            "renaming the click log into place at {}: {e}",
            path.display()
        )
    })
}

/// Spawns the thread that owns the scene window: it creates the window,
/// then loops `tick(frame)` + `pump_events()` every 16 ms for the whole
/// run (only the creating thread may drive the window). The creation
/// result travels back through `created`. `pub(crate)` so the in-process
/// weak-net scenario can run `--source scene` too.
pub(crate) fn spawn_scene_thread(stop: Arc<AtomicBool>) -> Result<SceneThread, String> {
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
        cc: Default::default(),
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
    // 码率未显式给出时按源取默认（合成源是 M8 带宽的中点 80000，其余
    // 8000）；父进程通常会显式传。合成源的出帧节奏是设计的 60 帧/秒基线。
    let bitrate_kbps = args
        .bitrate_kbps
        .unwrap_or_else(|| crate::default_bitrate_kbps(args.source));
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

        // 媒体在等待连接时就开始建（GPU 选择 + 捕获（桌面或合成）+ 编码器
        // MFT，400–800 ms）：与控制器的拨号/握手重叠，连接一被接受就能发帧。
        // 捕获会话与编码器因此在等待期间就存在——DxgiCapture 本就会重建
        // 被桌面收走的会话。任何提前返回（超时/Busy/拒绝/accept 错误）都
        // 中止构建任务，不让它活过这一轮。
        let (width, height, bitrate_kbps) = (args.width, args.height, bitrate_kbps);
        let (source, detail) = (
            args.source,
            match args.detail {
                crate::Detail::Plain => SynthDetail::Plain,
                crate::Detail::Rich => SynthDetail::Rich,
            },
        );
        let media_task = tokio::task::spawn_blocking(move || match source {
            // 合成源：捕获是 GPU 上确定性出帧的 SynthCapture（4K 只能来自
            // 合成源，设计第 8 节），其余仍走桌面捕获。
            Source::Synth => controlled_media_synth(
                Codec::H264,
                width,
                height,
                bitrate_kbps,
                120,
                detail,
                SYNTH_FPS,
            ),
            _ => controlled_media(Codec::H264, width, height, bitrate_kbps, 120, 0, false),
        });
        let session = loop {
            if Instant::now() >= deadline {
                media_task.abort();
                return Err(format!(
                    "no controller connected for run {run} before the deadline"
                ));
            }
            // --click-pad 时：授权提示是给人的，基准里没有人在场——自动授予
            // 控制器请求的权限（Task 2 的 accept_controller_with）。没有它，
            // 控制器的 open_input 会被拒（view-only 会话不发输入流）。其余
            // 角色照旧：accept_controller 立即授予所请求的权限。
            let accepted = if args.click_pad {
                accept_controller_with(node, token, offer.clone(), false, |request| async move {
                    Decision::Allow(request.requested)
                })
                .await
            } else {
                accept_controller(node, token, offer.clone(), false).await
            };
            match accepted {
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
                bitrate_kbps,
                keyframe_interval: 120,
                // `--fps-cap`：与进程内损伤路径同一处生效——经
                // SenderConfig.max_fps 交给采集线程的节拍器；媒体构建
                // 不设帧率。0 是不设限（两进程场景的默认）。
                max_fps: args.fps_cap,
                adapt: yq_core::media::send::AdaptMode::Off,
                rebuild_shrinks_frames: true,
                intra_refresh: false,
                fec: yq_core::media::fec::FecConfig::default(),
            },
        )
        .map_err(|_| "run_sender must be called inside a runtime".to_string())?;

        // --click-pad 时：会话已建立、发送管线已起好——取来控制器的输入流，
        // 交给 run_input 注入（SendInputInjector）。这是本计划里被控端第一
        // 次真的注入输入：它只在 --click-pad 时发生。
        let mut input_task = None;
        if args.click_pad {
            let recv = loop {
                match session.next_incoming().await {
                    Ok(Some(Incoming::Input(recv))) => break recv,
                    // 基准的控制器不发剪贴板；真来了也不是本通道的事，跳过。
                    Ok(Some(Incoming::Clipboard(_))) => continue,
                    // Unreachable today: the bench's controller never
                    // announces FEATURE_FILE_TRANSFER, so no file stream can
                    // surface here. Skip it like the clipboard arm if one
                    // ever did.
                    Ok(Some(Incoming::File(_))) => continue,
                    Ok(None) => {
                        return Err(format!(
                            "the controller closed the session before its input stream \
                             arrived (run {run})"
                        ));
                    }
                    Err(e) => {
                        return Err(format!(
                            "waiting for the controller's input stream (run {run}): {e}"
                        ));
                    }
                }
            };
            let injector = SendInputInjector::new();
            input_task = Some(tokio::spawn(yq_core::input::run_input(
                Arc::clone(&session),
                recv,
                Box::new(injector),
            )));
        }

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

        // 会话结束：等输入通道跑完（run_input 结尾要 release_all，它不是可
        // 取消安全的——放弃或中止它都会跳过释放，所以只等，绝不 abort；上限
        // 1 s。超时只是不再等：丢掉 JoinHandle 是脱离，任务自己继续跑完）。
        if let Some(task) = input_task {
            match tokio::time::timeout(Duration::from_secs(1), task).await {
                Ok(Ok(Ok(stats))) => tracing::info!(?stats, run, "the input run finished"),
                Ok(Ok(Err(e))) => {
                    return Err(format!("the input run gave up (run {run}): {e}"));
                }
                Ok(Err(e)) => {
                    return Err(format!("the input run task failed (run {run}): {e}"));
                }
                Err(_) => {
                    tracing::warn!(
                        run,
                        "the input run did not finish within 1 s; waiting no longer for it"
                    );
                }
            }
        }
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
