use super::*;
use crate::folder_stage::pump_controlled_local_files;
use yq_core::clipboard::{run_rich_clipboard_sync_with, send_controlled_clipboard};
use yq_core::file::{FileEngineConfig, FileEvent};
use yq_core::protocol::ClipboardMessage;
use yq_core::testutil::{FakeClipboard, connected_pair_with_permission};

pub(crate) struct LoopbackHarness {
    pub(crate) state: Arc<AppState>,
    pub(crate) coord: Arc<ControllerClipboardCoordinator>,
    pub(crate) controller_clip: Arc<FakeClipboard>,
    pub(crate) controlled_clip: Arc<FakeClipboard>,
    _controller_engine: Arc<FileEngine>,
    _tasks: Vec<tokio::task::JoinHandle<()>>,
}

struct FakeClipNode {
    clip: Arc<FakeClipboard>,
    out_tx: mpsc::Sender<ClipboardMessage>,
    out_rx: mpsc::Receiver<ClipboardMessage>,
    in_tx: mpsc::Sender<ClipboardMessage>,
    lw_tx: mpsc::Sender<ClipboardLocalWrite>,
    ev_rx: mpsc::UnboundedReceiver<RichClipboardEvent>,
}

fn spawn_fake_clip_node(tasks: &mut Vec<tokio::task::JoinHandle<()>>) -> FakeClipNode {
    let clip = Arc::new(FakeClipboard::new(None));
    let (en_tx, en_rx) = watch::channel(true);
    std::mem::forget(en_tx);
    let (out_tx, out_rx) = mpsc::channel(64);
    let (in_tx, in_rx) = mpsc::channel(64);
    let (lw_tx, lw_rx) = mpsc::channel(16);
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let out_clone = out_tx.clone();
    tasks.push(tokio::spawn(run_rich_clipboard_sync_with(
        Box::new(Arc::clone(&clip)),
        RichClipboardEndpoints {
            outgoing: out_tx,
            incoming: in_rx,
            enabled: en_rx,
            local_writes: Some(lw_rx),
            events: Some(ev_tx),
        },
        || true,
        Duration::from_millis(15),
    )));
    FakeClipNode {
        clip,
        out_tx: out_clone,
        out_rx,
        in_tx,
        lw_tx,
        ev_rx,
    }
}

fn make_engine(
    transport: Arc<dyn FileTransport>,
    peer: yq_core::protocol::PeerFeatures,
    dir: PathBuf,
) -> (Arc<FileEngine>, mpsc::Receiver<FileEvent>) {
    let (tx, rx) = mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: dir.clone(),
        browse_root: dir,
        granted_control: true,
    };
    (FileEngine::new(transport, peer, cfg, tx).unwrap(), rx)
}

