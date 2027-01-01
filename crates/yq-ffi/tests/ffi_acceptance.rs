//! Black-box C-ABI acceptance tests for `yq-ffi` R2/R3/R4 contracts.
//!
//! Uses isolated temporary directories via `tempfile::tempdir()` so the host's
//! `%LOCALAPPDATA%` is never read or modified.

use std::ffi::{CStr, CString, c_char};
use std::sync::Mutex;

use serde_json::{Value, json};
use yq_ffi::{
    yq_ffi_dispatch_json, yq_ffi_free_string, yq_ffi_get_state_json, yq_ffi_init,
    yq_ffi_input_gamepad, yq_ffi_shutdown,
};

// Serialize tests sharing the process-wide FFI runtime singleton.
static FFI_TEST_LOCK: Mutex<()> = Mutex::new(());

// Integration tests link the normal library, so its cfg(test) service root
// does not apply. Give each FFI lifetime its own owner-control directory too.
fn isolated_profile() -> tempfile::TempDir {
    let profile = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    {
        let root = profile.path().join("service");
        // SAFETY: changing the environment is thread-safe on Windows. All
        // runtime lifetimes in this test binary are serialized by FFI_TEST_LOCK.
        unsafe { std::env::set_var("YQDESK_PROGRAM_DATA", &root) };
        assert_eq!(yq_ffi::program_data_root(), root);
    }
    profile
}

// Loopback fixtures must neither resolve the public relay nor merge arbitrary
// machines discovered on the test runner's network into the device list.
fn loopback_profile() -> tempfile::TempDir {
    use yq_core::settings::{SettingsFile, SettingsStore};
    let profile = isolated_profile();
    SettingsStore::open(profile.path())
        .unwrap()
        .save(&SettingsFile {
            lan_discovery: false,
            network_route_mode: "standard".into(),
            ..SettingsFile::default()
        })
        .unwrap();
    profile
}

fn take_c_string(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "FFI returned null string pointer");
    // SAFETY: `ptr` was allocated by `yq_ffi_*` and is freed immediately below.
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .expect("FFI must return valid UTF-8")
        .to_owned();
    unsafe { yq_ffi_free_string(ptr) };
    s
}

fn get_state() -> Value {
    let raw = unsafe { yq_ffi_get_state_json() };
    let text = take_c_string(raw);
    serde_json::from_str(&text).expect("yq_ffi_get_state_json must return valid JSON")
}

fn dispatch(cmd: &Value) -> Value {
    let cstr = CString::new(cmd.to_string()).expect("JSON command has no interior NUL");
    let raw = unsafe { yq_ffi_dispatch_json(cstr.as_ptr()) };
    let text = take_c_string(raw);
    serde_json::from_str(&text).expect("yq_ffi_dispatch_json must return valid JSON")
}

#[test]
fn same_account_prompt_survives_legacy_security_edits_and_restart() {
    use yq_core::settings::SettingsStore;

    let _guard = FFI_TEST_LOCK.lock().unwrap();
    let tmp = loopback_profile();
    let path = CString::new(tmp.path().to_str().unwrap()).unwrap();
    let store = SettingsStore::open(tmp.path()).unwrap();
    let mut legacy = store.load().unwrap();
    legacy.auth_dual = true;
    store.save(&legacy).unwrap();
    unsafe { assert_eq!(yq_ffi_init(path.as_ptr()), 0) };
    assert_eq!(get_state()["security"]["accountPromptOnly"], true);

    // Older callers can change general authentication without opting out of confirmation.
    let mut command = json!({
        "op": "saveSecurity", "authCode": true, "authPrompt": true, "authDual": false,
        "refreshMode": 2, "accountAutoTrust": true, "accountRequirePassword": false
    });
    assert_eq!(dispatch(&command)["ok"], true);
    assert_eq!(store.load().unwrap().account_prompt_only, Some(true));
    assert_eq!(get_state()["security"]["accountPromptOnly"], true);

    command["authDual"] = json!(true);
    command["accountPromptOnly"] = json!(false);
    assert_eq!(dispatch(&command)["ok"], true);
    assert_eq!(get_state()["security"]["accountPromptOnly"], false);
    assert_eq!(store.load().unwrap().account_prompt_only, Some(false));
    unsafe {
        yq_ffi_shutdown();
        assert_eq!(yq_ffi_init(path.as_ptr()), 0);
    }
    let state = get_state();
    assert_eq!(state["security"]["authDual"], true);
    assert_eq!(state["security"]["accountPromptOnly"], false);
    unsafe { yq_ffi_shutdown() };
}

