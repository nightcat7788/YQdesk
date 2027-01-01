use super::*;
use std::mem::offset_of;
use std::time::Instant;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IStream, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::ReleaseStgMedium;
use windows::Win32::UI::Shell::{FILEDESCRIPTORW, FILEGROUPDESCRIPTORW};
use yq_platform_windows::clipboard_stream::{
    VirtualClipboardDataObject, cf_file_contents, cf_file_descriptor_w,
};

#[derive(Clone)]
struct CapturedMount {
    batch_id: u64,
    entries: Arc<Vec<ValidatedVirtualEntry>>,
    chunk_timeout: Duration,
    callbacks: Arc<dyn VirtualStreamCallbacks>,
}

#[derive(Default)]
struct InMemoryTestMounter {
    latest: Mutex<Option<CapturedMount>>,
}

impl InMemoryTestMounter {
    fn instantiate_com(&self) -> Option<windows::Win32::System::Com::IDataObject> {
        let m = self.latest.lock().unwrap().clone()?;
        Some(VirtualClipboardDataObject::create_com_object(
            m.batch_id,
            m.entries,
            m.chunk_timeout,
            m.callbacks,
        ))
    }
}

impl VirtualClipboardMounter for InMemoryTestMounter {
    fn mount_virtual(
        &self,
        batch_id: u64,
        entries: Arc<Vec<ValidatedVirtualEntry>>,
        chunk_timeout: Duration,
        callbacks: Arc<dyn VirtualStreamCallbacks>,
        _local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
        *self.latest.lock().unwrap() = Some(CapturedMount {
            batch_id,
            entries,
            chunk_timeout,
            callbacks,
        });
        Box::pin(async { Ok(()) })
    }

    fn revoke_if_current(&self) {
        *self.latest.lock().unwrap() = None;
    }
}

#[tokio::test]
async fn controlled_virtual_progress_follows_reads_and_clears_on_cancel_or_disconnect() {
    let (_enabled, enabled) = watch::channel(true);
    let (tx, _rx) = mpsc::channel(16);
    let (host, pump) = VirtualClipboardHost::new_controlled(
        None,
        tx,
        None,
        enabled,
        Arc::new(InMemoryTestMounter::default()),
    );
    host.handle_wire_message(ClipboardMessage::VirtualEntriesOffer {
        batch_id: 12,
        entries: vec![ClipboardVirtualEntry {
            rel_path: "private.txt".into(),
            size: 100,
            is_dir: false,
        }],
    })
    .await;
    assert!(host.controlled_transfers().is_empty());
    let (id, _) = host.open_stream(12, 0, 100).unwrap();
    host.on_bytes_read(12, 0, 25, false);
    let rows = host.controlled_transfers();
    assert_eq!(rows[0].direction, "recv");
    assert_eq!(rows[0].progress, 0.25);
    assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
    host.on_stream_dropped(12, 0, id, true);
    assert!(host.controlled_transfers().is_empty());
    let (id, _) = host.open_stream(12, 0, 100).unwrap();
    host.on_bytes_read(12, 0, 100, true);
    host.on_stream_dropped(12, 0, id, false);
    assert_eq!(host.controlled_transfers()[0].state, "done");
    host.abort_all_and_revoke();
    assert!(host.controlled_transfers().is_empty());
    pump.abort();
}