pub(crate) async fn build_loopback_harness(
    ctrl_recv_dir: PathBuf,
    rem_recv_dir: PathBuf,
) -> LoopbackHarness {
    let (controlled_sess, controller_sess) =
        connected_pair_with_permission(permission::CONTROL).await;

    let deadline = Instant::now() + Duration::from_secs(3);
    while !controller_sess.peer_features().has(FEATURE_RICH_CLIPBOARD)
        || !controlled_sess.peer_features().has(FEATURE_RICH_CLIPBOARD)
    {
        assert!(Instant::now() < deadline, "features negotiation timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let state = Arc::new(AppState::default());
    state.update(|s| {
        s.session.phase = "connected".to_owned();
        s.session.clipboard_on = true;
    });

    let coord = ControllerClipboardCoordinator::new(Arc::clone(&state));
    let mut tasks = Vec::new();
    let ctrl_tp = Arc::new(Arc::clone(&controller_sess)) as Arc<dyn FileTransport>;
    let (controller_engine, mut ctrl_fe_rx) = make_engine(
        Arc::clone(&ctrl_tp),
        controller_sess.peer_features(),
        ctrl_recv_dir,
    );

    let peer_sess_chk = Arc::clone(&controller_sess);
    coord.attach_transport_and_engine(
        ctrl_tp,
        Arc::clone(&controller_engine),
        Arc::new(move || peer_sess_chk.peer_features().has(FEATURE_RICH_CLIPBOARD)),
    );

    let (eng_c1, coord_c1) = (Arc::clone(&controller_engine), Arc::clone(&coord));
    let mut ctrl_sub = controller_sess.subscribe_control();
    tasks.push(tokio::spawn(async move {
        while let Ok(msg) = ctrl_sub.recv().await {
            if let ControlMessage::ClipboardFilesMounted {
                batch_id,
                ok,
                message,
            } = &msg
            {
                coord_c1.on_remote_files_mounted(*batch_id, *ok, message.clone());
            }
            eng_c1.on_control(&msg);
        }
    }));

    let (eng_c2, sess_c2) = (Arc::clone(&controller_engine), Arc::clone(&controller_sess));
    tasks.push(tokio::spawn(async move {
        while let Some(recv) = sess_c2.next_file_stream().await {
            eng_c2.on_stream(recv);
        }
    }));

    let (eng_c3, coord_c3) = (Arc::clone(&controller_engine), Arc::clone(&coord));
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = ctrl_fe_rx.recv().await {
            if let FileEvent::OpResult { error, .. } = &ev
                && !error.is_empty()
            {
                coord_c3.on_pull_op_error(error, &eng_c3);
            }
            coord_c3.reconcile_with_engine(&eng_c3);
        }
    }));

    let mut ctrl_node = spawn_fake_clip_node(&mut tasks);
    let controller_clip = ctrl_node.clip;
    coord.set_local_write_sender(Some(ctrl_node.lw_tx));
    tasks.push(tokio::spawn(send_controller_clipboard(
        ctrl_node.out_rx,
        Arc::clone(&controller_sess),
    )));
    tasks.push(tokio::spawn(receive_controller_clipboard(
        Arc::clone(&controller_sess),
        ctrl_node.in_tx,
    )));
    let coord_ev = Arc::clone(&coord);
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = ctrl_node.ev_rx.recv().await {
            coord_ev.handle_clipboard_event(ev);
        }
    }));

    let rem_node = spawn_fake_clip_node(&mut tasks);
    let (controlled_clip, rem_in_tx, rem_lw_tx) = (rem_node.clip, rem_node.in_tx, rem_node.lw_tx);
    tasks.push(tokio::spawn(send_controlled_clipboard(
        rem_node.out_rx,
        Arc::clone(&controlled_sess),
    )));
    let peer_folder_chk = Arc::clone(&controlled_sess);
    tasks.push(tokio::spawn(pump_controlled_local_files(
        rem_node.ev_rx,
        rem_node.out_tx,
        move || peer_folder_chk.peer_features().has(FEATURE_FOLDER_TRANSFER),
    )));

    let rem_tp = Arc::new(Arc::clone(&controlled_sess)) as Arc<dyn FileTransport>;
    let stage_coord = ControlledClipboardStageCoordinator::new(Arc::clone(&rem_tp), rem_lw_tx);
    let (controlled_engine, mut rem_fe_rx) =
        make_engine(rem_tp, controlled_sess.peer_features(), rem_recv_dir);

    let sc_ev = Arc::clone(&stage_coord);
    tasks.push(tokio::spawn(async move {
        while let Some(ev) = rem_fe_rx.recv().await {
            if let FileEvent::Update(view) = ev {
                sc_ev.on_transfer_update(&view).await;
            }
        }
    }));

    let (eng_r1, sc_r1) = (Arc::clone(&controlled_engine), Arc::clone(&stage_coord));
    let mut rem_sub = controlled_sess.subscribe_control();
    tasks.push(tokio::spawn(async move {
        while let Ok(msg) = rem_sub.recv().await {
            eng_r1.on_control(&msg);
            if let ControlMessage::ClipboardStageFiles {
                batch_id,
                transfer_ids,
            } = msg
            {
                sc_r1.on_stage_files(batch_id, transfer_ids, &eng_r1).await;
            }
        }
    }));

    let (eng_r2, sess_r2) = (Arc::clone(&controlled_engine), Arc::clone(&controlled_sess));
    tasks.push(tokio::spawn(async move {
        while let Ok(Some(inc)) = sess_r2.next_incoming().await {
            match inc {
                yq_core::transport::Incoming::Clipboard(recv) => {
                    tokio::spawn(yq_core::clipboard::read_clipboard_stream(
                        recv,
                        rem_in_tx.clone(),
                    ));
                }
                yq_core::transport::Incoming::File(recv) => eng_r2.on_stream(recv),
                _ => {}
            }
        }
    }));

    tokio::task::yield_now().await;
    LoopbackHarness {
        state,
        coord,
        controller_clip,
        controlled_clip,
        _controller_engine: controller_engine,
        _tasks: tasks,
    }
}

