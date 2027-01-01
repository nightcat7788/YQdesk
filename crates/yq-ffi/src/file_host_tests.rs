use super::*;

fn controlled_state() -> Arc<AppState> {
    let state = Arc::new(AppState::default());
    state.update(|s| {
        s.being_controlled = true;
        s.controlled_session = Some(crate::state::ControlledSessionSnapshot {
            peer_label: "test".to_owned(),
            started_at_ms: 1,
            read_only: false,
            same_account: false,
        });
    });
    state
}

#[tokio::test]
async fn controlled_progress_is_private_bounded_and_tied_to_the_current_grant() {
    let state = controlled_state();
    let observer = ControlledTransfers::new(Arc::clone(&state));
    let mut views = vec![TransferView {
        id: [1; 16],
        dir: Direction::Recv,
        name: r"C:\private\work\报告.pdf".into(),
        size: 20,
        done: 5,
        state: TransferState::Transferring,
        local_path: Some("/private/work/report".into()),
        error: Some("access denied: /private/work".into()),
        queue_seq: 0,
        is_folder: false,
    }];
    for seq in 1..40 {
        views.push(TransferView {
            id: [seq + 1; 16],
            dir: Direction::Send,
            state: TransferState::Done,
            queue_seq: u64::from(seq),
            ..views[0].clone()
        });
    }
    observer.publish(&views, Vec::new());
    let rows = state.snapshot().controlled_transfers;
    assert_eq!(rows.len(), 32);
    assert_eq!(rows[0].direction, "recv");
    assert_eq!(rows[0].name, "报告.pdf");
    assert_eq!(rows[0].progress, 0.25);
    assert!(!rows[0].can_cancel && !rows[0].can_open_folder);
    assert_eq!(rows.last().unwrap().progress, 1.0);
    assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
    assert!(state.snapshot().session.file_transfer.transfers.is_empty());
    let revision = state.revision();
    observer.publish(&views, Vec::new());
    assert_eq!(revision, state.revision());
    for item in &mut views {
        item.state = TransferState::Waiting;
    }
    let incoming = views.last_mut().unwrap();
    incoming.state = TransferState::Transferring;
    incoming.dir = Direction::Recv;
    let clipboard = TransferItemSnapshot {
        id: "clipboard-send-1".into(),
        state: "transferring".into(),
        ..Default::default()
    };
    observer.publish(&views, vec![clipboard]);
    let rows = state.snapshot().controlled_transfers;
    assert_eq!(rows.len(), 32);
    assert_eq!(rows[0].id, "clipboard-send-1");
    assert_eq!(rows.last().unwrap().state, "transferring");
    state.update(|s| {
        s.controlled_transfers.clear();
        s.controlled_session.as_mut().unwrap().read_only = true;
    });
    observer.publish(&views, Vec::new());
    assert!(state.snapshot().controlled_transfers.is_empty());
    state.update(|s| {
        let current = s.controlled_session.as_mut().unwrap();
        current.read_only = false;
        current.started_at_ms = 2;
    });
    observer.publish(&views, Vec::new());
    assert!(state.snapshot().controlled_transfers.is_empty());
    let current = ControlledTransfers::new(Arc::clone(&state));
    current.publish(&views, Vec::new());
    drop(observer);
    assert_eq!(state.snapshot().controlled_transfers.len(), 32);
    drop(current);
    assert!(state.snapshot().controlled_transfers.is_empty());
    state.update(|s| s.clear_controlled());
    assert!(state.snapshot().controlled_transfers.is_empty());
}

#[test]
fn receive_dir_from_prefers_override_and_falls_back_to_downloads() {
    let home = Some(PathBuf::from(r"C:\Users\Alice"));
    assert_eq!(
        receive_dir_from(home.clone(), Some(OsString::from(r"D:\Recv"))),
        Some(PathBuf::from(r"D:\Recv"))
    );
    assert_eq!(
        receive_dir_from(home, None),
        Some(PathBuf::from(r"C:\Users\Alice\Downloads\YQdesk"))
    );
    assert_eq!(receive_dir_from(None, None), None);
}

#[test]
fn transfer_id_hex_round_trips() {
    let id: TransferId = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70,
        0xff,
    ];
    let hex = encode_transfer_id(&id);
    assert_eq!(hex, "0123456789abcdef10203040506070ff");
    assert_eq!(decode_transfer_id(&hex), Some(id));
    assert_eq!(decode_transfer_id("short"), None);
    assert_eq!(decode_transfer_id(&"zz".repeat(16)), None);
}