async fn wait_for_phase(state: &AppState, want: &str) -> ClipboardSyncSnapshot {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = state.snapshot().session.clipboard_sync;
        if snap.phase == want {
            return snap;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for phase {want:?}, got {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidirectional_virtual_clipboard_streams_multichunk_tree_via_com_and_blocks_reparse_or_arbitrary_read()
 {
    let tmp = tempfile::tempdir().unwrap();
    let src_root = tmp.path().join("SrcBundle");
    std::fs::create_dir_all(src_root.join("sub")).unwrap();
    // 0-byte empty file inside directory tree: Explorer reads FILEDESCRIPTORW and skips
    // calling GetData(CFSTR_FILECONTENTS) for 0-byte files!
    let empty_keep = src_root.join("sub").join(".gitkeep");
    std::fs::write(&empty_keep, b"").unwrap();
    // 600 KiB payload -> spans 3 chunks (`256 KiB + 256 KiB + 88 KiB`), testing credit flow!
    let big_payload: Vec<u8> = (0..(600 * 1024))
        .map(|i| ((i * 7 + 3) % 251) as u8)
        .collect();
    let big_file = src_root.join("sub").join("dataset.bin");
    std::fs::write(&big_file, &big_payload).unwrap();
    let small_file = tmp.path().join("note.txt");
    std::fs::write(&small_file, b"zero-prestage-ok").unwrap();

    // Also plant an NTFS directory junction inside `SrcBundle` pointing outside -> must be skipped!
    let secret_outside = tmp.path().join("outside_secret");
    std::fs::create_dir_all(&secret_outside).unwrap();
    std::fs::write(secret_outside.join("secret.key"), b"TOP_SECRET").unwrap();
    let junc = src_root.join("junction_escape");
    assert!(
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junc)
            .arg(&secret_outside)
            .output()
            .unwrap()
            .status
            .success()
    );

    let state = Arc::new(AppState::default());
    let (ctrl_en_tx, ctrl_en_rx) = watch::channel(true);
    let (_rem_en_tx, rem_en_rx) = watch::channel(true);
    let (c2r_tx, c2r_rx) = mpsc::channel(64);
    let (r2c_tx, r2c_rx) = mpsc::channel(64);
    let (ctrl_base_tx, _ctrl_base_rx) = mpsc::channel(16);
    let (rem_base_tx, _rem_base_rx) = mpsc::channel(16);

    let ctrl_mounter = Arc::new(InMemoryTestMounter::default());
    let rem_mounter = Arc::new(InMemoryTestMounter::default());

    let (mut ctrl_host, ctrl_pump) = VirtualClipboardHost::new_controller(
        Arc::clone(&state),
        c2r_tx,
        None,
        ctrl_en_rx,
        ctrl_mounter.clone(),
        None,
    );
    ctrl_host.set_chunk_timeout_for_test(Duration::from_millis(400));

    let (rem_host, rem_pump) =
        VirtualClipboardHost::new_controlled(None, r2c_tx, None, rem_en_rx, rem_mounter);

    let r1 = tokio::spawn(route_incoming_clipboard(
        r2c_rx,
        ctrl_base_tx,
        Arc::clone(&ctrl_host),
    ));
    let r2 = tokio::spawn(route_incoming_clipboard(
        c2r_rx,
        rem_base_tx.clone(),
        Arc::clone(&rem_host),
    ));

    // 1. Controlled user copies `SrcBundle` + `note.txt` -> Controller immediately enters `virtual_ready`!
    rem_host.on_local_files_copied(vec![src_root.clone(), small_file.clone()]);
    let vready = wait_for_phase(&state, "virtual_ready").await;
    assert_eq!(vready.direction, "remote_to_local");
    assert_eq!(vready.primary_path, "");
    assert_eq!(vready.file_count, 3);
    assert_eq!(vready.total_bytes, (big_payload.len() + 16) as u64);

    let data_obj = ctrl_mounter
        .instantiate_com()
        .expect("mounted COM IDataObject");

    // 2. Inspect `CFSTR_FILEDESCRIPTORW`: must have `SrcBundle` (dir), `SrcBundle\sub` (dir),
    //    `SrcBundle\sub\.gitkeep` (0 B file), `SrcBundle\sub\dataset.bin` (file), `note.txt` (file) — and NO `junction_escape`!
    let fgd_fmt = FORMATETC {
        cfFormat: cf_file_descriptor_w(),
        ptd: core::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut fgd_med = unsafe { data_obj.GetData(&fgd_fmt) }.unwrap();
    let mut desc_names = Vec::new();
    unsafe {
        let ptr = GlobalLock(fgd_med.u.hGlobal).cast::<u8>();
        let count = u32::from_le_bytes(*ptr.cast::<[u8; 4]>()) as usize;
        let fds = ptr
            .add(offset_of!(FILEGROUPDESCRIPTORW, fgd))
            .cast::<FILEDESCRIPTORW>();
        for i in 0..count {
            let fd = core::ptr::read_unaligned(fds.add(i));
            let cname = fd.cFileName;
            let end = cname.iter().position(|&u| u == 0).unwrap();
            let s = String::from_utf16_lossy(&cname[..end]);
            let is_dir = (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            desc_names.push((s, is_dir));
        }
        let _ = GlobalUnlock(fgd_med.u.hGlobal);
        ReleaseStgMedium(&mut fgd_med);
    }
    assert_eq!(
        desc_names,
        vec![
            ("SrcBundle".into(), true),
            (r"SrcBundle\sub".into(), true),
            (r"SrcBundle\sub\.gitkeep".into(), false),
            (r"SrcBundle\sub\dataset.bin".into(), false),
            ("note.txt".into(), false),
        ]
    );

    // 3. Simulate Explorer skipping `0 B` `.gitkeep` (`lindex = 2`) and ONLY streaming non-empty
    //    `dataset.bin` (`lindex = 3`) and `note.txt` (`lindex = 4`) through COM `IStream::Read`!
    let host_read_handle = tokio::task::spawn_blocking({
        let data_obj_raw = windows_core::Interface::as_raw(&data_obj) as usize;
        move || {
            // Re-borrow on blocking worker for synchronous COM `IStream::Read` calls.
            let borrowed: &windows::Win32::System::Com::IDataObject = unsafe {
                &*((&raw const data_obj_raw).cast::<windows::Win32::System::Com::IDataObject>())
            };
            let pull = |idx: i32| -> Result<Vec<u8>, windows_core::HRESULT> {
                let fmt = FORMATETC {
                    cfFormat: cf_file_contents(),
                    ptd: core::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: idx,
                    tymed: TYMED_ISTREAM.0 as u32,
                };
                let mut med = unsafe { borrowed.GetData(&fmt) }.map_err(|e| e.code())?;
                unsafe {
                    let stream: &IStream = med.u.pstm.as_ref().unwrap();
                    let mut acc = Vec::new();
                    let mut buf = vec![0u8; 65_536];
                    loop {
                        let mut got = 0u32;
                        let hr =
                            stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut got));
                        if hr.is_err() {
                            ReleaseStgMedium(&mut med);
                            return Err(hr);
                        }
                        if got == 0 {
                            break;
                        }
                        acc.extend_from_slice(&buf[..got as usize]);
                    }
                    ReleaseStgMedium(&mut med);
                    Ok(acc)
                }
            };
            let b1 = pull(3)?;
            let b2 = pull(4)?;
            Ok::<_, windows_core::HRESULT>((b1, b2))
        }
    });
    let (pulled_big, pulled_small) = host_read_handle.await.unwrap().unwrap();
    assert_eq!(pulled_big, big_payload);
    assert_eq!(pulled_small, b"zero-prestage-ok");

    // Capsule MUST transition to `ready` with `(3, 3)` even though `.gitkeep` was skipped!
    let done_snap = wait_for_phase(&state, "ready").await;
    assert_eq!(done_snap.primary_path, "");
    assert_eq!((done_snap.done_count, done_snap.file_count), (3, 3));
    assert_eq!(done_snap.transferred_bytes, done_snap.total_bytes);
    let sent = rem_host.controlled_transfers();
    assert_eq!(sent[0].direction, "send");
    assert_eq!(sent[0].state, "done");
    assert_eq!(sent[0].done_bytes, done_snap.total_bytes);

    // Also verify opening & immediately dropping `0 B` `.gitkeep` (`lindex = 2`) without calling `Read`
    // does NOT falsely flash `"已取消本次粘贴"`.
    {
        let fmt_zero = FORMATETC {
            cfFormat: cf_file_contents(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: 2,
            tymed: TYMED_ISTREAM.0 as u32,
        };
        let mut med_zero = unsafe { data_obj.GetData(&fmt_zero) }.unwrap();
        unsafe {
            ReleaseStgMedium(&mut med_zero);
        }
        assert!(
            !state
                .snapshot()
                .session
                .clipboard_sync
                .message
                .contains("已取消")
        );
    }

    // 4. Red-team TOCTOU check: replace `note.txt` (`lindex = 4`) on sender disk with a symlink/reparse
    //    after `VirtualEntriesOffer` was already issued -> next `IStream::Read` MUST fail with `E_FAIL`!
    std::fs::remove_file(&small_file).unwrap();
    assert!(
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&small_file)
            .arg(&secret_outside)
            .output()
            .unwrap()
            .status
            .success()
    );
    let toctou_handle = tokio::task::spawn_blocking({
        let data_obj_raw = windows_core::Interface::as_raw(&data_obj) as usize;
        move || {
            let borrowed: &windows::Win32::System::Com::IDataObject = unsafe {
                &*((&raw const data_obj_raw).cast::<windows::Win32::System::Com::IDataObject>())
            };
            let fmt = FORMATETC {
                cfFormat: cf_file_contents(),
                ptd: core::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: 4,
                tymed: TYMED_ISTREAM.0 as u32,
            };
            let mut med = unsafe { borrowed.GetData(&fmt) }.unwrap();
            unsafe {
                let stream: &IStream = med.u.pstm.as_ref().unwrap();
                let mut buf = [0u8; 32];
                let mut got = 0u32;
                let hr = stream.Read(buf.as_mut_ptr().cast(), 32, Some(&mut got));
                ReleaseStgMedium(&mut med);
                hr
            }
        }
    });
    let toctou_hr = toctou_handle.await.unwrap();
    assert_eq!(toctou_hr, E_FAIL);

    // Disabling sync revokes mounter cleanly.
    let _ = ctrl_en_tx.send(false);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(ctrl_mounter.instantiate_com().is_none());

    drop(data_obj);
    let _ = std::fs::remove_dir(&junc);
    let _ = std::fs::remove_dir(&small_file);
    ctrl_pump.abort();
    rem_pump.abort();
    r1.abort();
    r2.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ole_clipboard_mounter_and_weak_callbacks_teardown_cleanly_under_500ms_without_cycle_or_self_join()
 {
    let start = Instant::now();
    let state = Arc::new(AppState::default());
    let (_en_tx, en_rx) = watch::channel(true);
    let (out_tx, _out_rx) = mpsc::channel(16);

    // 1. Test `OleClipboardMounter` backed by real `yq-ole-vclip` STA apartment (`OleInitialize` +
    //    live STA `mounted: Some(IDataObject)` retention) & full drop teardown without self-join!
    let ole_mounter = OleClipboardMounter::new_in_memory_sta();
    let (host, pump) = VirtualClipboardHost::new_controller(
        Arc::clone(&state),
        out_tx,
        None,
        en_rx,
        ole_mounter,
        None,
    );
    let weak_host = Arc::downgrade(&host);

    host.handle_wire_message(ClipboardMessage::VirtualEntriesOffer {
        batch_id: 901,
        entries: vec![ClipboardVirtualEntry {
            rel_path: "sta_lifecycle.txt".into(),
            size: 32,
            is_dir: false,
        }],
    })
    .await;
    let snap_after = state.snapshot().session.clipboard_sync;
    assert_eq!(
        snap_after.phase, "virtual_ready",
        "unexpected mount snapshot: {snap_after:?}"
    );

    // Also hold an external COM `IDataObject` constructed with `WeakVirtualCallbacks` across `host` drop
    // (simulating `explorer.exe` / `cbdhsvc` holding a live COM proxy after session disconnect).
    let validated = Arc::new(
        validate_virtual_entries(&[ClipboardVirtualEntry {
            rel_path: "sta_lifecycle.txt".into(),
            size: 32,
            is_dir: false,
        }])
        .unwrap(),
    );
    let lingering_com = VirtualClipboardDataObject::create_com_object(
        901,
        validated,
        Duration::from_millis(50),
        Arc::new(WeakVirtualCallbacks(Arc::downgrade(&host))),
    );

    // Simulate session teardown where `abort_all_and_revoke()` fires async revoke and drops `host`
    // BEFORE `yq-ole-vclip` finishes processing or while `lingering_com` is still alive!
    host.abort_all_and_revoke();
    drop(host);
    let _ = tokio::time::timeout(Duration::from_millis(450), pump)
        .await
        .expect("pump & OleVirtualClipboard teardown must finish within < 500ms without deadlock");

    assert!(
        weak_host.upgrade().is_none(),
        "COM IDataObject must NOT keep VirtualClipboardHost alive via strong cycle"
    );

    // Accessing `CFSTR_FILECONTENTS` on the lingering COM object after session drop fails fast with `E_FAIL`.
    let fmt = FORMATETC {
        cfFormat: cf_file_contents(),
        ptd: core::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: 0,
        tymed: TYMED_ISTREAM.0 as u32,
    };
    let err = match unsafe { lingering_com.GetData(&fmt) } {
        Ok(mut med) => {
            unsafe { ReleaseStgMedium(&mut med) };
            panic!("expected GetData on dropped host to fail with E_FAIL");
        }
        Err(e) => e,
    };
    assert_eq!(err.code(), E_FAIL);
    drop(lingering_com);

    assert!(
        start.elapsed() < Duration::from_millis(500),
        "teardown took {:?}, expected < 500ms",
        start.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smart_dual_mode_virtual_resumable_hint_and_clipboard_pull_resumable_mount_cf_hdrop() {
    use crate::clipboard_host::ControllerClipboardCoordinator;
    use crate::folder_stage::ControlledClipboardStageCoordinator;
    use yq_core::file::{FileEngine, FileEngineConfig, FileEvent, FileTransport};
    use yq_core::protocol::{
        ControlMessage, FEATURE_FILE_TRANSFER, FEATURE_FOLDER_TRANSFER, FEATURE_RICH_CLIPBOARD,
        FEATURE_ULTRA_FILE_TRANSFER, FEATURE_VIRTUAL_CLIPBOARD, our_features, permission,
    };
    use yq_core::testutil::connected_pair_announcing_with_endpoints;
    use yq_core::transport::Incoming;

    let tmp = tempfile::tempdir().unwrap();
    let ctrl_recv = tmp.path().join("ctrl_recv");
    let rem_recv = tmp.path().join("rem_recv");
    let src_root = tmp.path().join("src_root");
    std::fs::create_dir_all(&ctrl_recv).unwrap();
    std::fs::create_dir_all(&rem_recv).unwrap();
    std::fs::create_dir_all(&src_root).unwrap();

    let (controlled_sess, controller_sess, [remote, local]) =
        connected_pair_announcing_with_endpoints(
            permission::CONTROL,
            our_features(),
            our_features(),
        )
        .await;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !controller_sess
        .peer_features()
        .has(FEATURE_ULTRA_FILE_TRANSFER)
        || !controlled_sess
            .peer_features()
            .has(FEATURE_ULTRA_FILE_TRANSFER)
    {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let state = Arc::new(AppState::default());
    state.update(|s| {
        s.session.phase = "connected".to_owned();
        s.session.clipboard_on = true;
    });

    // Wire VirtualClipboardHosts over in-memory clipboard channels.
    let (c2r_tx, c2r_rx) = mpsc::channel::<ClipboardMessage>(64);
    let (r2c_tx, r2c_rx) = mpsc::channel::<ClipboardMessage>(64);
    let (c_base_tx, _c_base_rx) = mpsc::channel::<ClipboardMessage>(16);
    let (r_base_tx, _r_base_rx) = mpsc::channel::<ClipboardMessage>(16);
    let (_ctrl_en_tx, ctrl_en_rx) = watch::channel(true);
    let (_rem_en_tx, rem_en_rx) = watch::channel(true);
    let (ctrl_lw_tx, mut ctrl_lw_rx) = mpsc::channel::<ClipboardLocalWrite>(16);
    let (rem_lw_tx, _rem_lw_rx) = mpsc::channel::<ClipboardLocalWrite>(16);

    let mounted_cf_hdrop: Arc<Mutex<Vec<Vec<PathBuf>>>> = Arc::new(Mutex::new(Vec::new()));
    let mounted_sink = Arc::clone(&mounted_cf_hdrop);
    let lw_task = tokio::spawn(async move {
        while let Some(write) = ctrl_lw_rx.recv().await {
            if let ClipboardLocalWrite::Files { paths, reply } = write {
                mounted_sink.lock().unwrap().push(paths);
                if let Some(tx) = reply {
                    let _ = tx.send(Ok(()));
                }
            }
        }
    });

    let ctrl_mounter = Arc::new(InMemoryTestMounter::default());
    let rem_mounter = Arc::new(InMemoryTestMounter::default());
    let (ctrl_vhost, ctrl_vpump) = VirtualClipboardHost::new_controller(
        Arc::clone(&state),
        c2r_tx,
        Some(ctrl_lw_tx.clone()),
        ctrl_en_rx,
        Arc::clone(&ctrl_mounter) as Arc<dyn VirtualClipboardMounter>,
        None,
    );
    let (rem_vhost, rem_vpump) = VirtualClipboardHost::new_controlled(
        None,
        r2c_tx,
        Some(rem_lw_tx.clone()),
        rem_en_rx,
        Arc::clone(&rem_mounter) as Arc<dyn VirtualClipboardMounter>,
    );
    ctrl_vhost.set_peer_ultra_fn(Arc::new(|| true));
    rem_vhost.set_peer_ultra_fn(Arc::new(|| true));
    rem_vhost.set_resumable_hint_min_bytes_for_test(1024);

    let r1 = tokio::spawn(route_incoming_clipboard(
        r2c_rx,
        c_base_tx,
        Arc::clone(&ctrl_vhost),
    ));
    let r2 = tokio::spawn(route_incoming_clipboard(
        c2r_rx,
        r_base_tx,
        Arc::clone(&rem_vhost),
    ));

    // Wire FileEngines + clipboard coordinators on both ends.
    let (ctrl_fe_tx, mut ctrl_fe_rx) = mpsc::channel::<FileEvent>(64);
    let (rem_fe_tx, _rem_fe_rx) = mpsc::channel::<FileEvent>(64);
    let ctrl_engine = FileEngine::new(
        Arc::new(Arc::clone(&controller_sess)) as Arc<dyn FileTransport>,
        controller_sess.peer_features(),
        FileEngineConfig {
            receive_dir: ctrl_recv.clone(),
            browse_root: ctrl_recv.clone(),
            granted_control: true,
        },
        ctrl_fe_tx,
    )
    .unwrap();
    let rem_engine = FileEngine::new(
        Arc::new(Arc::clone(&controlled_sess)) as Arc<dyn FileTransport>,
        controlled_sess.peer_features(),
        FileEngineConfig {
            receive_dir: rem_recv.clone(),
            browse_root: src_root.clone(),
            granted_control: true,
        },
        rem_fe_tx,
    )
    .unwrap();

    let coord = ControllerClipboardCoordinator::new(Arc::clone(&state));
    coord.set_local_write_sender(Some(ctrl_lw_tx));
    coord.attach_transport_and_engine(
        Arc::new(Arc::clone(&controller_sess)) as Arc<dyn FileTransport>,
        Arc::clone(&ctrl_engine),
        Arc::new(|| true),
    );
    coord.attach_virtual_host(Arc::clone(&ctrl_vhost), Arc::new(|| true));

    let stage_coord = ControlledClipboardStageCoordinator::new_with_service(
        Arc::new(Arc::clone(&controlled_sess)) as Arc<dyn FileTransport>,
        rem_lw_tx,
        None,
        Some(Arc::clone(&rem_vhost)),
    );

    // Control + file stream pumps.
    let mut ctrl_sub = controller_sess.subscribe_control();
    let (ce1, coord1) = (Arc::clone(&ctrl_engine), Arc::clone(&coord));
    let t_c_ctrl = tokio::spawn(async move {
        while let Ok(msg) = ctrl_sub.recv().await {
            ce1.on_control(&msg);
            match msg {
                ControlMessage::ClipboardStageFiles {
                    batch_id,
                    transfer_ids,
                } => coord1.on_resumable_pull_staged(batch_id, transfer_ids),
                ControlMessage::ClipboardFilesMounted {
                    batch_id,
                    ok,
                    message,
                } => coord1.on_remote_files_mounted(batch_id, ok, message),
                _ => {}
            }
        }
    });
    let (cs_s, ce2) = (Arc::clone(&controller_sess), Arc::clone(&ctrl_engine));
    let t_c_str = tokio::spawn(async move {
        while let Some(s) = cs_s.next_file_stream().await {
            ce2.on_stream(s);
        }
    });
    let (ce3, coord3) = (Arc::clone(&ctrl_engine), Arc::clone(&coord));
    let t_c_ev = tokio::spawn(async move {
        while ctrl_fe_rx.recv().await.is_some() {
            coord3.reconcile_with_engine(&ce3);
        }
    });

    let mut rem_sub = controlled_sess.subscribe_control();
    let (re1, sc1) = (Arc::clone(&rem_engine), Arc::clone(&stage_coord));
    let t_r_ctrl = tokio::spawn(async move {
        while let Ok(msg) = rem_sub.recv().await {
            re1.on_control(&msg);
            if let ControlMessage::ClipboardPullResumable { batch_id } = msg {
                let sc = Arc::clone(&sc1);
                let eng = Arc::clone(&re1);
                tokio::spawn(async move {
                    sc.on_pull_resumable(batch_id, eng).await;
                });
            }
        }
    });
    let (rs_s, re2) = (Arc::clone(&controlled_sess), Arc::clone(&rem_engine));
    let t_r_str = tokio::spawn(async move {
        while let Ok(Some(inc)) = rs_s.next_incoming().await {
            if let Incoming::File(s) = inc {
                re2.on_stream(s);
            }
        }
    });

    // Case 1: Large file (> 1 KiB test threshold, !truncated) -> stays virtual_ready with
    // `canPullResumable = true`, `truncated = false`, COM mounter ALSO mounted for Ctrl+V,
    // and clicking `pull_resumable()` downloads over FileEngine & mounts local CF_HDROP!
    let big_file = src_root.join("big_model.bin");
    let big_bytes = vec![0xABu8; 4096];
    std::fs::write(&big_file, &big_bytes).unwrap();
    rem_vhost.on_local_files_copied(vec![big_file.clone()]);

    let snap_large = {
        let dl = Instant::now() + Duration::from_secs(5);
        loop {
            let s = state.snapshot().session.clipboard_sync;
            if s.phase == "virtual_ready" && s.can_pull_resumable {
                break s;
            }
            assert!(
                Instant::now() < dl,
                "timed out waiting for canPullResumable: {s:?}"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    };
    assert!(!snap_large.truncated);
    assert_eq!(snap_large.total_bytes, 4096);
    assert!(
        ctrl_mounter.instantiate_com().is_some(),
        "non-truncated >2GiB batch must keep OLE IDataObject mounted for direct Ctrl+V"
    );

    coord.pull_resumable().unwrap();
    let ready_large = wait_for_phase(&state, "ready").await;
    assert_eq!(ready_large.direction, "remote_to_local");
    assert_eq!(
        std::fs::read(ctrl_recv.join("big_model.bin")).unwrap(),
        big_bytes
    );
    {
        let mounted = mounted_cf_hdrop.lock().unwrap();
        assert_eq!(
            mounted.last().unwrap(),
            &vec![ctrl_recv.join("big_model.bin")]
        );
    }

    // Case 2: Huge directory with 2,055 files (> 2,048 entries, truncated = true) -> emits
    // VirtualResumableHint with exact count (2056 = root + 2055 files), actionable message,
    // and `pull_resumable()` syncs the full directory via zero-temp-disk `tree_sync` & mounts CF_HDROP!
    let huge_dir = src_root.join("HugeTree2055");
    std::fs::create_dir_all(&huge_dir).unwrap();
    for idx in 0..2055u32 {
        std::fs::write(huge_dir.join(format!("f_{idx:04}.txt")), b"x").unwrap();
    }

    let scan_check = scan_virtual_clipboard_offer(std::slice::from_ref(&huge_dir), None).unwrap();
    assert!(scan_check.truncated);
    assert_eq!(scan_check.entries.len(), CLIPBOARD_VIRTUAL_MAX_ENTRIES);
    assert_eq!(scan_check.total_entries, 2056);
    assert_eq!(scan_check.total_bytes, 2055);
    assert_eq!(scan_check.source_roots, vec![huge_dir.clone()]);

    rem_vhost.on_local_files_copied(vec![huge_dir.clone()]);
    let snap_trunc = {
        let dl = Instant::now() + Duration::from_secs(5);
        loop {
            let s = state.snapshot().session.clipboard_sync;
            if s.phase == "virtual_ready" && s.truncated && s.can_pull_resumable {
                break s;
            }
            assert!(
                Instant::now() < dl,
                "timed out waiting for truncated hint: {s:?}"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    };
    assert_eq!(
        snap_trunc.message,
        "远端已复制超大目录（共 2056 项）· 点击断点续传拉取"
    );
    assert_eq!(snap_trunc.file_count, 2056);
    assert_eq!(snap_trunc.total_bytes, 2055);

    coord.pull_resumable().unwrap();
    let ready_trunc = {
        let dl = Instant::now() + Duration::from_secs(20);
        loop {
            let s = state.snapshot().session.clipboard_sync;
            if s.phase == "ready" && s.batch_id == snap_trunc.batch_id {
                break s;
            }
            assert!(
                Instant::now() < dl,
                "timed out waiting for truncated pull ready: {s:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    assert_eq!(ready_trunc.direction, "remote_to_local");
    let landed_dir = ctrl_recv.join("HugeTree2055");
    assert!(landed_dir.is_dir());
    assert_eq!(std::fs::read(landed_dir.join("f_0000.txt")).unwrap(), b"x");
    assert_eq!(std::fs::read(landed_dir.join("f_2054.txt")).unwrap(), b"x");
    {
        let mounted = mounted_cf_hdrop.lock().unwrap();
        assert_eq!(mounted.last().unwrap(), &vec![landed_dir]);
    }

    // Case 3: Non-whitelisted `batch_id` is rejected cleanly with `ClipboardFilesMounted { ok: false }`.
    let mut err_sub = controller_sess.subscribe_control();
    controller_sess
        .send_control(ControlMessage::ClipboardPullResumable { batch_id: 999_999 })
        .await
        .unwrap();
    let rejected = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(ControlMessage::ClipboardFilesMounted {
                batch_id: 999_999,
                ok,
                ..
            }) = err_sub.recv().await
            {
                return ok;
            }
        }
    })
    .await
    .unwrap();
    assert!(!rejected, "non-whitelisted batch_id must be refused");

    // Clean up background tasks.
    let _ = (
        FEATURE_FILE_TRANSFER,
        FEATURE_FOLDER_TRANSFER,
        FEATURE_RICH_CLIPBOARD,
        FEATURE_VIRTUAL_CLIPBOARD,
    );
    let tasks = [
        lw_task, ctrl_vpump, rem_vpump, r1, r2, t_c_ctrl, t_c_str, t_c_ev, t_r_ctrl, t_r_str,
    ];
    for h in &tasks {
        h.abort();
    }
    for h in tasks {
        let _ = h.await;
    }
    controlled_sess.close().await;
    tokio::join!(remote.close(), local.close());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copying_over_128_top_level_files_suppresses_resumable_hint_and_tb_formatting_matches() {
    assert_eq!(format_byte_size(2 * 1024 * 1024 * 1024 * 1024), "2.00 TB");

    let tmp = tempfile::tempdir().unwrap();
    let mut many_roots = Vec::with_capacity(130);
    for i in 0..130u32 {
        let p = tmp.path().join(format!("flat_{i:03}.bin"));
        std::fs::write(&p, vec![0x11u8; 32]).unwrap();
        many_roots.push(p);
    }

    let state = Arc::new(AppState::default());
    let (out_tx, mut out_rx) = mpsc::channel::<ClipboardMessage>(16);
    let (_en_tx, en_rx) = watch::channel(true);
    let mounter = Arc::new(InMemoryTestMounter::default());
    let (host, pump) = VirtualClipboardHost::new_controller(
        Arc::clone(&state),
        out_tx,
        None,
        en_rx,
        mounter,
        None,
    );
    host.set_peer_ultra_fn(Arc::new(|| true));
    // Set tiny threshold (64 B) so 130 * 32 = 4160 B WOULD emit a hint if roots <= 128.
    host.set_resumable_hint_min_bytes_for_test(64);

    host.on_local_files_copied(many_roots);

    let first = tokio::time::timeout(Duration::from_secs(3), out_rx.recv())
        .await
        .expect("VirtualEntriesOffer timed out")
        .expect("channel closed");
    assert!(
        matches!(first, ClipboardMessage::VirtualEntriesOffer { ref entries, .. } if entries.len() == 130),
        "130 top-level files <= 2048 should still send VirtualEntriesOffer for Explorer Ctrl+V"
    );
    // Must NOT emit VirtualResumableHint because top-level roots (130) > MAX_RESUMABLE_CLIPBOARD_ROOTS (128).
    let second = tokio::time::timeout(Duration::from_millis(120), out_rx.recv()).await;
    assert!(
        second.is_err(),
        "must not emit VirtualResumableHint when top-level roots exceed 128: {second:?}"
    );
    assert!(!state.snapshot().session.clipboard_sync.can_pull_resumable);

    pump.abort();
}