pub(crate) async fn wait_phase(state: &AppState, expected: &str) -> ClipboardSyncSnapshot {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = state.snapshot().session.clipboard_sync;
        if snap.phase == expected {
            return snap;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for clipboardSync.phase == {expected:?}, got {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[test]
fn stage_tracker_handles_out_of_order_stage_and_completion() {
    let mut tracker = ControlledStageTracker::new();
    let (t1, t2): (TransferId, TransferId) = ([1; 16], [2; 16]);
    let mk_view = |id, name: &str, path: &str, seq| TransferView {
        id,
        name: name.into(),
        dir: Direction::Recv,
        size: 10,
        done: 10,
        state: TransferState::Done,
        error: None,
        local_path: Some(path.into()),
        queue_seq: seq,
        is_folder: false,
    };
    let v1 = mk_view(t1, "a.txt", r"C:\Recv\a.txt", 0);
    let v2 = mk_view(t2, "b.txt", r"C:\Recv\b.txt", 1);

    assert_eq!(tracker.record_view(&v1), StageOutcome::Pending);
    assert_eq!(
        tracker.stage_batch(9, vec![t1, t2], std::slice::from_ref(&v1)),
        StageOutcome::Pending
    );
    assert_eq!(
        tracker.record_view(&v2),
        StageOutcome::Ready {
            batch_id: 9,
            paths: vec![
                PathBuf::from(r"C:\Recv\a.txt"),
                PathBuf::from(r"C:\Recv\b.txt")
            ],
        }
    );
}

pub(crate) fn setup_dirs(root: &std::path::Path) -> (PathBuf, PathBuf, PathBuf) {
    let (a, b, c) = (
        root.join("ctrl_recv"),
        root.join("rem_recv"),
        root.join("src"),
    );
    for d in [&a, &b, &c] {
        std::fs::create_dir_all(d).unwrap();
    }
    (a, b, c)
}

#[tokio::test]
async fn small_remote_files_auto_pull_and_mount_local_clipboard_without_echo() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctrl_recv, rem_recv, rem_src) = setup_dirs(tmp.path());
    let (f1, f2) = (rem_src.join("alpha.txt"), rem_src.join("beta.bin"));
    std::fs::write(&f1, b"hello rich clipboard").unwrap();
    std::fs::write(&f2, vec![0x5Au8; 4096]).unwrap();

    let h = build_loopback_harness(ctrl_recv, rem_recv).await;
    h.controlled_clip.user_copies_files(vec![f1, f2]);

    let ready = wait_phase(&h.state, "ready").await;
    assert_eq!(ready.direction, "remote_to_local");
    assert_eq!(ready.kind, "files");
    assert_eq!((ready.file_count, ready.done_count), (2, 2));
    assert_eq!(ready.transfer_ids.len(), 2);
    assert_ne!(ready.transfer_ids[0], ready.transfer_ids[1]);
    assert_eq!(ready.total_bytes, 20 + 4096);
    assert!(PathBuf::from(&ready.primary_path).is_file());

    let mounted = h.controller_clip.files().expect("controller files mounted");
    assert_eq!(mounted.len(), 2);
    assert_eq!(std::fs::read(&mounted[0]).unwrap(), b"hello rich clipboard");

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        (h.controller_clip.set_count(), h.controlled_clip.set_count()),
        (1, 0)
    );
    h.coord.dismiss();
    assert_eq!(h.state.snapshot().session.clipboard_sync.phase, "idle");
}

#[tokio::test]
async fn over_50mb_remote_batch_waits_in_confirm_and_supports_cancel_or_dismiss() {
    let state = Arc::new(AppState::default());
    let coord = ControllerClipboardCoordinator::new(Arc::clone(&state));
    let item = ClipboardFileItem {
        path: r"C:\Big\archive.iso".into(),
        name: "archive.iso".into(),
        size: 60 * 1024 * 1024,
    };
    coord.on_remote_files_copied(12, vec![item]);
    let snap = state.snapshot().session.clipboard_sync;
    assert_eq!(
        (
            snap.phase.as_str(),
            snap.direction.as_str(),
            snap.file_count
        ),
        ("confirm", "remote_to_local", 1)
    );

    coord.cancel_sync();
    assert_eq!(state.snapshot().session.clipboard_sync.phase, "idle");

    coord.on_remote_files_copied(13, Vec::new());
    let err_snap = state.snapshot().session.clipboard_sync;
    assert_eq!(
        (err_snap.phase.as_str(), err_snap.message.as_str()),
        ("error", CLIPBOARD_DIR_ONLY_ERROR)
    );
    coord.dismiss();
    assert_eq!(state.snapshot().session.clipboard_sync.phase, "idle");
}