#[test]
fn access_setup_survives_cancellation_directory_edits_and_both_explicit_choices() {
    use yq_core::settings::SettingsStore;

    let _guard = FFI_TEST_LOCK.lock().unwrap();
    assert_eq!(yq_ffi::yq_ffi_access_setup_version(), 1);
    let tmp = isolated_profile();
    let path = CString::new(tmp.path().to_str().unwrap()).unwrap();
    let store = SettingsStore::open(tmp.path()).unwrap();
    let restart = || {
        unsafe {
            yq_ffi_shutdown();
            assert_eq!(yq_ffi_init(path.as_ptr()), 0);
        }
        get_state()
    };
    for _ in 0..2 {
        let state = restart();
        assert_eq!(state["serverUrl"], "https://desktop.homedns.net");
        assert_eq!(state["needsAccessSetup"], true);
        assert_eq!(state["allowRemote"], false);
        assert_eq!(store.load().unwrap().allow_remote, None);
    }
    assert_eq!(
        dispatch(&json!({"op":"save_network","serverUrl":"","registrationCode":""}))["ok"],
        true
    );
    assert_eq!(
        dispatch(&json!({"op":"set_lan_discovery","enabled":false}))["ok"],
        true
    );
    let pending = restart();
    assert_eq!(
        pending["localLanIp"],
        yq_core::net_iface::local_lan_ipv4()
            .map(|ip| ip.to_string())
            .unwrap_or_default()
    );
    assert_eq!(pending["serverUrl"], "");
    assert_eq!(pending["needsAccessSetup"], true);
    assert_eq!(pending["allowRemote"], false);
    assert_eq!(pending["ticket"], "");

    for enabled in [false, true, false] {
        assert_eq!(
            dispatch(&json!({"op":"set_allow_remote","enabled":enabled}))["ok"],
            true
        );
        assert_eq!(store.load().unwrap().allow_remote, Some(enabled));
        let reloaded = restart();
        assert_eq!(reloaded["needsAccessSetup"], false);
        assert_eq!(reloaded["allowRemote"], enabled);
        assert_eq!(reloaded["serverUrl"], "");
    }
    unsafe { yq_ffi_shutdown() };
}

#[test]
fn damaged_settings_cannot_silently_enable_inbound_access() {
    let _guard = FFI_TEST_LOCK.lock().unwrap();
    let tmp = isolated_profile();
    let path = CString::new(tmp.path().to_str().unwrap()).unwrap();
    let file = tmp.path().join("settings.json");
    std::fs::write(&file, "invalid").unwrap();
    unsafe {
        yq_ffi_shutdown();
        assert_eq!(yq_ffi_init(path.as_ptr()), 0);
    }
    let failed = dispatch(&json!({"op":"set_allow_remote","enabled":true}));
    assert_eq!(failed["ok"], false);
    assert!(!failed["message"].as_str().unwrap().is_empty());
    let state = get_state();
    assert_eq!(state["allowRemote"], false);
    assert_eq!(state["needsAccessSetup"], true);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "invalid");
    unsafe { yq_ffi_shutdown() };
}

