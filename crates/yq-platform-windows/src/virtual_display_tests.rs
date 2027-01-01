use super::*;

fn slot(name: &str, attached: bool, usable: bool) -> GdiAdapterInfo {
    GdiAdapterInfo {
        device_name: name.into(),
        friendly_name: String::new(),
        is_primary: false,
        attached,
        is_virtual: true,
        vdd_backend: Some("VirtualDisplay"),
        usable,
        monitor_path: (attached && usable).then(|| format!("monitor-{name}")),
    }
}

#[test]
fn empty_adapter_slots_are_not_targets_and_cannot_hide_a_usable_output() {
    let mut devices = vec![slot("empty", false, false); 10];
    assert!(usable_virtual_adapter(&devices).unwrap().is_none());
    let inactive = probe_virtual_adapters(&devices).unwrap();
    assert!(inactive.installed && !inactive.ready);
    devices.push(slot("available", false, true));
    assert_eq!(
        usable_virtual_adapter(&devices)
            .unwrap()
            .unwrap()
            .device_name,
        "available"
    );
    devices.push(slot("active", true, true));
    assert_eq!(
        usable_virtual_adapter(&devices)
            .unwrap()
            .unwrap()
            .device_name,
        "active"
    );
    devices.push(slot("ambiguous", true, true));
    assert!(usable_virtual_adapter(&devices).is_err());
}

#[test]
fn ambiguous_outputs_block_activation() {
    for devices in [
        vec![slot("a", true, true), slot("b", true, true)],
        vec![slot("a", true, false), slot("b", false, true)],
        vec![slot("a", false, true), slot("b", false, true)],
    ] {
        let probe = probe_virtual_adapters(&devices).unwrap();
        assert!(probe.installed && !probe.ready);
        assert!(prepare_virtual_target(&devices).is_err());
    }
}

#[test]
fn mtt_requires_a_real_output_and_never_masks_another_driver() {
    let mut idle = slot("idle", false, false);
    idle.vdd_backend = Some("MttVDD");
    assert!(
        !probe_virtual_adapters(std::slice::from_ref(&idle))
            .unwrap()
            .ready
    );
    assert!(prepare_virtual_target(std::slice::from_ref(&idle)).is_err());
    for attached in [true, false] {
        let devices = [idle.clone(), slot("other", attached, true)];
        let chosen = prepare_virtual_target(&devices).unwrap();
        assert_eq!(chosen.device_name, "other");
    }
    let mut active = slot("mtt", true, true);
    active.vdd_backend = Some("MttVDD");
    assert!(probe_virtual_adapters(&[active]).unwrap().ready);
}