#[test]
fn delayed_progress_and_timeout_cannot_overwrite_mount_ack() {
    let state = Arc::new(AppState::default());
    let coord = ControllerClipboardCoordinator::new(Arc::clone(&state));
    for (batch_id, ok) in [(1, true), (2, false)] {
        let progress = files_snap("syncing", "local_to_remote", batch_id, (1, 1), (8, 8), "");
        let timeout = files_snap(
            "error",
            "local_to_remote",
            batch_id,
            (1, 1),
            (8, 8),
            "timeout",
        );
        coord.set_snapshot(progress.clone());
        coord.lock().phase = CoordinatorPhase::MountUnconfirmed {
            batch_id,
            file_count: 1,
            total_bytes: 8,
        };
        // The ACK arrives between calculating the timeout and publishing it.
        coord.on_remote_files_mounted(batch_id, ok, String::new());
        let ack = state.snapshot().session.clipboard_sync;
        assert_eq!(ack.phase, if ok { "ready" } else { "error" });
        coord.publish_file_progress(progress);
        coord.publish_file_progress(timeout);
        assert_eq!(state.snapshot().session.clipboard_sync, ack);
    }
}

#[tokio::test]
async fn drag_drop_mount_clipboard_pushes_and_mounts_on_controlled_without_echo() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctrl_recv, rem_recv, ctrl_src) = setup_dirs(tmp.path());
    let local_file = ctrl_src.join("dragged_payload.dat");
    std::fs::write(&local_file, vec![0xABu8; 8192]).unwrap();

    let h = build_loopback_harness(ctrl_recv, rem_recv.clone()).await;
    h.coord.on_local_files_copied(vec![local_file], true);

    let ready = wait_phase(&h.state, "ready").await;
    assert_eq!(
        (
            ready.direction.as_str(),
            ready.kind.as_str(),
            ready.done_count
        ),
        ("local_to_remote", "files", 1)
    );
    assert_eq!(ready.total_bytes, 8192);

    let rem_mounted = h.controlled_clip.files().expect("controlled files mounted");
    assert_eq!(rem_mounted.len(), 1);
    assert!(rem_mounted[0].starts_with(&rem_recv));

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        (h.controlled_clip.set_count(), h.controller_clip.set_count()),
        (1, 0)
    );

    // Reuse the completed file to simulate a missing mount reply without
    // relying on wall-clock sleeps or delaying real file transport.
    let engine = &h._controller_engine;
    let view = engine
        .snapshot()
        .into_iter()
        .find(|v| v.dir == Direction::Send)
        .unwrap();
    assert_eq!(ready.transfer_ids, [encode_transfer_id(&view.id)]);
    let batch_id = ready.batch_id + 1;
    h.coord.set_snapshot(ClipboardSyncSnapshot {
        phase: "syncing".to_owned(),
        batch_id,
        ..ready.clone()
    });
    h.coord.lock().phase = CoordinatorPhase::SyncingLocalToRemote {
        batch_id,
        file_count: 1,
        offered_ids: vec![view.id],
        offers_complete: true,
        all_done_since: Some(Instant::now() - MOUNT_ACK_TIMEOUT),
        total_bytes: ready.total_bytes,
    };
    h.coord.reconcile_with_engine(engine);
    let pending = h.state.snapshot().session.clipboard_sync;
    assert_eq!(pending.phase, "error");
    assert!(pending.message.contains("尚未收到"));
    h.coord
        .on_remote_files_mounted(ready.batch_id, true, String::new());
    assert_eq!(h.state.snapshot().session.clipboard_sync.phase, "error");
    h.coord
        .on_remote_files_mounted(batch_id, true, String::new());
    assert_eq!(h.state.snapshot().session.clipboard_sync.phase, "ready");
}

#[tokio::test]
async fn over_50mb_confirm_then_confirm_sync_transfers_and_mounts_local_clipboard() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctrl_recv, rem_recv, rem_src) = setup_dirs(tmp.path());
    let real_remote_file = rem_src.join("confirmed_bundle.bin");
    std::fs::write(&real_remote_file, b"confirmed payload bytes").unwrap();

    let h = build_loopback_harness(ctrl_recv, rem_recv).await;
    let item = ClipboardFileItem {
        path: real_remote_file.to_string_lossy().into_owned(),
        name: "confirmed_bundle.bin".into(),
        size: CLIPBOARD_AUTO_SYNC_MAX_BYTES + 1,
    };
    h.coord.on_remote_files_copied(77, vec![item]);
    assert_eq!(h.state.snapshot().session.clipboard_sync.phase, "confirm");

    h.coord.confirm_sync();
    let ready = wait_phase(&h.state, "ready").await;
    assert_eq!(ready.direction, "remote_to_local");
    assert_eq!(
        std::fs::read(&ready.primary_path).unwrap(),
        b"confirmed payload bytes"
    );
    assert_eq!(h.controller_clip.files().unwrap().len(), 1);
}
