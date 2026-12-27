use super::*;

#[test]
fn resolution_sanitization_even_aligns_clamps_and_normalizes_refresh_hz() {
    for ((w, h), want) in [
        ((0, 0), (640, 480)),
        ((320, 200), (640, 480)),
        ((641, 481), (640, 480)),
        ((1919, 1079), (1918, 1078)),
        ((1920, 1080), (1920, 1080)),
        ((2561, 1601), (2560, 1600)),
        ((4096, 3000), (3840, 2160)),
        ((u16::MAX, u16::MAX), (3840, 2160)),
    ] {
        assert_eq!(sanitize_virtual_resolution(w, h), want);
    }
    for (hz, want) in [
        (0, 60),
        (30, 60),
        (60, 60),
        (75, 60),
        (90, 120),
        (120, 120),
        (131, 120),
        (132, 144),
        (144, 144),
        (240, 144),
    ] {
        assert_eq!(sanitize_virtual_refresh_hz(hz), want);
    }
}

#[test]
fn vdd_signature_classifier_and_missing_inf_helper_behave_safely() {
    assert_eq!(classify_vdd_signature("ROOT\\MttVDD\\0000"), Some("MttVDD"));
    assert_eq!(
        classify_vdd_signature("Virtual Display Driver (HDR)"),
        Some("VirtualDisplay")
    );
    assert_eq!(
        classify_vdd_signature("IddSampleDriver Device"),
        Some("IddSampleDriver")
    );
    assert_eq!(
        classify_vdd_signature("Amyuni USB Mobile Monitor (usbmmidd)"),
        Some("usbmmidd")
    );
    assert_eq!(
        classify_vdd_signature("Parsec Virtual Display Adapter"),
        Some("Parsec VDA")
    );
    assert_eq!(classify_vdd_signature("NVIDIA GeForce RTX 4070"), None);
    assert_eq!(
        classify_vdd_signature("Microsoft Basic Display Adapter"),
        None
    );

    let dir = tempfile::tempdir().unwrap();
    assert_eq!(find_bundled_vdd_inf(dir.path()), None);
    let err = install_bundled_vdd_driver(dir.path()).unwrap_err();
    assert_eq!(err, MISSING_BUNDLED_VDD_MSG);

    // Verify `.inf` discovery picks bundled file when present (without running UAC).
    let vdd_dir = dir.path().join("drivers").join("vdd");
    std::fs::create_dir_all(&vdd_dir).unwrap();
    let inf = vdd_dir.join("MttVDD.inf");
    std::fs::write(&inf, "; dummy inf").unwrap();
    assert_eq!(find_bundled_vdd_inf(dir.path()), Some(inf));
}

#[test]
fn without_vdd_match_and_extend_gracefully_fallback_without_touching_physical_display() {
    let dir = tempfile::tempdir().unwrap();
    let rec_path = display_recovery_path(dir.path());
    let (fake, state) = FakeVddBackend::with_single_physical(false, Some(rec_path.clone()));
    let ctrl = VirtualDisplayController::with_backend(
        dir.path().to_path_buf(),
        Box::new(fake),
        0,
        (1920, 1080),
    );

    let init = ctrl.initial_state(0, (1920, 1080));
    assert_eq!(init.mode, VirtualDisplayMode::Off);
    assert!(!init.driver_ready);

    // MatchClient without VDD: keeps physical screen untouched, no recovery file written.
    let match_out = ctrl.apply_mode(
        VirtualDisplayMode::MatchClient,
        2560,
        1600,
        120,
        0,
        (1920, 1080),
    );
    assert!(!match_out.should_switch_capture);
    assert_eq!(match_out.state.mode, VirtualDisplayMode::Off);
    assert!(!match_out.state.driver_ready);
    assert_eq!(match_out.state.active_display_id, 0);
    assert_eq!(match_out.state.width, 1920);
    assert_eq!(match_out.state.height, 1080);
    assert_eq!(match_out.state.message, MATCH_NO_VDD_MSG);
    assert!(!rec_path.exists());

    // ExtendSecond without VDD: exact contract fallback message, zero display mutation.
    let ext_out = ctrl.apply_mode(
        VirtualDisplayMode::ExtendSecond,
        2560,
        1440,
        60,
        0,
        (1920, 1080),
    );
    assert!(!ext_out.should_switch_capture);
    assert_eq!(ext_out.state.mode, VirtualDisplayMode::Off);
    assert!(!ext_out.state.driver_ready);
    assert_eq!(ext_out.state.message, EXTEND_NO_VDD_MSG);
    assert!(!rec_path.exists());

    let st = state.lock().unwrap();
    assert!(st.ensure_calls.is_empty());
    assert!(!st.physical_mutated);
    assert_eq!(st.outputs.len(), 1);
    assert_eq!(st.outputs[0].width, 1920);
    assert_eq!(st.outputs[0].height, 1080);
}