#[test]
fn ffi_c_abi_exposes_r2_r3_schema_persists_crud_across_restart_and_guards_gamepad_bounds() {
    let _guard = FFI_TEST_LOCK.lock().unwrap();
    let tmp = isolated_profile();
    let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();

    unsafe {
        yq_ffi_shutdown();
        yq_ffi_free_string(std::ptr::null_mut());
        assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
    }

    // 1. Verify initial camelCase schema for R2/R3 top-level and session fields.
    let state = get_state();
    assert!(state["keymapPresets"].is_array());
    let builtins = state["keymapPresets"].as_array().unwrap();
    assert!(builtins.len() >= 3, "expected built-in keymap presets");
    let builtin_ids: Vec<&str> = builtins.iter().filter_map(|p| p["id"].as_str()).collect();
    for id in ["builtin-fps", "builtin-moba", "builtin-office"] {
        assert!(builtin_ids.contains(&id), "missing built-in preset {id}");
    }
    assert_eq!(state["activeKeymapId"], "builtin-fps");
    assert!(state["shortcutMacros"].is_array());
    assert!(state["portForwards"].is_array());

    let session = &state["session"];
    for key in [
        "colorMode",
        "colorSupported",
        "targetFps",
        "highFpsSupported",
        "gamepadEnabled",
        "gamepadSupported",
        "gamepadBackend",
        "portForwardSupported",
    ] {
        assert!(session.get(key).is_some(), "missing session.{key}");
    }
    assert_eq!(session["colorMode"], "yuv420");
    assert_eq!(session["targetFps"], 0);
    assert_eq!(session["gamepadEnabled"], false);

    // 2. Null dispatch & idle live-session command rejections.
    let null_resp: Value = serde_json::from_str(&take_c_string(unsafe {
        yq_ffi_dispatch_json(std::ptr::null())
    }))
    .unwrap();
    assert_eq!(null_resp["ok"], false);

    for cmd in [
        json!({ "op": "set_color_mode", "mode": "yuv444" }),
        json!({ "op": "set_color_mode", "mode": "invalid_mode" }),
        json!({ "op": "set_target_fps", "fps": 120 }),
        json!({ "op": "set_target_fps", "fps": 144 }),
        json!({ "op": "set_target_fps", "fps": 99 }),
        json!({ "op": "set_gamepad_enabled", "enabled": true }),
        json!({ "op": "macro_replay", "id": "nonexistent" }),
    ] {
        assert_eq!(
            dispatch(&cmd)["ok"],
            false,
            "idle/invalid command should fail: {cmd}"
        );
    }

    // 3. Keymap CRUD & built-in protection.
    assert_eq!(
        dispatch(&json!({ "op": "keymap_delete", "id": "builtin-fps" }))["ok"],
        false,
        "built-in preset must not be deletable"
    );
    assert_eq!(
        dispatch(&json!({ "op": "keymap_select", "id": "builtin-moba" }))["ok"],
        true
    );
    assert_eq!(get_state()["activeKeymapId"], "builtin-moba");

    assert_eq!(
        dispatch(&json!({
            "op": "keymap_save",
            "preset": {
                "id": "accept-custom-km",
                "name": "验收键位",
                "category": "自定义",
                "builtin": false,
                "bindings": [
                    {
                        "id": "b-space",
                        "label": "Space",
                        "kind": "key",
                        "scancode": 57,
                        "extended": false,
                        "mouseButton": 0,
                        "x": 0.5,
                        "y": 0.8,
                        "size": 56.0
                    }
                ]
            }
        }))["ok"],
        true
    );
    assert_eq!(get_state()["activeKeymapId"], "accept-custom-km");

    // 4. Macro CRUD.
    assert_eq!(
        dispatch(&json!({
            "op": "macro_save",
            "macro": {
                "id": "accept-macro-1",
                "name": "验收宏",
                "steps": [
                    { "scancode": 29, "extended": false, "down": true, "delayMs": 0, "label": "Ctrl" },
                    { "scancode": 46, "extended": false, "down": true, "delayMs": 10, "label": "C" },
                    { "scancode": 46, "extended": false, "down": false, "delayMs": 10, "label": "C" },
                    { "scancode": 29, "extended": false, "down": false, "delayMs": 10, "label": "Ctrl" }
                ]
            }
        }))["ok"],
        true
    );

    // 5. Port forward CRUD & validation.
    for invalid_pf in [
        json!({ "op": "port_forward_add", "name": "ZeroLocal", "localPort": 0, "remoteHost": "127.0.0.1", "remotePort": 8080 }),
        json!({ "op": "port_forward_add", "name": "ZeroRemote", "localPort": 18080, "remoteHost": "127.0.0.1", "remotePort": 0 }),
        json!({ "op": "port_forward_add", "name": "LongHost", "localPort": 18081, "remoteHost": "a".repeat(300), "remotePort": 8080 }),
    ] {
        assert_eq!(
            dispatch(&invalid_pf)["ok"],
            false,
            "invalid port forward must be rejected: {invalid_pf}"
        );
    }

    assert_eq!(
        dispatch(&json!({
            "op": "port_forward_add",
            "name": "Acceptance Tunnel",
            "localPort": 19080,
            "remoteHost": "127.0.0.1",
            "remotePort": 3000
        }))["ok"],
        true
    );
    let after_add = get_state();
    let rules = after_add["portForwards"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    let pf_id = rules[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(rules[0]["localPort"], 19080);
    assert_eq!(rules[0]["remotePort"], 3000);
    assert_eq!(rules[0]["enabled"], true);

    assert_eq!(
        dispatch(&json!({ "op": "port_forward_toggle", "id": pf_id, "enabled": false }))["ok"],
        true
    );
    assert_eq!(dispatch(&json!({ "op": "disconnect_session" }))["ok"], true);
    let after_dc = get_state();
    assert_eq!(after_dc["portForwards"].as_array().unwrap().len(), 1);
    assert_eq!(after_dc["portForwards"][0]["enabled"], false);
    assert_eq!(after_dc["portForwards"][0]["boundPort"], 0);

    // 6. High-frequency gamepad C-ABI accepts 0..4 and ignores >= 4 without panicking.
    unsafe {
        for pad in 0..4u8 {
            yq_ffi_input_gamepad(pad, 0x1000, 128, 64, 12_000, -12_000, 500, -500);
            yq_ffi_input_gamepad(pad, 0, 0, 0, 0, 0, 0, 0);
        }
        for out_of_range in [4u8, 5, 16, 255] {
            yq_ffi_input_gamepad(
                out_of_range,
                0xFFFF,
                255,
                255,
                i16::MAX,
                i16::MIN,
                i16::MAX,
                i16::MIN,
            );
        }
    }

    // 7. Shutdown + re-init on the same temp dir preserves keymaps, macros, and port forwards.
    unsafe {
        yq_ffi_shutdown();
        assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
    }
    let reloaded = get_state();
    assert_eq!(reloaded["activeKeymapId"], "accept-custom-km");
    assert!(
        reloaded["keymapPresets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "accept-custom-km")
    );
    assert_eq!(reloaded["shortcutMacros"].as_array().unwrap().len(), 1);
    assert_eq!(reloaded["shortcutMacros"][0]["id"], "accept-macro-1");
    assert_eq!(reloaded["portForwards"].as_array().unwrap().len(), 1);
    assert_eq!(reloaded["portForwards"][0]["id"], pf_id);
    assert_eq!(reloaded["portForwards"][0]["enabled"], false);

    // 8. Clean up created entries via C-ABI delete/remove commands.
    assert_eq!(
        dispatch(&json!({ "op": "port_forward_remove", "id": pf_id }))["ok"],
        true
    );
    assert_eq!(
        dispatch(&json!({ "op": "keymap_delete", "id": "accept-custom-km" }))["ok"],
        true
    );
    assert_eq!(
        dispatch(&json!({ "op": "macro_delete", "id": "accept-macro-1" }))["ok"],
        true
    );

    let cleaned = get_state();
    assert!(cleaned["portForwards"].as_array().unwrap().is_empty());
    assert!(cleaned["shortcutMacros"].as_array().unwrap().is_empty());
    assert_eq!(cleaned["activeKeymapId"], "builtin-fps");

    unsafe { yq_ffi_shutdown() };
}

#[test]
fn read_only_session_refuses_file_media_and_gamepad_dispatch_synchronously() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use yq_core::protocol::{Codec, DisplayInfo, our_features};
    use yq_core::ticket::{TICKET_TTL, new_ticket};
    use yq_core::transport::controlled::{AcceptOutcome, VideoOffer, accept_controller_within};
    use yq_core::transport::{EndpointConfig, build_endpoint};

    let _guard = FFI_TEST_LOCK.lock().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (stop_srv, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let (ticket_tx, ticket_rx) = std::sync::mpsc::channel::<String>();

    let srv = rt.spawn(async move {
        let ep = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let token = [0x66u8; 32];
        let ticket = new_ticket(ep.addr.clone(), token, TICKET_TTL).unwrap();
        ticket_tx.send(ticket.encode_to_string()).unwrap();
        let offer = VideoOffer {
            display: DisplayInfo {
                display_id: 0,
                width: 1280,
                height: 720,
            },
            codec: Codec::H264,
            width: 1280,
            height: 720,
        };
        let mut sessions = Vec::new();
        loop {
            let result = tokio::select! {
                _ = &mut stopped => break,
                result = accept_controller_within(
                    &ep, token, offer.clone(), false, Duration::from_secs(5), our_features(),
                ) => result,
            };
            if let Ok(AcceptOutcome::Session(s)) = result {
                sessions.push(Arc::new(s));
            }
        }
        let _ = ep.endpoint.close().await;
    });

    let ticket = ticket_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let tmp = loopback_profile();
    let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();
    unsafe {
        yq_ffi_shutdown();
        assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
    }

    assert_eq!(
        dispatch(&json!({
            "op": "connect",
            "target": ticket,
            "permission": "view"
        }))["ok"],
        true
    );

    let start = Instant::now();
    let mut connected = false;
    while start.elapsed() < Duration::from_secs(5) {
        let s = get_state();
        if s["session"]["phase"] == "connected" {
            connected = true;
            assert_eq!(s["session"]["readOnly"], true);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(connected, "VIEW loopback session must connect");
    let trace = get_state()["connectionTrace"].clone();
    assert_eq!(trace["attemptId"].as_str().unwrap().len(), 8);
    let events = trace["events"].as_array().unwrap();
    let stages: Vec<_> = events
        .iter()
        .map(|e| e["stage"].as_str().unwrap())
        .collect();
    assert!(stages.starts_with(&["started", "checking", "candidate"]));
    assert!(stages.ends_with(&["authorized", "selected"]));
    assert_eq!(events.last().unwrap()["route"], "lan");
    assert!(!trace.to_string().contains(&ticket));
    assert!(!trace.to_string().contains("127.0.0.1"));

    for cmd in [
        json!({ "op": "file_browse_remote", "path": "" }),
        json!({ "op": "file_send", "paths": ["中文测试.txt"] }),
        json!({ "op": "file_pull", "paths": ["中文测试.txt"] }),
        json!({ "op": "set_color_mode", "mode": "yuv444" }),
        json!({ "op": "set_target_fps", "fps": 120 }),
        json!({ "op": "set_gamepad_enabled", "enabled": true }),
    ] {
        let resp = dispatch(&cmd);
        assert_eq!(
            resp["ok"], false,
            "read-only session must synchronously refuse {cmd}, got {resp}"
        );
    }

    assert_eq!(dispatch(&json!({"op":"disconnect_session"}))["ok"], true);
    let after = get_state();
    assert_eq!(after["connectionTrace"]["attemptId"], trace["attemptId"]);
    assert_eq!(
        after["connectionTrace"]["events"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["stage"],
        "ended"
    );
    unsafe { yq_ffi_shutdown() };
    let _ = stop_srv.send(());
    let _ = rt.block_on(srv);
}

#[test]
fn account_c_abi_end_to_end_bind_rename_wol_sync_security_and_logout() {
    use iroh::{EndpointAddr, SecretKey, TransportAddr};
    use std::time::{Duration, Instant};
    use yq_core::directory::{AccountBindDeviceRequest, Directory, HttpDirectory};
    use yq_core::settings::{AccountPeersStore, AccountSessionStore};
    use yq_server::{ServerOpts, run_api};

    let _guard = FFI_TEST_LOCK.lock().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    let srv_dir = tempfile::tempdir().unwrap();
    let (server, base) = rt.block_on(async {
        let (srv, _) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: srv_dir.path().join("yq.sqlite"),
            registration_code: Some("ffi-reg-code".into()),
            relay: None,
            trust_proxy: false,
        })
        .await
        .expect("start yq-server");
        let base = format!("http://{}", srv.http_addr);
        (srv, base)
    });

    let tmp = loopback_profile();
    let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();
    unsafe {
        yq_ffi_shutdown();
        assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
    }

    // 1. Initial schema check for `account` and `security` extensions.
    let init_state = get_state();
    assert_eq!(init_state["account"]["loggedIn"], false);
    assert_eq!(init_state["account"]["username"], "");
    assert_eq!(init_state["account"]["thisDeviceBound"], false);
    assert_eq!(init_state["account"]["autoTrustPeers"], true);
    assert_eq!(init_state["account"]["requirePassword"], false);
    assert_eq!(init_state["account"]["peerCount"], 0);
    assert_eq!(init_state["account"]["busy"], false);
    assert_eq!(init_state["account"]["statusKind"], "none");
    assert_eq!(init_state["security"]["accountAutoTrust"], true);
    assert_eq!(init_state["security"]["accountRequirePassword"], false);
    assert_eq!(init_state["security"]["accountPromptOnly"], false);

    // 2. Register & bind local via canonical `op: account_register`.
    let reg_resp = dispatch(&json!({
        "op": "account_register",
        "serverUrl": base,
        "registrationCode": "ffi-reg-code",
        "username": "ffi_alice",
        "password": "ffi-password-123",
        "bindThisDevice": true
    }));
    assert_eq!(reg_resp["ok"], true, "register dispatch failed: {reg_resp}");

    let start = Instant::now();
    let mut logged_in_ok = false;
    while start.elapsed() < Duration::from_secs(10) {
        let s = get_state();
        if s["account"]["busy"] == false && s["account"]["loggedIn"] == true {
            assert_eq!(s["account"]["username"], "ffi_alice");
            assert_eq!(s["account"]["thisDeviceBound"], true);
            assert_eq!(s["account"]["statusKind"], "ok");
            logged_in_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(logged_in_ok, "account_register did not complete in time");

    // 3. Register a second peer device under the same account on the server.
    let peer_secret = SecretKey::generate();
    let peer_short_id = rt.block_on(async {
        let sess = AccountSessionStore::open(tmp.path())
            .unwrap()
            .load()
            .unwrap();
        let peer_dir = HttpDirectory::new(&base, "")
            .unwrap()
            .with_account_token(sess.session_token.clone());
        let sid = peer_dir
            .register(&peer_secret, "PeerMacBook", "macos", "")
            .await
            .unwrap();
        let addr = EndpointAddr::from_parts(
            peer_secret.public(),
            [TransportAddr::Ip("127.0.0.1:9999".parse().unwrap())],
        );
        peer_dir.publish(&peer_secret, &addr).await.unwrap();
        peer_dir
            .account_bind_device(
                &peer_secret,
                &sess.session_token,
                &AccountBindDeviceRequest::default(),
            )
            .await
            .unwrap();
        sid
    });

    // 4. Rename peer via spec `"cmd": "accountRenameDevice"` alias & verify state + peers sync!
    let rename_resp = dispatch(&json!({
        "cmd": "accountRenameDevice",
        "id": peer_short_id,
        "alias": "MacBook 工作室"
    }));
    assert_eq!(rename_resp["ok"], true, "rename failed: {rename_resp}");

    let start = Instant::now();
    let mut renamed_ok = false;
    while start.elapsed() < Duration::from_secs(5) {
        let s = get_state();
        if s["account"]["busy"] == false
            && s["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["id"] == peer_short_id && d["alias"] == "MacBook 工作室")
        {
            let dev = s["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["id"] == peer_short_id)
                .unwrap();
            assert_eq!(dev["name"], "MacBook 工作室");
            assert_eq!(dev["hostname"], "PeerMacBook");
            assert_eq!(dev["accountBound"], true);
            assert_eq!(dev["isSelf"], false);
            assert!(dev["lastSeenUnixMs"].as_u64().unwrap_or(0) > 0);
            assert_eq!(s["account"]["peerCount"], 1);
            // Local bound machine must ALSO appear in `devices` with `isSelf == true`!
            assert_eq!(s["devices"].as_array().unwrap().len(), 2);
            assert!(
                s["devices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|d| d["isSelf"] == true && d["accountBound"] == true)
            );
            renamed_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(renamed_ok, "accountRenameDevice did not update devices");
    assert_eq!(dispatch(&json!({ "op": "refresh_devices" }))["ok"], true);

    // Verify `account_peers.json` recorded the peer EndpointId.
    let peers = AccountPeersStore::open(tmp.path()).unwrap().load().unwrap();
    assert!(peers.contains_peer(&peer_secret.public()));

    // 5. Save security flags and verify snapshot sync.
    assert_eq!(
        dispatch(&json!({
            "op": "save_security",
            "authCode": true,
            "authPrompt": true,
            "authDual": false,
            "refreshMode": 2,
            "accountAutoTrust": false,
            "accountRequirePassword": true
        }))["ok"],
        true
    );
    let sec_state = get_state();
    assert_eq!(sec_state["security"]["accountAutoTrust"], false);
    assert_eq!(sec_state["security"]["accountRequirePassword"], true);
    assert_eq!(sec_state["account"]["autoTrustPeers"], false);
    assert_eq!(sec_state["account"]["requirePassword"], true);

    // 6. Logout via `"cmd": "accountLogout"` immediately clears session & peer trust!
    assert_eq!(dispatch(&json!({ "cmd": "accountLogout" }))["ok"], true);
    let after_logout = get_state();
    assert_eq!(after_logout["account"]["loggedIn"], false);
    assert_eq!(after_logout["account"]["thisDeviceBound"], false);
    assert_eq!(after_logout["account"]["peerCount"], 0);
    let peers_after = AccountPeersStore::open(tmp.path()).unwrap().load().unwrap();
    assert!(!peers_after.contains_peer(&peer_secret.public()));
    assert!(
        !AccountSessionStore::open(tmp.path())
            .unwrap()
            .load()
            .unwrap()
            .is_logged_in()
    );

    unsafe { yq_ffi_shutdown() };
    rt.block_on(server.shutdown());
}

#[test]
fn share_create_and_share_revoke_c_abi_end_to_end() {
    use std::time::{Duration, Instant};
    use yq_server::{RelayOpts, ServerOpts, run_api};

    let _guard = FFI_TEST_LOCK.lock().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    let srv_dir = tempfile::tempdir().unwrap();
    let (server, base) = rt.block_on(async {
        let (srv, _) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: srv_dir.path().join("yq.sqlite"),
            registration_code: Some("ffi-share-reg".into()),
            // Presence starts only after the standby endpoint comes online.
            // Supply a local relay so registration never needs a public one.
            relay: Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().unwrap()),
                quic_bind: None,
                public_host: Some("127.0.0.1".into()),
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .expect("start yq-server");
        let base = format!("http://{}", srv.http_addr);
        (srv, base)
    });

    let tmp = isolated_profile();
    let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();
    unsafe {
        yq_ffi_shutdown();
        assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
    }

    // 0. Fresh install pre-populates the built-in official HTTPS server out of the box.
    let initial_state = get_state();
    assert_eq!(initial_state["serverUrl"], "https://desktop.homedns.net");
    assert!(
        !initial_state["registrationCode"]
            .as_str()
            .unwrap_or("")
            .is_empty()
    );

    // 1. When `serverUrl` is explicitly cleared, `share_create` fails cleanly with exact guidance.
    assert_eq!(
        dispatch(&json!({
            "op": "save_network",
            "serverUrl": "",
            "registrationCode": ""
        }))["ok"],
        true
    );
    let no_srv = dispatch(&json!({ "op": "share_create", "ttlSecs": 900 }));
    assert_eq!(no_srv["ok"], false);
    assert_eq!(no_srv["message"], "请先在设置 › 网络配置目录服务器地址");
    let st_err = get_state();
    assert_eq!(st_err["share"]["active"], false);
    assert_eq!(st_err["share"]["statusKind"], "error");
    assert_eq!(
        st_err["share"]["statusMessage"],
        "请先在设置 › 网络配置目录服务器地址"
    );

    // 2. Configure network, verify `allowRemote == false` rejects share creation.
    assert_eq!(
        dispatch(&json!({
            "op": "save_network",
            "serverUrl": base,
            "registrationCode": "ffi-share-reg"
        }))["ok"],
        true
    );
    assert_eq!(
        dispatch(&json!({ "op": "toggle_allow_remote", "enabled": false }))["ok"],
        true
    );
    // Even outgoing-only setup must wake the directory supervisor, using the
    // selected loopback directory and never the prefilled default directory.
    let deadline = Instant::now() + Duration::from_secs(8);
    let device_id = loop {
        let s = get_state();
        assert_eq!(s["needsAccessSetup"], false);
        assert_eq!(s["allowRemote"], false);
        assert_eq!(s["serverUrl"], base);
        if let Some(id) = s["deviceId"].as_str().filter(|id| !id.is_empty()) {
            break id.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "loopback directory did not register"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(
        dispatch(&json!({ "op": "share_create", "ttlSecs": 900 }))["ok"],
        false
    );
    assert_eq!(
        dispatch(&json!({ "op": "toggle_allow_remote", "enabled": true }))["ok"],
        true
    );

    // 3. Create 15-minute share link and poll until active.
    let create_resp = dispatch(&json!({ "op": "share_create", "ttlSecs": 900 }));
    assert_eq!(create_resp["ok"], true);

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut share_url = String::new();
    while Instant::now() < deadline {
        let s = get_state();
        if s["share"]["active"] == true {
            share_url = s["share"]["shareUrl"].as_str().unwrap_or("").to_owned();
            assert!(!s["share"]["shareId"].as_str().unwrap_or("").is_empty());
            assert!(s["share"]["expiresUnixMs"].as_u64().unwrap_or(0) > 0);
            assert_eq!(s["share"]["statusKind"], "ok");
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        share_url.starts_with(&format!("{base}/s/")),
        "expected shareUrl under {base}/s/, got {share_url:?}"
    );
    let token = share_url
        .strip_prefix(&format!("{base}/s/"))
        .expect("share token suffix")
        .to_owned();

    async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        sock.write_all(req.as_bytes()).await.unwrap();
        let mut response = String::new();
        sock.read_to_string(&mut response).await.unwrap();
        let (head, body) = response.split_once("\r\n\r\n").expect("HTTP response");
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (status, body.to_owned())
    }

    // Verify the share exists on the server.
    let srv_addr = server.http_addr;
    let share_info_path = format!("/api/v1/share/{token}");
    let (info_status, body) = rt.block_on(http_get(srv_addr, &share_info_path));
    assert_eq!(info_status, 200);
    let info: Value = serde_json::from_str(&body).expect("share metadata");
    assert_eq!(info["shortId"], device_id);

    // 4. Revoke share via `{"op": "share_revoke"}` -> immediate local clear + server 404.
    let rev_resp = dispatch(&json!({ "op": "share_revoke" }));
    assert_eq!(rev_resp["ok"], true);
    let after_local = get_state();
    assert_eq!(after_local["share"]["active"], false);
    assert_eq!(after_local["share"]["shareUrl"], "");
    assert_eq!(after_local["share"]["shareId"], "");

    let rev_deadline = Instant::now() + Duration::from_secs(5);
    let mut server_gone = false;
    while Instant::now() < rev_deadline {
        let (code, _) = rt.block_on(http_get(srv_addr, &share_info_path));
        if code == 404 {
            server_gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(server_gone, "share_revoke did not revoke share on server");

    unsafe { yq_ffi_shutdown() };
    rt.block_on(server.shutdown());
}