#[test]
#[ignore = "read-only Windows display readiness probe, requires an interactive desktop"]
fn inspect_virtual_display_readiness() {
    // Match the Windows runner manifest and the service desktop agent.
    // Otherwise DXGI may report logical coordinates on a scaled monitor.
    crate::dpi::enable_per_monitor_v2().unwrap();
    let mut backend = Win32VddBackend::new();
    let before = backend.capture_original_modes().unwrap();
    let driver = backend.detect_driver();
    let adapters = enumerate_gdi_adapters();
    let virtuals: Vec<_> = adapters.iter().filter(|a| a.is_virtual).collect();
    println!(
        "driver={} installed={} ready={} virtual_slots={} usable={} attached={}",
        driver.backend,
        driver.installed,
        driver.ready,
        virtuals.len(),
        virtuals.iter().filter(|a| a.usable).count(),
        virtuals.iter().filter(|a| a.attached).count()
    );
    for output in backend.list_active_outputs().unwrap() {
        println!(
            "active={} virtual={} size={}x{} hz={}",
            output.display_id, output.is_virtual, output.width, output.height, output.refresh_hz
        );
        let mode = before
            .iter()
            .find(|m| m.device_name == output.device_name)
            .unwrap();
        assert_eq!(
            (u32::from(output.width), u32::from(output.height)),
            (mode.width, mode.height)
        );
    }
    assert_eq!(before, backend.capture_original_modes().unwrap());
}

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
        classify_vdd_signature("Virtual Display Driver"),
        Some("MttVDD")
    );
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
        version: 0,
        session_output: None,
        vdd_mounted_by_session: true,
        backend: "MttVDD".to_owned(),
        displays: vec![SavedDisplayMode {
            device_name: r"\\.\DISPLAY1".to_owned(),
            monitor_path: None,
            orientation: None,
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

    // A missing physical screen is not recreated on paper.
    let (missing, _) = FakeVddBackend::headless(true, None);
    assert!(!recover_stale_display_with(dir.path(), || Box::new(
        missing
    )));
    assert!(rec_path.exists());
    let (fake2, state2) = FakeVddBackend::with_single_physical(true, None);
    {
        let mut st = state2.lock().unwrap();
        st.outputs[0].width = 2560;
        st.outputs[0].height = 1440;
        st.outputs[0].refresh_hz = 144;
    }
    assert!(recover_stale_display_with(dir.path(), || Box::new(fake2)));
    assert!(!rec_path.exists());
    let st2 = state2.lock().unwrap();
    assert_eq!(st2.restore_calls, 1);
    assert_eq!(st2.outputs.len(), 1);
    assert_eq!((st2.outputs[0].width, st2.outputs[0].height), (2560, 1440));

    // Case 3: Corrupted `display_recovery.json` is retained and never applied.
    std::fs::write(&rec_path, b"{broken json").unwrap();
    assert!(!recover_stale_display_with(dir.path(), || {
        panic!("corrupted JSON must not invoke backend")
    }));
    assert_eq!(std::fs::read(&rec_path).unwrap(), b"{broken json");
}

struct FailingRestoreBackend(bool);

impl VirtualDisplayBackend for FailingRestoreBackend {
    fn detect_driver(&self) -> VddDriverInfo {
        VddDriverInfo {
            supported: true,
            installed: true,
            ready: true,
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
        if self.0 {
            return Ok(()); // Driver claims success, but the display stays missing.
        }
        Err(PlatformError::Other(
            "transient display restore error".into(),
        ))
    }
}

#[test]
fn stale_display_recovery_preserves_evidence_and_stops_at_the_retry_cap() {
    let dir = tempfile::tempdir().unwrap();
    let rec_path = display_recovery_path(dir.path());
    let record = DisplayRecoveryRecord {
        version: 0,
        session_output: None,
        vdd_mounted_by_session: true,
        backend: "MttVDD".to_owned(),
        displays: vec![SavedDisplayMode {
            device_name: r"\\.\DISPLAY1".to_owned(),
            monitor_path: None,
            orientation: None,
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
        Box::new(FailingRestoreBackend(false))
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

    assert!(!recover_stale_display_with(dir.path(), || Box::new(
        FailingRestoreBackend(true)
    )));
    assert!(rec_path.exists());

    // 2. Subsequent Ok with matching readback deletes display_recovery.json.
    let (fake_ok, _) = FakeVddBackend::with_single_physical(true, None);
    assert!(recover_stale_display_with(dir.path(), || Box::new(fake_ok)));
    assert!(!rec_path.exists());

    // 3. Repeated failures pause automatic retries without erasing the file.
    write_display_recovery_file(dir.path(), &record).unwrap();
    for attempt in 1..=DISPLAY_RECOVERY_MAX_ATTEMPTS {
        assert!(!recover_stale_display_with(dir.path(), || {
            Box::new(FailingRestoreBackend(false))
        }));
        assert!(rec_path.exists());
        assert_eq!(
            read_display_recovery_file(dir.path())
                .unwrap()
                .failed_attempts,
            attempt
        );
    }
    assert!(!recover_stale_display_with(dir.path(), || panic!(
        "must stop retrying"
    )));
    assert!(rec_path.exists());
    let (manual, _) = FakeVddBackend::with_single_physical(true, None);
    assert!(!recover_display_with(dir.path(), Some(&record), || panic!(
        "stale request"
    )));
    let expected = read_display_recovery_file(dir.path()).unwrap();
    assert!(recover_display_with(dir.path(), Some(&expected), || {
        Box::new(manual)
    }));
    assert!(!rec_path.exists());
}

fn fake_controller(dir: &Path) -> (VirtualDisplayController, Arc<Mutex<FakeVddState>>) {
    let (backend, state) =
        FakeVddBackend::with_single_physical(true, Some(display_recovery_path(dir)));
    (
        VirtualDisplayController::with_backend(dir.to_owned(), Box::new(backend), 0, (1920, 1080)),
        state,
    )
}

fn start_virtual(ctrl: &VirtualDisplayController) -> VirtualDisplayOutcome {
    ctrl.apply_mode(
        VirtualDisplayMode::ExtendSecond,
        1600,
        900,
        60,
        0,
        (1920, 1080),
    )
}

fn stop_virtual(ctrl: &VirtualDisplayController) -> VirtualDisplayOutcome {
    ctrl.apply_mode(VirtualDisplayMode::Off, 1920, 1080, 60, 1, (1600, 900))
}

#[test]
fn follow_only_resizes_the_active_session_screen_and_restores_original_layout() {
    let dir = tempfile::tempdir().unwrap();
    let (ctrl, state) = fake_controller(dir.path());
    let physical = state.lock().unwrap().outputs.clone();
    let follow = |id, from, to| ctrl.resize_active_virtual(id, from, to, 60);
    assert!(follow(0, (1920, 1080), (1280, 720)).is_err());
    assert!(!display_recovery_path(dir.path()).exists());
    assert!(start_virtual(&ctrl).should_switch_capture);
    let position = state.lock().unwrap().outputs[1].pos_x;
    assert!(follow(0, (1920, 1080), (1280, 720)).is_err());
    assert!(follow(1, (1920, 1080), (1280, 720)).is_err());
    assert!(follow(1, (1600, 900), (1279, 720)).is_err());
    assert!(follow(1, (1600, 900), (3842, 2160)).is_err());
    for (from, to) in [((1600, 900), (1280, 720)), ((1280, 720), (2560, 1440))] {
        let next = follow(1, from, to).unwrap();
        assert!(next.should_switch_capture);
        assert_eq!(next.state.active_display_id, 1);
        assert_eq!(next.state.mode, VirtualDisplayMode::ExtendSecond);
        assert_eq!((next.state.width, next.state.height), to);
        let guard = state.lock().unwrap();
        assert_eq!(guard.outputs[0], physical[0]);
        assert_eq!(guard.ensure_calls.len(), 1);
        assert_eq!(guard.outputs[1].pos_x, position);
        let record = read_display_recovery_file(dir.path()).unwrap();
        let saved = record.session_output.unwrap();
        assert_eq!(
            (saved.width, saved.height),
            (u32::from(to.0), u32::from(to.1))
        );
    }
    assert!(stop_virtual(&ctrl).should_switch_capture);
    assert_eq!(state.lock().unwrap().outputs, physical);
    assert!(follow(1, (2560, 1440), (1440, 900)).is_err());
    assert!(!display_recovery_path(dir.path()).exists());
}

#[test]
fn follow_refuses_missing_driver_reused_identity_or_ambiguous_virtual_output() {
    let dir = tempfile::tempdir().unwrap();
    let (ctrl, state) = fake_controller(dir.path());
    assert!(start_virtual(&ctrl).should_switch_capture);
    let original = state.lock().unwrap().outputs.clone();
    let recovery = read_display_recovery_file(dir.path()).unwrap();
    for variant in 0..7 {
        let before = {
            let mut guard = state.lock().unwrap();
            guard.outputs.clone_from(&original);
            guard.driver_installed = true;
            match variant {
                0 => guard.driver_installed = false,
                1 => guard.outputs[1].display_id = 2,
                2 => guard.outputs[1].friendly_name = "replacement".into(),
                3 => guard.outputs[1].is_virtual = false,
                4 => guard.outputs.push(original[1].clone()),
                5 => guard.outputs.truncate(1),
                _ => guard.outputs[1].pos_x += 1,
            }
            guard.outputs.clone()
        };
        assert!(
            ctrl.resize_active_virtual(1, (1600, 900), (1280, 720), 60)
                .is_err()
        );
        assert_eq!(state.lock().unwrap().outputs, before);
        assert_eq!(
            read_display_recovery_file(dir.path()).as_ref(),
            Some(&recovery)
        );
    }
    state.lock().unwrap().outputs = original;
    assert!(stop_virtual(&ctrl).should_switch_capture);
}

#[test]
fn unsupported_first_window_can_retry_and_waits_for_the_capture_output() {
    let dir = tempfile::tempdir().unwrap();
    let path = display_recovery_path(dir.path());
    let (mut backend, state) = FakeVddBackend::with_single_physical(true, Some(path.clone()));
    let original = state.lock().unwrap().outputs.clone();
    backend.reject_next_mount = true;
    backend.previous_outputs = Some(original.clone());
    let ctrl = VirtualDisplayController::with_backend(
        dir.path().to_owned(),
        Box::new(backend),
        0,
        (1920, 1080),
    );
    let request =
        |w, h| ctrl.apply_mode(VirtualDisplayMode::MatchClient, w, h, 60, 0, (1920, 1080));
    assert!(!request(1410, 922).should_switch_capture);
    assert!(!path.exists());
    assert_eq!(state.lock().unwrap().outputs, original);
    let retry = request(1280, 720);
    assert!(retry.should_switch_capture);
    assert_eq!(retry.state.active_display_id, 1);
    assert!(
        read_display_recovery_file(dir.path())
            .unwrap()
            .session_output
            .is_some()
    );
    ctrl.restore_and_clear();
    assert_eq!(state.lock().unwrap().outputs, original);
    assert!(!path.exists());
}

#[test]
fn follow_waits_for_dxgi_after_gdi_updates_and_preserves_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let (mut backend, state) = FakeVddBackend::with_single_physical(true, None);
    backend.delay_first_read = true;
    let ctrl = VirtualDisplayController::with_backend(
        dir.path().to_owned(),
        Box::new(backend),
        0,
        (1920, 1080),
    );
    assert!(start_virtual(&ctrl).should_switch_capture);
    let out = ctrl
        .resize_active_virtual(1, (1600, 900), (1280, 720), 60)
        .unwrap();
    assert!(out.should_switch_capture);
    assert_eq!((out.state.width, out.state.height), (1280, 720));
    let saved = read_display_recovery_file(dir.path())
        .unwrap()
        .session_output
        .unwrap();
    assert_eq!((saved.width, saved.height), (1280, 720));
    ctrl.restore_and_clear();
    assert_eq!(state.lock().unwrap().outputs.len(), 1);
    assert!(!display_recovery_path(dir.path()).exists());
}

#[test]
fn follow_does_not_resume_a_stale_capture_if_recovery_write_fails_after_resize() {
    let dir = tempfile::tempdir().unwrap();
    let (ctrl, state) = fake_controller(dir.path());
    assert!(start_virtual(&ctrl).should_switch_capture);
    let temp = dir
        .path()
        .join(format!("display_recovery.{}.tmp", std::process::id()));
    std::fs::create_dir(&temp).unwrap();
    let refusal = ctrl
        .resize_active_virtual(1, (1600, 900), (1280, 720), 60)
        .unwrap_err();
    assert!(refusal.capture_lost);
    assert_eq!(state.lock().unwrap().outputs[1].width, 1280);
    ctrl.restore_and_clear();
    assert_eq!(state.lock().unwrap().outputs.len(), 1);
    assert!(!display_recovery_path(dir.path()).exists());
}

#[test]
fn headless_fallback_alone_cannot_enable_follow() {
    let dir = tempfile::tempdir().unwrap();
    let (fake, state) = FakeVddBackend::headless(true, Some(display_recovery_path(dir.path())));
    let ctrl = VirtualDisplayController::with_backend(
        dir.path().to_owned(),
        Box::new(fake),
        0,
        (1920, 1080),
    );
    let screen = ctrl.ensure_headless_fallback().unwrap().unwrap();
    assert!(
        ctrl.resize_active_virtual(
            screen.display_id,
            (screen.width, screen.height),
            (1280, 720),
            60
        )
        .is_err()
    );
    assert_eq!(state.lock().unwrap().outputs, vec![screen]);
}

#[test]
fn active_session_blocks_startup_restore_and_competing_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _) = fake_controller(dir.path());
    let (second, state) = fake_controller(dir.path());
    assert!(start_virtual(&first).should_switch_capture);
    let original = std::fs::read(display_recovery_path(dir.path())).unwrap();
    assert!(!recover_stale_display_with(dir.path(), || panic!(
        "live owner's backend opened"
    )));
    assert!(!start_virtual(&second).should_switch_capture);
    assert!(state.lock().unwrap().ensure_calls.is_empty());
    assert_eq!(
        std::fs::read(display_recovery_path(dir.path())).unwrap(),
        original
    );
    assert!(stop_virtual(&first).should_switch_capture);
    assert!(start_virtual(&second).should_switch_capture);
}

#[test]
fn activation_fails_closed_on_write_failure_or_unreadable_layout() {
    let dir = tempfile::tempdir().unwrap();
    let (ctrl, state) = fake_controller(dir.path());
    let path = display_recovery_path(dir.path());
    let temp = dir
        .path()
        .join(format!("display_recovery.{}.tmp", std::process::id()));
    std::fs::create_dir(&temp).unwrap();
    assert!(!start_virtual(&ctrl).should_switch_capture);
    assert!(!path.exists());
    assert!(temp.is_dir());
    for raw in [
        r#"{bad"#,
        r#"{"version":99,"vddMountedBySession":true,"backend":"MttVDD","displays":[]}"#,
    ] {
        std::fs::write(&path, raw).unwrap();
        assert!(!recover_stale_display_with(dir.path(), || panic!(
            "unexpected restore"
        )));
        assert!(!start_virtual(&ctrl).should_switch_capture);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }
    assert!(state.lock().unwrap().ensure_calls.is_empty());
}

#[test]
fn missing_monitor_or_local_takeover_keeps_the_last_virtual_output_until_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let (ctrl, state) = fake_controller(dir.path());
    assert!(start_virtual(&ctrl).should_switch_capture);
    let path = display_recovery_path(dir.path());
    let physical = state.lock().unwrap().outputs.remove(0);
    let off = stop_virtual(&ctrl);
    assert!(!off.should_switch_capture);
    assert!(off.state.message.contains("尚未恢复"));
    assert_eq!(off.state.mode, VirtualDisplayMode::ExtendSecond);
    assert!(path.exists());
    assert!(state.lock().unwrap().outputs[0].is_virtual);
    {
        let mut st = state.lock().unwrap();
        st.outputs.insert(0, physical);
        st.outputs[0].is_primary = false;
        st.outputs[1].is_primary = true;
    }
    assert!(!stop_virtual(&ctrl).should_switch_capture);
    assert!(path.exists());
    {
        let mut st = state.lock().unwrap();
        st.outputs[0].is_primary = true;
        st.outputs[1].is_primary = false;
    }
    assert!(stop_virtual(&ctrl).should_switch_capture);
    assert!(!path.exists());
}

#[test]
fn restore_neither_detaches_an_unrelated_output_nor_trusts_a_reused_display_name() {
    let dir = tempfile::tempdir().unwrap();
    let (ctrl, state) = fake_controller(dir.path());
    assert!(start_virtual(&ctrl).should_switch_capture);
    let owned = state.lock().unwrap().outputs[1].clone();
    let mut other = owned.clone();
    other.friendly_name = "Other vendor".into();
    state.lock().unwrap().outputs[1] = other.clone();
    assert!(!stop_virtual(&ctrl).should_switch_capture);
    assert!(display_recovery_path(dir.path()).exists());
    other.device_name = r"\\.\DISPLAY3".into();
    other.display_id = 2;
    {
        let mut st = state.lock().unwrap();
        st.outputs[1] = owned;
        st.outputs.push(other.clone());
    }
    // An update must not silently retarget to whichever virtual screen
    // happened to be enumerated first.
    assert!(!start_virtual(&ctrl).should_switch_capture);
    assert_eq!(state.lock().unwrap().ensure_calls.len(), 1);
    assert!(stop_virtual(&ctrl).should_switch_capture);
    let st = state.lock().unwrap();
    assert_eq!(st.outputs.len(), 2);
    assert_eq!(st.outputs[1], other);
}

#[test]
fn a_preexisting_virtual_display_is_restored_not_detached() {
    let dir = tempfile::tempdir().unwrap();
    let (ctrl, state) = fake_controller(dir.path());
    let mut existing = state.lock().unwrap().outputs[0].clone();
    existing.device_name = r"\\.\DISPLAY2".into();
    existing.friendly_name = "MttVDD Virtual Display".into();
    existing.display_id = 1;
    existing.is_primary = false;
    existing.is_virtual = true;
    existing.pos_x = -1920;
    state.lock().unwrap().outputs.push(existing.clone());
    assert!(start_virtual(&ctrl).should_switch_capture);
    let record = read_display_recovery_file(dir.path()).unwrap();
    assert!(!record.vdd_mounted_by_session);
    assert_eq!(record.session_output.unwrap().pos_x, 1920);
    assert!(stop_virtual(&ctrl).should_switch_capture);
    assert_eq!(state.lock().unwrap().outputs[1], existing);
}

#[test]
fn legacy_recovery_never_infers_ownership_from_an_extra_virtual_display() {
    let dir = tempfile::tempdir().unwrap();
    let path = display_recovery_path(dir.path());
    // Old files have neither a schema version, device path nor attempt count.
    std::fs::write(
        &path,
        r#"{"vddMountedBySession":true,"backend":"MttVDD","displays":[]}"#,
    )
    .unwrap();
    let (mut fake, state) = FakeVddBackend::headless(true, None);
    fake.ensure_virtual_output(1920, 1080, 60, None).unwrap();
    assert!(!recover_stale_display_with(dir.path(), || Box::new(fake)));
    assert_eq!(state.lock().unwrap().outputs.len(), 1);
    assert!(path.exists());
    assert_eq!(
        read_display_recovery_file(dir.path())
            .unwrap()
            .failed_attempts,
        1
    );
}