#[test]
fn match_extend_off_state_machine_persists_atomic_recovery_first_and_restores_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let rec_path = display_recovery_path(dir.path());
    let (fake, state) = FakeVddBackend::with_single_physical(true, Some(rec_path.clone()));
    let ctrl = VirtualDisplayController::with_backend(
        dir.path().to_path_buf(),
        Box::new(fake),
        0,
        (1920, 1080),
    );

    let init = ctrl.initial_state(0, (1920, 1080));
    assert!(init.driver_ready);

    // 1. MatchClient with odd dimensions (2389x1491 @ 119Hz -> sanitized 2388x1490 @ 120Hz).
    let m1 = ctrl.apply_mode(
        VirtualDisplayMode::MatchClient,
        2389,
        1491,
        119,
        0,
        (1920, 1080),
    );
    assert!(m1.should_switch_capture);
    assert_eq!(m1.state.mode, VirtualDisplayMode::MatchClient);
    assert!(m1.state.driver_ready);
    assert_eq!(m1.state.active_display_id, 1);
    assert_eq!(m1.state.width, 2388);
    assert_eq!(m1.state.height, 1490);
    assert!(rec_path.exists());
    assert!(
        state.lock().unwrap().recovery_existed_before_mutation,
        "display_recovery.json must be persisted BEFORE backend mutates displays"
    );
    let on_disk = read_display_recovery_file(dir.path()).unwrap();
    assert_eq!(on_disk.displays.len(), 1);
    assert_eq!(on_disk.displays[0].width, 1920);
    assert_eq!(on_disk.displays[0].height, 1080);

    // 2. ExtendSecond positions virtual secondary screen to the right of primary (x = 1920, y = 0).
    let e1 = ctrl.apply_mode(
        VirtualDisplayMode::ExtendSecond,
        2560,
        1600,
        144,
        m1.state.active_display_id,
        (m1.state.width, m1.state.height),
    );
    assert!(e1.should_switch_capture);
    assert_eq!(e1.state.mode, VirtualDisplayMode::ExtendSecond);
    assert_eq!(e1.state.active_display_id, 1);
    assert_eq!(e1.state.width, 2560);
    assert_eq!(e1.state.height, 1600);
    assert_eq!(
        state.lock().unwrap().ensure_calls.last().copied(),
        Some((2560, 1600, 144, Some((1920, 0))))
    );

    // 3. Switch back to Off: restores original 1920x1080 physical display and deletes recovery file!
    let off = ctrl.apply_mode(
        VirtualDisplayMode::Off,
        1920,
        1080,
        60,
        e1.state.active_display_id,
        (e1.state.width, e1.state.height),
    );
    assert!(off.should_switch_capture);
    assert_eq!(off.state.mode, VirtualDisplayMode::Off);
    assert_eq!(off.state.active_display_id, 0);
    assert_eq!(off.state.width, 1920);
    assert_eq!(off.state.height, 1080);
    assert!(!rec_path.exists());
    assert_eq!(state.lock().unwrap().outputs.len(), 1);
    assert!(!state.lock().unwrap().outputs[0].is_virtual);
}

#[test]
fn headless_fallback_session_guard_drop_and_crash_recovery_self_heal() {
    let dir = tempfile::tempdir().unwrap();
    let rec_path = display_recovery_path(dir.path());

    // Case 1: Headless host (0 physical outputs) + VDD installed -> auto-mounts 1920x1080@60
    // and unmounts + deletes display_recovery.json immediately when SessionVirtualDisplayGuard drops.
    {
        let (fake, state) = FakeVddBackend::headless(true, Some(rec_path.clone()));
        let ctrl = Arc::new(VirtualDisplayController::with_backend(
            dir.path().to_path_buf(),
            Box::new(fake),
            0,
            (1920, 1080),
        ));
        let session_guard = ctrl.session_guard();
        let bg_clone = Arc::clone(&ctrl);

        let mounted = ctrl
            .ensure_headless_fallback()
            .unwrap()
            .expect("headless host with VDD must auto-mount 1920x1080@60");
        assert_eq!(mounted.display_id, 0);
        assert_eq!(
            (mounted.width, mounted.height, mounted.refresh_hz),
            (1920, 1080, 60)
        );
        assert!(rec_path.exists());
        assert!(state.lock().unwrap().recovery_existed_before_mutation);

        // Dropping session_guard restores 0-output topology and deletes display_recovery.json
        // even while bg_clone still lives!
        drop(session_guard);
        assert!(!rec_path.exists());
        assert!(state.lock().unwrap().outputs.is_empty());
        assert_eq!(state.lock().unwrap().restore_calls, 1);

        drop(bg_clone);
        drop(ctrl);
        assert_eq!(state.lock().unwrap().restore_calls, 1);
    }

    // Case 2: Simulated hard crash left stale `display_recovery.json` on disk.
    assert!(!recover_stale_display_with(dir.path(), || {
        panic!("must not open display backend when no recovery file exists")
    }));

    let crashed_record = DisplayRecoveryRecord {
        vdd_mounted_by_session: true,
        backend: "MttVDD".to_owned(),
        displays: vec![SavedDisplayMode {
            device_name: r"\\.\DISPLAY1".to_owned(),
            width: 2560,
            height: 1440,
            bits_per_pel: 32,
            refresh_hz: 144,
            pos_x: 0,
            pos_y: 0,
            is_primary: true,
            is_virtual: false,
        }],
        failed_attempts: 0,
    };
    write_display_recovery_file(dir.path(), &crashed_record).unwrap();
    assert!(rec_path.exists());

    let (fake2, state2) = FakeVddBackend::headless(true, None);
    assert!(recover_stale_display_with(dir.path(), || Box::new(fake2)));
    assert!(!rec_path.exists());
    let st2 = state2.lock().unwrap();
    assert_eq!(st2.restore_calls, 1);
    assert_eq!(st2.outputs.len(), 1);
    assert_eq!((st2.outputs[0].width, st2.outputs[0].height), (2560, 1440));

    // Case 3: Corrupted `display_recovery.json` is cleaned up without panicking.
    std::fs::write(&rec_path, b"{broken json").unwrap();
    assert!(recover_stale_display_with(dir.path(), || {
        panic!("corrupted JSON must not invoke backend")
    }));
    assert!(!rec_path.exists());
}