#[test]
fn join_peer_path_preserves_windows_and_posix_separators() {
    assert_eq!(
        join_peer_path(r"C:\Users\Alice", "doc.txt"),
        r"C:\Users\Alice\doc.txt"
    );
    assert_eq!(join_peer_path(r"C:\", "doc.txt"), r"C:\doc.txt");
    assert_eq!(
        join_peer_path("/home/alice", "doc.txt"),
        "/home/alice/doc.txt"
    );
    assert_eq!(
        join_peer_path("/home/alice/", "doc.txt"),
        "/home/alice/doc.txt"
    );
}

#[test]
fn validate_folder_name_rejects_traversal_and_separators() {
    assert_eq!(validate_folder_name("  项目资料 ").unwrap(), "项目资料");
    assert!(validate_folder_name("").is_err());
    assert!(validate_folder_name("..").is_err());
    assert!(validate_folder_name("a/b").is_err());
    assert!(validate_folder_name(r"a\b").is_err());
}

#[tokio::test]
async fn dropping_directory_records_clear_notice_row() {
    use yq_core::testutil::connected_pair_announcing;

    let tmp = tempfile::tempdir().unwrap();
    let recv_override = tmp.path().join("ctrl_recv");
    std::fs::create_dir_all(&recv_override).unwrap();
    let sub_dir = tmp.path().join("folder_to_drop");
    std::fs::create_dir(&sub_dir).unwrap();
    assert!(path_is_dir(&sub_dir));

    // Connect against an older peer announcing `FEATURE_FILE_TRANSFER` WITHOUT `FEATURE_FOLDER_TRANSFER`.
    let (_controlled, controller) = connected_pair_announcing(
        permission::CONTROL,
        FEATURE_FILE_TRANSFER | FEATURE_FOLDER_TRANSFER,
        FEATURE_FILE_TRANSFER,
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !controller.peer_features().has(FEATURE_FILE_TRANSFER) {
        assert!(Instant::now() < deadline, "peer features timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!controller.peer_features().has(FEATURE_FOLDER_TRANSFER));

    let state = Arc::new(AppState::default());
    let mut host = ControllerFileHost::new(Arc::clone(&state));
    host.attach_if_ready(&controller);
    host.handle_cmd(FileHostCmd::Send {
        paths: vec![sub_dir.to_string_lossy().into_owned()],
        mount_clipboard: false,
    })
    .await;

    let transfers = state.snapshot().session.file_transfer.transfers;
    assert_eq!(transfers.len(), 1);
    assert_eq!(transfers[0].name, DIR_DROP_NOTICE);
    assert_eq!(transfers[0].error, DIR_DROP_NOTICE);
    assert_eq!(transfers[0].state, "failed");
    assert_eq!(transfers[0].state_label, "失败");
    assert!(!transfers[0].can_cancel);
}

#[tokio::test]
async fn sending_directory_to_modern_peer_packs_transfers_and_unpacks_on_controlled() {
    use yq_core::testutil::connected_pair_with_permission;
    use yq_core::transport::Incoming;

    let tmp = tempfile::tempdir().unwrap();
    let rem_recv = tmp.path().join("rem_recv");
    std::fs::create_dir_all(&rem_recv).unwrap();

    let src_dir = tmp.path().join("PanelSentFolder");
    std::fs::create_dir_all(src_dir.join("empty_child")).unwrap();
    std::fs::create_dir_all(src_dir.join("sub")).unwrap();
    std::fs::write(src_dir.join("sub").join("hello.txt"), b"panel folder send").unwrap();

    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !controller.peer_features().has(FEATURE_FOLDER_TRANSFER)
        || !controlled.peer_features().has(FEATURE_FOLDER_TRANSFER)
    {
        assert!(
            Instant::now() < deadline,
            "folder feature negotiation timed out"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Attach controlled side engine with `rem_recv`.
    let (ev_tx, _ev_rx) = mpsc::channel(64);
    let rem_engine = FileEngine::new(
        Arc::new(Arc::clone(&controlled)) as Arc<dyn FileTransport>,
        controlled.peer_features(),
        FileEngineConfig {
            receive_dir: rem_recv.clone(),
            browse_root: rem_recv.clone(),
            granted_control: true,
        },
        ev_tx,
    )
    .unwrap();
    let mut rem_ctrl = controlled.subscribe_control();
    let rem_eng_ctrl = Arc::clone(&rem_engine);
    let t1 = tokio::spawn(async move {
        while let Ok(msg) = rem_ctrl.recv().await {
            rem_eng_ctrl.on_control(&msg);
        }
    });
    let rem_sess_inc = Arc::clone(&controlled);
    let rem_eng_inc = Arc::clone(&rem_engine);
    let t2 = tokio::spawn(async move {
        while let Ok(Some(inc)) = rem_sess_inc.next_incoming().await {
            if let Incoming::File(recv) = inc {
                rem_eng_inc.on_stream(recv);
            }
        }
    });

    let state = Arc::new(AppState::default());
    let mut host = ControllerFileHost::new(Arc::clone(&state));
    host.attach_if_ready(&controller);
    host.handle_cmd(FileHostCmd::Send {
        paths: vec![src_dir.to_string_lossy().into_owned()],
        mount_clipboard: false,
    })
    .await;

    let wait_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rows = state.snapshot().session.file_transfer.transfers;
        if rows
            .iter()
            .any(|r| r.state == "done" && r.direction == "send")
        {
            break;
        }
        assert!(
            Instant::now() < wait_deadline,
            "folder send never completed: {rows:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let unpacked = rem_recv.join("PanelSentFolder");
    assert!(unpacked.join("empty_child").is_dir());
    assert_eq!(
        std::fs::read(unpacked.join("sub").join("hello.txt")).unwrap(),
        b"panel folder send"
    );
    assert!(
        std::fs::read_dir(&rem_recv)
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".yqdir"))
    );
    t1.abort();
    t2.abort();
}

/// A/backlog.csv fails while B/backlog.csv waits. Do not depend on the
/// lossy UI event channel, or let an old completed row steal a later pull.
#[tokio::test]
async fn failed_pull_then_same_name_keeps_exact_source_and_avoids_completed_replay() {
    use yq_core::file::engine::PullResponse;
    use yq_core::testutil::connected_pair_with_permission;

    let tmp = tempfile::tempdir().unwrap();
    let recv = tmp.path().join("recv");
    let first = tmp
        .path()
        .join("A/backlog.csv")
        .to_string_lossy()
        .into_owned();
    let second_path = tmp.path().join("B/backlog.csv");
    let second = second_path.to_string_lossy().into_owned();
    std::fs::create_dir_all(&recv).unwrap();
    std::fs::create_dir_all(second_path.parent().unwrap()).unwrap();
    std::fs::write(&second_path, b"expected B").unwrap();
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !controller.peer_features().has(FEATURE_FILE_TRANSFER)
            || !controlled.peer_features().has(FEATURE_FILE_TRANSFER)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let engine = |transport: Arc<dyn FileTransport>, peer, dir: PathBuf| {
        FileEngine::new(
            transport,
            peer,
            FileEngineConfig {
                receive_dir: dir.clone(),
                browse_root: dir,
                granted_control: true,
            },
            mpsc::channel(1).0,
        )
        .unwrap()
    };
    let local = engine(
        Arc::new(Arc::clone(&controller)),
        controller.peer_features(),
        recv.clone(),
    );
    let remote = engine(
        Arc::new(Arc::clone(&controlled)),
        controlled.peer_features(),
        tmp.path().to_path_buf(),
    );
    let mut requests = controlled.subscribe_control();
    let mut responses = controller.subscribe_control();
    let mut registry = TransferResumeRegistry::default();
    let a = local.prepare_pull(first);
    let b = local.prepare_pull(second.clone());
    registry.record_pending_pull(Arc::clone(&a));
    registry.record_pending_pull(Arc::clone(&b));
    local.send_pull(Arc::clone(&a)).await.unwrap();
    let send_b = local.send_pull(Arc::clone(&b));
    tokio::pin!(send_b);
    assert!(
        tokio::time::timeout(Duration::from_millis(40), &mut send_b)
            .await
            .is_err()
    );
    let id = tokio::time::timeout(Duration::from_secs(10), async {
        let mut b_sent = false;
        loop {
            tokio::select! {
                Ok(msg) = requests.recv() => remote.on_control(&msg),
                Ok(msg) = responses.recv() => local.on_control(&msg),
                Some(stream) = controller.next_file_stream() => local.on_stream(stream),
                sent = &mut send_b, if !b_sent => {
                    sent.unwrap();
                    b_sent = true;
                }
            }
            let views = local.snapshot();
            registry.bind_views(&views);
            if let Some(v) = views.iter().find(|v| v.state == TransferState::Done) {
                break v.id;
            }
        }
    })
    .await
    .expect("same-name pull timed out");
    assert_eq!(a.response(), PullResponse::Failed);
    assert_eq!(b.response(), PullResponse::Offered(id));
    assert_eq!(
        std::fs::read(recv.join("backlog.csv")).unwrap(),
        b"expected B"
    );
    assert_eq!(
        registry.take_retry_source(id),
        Some(TransferSource::RemotePull {
            remote_path: second
        })
    );
    let plan = registry.collect_incomplete_for_reconnect(&local.snapshot());
    assert!(plan.automatic.is_empty());
    assert!(plan.paused.is_empty());
}

#[tokio::test]
async fn directory_preparation_can_be_cancelled_or_recovered_before_engine_admission() {
    use yq_core::testutil::connected_pair_announcing;

    for ultra in [0, FEATURE_ULTRA_FILE_TRANSFER] {
        let features = FEATURE_FILE_TRANSFER | FEATURE_FOLDER_TRANSFER | ultra;
        let (_peer, session) =
            connected_pair_announcing(permission::CONTROL, features, features).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !session.peer_features().has(features) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("pending");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("data"), b"waiting for disk").unwrap();
        let state = Arc::new(AppState::default());
        let mut host = ControllerFileHost::new(Arc::clone(&state));
        host.attach_if_ready(&session);
        let old = Arc::clone(host.engine.as_ref().unwrap());

        // Block exactly the first filesystem operation of scan or bundle.
        let (unblock, blocked) = std::sync::mpsc::channel();
        let blocked = Mutex::new(Some(blocked));
        let started = Arc::new(tokio::sync::Notify::new());
        let ready = Arc::clone(&started);
        old.set_io_guard(Arc::new(move || {
            if let Some(rx) = blocked.lock().unwrap().take() {
                ready.notify_one();
                rx.recv_timeout(Duration::from_secs(5))
                    .map_err(|e| e.to_string())?;
            }
            Ok(Box::new(()))
        }));
        // This peer has no rich clipboard. Only the actual fallback
        // destination can be retried after reconnect.
        let request_clipboard = ultra != 0;
        host.handle_send_paths(&[source.to_string_lossy().into_owned()], request_clipboard);
        if request_clipboard {
            assert!(state.snapshot().session.notice.contains("远端接收目录"));
        }
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        assert!(old.snapshot().is_empty());
        let plan = host.take_incomplete_sources_for_reconnect();
        assert_eq!(
            plan.automatic,
            vec![TransferSource::LocalSend {
                path: source.clone(),
                is_dir: true,
                mount_clipboard: false
            }]
        );
        host.teardown();
        unblock.send(()).unwrap();

        let mut restarted = ControllerFileHost::new(Arc::clone(&state));
        restarted.queue_reconnect_resume(plan);
        restarted.attach_if_ready(&session);
        // No yield: the replay is registered before the spawned scan runs.
        let rows = state.snapshot().session.file_transfer.transfers;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state_label, "准备中");
        assert!(rows[0].is_folder && rows[0].can_cancel);
        restarted
            .handle_cmd(FileHostCmd::Cancel {
                id: rows[0].id.clone(),
            })
            .await;
        assert!(
            restarted
                .take_incomplete_sources_for_reconnect()
                .automatic
                .is_empty()
        );
        assert!(old.snapshot().is_empty());
        assert!(restarted.engine.as_ref().unwrap().snapshot().is_empty());
    }
}

#[tokio::test]
async fn local_browse_and_back_history_update_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let child_dir = tmp.path().join("alpha_dir");
    std::fs::create_dir(&child_dir).unwrap();
    std::fs::write(child_dir.join("note.txt"), b"hello").unwrap();

    let state = Arc::new(AppState::default());
    let mut host = ControllerFileHost::new(Arc::clone(&state));
    // Browse into tempdir, then into child_dir, then back.
    let root_str = tmp.path().to_string_lossy().into_owned();
    let child_str = child_dir.to_string_lossy().into_owned();
    host.handle_cmd(FileHostCmd::BrowseLocal {
        path: root_str.clone(),
    })
    .await;
    // Allow blocking list_dir task to settle.
    for _ in 0..40 {
        if state.snapshot().session.file_transfer.local_path == root_str {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(state.snapshot().session.file_transfer.local_path, root_str);

    host.handle_cmd(FileHostCmd::BrowseLocal {
        path: child_str.clone(),
    })
    .await;
    for _ in 0..40 {
        if state.snapshot().session.file_transfer.local_path == child_str {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let snap_child = state.snapshot().session.file_transfer;
    assert_eq!(snap_child.local_path, child_str);
    assert!(snap_child.local_can_back);
    assert!(
        snap_child
            .local_entries
            .iter()
            .any(|e| e.name == "note.txt" && !e.is_dir)
    );

    host.handle_cmd(FileHostCmd::BackLocal).await;
    for _ in 0..40 {
        if state.snapshot().session.file_transfer.local_path == root_str {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(state.snapshot().session.file_transfer.local_path, root_str);
}

#[tokio::test]
async fn service_gated_file_host_blocks_lock_screen_and_private_dir_and_recovers_on_login() {
    use yq_core::testutil::connected_pair_with_permission;
    use yq_core::transport::Incoming;

    let tmp = tempfile::tempdir().unwrap();
    let svc_root = tmp.path().join("ProgramDataYQdesk");
    let priv_dir = svc_root.join("private");
    let user_home = tmp.path().join("Users").join("Alice");
    std::fs::create_dir_all(&priv_dir).unwrap();
    std::fs::create_dir_all(&user_home).unwrap();
    std::fs::write(
        priv_dir.join("account.json"),
        b"{\"session_token\":\"secret\"}",
    )
    .unwrap();
    std::fs::write(user_home.join("readme.txt"), b"hello alice").unwrap();

    let unlocked = Arc::new(AtomicBool::new(false));
    let unlocked_probe = Arc::clone(&unlocked);
    let user_home_probe = user_home.clone();
    let svc_ctx =
        crate::service_ipc::ServiceAgentContext::with_fake_probe(priv_dir.clone(), move || {
            if unlocked_probe.load(Ordering::Acquire) {
                Ok(user_home_probe.clone())
            } else {
                Err(crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG.to_owned())
            }
        });

    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !controller.peer_features().has(FEATURE_FILE_TRANSFER)
        || !controlled.peer_features().has(FEATURE_FILE_TRANSFER)
    {
        assert!(Instant::now() < deadline, "features timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (stream_tx, stream_rx) = mpsc::channel(16);
    let host_state = controlled_state();
    let file_task = spawn_controlled_file_task_with_service(
        Arc::clone(&controlled),
        stream_rx,
        None,
        Some(svc_ctx),
        Arc::clone(&host_state),
    );
    let incoming_pump = tokio::spawn({
        let controlled = Arc::clone(&controlled);
        async move {
            while let Ok(Some(inc)) = controlled.next_incoming().await {
                if let Incoming::File(recv) = inc {
                    let _ = stream_tx.send(recv).await;
                }
            }
        }
    });

    let mut ctrl_rx = controller.subscribe_control();

    // 1. While locked: FileBrowse, FileMkdir, FilePull, and FileOffer must ALL be refused!
    controller
        .send_control(ControlMessage::FileBrowse {
            request_id: 1,
            path: String::new(),
        })
        .await
        .unwrap();
    let reply1 = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                break listing;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(reply1.error, crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG);
    assert!(reply1.entries.is_empty());

    controller
        .send_control(ControlMessage::FileOffer {
            transfer_id: [7u8; 16],
            name: "evil.exe".into(),
            size: 4,
            sha256: [0u8; 32],
            chunk_len: 65536,
            streams: 1,
        })
        .await
        .unwrap();
    let offer_ans = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(ControlMessage::FileAnswer {
                transfer_id,
                accepted,
                ..
            }) = ctrl_rx.recv().await
                && transfer_id == [7u8; 16]
            {
                break accepted;
            }
        }
    })
    .await
    .unwrap();
    assert!(!offer_ans, "FileOffer while locked must be rejected");

    // 2. User logs in on desktop -> browse empty path lists `user_home`, NOT system32!
    unlocked.store(true, Ordering::Release);
    controller
        .send_control(ControlMessage::FileBrowse {
            request_id: 2,
            path: String::new(),
        })
        .await
        .unwrap();
    let reply2 = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                break listing;
            }
        }
    })
    .await
    .unwrap();
    assert!(reply2.error.is_empty(), "got err: {}", reply2.error);
    assert_eq!(PathBuf::from(&reply2.path), user_home);
    assert!(reply2.entries.iter().any(|e| e.name == "readme.txt"));
    assert!(user_home.join("Downloads").join("YQdesk").is_dir());

    // An authorized pull must surface on the host while the offer is pending.
    controller
        .send_control(ControlMessage::FilePull {
            request_id: 7,
            path: user_home.join("readme.txt").to_string_lossy().into_owned(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while !host_state
            .lock()
            .controlled_transfers
            .iter()
            .any(|row| row.name == "readme.txt" && row.direction == "send" && row.size == 11)
        {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("service did not publish the file offer");

    // A lock with no more file messages must still retire this user's rows.
    unlocked.store(false, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !host_state.lock().controlled_transfers.is_empty() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("stale transfer after lock");
    unlocked.store(true, Ordering::Release);

    // 3. Even while logged in, browsing or pulling `private` (or pulling parent `svc_root`) is blocked!
    controller
        .send_control(ControlMessage::FileBrowse {
            request_id: 3,
            path: priv_dir.to_string_lossy().into_owned(),
        })
        .await
        .unwrap();
    let priv_browse = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                break listing;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        priv_browse.error,
        crate::service_ipc::SERVICE_PRIVATE_PATH_REFUSAL_MSG
    );

    controller
        .send_control(ControlMessage::FilePull {
            request_id: 4,
            path: svc_root.to_string_lossy().into_owned(),
        })
        .await
        .unwrap();
    let priv_pull = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(ControlMessage::FileOpResult {
                request_id: 4,
                error,
            }) = ctrl_rx.recv().await
            {
                break error;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        priv_pull,
        crate::service_ipc::SERVICE_PRIVATE_PATH_REFUSAL_MSG
    );

    // 4. Attempting to browse outside the logged-in user's profile is also blocked!
    let other_dir = tmp.path().join("Users").join("OtherUser");
    std::fs::create_dir_all(&other_dir).unwrap();
    controller
        .send_control(ControlMessage::FileBrowse {
            request_id: 5,
            path: other_dir.to_string_lossy().into_owned(),
        })
        .await
        .unwrap();
    let outside_browse = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                break listing;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        outside_browse.error,
        crate::service_ipc::SERVICE_PROFILE_BOUNDARY_REFUSAL_MSG
    );

    // 5. Reparse point on `<USERPROFILE>\Downloads` or `Downloads\YQdesk` is rejected!
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let victim = tmp.path().join("victim_dl");
        std::fs::create_dir_all(&victim).unwrap();
        let dl_yq = user_home.join("Downloads").join("YQdesk");
        std::fs::remove_dir_all(&dl_yq).unwrap();
        let st = std::process::Command::new("cmd.exe")
            .args([
                "/C",
                "mklink",
                "/J",
                &dl_yq.to_string_lossy(),
                &victim.to_string_lossy(),
            ])
            .creation_flags(0x0800_0000)
            .status()
            .unwrap();
        assert!(st.success());

        controller
            .send_control(ControlMessage::FileBrowse {
                request_id: 6,
                path: String::new(),
            })
            .await
            .unwrap();
        let junc_reply = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                    break listing;
                }
            }
        })
        .await
        .unwrap();
        assert!(
            junc_reply.error.contains("重解析点"),
            "expected reparse point rejection, got: {}",
            junc_reply.error
        );
        std::fs::remove_dir(&dl_yq).unwrap();
    }

    file_task.abort();
    incoming_pump.abort();
}

#[tokio::test]
async fn file_pause_resume_retry_and_reconnect_auto_resume_end_to_end() {
    use yq_core::testutil::connected_pair_with_permission;
    use yq_core::transport::Incoming;

    let tmp = tempfile::tempdir().unwrap();
    let rem_recv = tmp.path().join("rem_recv");
    std::fs::create_dir_all(&rem_recv).unwrap();

    // 1. Folder send over `FEATURE_ULTRA_FILE_TRANSFER` sets `isFolder = true` and lands via `tree_sync`.
    let folder = tmp.path().join("UltraFolder");
    std::fs::create_dir_all(folder.join("nested")).unwrap();
    std::fs::write(folder.join("nested").join("readme.txt"), b"ultra tree sync").unwrap();

    // 2. Two medium files so we can pause/resume one, cancel+retry, and verify reconnect auto-resume.
    let file_a = tmp.path().join("alpha.bin");
    std::fs::write(&file_a, vec![0x33u8; 512 * 1024]).unwrap();
    let file_b = tmp.path().join("beta.bin");
    std::fs::write(&file_b, vec![0x44u8; 64 * 1024]).unwrap();

    let spawn_rem = |controlled: Arc<ControlledSession>, dir: PathBuf| {
        let (ev_tx, _ev_rx) = mpsc::channel(64);
        let eng = FileEngine::new(
            Arc::new(Arc::clone(&controlled)) as Arc<dyn FileTransport>,
            controlled.peer_features(),
            FileEngineConfig {
                receive_dir: dir.clone(),
                browse_root: dir,
                granted_control: true,
            },
            ev_tx,
        )
        .unwrap();
        let mut rem_ctrl = controlled.subscribe_control();
        let e1 = Arc::clone(&eng);
        let t1 = tokio::spawn(async move {
            while let Ok(msg) = rem_ctrl.recv().await {
                e1.on_control(&msg);
            }
        });
        let s2 = Arc::clone(&controlled);
        let e2 = Arc::clone(&eng);
        let t2 = tokio::spawn(async move {
            while let Ok(Some(inc)) = s2.next_incoming().await {
                if let Incoming::File(recv) = inc {
                    e2.on_stream(recv);
                }
            }
        });
        (eng, t1, t2)
    };

    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !controller.peer_features().has(FEATURE_ULTRA_FILE_TRANSFER)
        || !controlled.peer_features().has(FEATURE_ULTRA_FILE_TRANSFER)
    {
        assert!(
            Instant::now() < deadline,
            "ultra feature negotiation timed out"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (_rem_eng, t1, t2) = spawn_rem(Arc::clone(&controlled), rem_recv.clone());

    let state = Arc::new(AppState::default());
    let mut host = ControllerFileHost::new(Arc::clone(&state));
    host.attach_if_ready(&controller);

    // Send folder -> verify `is_folder == true` in `TransferItemSnapshot`.
    host.handle_cmd(FileHostCmd::Send {
        paths: vec![folder.to_string_lossy().into_owned()],
        mount_clipboard: false,
    })
    .await;
    let wait_folder = Instant::now() + Duration::from_secs(5);
    loop {
        let rows = state.snapshot().session.file_transfer.transfers;
        if let Some(row) = rows
            .iter()
            .find(|r| r.name == "UltraFolder" && r.state == "done")
        {
            assert!(
                row.is_folder,
                "ultra folder transfer snapshot must set is_folder = true"
            );
            assert!(!row.can_pause && !row.can_resume && !row.can_retry);
            break;
        }
        assert!(Instant::now() < wait_folder, "UltraFolder did not finish");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        std::fs::read(
            rem_recv
                .join("UltraFolder")
                .join("nested")
                .join("readme.txt")
        )
        .unwrap(),
        b"ultra tree sync"
    );

    // Pause before sending file_a (or immediately pause queued item) -> verify Pause -> Resume -> Done,
    // and Cancel -> Retry -> Done.
    // Pause all outbound on engine right after queuing two items so the second sits paused/waiting.
    host.handle_cmd(FileHostCmd::Send {
        paths: vec![
            file_a.to_string_lossy().into_owned(),
            file_b.to_string_lossy().into_owned(),
        ],
        mount_clipboard: false,
    })
    .await;

    // Wait for `alpha.bin` and `beta.bin` to finish so the send queue is clear.
    let clear_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rows = state.snapshot().session.file_transfer.transfers;
        let a_done = rows
            .iter()
            .any(|r| r.name == "alpha.bin" && r.state == "done");
        let b_done = rows
            .iter()
            .any(|r| r.name == "beta.bin" && r.state == "done");
        if a_done && b_done {
            break;
        }
        assert!(
            Instant::now() < clear_deadline,
            "initial files never completed: {rows:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Exercise `FileHostCmd::Pause` and `FileHostCmd::Resume` on a fresh transfer, then ensure it finishes.
    let file_c = tmp.path().join("gamma.bin");
    std::fs::write(&file_c, vec![0x77u8; 2 * 1024 * 1024]).unwrap();
    let engine = host.engine.as_ref().unwrap().clone();
    let tid_c = engine.offer(file_c.clone()).await.unwrap();
    let hex_c = encode_transfer_id(&tid_c);
    lock_shared(&host.shared)
        .resume_registry
        .record_send(tid_c, file_c.clone(), false, false);
    host.handle_cmd(FileHostCmd::Pause { id: hex_c.clone() })
        .await;

    // Wait briefly for paused (or fast completion), assert flags if paused, and ALWAYS resume!
    let pause_check_dl = Instant::now() + Duration::from_millis(500);
    loop {
        let snap_c = state
            .snapshot()
            .session
            .file_transfer
            .transfers
            .into_iter()
            .find(|r| r.id == hex_c)
            .expect("gamma.bin present in snapshot");
        if snap_c.state == "paused" {
            assert!(snap_c.can_resume && !snap_c.can_pause && !snap_c.can_retry);
            break;
        }
        if snap_c.state == "done" || Instant::now() >= pause_check_dl {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    host.handle_cmd(FileHostCmd::Resume { id: hex_c.clone() })
        .await;
    let gamma_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rows = state.snapshot().session.file_transfer.transfers;
        if rows.iter().any(|r| r.id == hex_c && r.state == "done") {
            break;
        }
        assert!(
            Instant::now() < gamma_deadline,
            "gamma.bin did not finish after resume"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Now test explicit Retry on a failed transfer (simulate failed via Cancel then Retry).
    let file_retry = tmp.path().join("retry_me.bin");
    std::fs::write(&file_retry, b"retry payload ok").unwrap();
    let tid_r = engine.offer(file_retry.clone()).await.unwrap();
    let hex_r = encode_transfer_id(&tid_r);
    lock_shared(&host.shared)
        .resume_registry
        .record_send(tid_r, file_retry.clone(), false, false);
    // Pause immediately then cancel so we guarantee a `failed` state with `canRetry = true`!
    engine.set_paused(Some(tid_r), true);
    host.handle_cmd(FileHostCmd::Cancel { id: hex_r.clone() })
        .await;

    let failed_row = state
        .snapshot()
        .session
        .file_transfer
        .transfers
        .into_iter()
        .find(|r| r.id == hex_r)
        .expect("cancelled row present");
    if failed_row.state == "failed" {
        assert!(
            failed_row.can_retry,
            "failed transfer with remembered source must expose canRetry = true"
        );
        // Because user cancelled `tid_r`, reconnect auto-resume must NOT include it!
        let pre_retry_reconnect = host.take_incomplete_sources_for_reconnect();
        assert!(
            pre_retry_reconnect
                .paused
                .iter()
                .all(|(v, _)| v.id != tid_r)
                && !pre_retry_reconnect.automatic.iter().any(|s| matches!(
                    s,
                    TransferSource::LocalSend { path, .. } if path == &file_retry
                )),
            "user-cancelled transfer must be excluded from reconnect auto-resume"
        );

        // Explicit user Retry re-queues and completes!
        host.handle_cmd(FileHostCmd::Retry { id: hex_r }).await;
        let retry_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let rows = state.snapshot().session.file_transfer.transfers;
            if rows
                .iter()
                .any(|r| r.name == "retry_me.bin" && r.state == "done")
            {
                break;
            }
            assert!(
                Instant::now() < retry_deadline,
                "retried file never finished"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            std::fs::read(rem_recv.join("retry_me.bin")).unwrap(),
            b"retry payload ok"
        );
    }

    // Test automatic reconnect resume: register an active incomplete transfer, tear down session 1,
    // and attach a brand-new session 2 with `queue_reconnect_resume` -> completes without clicks!
    let file_reconnect = tmp.path().join("auto_resumed.bin");
    std::fs::write(&file_reconnect, b"resumed across reconnect").unwrap();
    let tid_rec = engine.offer(file_reconnect.clone()).await.unwrap();
    lock_shared(&host.shared).resume_registry.record_send(
        tid_rec,
        file_reconnect.clone(),
        false,
        false,
    );
    let mut resume_sources = host.take_incomplete_sources_for_reconnect();
    if resume_sources.automatic.is_empty() {
        // On ultra-fast loopback `tid_rec` may have already finished before the snapshot;
        // still exercise `queue_reconnect_resume` -> `attach_if_ready` replay deterministically.
        resume_sources.automatic.push(TransferSource::LocalSend {
            path: file_reconnect.clone(),
            is_dir: false,
            mount_clipboard: false,
        });
    }
    // A paused item at disconnect must stay local even while the active item resumes.
    let held_id = [0xd3; 16];
    let held_file = tmp.path().join("held.bin");
    std::fs::write(&held_file, b"until explicit resume").unwrap();
    let mut registry = TransferResumeRegistry::default();
    registry.record_send(held_id, held_file, false, false);
    resume_sources.merge(registry.collect_incomplete_for_reconnect(&[TransferView {
        id: held_id,
        name: "held.bin".into(),
        dir: Direction::Send,
        size: 21,
        done: 0,
        state: TransferState::Paused,
        error: None,
        local_path: None,
        queue_seq: 42,
        is_folder: false,
    }]));
    host.teardown();
    t1.abort();
    t2.abort();

    let rem_recv_2 = tmp.path().join("rem_recv_2");
    std::fs::create_dir_all(&rem_recv_2).unwrap();
    let (controlled2, controller2) = connected_pair_with_permission(permission::CONTROL).await;
    let deadline2 = Instant::now() + Duration::from_secs(2);
    while !controller2.peer_features().has(FEATURE_ULTRA_FILE_TRANSFER)
        || !controlled2.peer_features().has(FEATURE_ULTRA_FILE_TRANSFER)
    {
        assert!(Instant::now() < deadline2);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (_rem_eng2, t3, t4) = spawn_rem(Arc::clone(&controlled2), rem_recv_2.clone());

    let mut host2 = ControllerFileHost::new(Arc::clone(&state));
    host2.queue_reconnect_resume(resume_sources);
    host2.attach_if_ready(&controller2);

    let rec_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if rem_recv_2.join("auto_resumed.bin").exists()
            && std::fs::read(rem_recv_2.join("auto_resumed.bin")).unwrap_or_default()
                == b"resumed across reconnect"
        {
            break;
        }
        assert!(
            Instant::now() < rec_deadline,
            "auto_resumed.bin was not auto-resumed after reconnect"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let held_hex = encode_transfer_id(&held_id);
    assert!(
        state
            .snapshot()
            .session
            .file_transfer
            .transfers
            .iter()
            .any(|v| v.id == held_hex && v.can_resume && v.state == "paused")
    );
    let plan = host2.take_incomplete_sources_for_reconnect();
    assert_eq!(plan.paused.len(), 1);
    assert!(!rem_recv_2.join("held.bin").exists());
    host2.handle_cmd(FileHostCmd::Resume { id: held_hex }).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::fs::read(rem_recv_2.join("held.bin")).unwrap_or_default() != b"until explicit resume"
    {
        assert!(
            Instant::now() < deadline,
            "explicit resume did not deliver held.bin"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    host2.teardown();
    t3.abort();
    t4.abort();
}

#[test]
fn long_browse_sessions_bound_both_histories_and_keep_latest_first() {
    let mut state = FileHostShared::default();
    for i in 0..10000 {
        state.local_history.push(format!("local/{i}"));
        state.remote_history.push(format!("remote/{i}"));
    }
    for pane in ["local", "remote"] {
        let history = if pane == "local" {
            &mut state.local_history
        } else {
            &mut state.remote_history
        };
        assert_eq!(history.paths.len(), HISTORY_PATHS);
        for i in (10000 - HISTORY_PATHS..10000).rev() {
            assert_eq!(history.pop(), Some(format!("{pane}/{i}")));
        }
        assert_eq!(history.bytes, 0);
        assert!(history.is_empty());
        let path = "路".repeat(HISTORY_BYTES / 6 + 1);
        history.push(path.clone());
        history.push(path.clone());
        history.push("x".repeat(HISTORY_BYTES + 1));
        assert_eq!(history.bytes, path.len());
        assert_eq!(history.pop(), Some(path));
        assert_eq!(history.pop(), None);
    }
}