struct FailingRestoreBackend;

impl VirtualDisplayBackend for FailingRestoreBackend {
    fn detect_driver(&self) -> VddDriverInfo {
        VddDriverInfo {
            supported: true,
            installed: true,
            backend: "FakeFail".to_owned(),
            status_message: String::new(),
        }
    }

    fn list_active_outputs(&mut self) -> Result<Vec<BackendDisplayOutput>, PlatformError> {
        Ok(Vec::new())
    }

    fn capture_original_modes(&mut self) -> Result<Vec<SavedDisplayMode>, PlatformError> {
        Ok(Vec::new())
    }

    fn ensure_virtual_output(
        &mut self,
        _width: u16,
        _height: u16,
        _refresh_hz: u16,
        _extend_right_of: Option<(i32, i32)>,
    ) -> Result<BackendDisplayOutput, PlatformError> {
        Err(PlatformError::Other("transient failure".into()))
    }

    fn restore_display_modes(
        &mut self,
        _record: &DisplayRecoveryRecord,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::Other(
            "transient display restore error".into(),
        ))
    }
}

#[test]
fn stale_display_recovery_keeps_file_on_transient_err_and_deletes_on_ok_or_retry_cap() {
    let dir = tempfile::tempdir().unwrap();
    let rec_path = display_recovery_path(dir.path());
    let record = DisplayRecoveryRecord {
        vdd_mounted_by_session: true,
        backend: "MttVDD".to_owned(),
        displays: vec![SavedDisplayMode {
            device_name: r"\\.\DISPLAY1".to_owned(),
            width: 1920,
            height: 1080,
            bits_per_pel: 32,
            refresh_hz: 60,
            pos_x: 0,
            pos_y: 0,
            is_primary: true,
            is_virtual: false,
        }],
        failed_attempts: 0,
    };
    write_display_recovery_file(dir.path(), &record).unwrap();

    // 1. Transient failure retains display_recovery.json and bumps failed_attempts.
    assert!(!recover_stale_display_with(dir.path(), || {
        Box::new(FailingRestoreBackend)
    }));
    assert!(
        rec_path.exists(),
        "transient restore Err must retain display_recovery.json"
    );
    assert_eq!(
        read_display_recovery_file(dir.path())
            .unwrap()
            .failed_attempts,
        1
    );

    // 2. Subsequent Ok restores and deletes display_recovery.json.
    let (fake_ok, _) = FakeVddBackend::headless(true, None);
    assert!(recover_stale_display_with(dir.path(), || Box::new(fake_ok)));
    assert!(!rec_path.exists());

    // 3. Repeated failures up to DISPLAY_RECOVERY_MAX_ATTEMPTS eventually retire the stale file.
    write_display_recovery_file(dir.path(), &record).unwrap();
    for attempt in 1..DISPLAY_RECOVERY_MAX_ATTEMPTS {
        assert!(!recover_stale_display_with(dir.path(), || {
            Box::new(FailingRestoreBackend)
        }));
        assert!(rec_path.exists());
        assert_eq!(
            read_display_recovery_file(dir.path())
                .unwrap()
                .failed_attempts,
            attempt
        );
    }
    assert!(recover_stale_display_with(dir.path(), || {
        Box::new(FailingRestoreBackend)
    }));
    assert!(
        !rec_path.exists(),
        "must remove stale display_recovery.json once retry cap is exceeded"
    );
}
