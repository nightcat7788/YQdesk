//! Background Tokio runtime singleton, initialization/shutdown lifecycle, and
//! JSON command dispatcher (`yq_ffi_init`, `yq_ffi_shutdown`,
//! `yq_ffi_get_state_json`, `yq_ffi_dispatch_json`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use yq_core::auth::{RateLimitConfig, RateLimiterState};
use yq_core::gamepad::{GamepadSnapshot, MAX_GAMEPADS};
use yq_core::protocol::{ColorMode, PowerAction, QualityTier};
use yq_core::settings::{AuthStateFile, parse_share_text};

use crate::account_host::AccountHost;
use crate::auth_store::{
    FfiAuthState, SecuritySettings, default_data_dir, generate_fixed_password, generate_temp_code,
    list_trusted_devices, load_or_create_node_key, recent_device_snapshots, save_alias,
    save_direct_physical_nic, save_lan_discovery, save_network, save_network_route_mode,
    save_overlay_show, save_security, security_from_settings, set_fixed_password, untrust,
};
use crate::controlled_host::{
    ControlledBridge, ControlledHostOptions, PromptAnswer, spawn_controlled_host_full,
};
use crate::controller_host::ControllerHost;
use crate::doctor_host::DoctorHost;
use crate::file_host::{self, FileHostCmd};
use crate::gnb_host::GnbHost;
use crate::port_forward_host;
use crate::presence_host::LanDiscoveryCache;
use crate::preset_host;
use crate::service_host::{ServiceAction, ServiceCoordinator, ServiceProbe};
use crate::share_host::ShareHost;
use crate::state::{
    AppState, AppStateSnapshot, DispatchResponse, GeneratePasswordResponse, KeymapPresetSnapshot,
    SecuritySnapshot, ShareTextResponse, ShortcutMacroSnapshot, UiFormat, format_auth_summary,
    local_host_name, mode_to_refresh, normalize_share_whitespace, refresh_to_mode, unix_ms_now,
};
use crate::video_surface::VideoSurfaceBridge;
use crate::wol_host;

#[cfg(windows)]
#[path = "display_recovery.rs"]
mod display_recovery;

const RUNTIME_SHUTDOWN_BOUND: Duration = Duration::from_secs(3);

// Capture, codecs and blocking jobs run separately. Keep more than one
// scheduler lane for simultaneous video, input and file traffic when
// supported. The agent also serves the Windows session and owner IPC.
pub(crate) fn io_workers(cpus: usize, service_agent: bool) -> usize {
    cpus.clamp(1, if service_agent { 4 } else { 3 })
}

struct FfiRuntime {
    data_dir: PathBuf,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    #[cfg(windows)]
    display_recovery: Arc<display_recovery::Job>,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Arc<LanDiscoveryCache>,
    controlled: Arc<ControlledBridge>,
    controller: ControllerHost,
    service: Arc<ServiceCoordinator>,
    account: AccountHost,
    share: ShareHost,
    doctor: DoctorHost,
    gnb: GnbHost,
}

static GLOBAL_RUNTIME: Mutex<Option<Arc<FfiRuntime>>> = Mutex::new(None);

fn lock_global() -> std::sync::MutexGuard<'static, Option<Arc<FfiRuntime>>> {
    GLOBAL_RUNTIME
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn current_runtime() -> Option<Arc<FfiRuntime>> {
    lock_global().clone()
}

fn init_tracing_once() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let fmt = tracing_subscriber::fmt().with_ansi(false);
        match tracing_subscriber::EnvFilter::try_from_default_env() {
            Ok(filter) => {
                let _ = fmt.with_env_filter(filter).try_init();
            }
            Err(_) => {
                let _ = fmt.with_max_level(tracing::Level::INFO).try_init();
            }
        }
    });
}

struct StartupInputs {
    state: Arc<AppState>,
    node_key: yq_core::transport::keys::NodeKey,
    limiter: RateLimiterState,
    allow_remote: bool,
    service_binary_found: bool,
}

/// Keep ordered recovery, migration and device probes on the calling thread.
/// Only the data required by the live runtime survives this initialization.
fn load_startup_inputs(data_dir: &Path) -> Result<StartupInputs, String> {
    #[cfg(windows)]
    {
        let _ = yq_platform_windows::audio_mute::recover_stale_mute(data_dir);
        let _ = yq_platform_windows::virtual_display::recover_stale_display(data_dir);
        let _ = yq_platform_windows::window_fit::recover_stale_window_fit(data_dir);
    }

    let node_key = load_or_create_node_key(data_dir)?;

    let (settings, account) = crate::auth_store::load_startup_settings(data_dir);
    let security = security_from_settings(data_dir, &settings);
    let trusted_list = list_trusted_devices(data_dir);
    let recent_list = recent_device_snapshots(&settings);

    let limiter_entries = AuthStateFile::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let limiter = RateLimiterState::restore(limiter_entries, RateLimitConfig::default());

    let device_id = settings
        .short_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned();

    let state = Arc::new(AppState::default());
    // The remaining projections borrow specific fields. Transfer ownership
    // of strings retained by the snapshot instead of duplicating them.
    preset_host::sync_presets_and_macros(&settings, &state);
    let local_lan_ip = yq_core::net_iface::local_lan_ipv4()
        .map(|ip| ip.to_string())
        .unwrap_or_default();
    state.update(|s| {
        s.local_lan_ip = local_lan_ip;
        s.account = account;
        // AppState::default already sampled the host name and health.
        let alias = settings.device_alias.trim();
        if !alias.is_empty() {
            alias.clone_into(&mut s.device_name);
        }
        s.device_id = device_id;
        s.allow_remote = settings.allow_remote.unwrap_or(false);
        s.needs_access_setup = settings.allow_remote.is_none();
        s.clear_controlled();
        s.auth_summary = format_auth_summary(
            security.code,
            security.prompt,
            security.dual,
            security.refresh.clone(),
        );
        s.server_url = settings.server_url;
        s.registration_code = settings.registration_code;
        s.lan_discovery = settings.lan_discovery;
        s.direct_physical_nic = settings.direct_physical_nic;
        s.network_route_mode =
            yq_core::settings::normalize_network_route_mode(&settings.network_route_mode)
                .to_owned();
        s.machine_alias = settings.device_alias;
        s.overlay_show = settings.overlay_show;
        s.theme_mode = settings.theme_mode;
        s.default_color_mode = if settings.default_color_mode.eq_ignore_ascii_case("yuv444") {
            "yuv444".to_owned()
        } else {
            "yuv420".to_owned()
        };
        s.default_target_fps = match settings.default_target_fps {
            120 => 120,
            144 => 144,
            _ => 60,
        };
        s.default_gamepad_auto_enable = settings.default_gamepad_auto_enable;
        s.prioritize_motion = settings.prioritize_motion;
        s.adaptive_text = settings.adaptive_text;
        s.security = SecuritySnapshot {
            auth_code: security.code,
            auth_prompt: security.prompt,
            auth_dual: security.dual,
            refresh_mode: refresh_to_mode(security.refresh),
            allow_terminal: security.allow_terminal,
            account_auto_trust: security.account_auto_trust,
            account_require_password: security.account_require_password,
            account_prompt_only: security.account_prompt_only,
            password_status: String::new(),
            trusted_devices: trusted_list,
        };
        s.recent_devices = recent_list;
    });
    wol_host::sync_wol_state(&state, &settings.wol_bindings);
    port_forward_host::sync_port_forwards(&settings.port_forwards, &state);
    crate::vdisplay_host::refresh_local_vdd(&state);
    crate::skill_host::refresh_ai_skill_state(&state, data_dir);

    Ok(StartupInputs {
        state,
        node_key,
        limiter,
        allow_remote: settings.allow_remote == Some(true),
        // Only the sibling binary lookup overlaps credential generation.
        // SCM and heartbeat checks stay next to the ownership decision.
        service_binary_found: crate::service_host::find_service_binary().is_some(),
    })
}

/// Idempotently initializes the background runtime, settings, node identity,
/// and controlled standby host.
pub fn init(data_dir_opt: Option<&str>) -> Result<(), String> {
    let mut slot = lock_global();
    if slot.is_some() {
        return Ok(());
    }
    let workers = io_workers(
        std::thread::available_parallelism().map_or(2, usize::from),
        false,
    );
    // Deriving the temporary credential is independent of the filesystem
    // and platform probes. A scoped worker cannot outlive a failed init or
    // the DLL. Fall back to serial startup on one CPU or thread exhaustion.
    let (data_dir, inputs, rt, (temp_code, temp_record)) = std::thread::scope(|scope| {
        let pending = if workers > 1 {
            std::thread::Builder::new()
                .name("yq-ffi-start".into())
                .spawn_scoped(scope, generate_temp_code)
                .ok()
        } else {
            None
        };
        // Overlap first-run tracing and directory setup with the independent
        // temporary-code derivation. The scoped worker is joined on errors too.
        init_tracing_once();
        let data_dir = match data_dir_opt.map(str::trim).filter(|s| !s.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => default_data_dir(),
        };
        std::fs::create_dir_all(&data_dir).map_err(|e| format!("无法创建数据目录：{e}"))?;
        let inputs = load_startup_inputs(&data_dir)?;
        // Start only the empty scheduler while the credential is derived.
        // No listener, task or service action runs before both succeed.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .enable_all()
            .thread_name("yq-ffi-rt")
            .build()
            .map_err(|e| format!("创建后台 Tokio 运行时失败：{e}"))?;
        let credential = match pending {
            Some(task) => task
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            None => generate_temp_code(),
        }?;
        Ok::<_, String>((data_dir, inputs, rt, credential))
    })?;
    let StartupInputs {
        state,
        node_key,
        limiter,
        allow_remote,
        service_binary_found,
    } = inputs;
    let auth_state = Arc::new(FfiAuthState::new(
        temp_record,
        temp_code,
        limiter,
        node_key.key.public(),
        unix_ms_now(),
    ));
    state.update(|s| s.device_code = auth_state.current_code());

    let rt_handle = rt.handle().clone();

    #[cfg(test)]
    let status_root = data_dir.join("_test_service_root");
    #[cfg(not(test))]
    let status_root = crate::service_host::program_data_root();
    crate::service_ipc::sync_owner_account_from_user_dir(&data_dir, &status_root);
    let probe = ServiceProbe::read_with_binary(&status_root, service_binary_found);
    let initial_delegated = probe.delegated(unix_ms_now());
    let (delegated_tx, delegated_rx) = tokio::sync::watch::channel(initial_delegated);

    let controlling_short_id = Arc::new(Mutex::new(None));
    let lan_cache = Arc::new(LanDiscoveryCache::new());
    let controlled = Arc::new(spawn_controlled_host_full(
        &rt_handle,
        data_dir.clone(),
        node_key.key.clone(),
        Arc::clone(&auth_state),
        Arc::clone(&state),
        Arc::clone(&controlling_short_id),
        ControlledHostOptions {
            initial_allow_remote: !initial_delegated && allow_remote,
            spawn_overlay: true,
            service_delegated_rx: delegated_rx,
            is_service_agent: false,
            console_session_id: 0,
        },
        Some(Arc::clone(&lan_cache)),
    ));
    let service = ServiceCoordinator::spawn_with_probe(
        &rt_handle,
        data_dir.clone(),
        status_root,
        Arc::clone(&state),
        Arc::clone(&controlled),
        Arc::clone(&auth_state),
        delegated_tx,
        initial_delegated,
        probe,
    );
    let account = AccountHost::new(
        rt_handle.clone(),
        data_dir.clone(),
        node_key.key.clone(),
        Arc::clone(&state),
        Arc::clone(&controlled),
        Arc::clone(&controlling_short_id),
        Arc::clone(&lan_cache),
    );
    let share = ShareHost::new(
        rt_handle.clone(),
        data_dir.clone(),
        node_key.key.clone(),
        Arc::clone(&auth_state),
        Arc::clone(&state),
    );
    let doctor = DoctorHost::new(rt_handle.clone(), Arc::clone(&state));
    let gnb = GnbHost::new(
        rt_handle.clone(),
        data_dir.clone(),
        node_key.key.clone(),
        Arc::clone(&state),
        Arc::clone(&controlling_short_id),
        Arc::clone(&lan_cache),
        Arc::clone(&service),
    );
    let controller = ControllerHost::new(
        rt_handle,
        data_dir.clone(),
        node_key.key,
        Arc::clone(&state),
        Arc::clone(&controlling_short_id),
        Arc::clone(&lan_cache),
    );

    *slot = Some(Arc::new(FfiRuntime {
        data_dir,
        runtime: Mutex::new(Some(rt)),
        #[cfg(windows)]
        display_recovery: Arc::default(),
        state,
        controlling_short_id,
        lan_cache,
        controlled,
        controller,
        service,
        account,
        share,
        doctor,
        gnb,
    }));
    Ok(())
}

/// Gracefully shuts down active sessions and the background Tokio runtime
/// within a bounded timeout. Idempotent and deterministic even if another
/// thread temporarily holds a cloned `Arc<FfiRuntime>`.
pub fn shutdown() {
    let taken = lock_global().take();
    VideoSurfaceBridge::global().set_frame_callback(None, std::ptr::null_mut());
    VideoSurfaceBridge::global().clear_active();
    let Some(rt_arc) = taken else {
        return;
    };
    rt_arc.share.revoke_if_active();
    rt_arc.gnb.shutdown();
    rt_arc.service.shutdown();
    rt_arc.controller.disconnect();
    rt_arc.controlled.request_disconnect();
    rt_arc.controlled.shutdown();

    let maybe_rt = rt_arc
        .runtime
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(rt) = maybe_rt {
        let incoming = rt_arc.controlled.take_host_task();
        let outgoing = rt_arc.controller.take_task();
        // Both sides own QUIC endpoints. Give them the same shared shutdown
        // budget so a late disconnect does not abort an outgoing session.
        if incoming.is_some() || outgoing.is_some() {
            rt.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(2), async {
                    for task in [incoming, outgoing].into_iter().flatten() {
                        let _ = task.await;
                    }
                })
                .await;
            });
        }
        rt.shutdown_timeout(RUNTIME_SHUTDOWN_BOUND);
    }
}

/// Returns the current aggregated application state as a JSON string.
pub fn get_state_json() -> String {
    get_state_json_since(0).1.unwrap_or_else(|| "{}".to_owned())
}

pub(crate) fn get_ui_json_since(last: u64, format: UiFormat) -> (u64, Option<String>) {
    match current_runtime() {
        Some(rt) if format == UiFormat::Hud => rt.state.ui_json_since(last),
        Some(rt) => rt.state.poll_ui(last, format),
        None => get_state_json_since(last),
    }
}

/// Returns `(current_revision, Some(json))` only when the state revision has
/// changed from `last_revision` (or `last_revision == 0`); otherwise returns
/// `(current_revision, None)` without cloning or serializing [`AppStateSnapshot`].
pub fn get_state_json_since(last_revision: u64) -> (u64, Option<String>) {
    match current_runtime() {
        Some(rt) => {
            let (rev, maybe_snap) = rt.state.snapshot_since(last_revision);
            let json = maybe_snap.map(|snap| {
                serde_json::to_string(snap.as_ref()).unwrap_or_else(|_| "{}".to_owned())
            });
            (rev, json)
        }
        None => {
            if last_revision == u64::MAX {
                (u64::MAX, None)
            } else {
                let json = serde_json::to_string(&AppStateSnapshot::default())
                    .unwrap_or_else(|_| "{}".to_owned());
                (u64::MAX, Some(json))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    // Main / Controlled
    #[serde(
        alias = "set_allow_remote",
        alias = "setAllowRemote",
        alias = "toggleAllowRemote"
    )]
    ToggleAllowRemote {
        #[serde(default)]
        enabled: Option<bool>,
    },
    NewTicket,
    DisconnectAll,
    #[serde(alias = "disconnectControlled")]
    DisconnectControlled,
    PromptAnswer {
        #[serde(rename = "requestId", default)]
        request_id: String,
        #[serde(alias = "answer")]
        decision: String,
        #[serde(default)]
        trust: bool,
    },
    ParseShareText {
        text: String,
    },
    // Settings
    SaveAlias {
        alias: String,
    },
    SaveNetwork {
        #[serde(rename = "serverUrl")]
        server_url: String,
        #[serde(rename = "registrationCode", default)]
        registration_code: String,
    },
    SetLanDiscovery {
        enabled: bool,
    },
    #[serde(alias = "setDirectPhysicalNic")]
    SetDirectPhysicalNic {
        enabled: bool,
    },
    #[serde(alias = "setNetworkRouteMode")]
    SetNetworkRouteMode {
        mode: String,
    },
    #[serde(alias = "triggerGnbHotUpgrade")]
    TriggerGnbHotUpgrade,
    RefreshLan,
    SetOverlayShow {
        show: bool,
    },
    SaveUiPreferences {
        #[serde(rename = "themeMode", default)]
        theme_mode: Option<String>,
        #[serde(rename = "defaultColorMode", default)]
        default_color_mode: Option<String>,
        #[serde(rename = "defaultTargetFps", default)]
        default_target_fps: Option<u16>,
        #[serde(rename = "defaultGamepadAutoEnable", default)]
        default_gamepad_auto_enable: Option<bool>,
        #[serde(rename = "prioritizeMotion", default)]
        prioritize_motion: Option<bool>,
        #[serde(rename = "adaptiveText", default)]
        adaptive_text: Option<bool>,
    },
    #[serde(alias = "saveSecurity")]
    SaveSecurity {
        #[serde(rename = "authCode")]
        auth_code: bool,
        #[serde(rename = "authPrompt")]
        auth_prompt: bool,
        #[serde(rename = "authDual")]
        auth_dual: bool,
        #[serde(rename = "refreshMode")]
        refresh_mode: u8,
        #[serde(rename = "allowTerminal", default)]
        allow_terminal: Option<bool>,
        #[serde(rename = "accountAutoTrust", default)]
        account_auto_trust: Option<bool>,
        #[serde(rename = "accountRequirePassword", default)]
        account_require_password: Option<bool>,
        #[serde(rename = "accountPromptOnly", default)]
        account_prompt_only: Option<bool>,
    },
    GeneratePassword,
    ChangePassword {
        password: String,
        confirm: String,
    },
    UntrustDevice {
        key: String,
    },
    // Controller Session
    Connect {
        target: String,
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        permission: Option<String>,
        #[serde(rename = "headlessTerminal", alias = "headless_terminal", default)]
        headless_terminal: bool,
        #[serde(rename = "headlessFiles", alias = "headless_files", default)]
        headless_files: bool,
    },
    DisconnectSession,
    PinAnswer {
        trust: bool,
    },
    SelectDisplay {
        id: u8,
    },
    SetAudio {
        enabled: bool,
    },
    SetRemoteMute {
        muted: bool,
    },
    SetClipboard {
        enabled: bool,
    },
    SetRelativeMouse {
        enabled: bool,
    },
    SetQualityTier {
        tier: String,
    },
    SetColorMode {
        mode: String,
    },
    SetTargetFps {
        fps: u16,
    },
    SetGamepadEnabled {
        enabled: bool,
    },
    SetPrivacyMode {
        enabled: bool,
    },
    RemotePower {
        action: PowerAction,
        #[serde(rename = "powerSessionId")]
        power_session_id: String,
    },
    PortForwardAdd {
        #[serde(default)]
        name: String,
        #[serde(rename = "localPort")]
        local_port: u16,
        #[serde(rename = "remoteHost", default)]
        remote_host: String,
        #[serde(rename = "remotePort")]
        remote_port: u16,
    },
    PortForwardRemove {
        id: String,
    },
    PortForwardToggle {
        id: String,
        enabled: bool,
    },
    KeymapSelect {
        id: String,
    },
    KeymapSave {
        preset: KeymapPresetSnapshot,
    },
    KeymapDelete {
        id: String,
    },
    MacroSave {
        #[serde(rename = "macro")]
        macro_item: ShortcutMacroSnapshot,
    },
    MacroDelete {
        id: String,
    },
    MacroReplay {
        id: String,
    },
    SetVideoPaused {
        paused: bool,
    },
    SetInputFeedback {
        enabled: bool,
    },
    SetTouchMode {
        mode: String,
    },
    SetMacKeySwap {
        enabled: bool,
    },
    // Remote terminal
    TerminalOpen {
        #[serde(default = "default_terminal_cols")]
        cols: u16,
        #[serde(default = "default_terminal_rows")]
        rows: u16,
    },
    TerminalInput {
        data: String,
    },
    TerminalClear,
    TerminalClose,
    // Wake-on-LAN
    #[serde(alias = "wolBind")]
    WolBind {
        id: String,
        #[serde(default)]
        name: String,
        mac: String,
        #[serde(default)]
        broadcast: String,
    },
    #[serde(alias = "wolUnbind")]
    WolUnbind {
        id: String,
    },
    WolWake {
        #[serde(default)]
        id: String,
        #[serde(default)]
        mac: String,
        #[serde(default)]
        broadcast: String,
        #[serde(rename = "viaActiveSession", default)]
        via_active_session: bool,
    },
    SendShortcut {
        combo: String,
    },
    SendText {
        text: String,
    },
    // File transfer
    FileBrowseLocal {
        #[serde(default)]
        path: String,
    },
    FileBackLocal,
    FileBrowseRemote {
        #[serde(default)]
        path: String,
    },
    FileBackRemote,
    FileMkdirRemote {
        name: String,
    },
    FileSend {
        paths: Vec<String>,
        #[serde(rename = "mountClipboard", alias = "mount_clipboard", default)]
        mount_clipboard: bool,
    },
    FilePull {
        paths: Vec<String>,
    },
    FileCancel {
        id: String,
    },
    #[serde(alias = "filePause")]
    FilePause {
        id: String,
    },
    #[serde(alias = "fileResume")]
    FileResume {
        id: String,
    },
    #[serde(alias = "fileRetry")]
    FileRetry {
        id: String,
    },
    FileOpenLocation {
        #[serde(default)]
        path: String,
    },
    #[serde(alias = "clipboardConfirmSync")]
    ClipboardConfirmSync,
    #[serde(alias = "clipboardCancelSync")]
    ClipboardCancelSync,
    #[serde(alias = "clipboardDismiss")]
    ClipboardDismiss,
    #[serde(alias = "clipboardPullResumable")]
    ClipboardPullResumable,
    // Windows unattended SYSTEM service management
    ServiceInstall,
    ServiceUninstall,
    ServiceStart,
    ServiceStop,
    ServiceSync,
    // Account & multi-device binding
    #[serde(alias = "accountRegister")]
    AccountRegister {
        #[serde(rename = "serverUrl")]
        server_url: String,
        #[serde(rename = "registrationCode", default)]
        registration_code: String,
        username: String,
        password: String,
        #[serde(rename = "bindThisDevice", default = "default_bind_this_device")]
        bind_this_device: bool,
    },
    #[serde(alias = "accountLogin")]
    AccountLogin {
        #[serde(rename = "serverUrl")]
        server_url: String,
        #[serde(rename = "registrationCode", default)]
        registration_code: String,
        username: String,
        password: String,
        #[serde(rename = "bindThisDevice", default = "default_bind_this_device")]
        bind_this_device: bool,
    },
    #[serde(alias = "accountLogout")]
    AccountLogout,
    #[serde(alias = "accountBindLocal")]
    AccountBindLocal,
    #[serde(alias = "accountUnbindLocal")]
    AccountUnbindLocal,
    #[serde(alias = "accountUnbindDevice")]
    AccountUnbindDevice {
        id: String,
    },
    #[serde(alias = "accountRenameDevice")]
    AccountRenameDevice {
        id: String,
        alias: String,
    },
    #[serde(
        alias = "refreshDevices",
        alias = "accountRefresh",
        alias = "account_refresh"
    )]
    RefreshDevices,
    #[serde(alias = "setDeviceTags")]
    SetDeviceTags {
        id: String,
        #[serde(default)]
        tags: Vec<String>,
    },
    // Virtual display & headless / wireless extended display
    #[serde(alias = "vddRefresh")]
    VddRefresh,
    #[serde(alias = "displayRecoveryStatus")]
    DisplayRecoveryStatus,
    #[serde(alias = "retryDisplayRecovery")]
    RetryDisplayRecovery,
    #[serde(alias = "vddInstall")]
    VddInstall,
    #[serde(alias = "setVirtualDisplay")]
    SetVirtualDisplay {
        mode: String,
        #[serde(default = "default_vdisplay_width")]
        width: u16,
        #[serde(default = "default_vdisplay_height")]
        height: u16,
        #[serde(
            rename = "refreshHz",
            alias = "refresh_hz",
            default = "default_vdisplay_refresh"
        )]
        refresh_hz: u16,
    },
    #[cfg(any(windows, target_os = "macos"))]
    #[serde(alias = "resizeVirtualDisplay")]
    ResizeVirtualDisplay {
        #[serde(rename = "requestId", alias = "request_id")]
        request_id: u64,
        #[serde(rename = "displayId", alias = "display_id")]
        display_id: u8,
        width: u16,
        height: u16,
        #[serde(
            rename = "refreshHz",
            alias = "refresh_hz",
            default = "default_vdisplay_refresh"
        )]
        refresh_hz: u16,
    },
    // 15-minute revocable read-only web screen share link
    #[serde(alias = "shareCreate")]
    ShareCreate {
        #[serde(
            rename = "ttlSecs",
            alias = "ttl_secs",
            default = "default_share_ttl_secs"
        )]
        ttl_secs: u32,
    },
    #[serde(alias = "shareRevoke")]
    ShareRevoke,
    #[serde(alias = "networkDoctorRun")]
    NetworkDoctorRun,
    #[serde(alias = "aiSkillInstall")]
    AiSkillInstall,
    #[serde(alias = "aiSkillRefresh")]
    AiSkillRefresh,
    #[serde(alias = "gnbSaveAndToggle")]
    GnbSaveAndToggle {
        enabled: bool,
        #[serde(default = "default_gnb_mode")]
        mode: String,
        #[serde(rename = "roomId", alias = "room_id", default)]
        room_id: String,
        #[serde(default)]
        passcode: String,
        #[serde(rename = "customConfDir", alias = "custom_conf_dir", default)]
        custom_conf_dir: String,
        #[serde(rename = "indexAddr", alias = "index_addr", default)]
        index_addr: String,
    },
    #[serde(alias = "gnbRefresh")]
    GnbRefresh,
    #[serde(alias = "exportDiagnosticBundle")]
    ExportDiagnosticBundle,
}

fn default_gnb_mode() -> String {
    "account".to_owned()
}

fn default_share_ttl_secs() -> u32 {
    900
}

fn default_vdisplay_width() -> u16 {
    1920
}

fn default_vdisplay_height() -> u16 {
    1080
}

fn default_vdisplay_refresh() -> u16 {
    60
}

fn default_bind_this_device() -> bool {
    true
}

/// Parses a JSON command string, accepting both the canonical `"op"` tag and
/// the `"cmd"` alias used in spec payloads.
fn parse_command_json(cmd_str: &str) -> Result<Command, serde_json::Error> {
    match serde_json::from_str::<Command>(cmd_str) {
        Ok(cmd) => Ok(cmd),
        Err(first_err) => {
            if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(cmd_str)
                && let Some(obj) = value.as_object_mut()
                && !obj.contains_key("op")
                && let Some(cmd_val) = obj.remove("cmd")
            {
                obj.insert("op".to_owned(), cmd_val);
                return serde_json::from_value::<Command>(value);
            }
            Err(first_err)
        }
    }
}

/// Executes a JSON command string and returns a JSON response string.
pub fn dispatch_json(cmd_str: &str) -> String {
    let cmd: Command = match parse_command_json(cmd_str) {
        Ok(c) => c,
        Err(err) => return DispatchResponse::err(format!("命令解析失败：{err}")).to_json(),
    };

    // Pure stateless commands work even before `yq_ffi_init`.
    match &cmd {
        Command::ParseShareText { text } => {
            let normalized = normalize_share_whitespace(text);
            let resp = match parse_share_text(&normalized) {
                Some((id, code)) => ShareTextResponse {
                    ok: true,
                    is_ticket: Some(id.starts_with("YQ1.")),
                    id: Some(id),
                    code,
                    message: None,
                },
                None => ShareTextResponse {
                    ok: false,
                    id: None,
                    code: None,
                    is_ticket: None,
                    message: Some("未识别到有效的设备 ID 或连接票据".to_owned()),
                },
            };
            return serde_json::to_string(&resp)
                .unwrap_or_else(|_| DispatchResponse::err("serialize error").to_json());
        }
        Command::GeneratePassword => {
            let resp = match generate_fixed_password() {
                Ok(password) => GeneratePasswordResponse {
                    ok: true,
                    password: Some(password),
                    message: None,
                },
                Err(err) => GeneratePasswordResponse {
                    ok: false,
                    password: None,
                    message: Some(err),
                },
            };
            return serde_json::to_string(&resp)
                .unwrap_or_else(|_| DispatchResponse::err("serialize error").to_json());
        }
        _ => {}
    }

    let Some(rt) = current_runtime() else {
        return DispatchResponse::err("运行时尚未初始化，请先调用 yq_ffi_init").to_json();
    };

    match cmd {
        Command::ParseShareText { .. } | Command::GeneratePassword => unreachable!(),
        Command::ToggleAllowRemote { enabled } => {
            let next = enabled.unwrap_or_else(|| !rt.state.lock().allow_remote);
            if !next {
                rt.share.revoke_if_active();
            }
            match rt.service.set_user_allow_remote(next) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(message) => DispatchResponse::err(message).to_json(),
            }
        }
        Command::NewTicket => {
            if rt.service.is_delegated() {
                return DispatchResponse::err("系统服务接管期间无法刷新直连票据").to_json();
            }
            rt.controlled.request_new_ticket();
            DispatchResponse::ok().to_json()
        }
        Command::DisconnectAll | Command::DisconnectControlled => {
            if matches!(cmd, Command::DisconnectAll) {
                rt.controller.disconnect();
            }
            rt.controlled.request_disconnect();
            match rt.service.notify_disconnect_controlled() {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(message) => DispatchResponse::err(message).to_json(),
            }
        }
        Command::PromptAnswer {
            request_id,
            decision,
            trust,
        } => {
            let answer = match decision.as_str() {
                "control" => PromptAnswer::Control,
                "view" => PromptAnswer::View,
                "reject" => PromptAnswer::Reject,
                other => {
                    return DispatchResponse::err(format!("未知的授权决定：{other}")).to_json();
                }
            };
            let result = if rt.service.is_delegated() {
                rt.service.answer_prompt(&request_id, answer, trust)
            } else {
                rt.controlled.answer_prompt(&request_id, answer, trust)
            };
            if let Err(err) = result {
                return DispatchResponse::err(err).to_json();
            }
            rt.state.update(|s| {
                if s.prompt
                    .as_ref()
                    .is_some_and(|p| p.request_id == request_id)
                {
                    s.prompt = None;
                }
            });
            DispatchResponse::ok().to_json()
        }
        Command::SaveAlias { alias } => match save_alias(&rt.data_dir, &alias) {
            Ok(saved) => {
                let effective_name = if saved.is_empty() {
                    local_host_name()
                } else {
                    saved.clone()
                };
                rt.lan_cache.clear_directory_base();
                rt.state.update(|s| {
                    s.machine_alias = saved;
                    s.device_name = effective_name;
                    s.alias_status = "设备别名已保存".to_owned();
                });
                rt.controlled.reload_presence();
                DispatchResponse::ok_msg("设备别名已保存").to_json()
            }
            Err(err) => DispatchResponse::err(format!("保存别名失败：{err}")).to_json(),
        },
        Command::SaveNetwork {
            server_url,
            registration_code,
        } => match save_network(&rt.data_dir, &server_url, &registration_code) {
            Ok(()) => {
                let trimmed = server_url.trim().to_owned();
                let status_msg = if trimmed.is_empty() {
                    "已清除服务器配置，当前使用局域网直连或连接票据".to_owned()
                } else {
                    "已保存配置，正在连接服务器验证注册…".to_owned()
                };
                rt.state.update(|s| {
                    s.server_url = trimmed.clone();
                    s.registration_code = registration_code;
                    s.network_status = status_msg.clone();
                    s.network_status_kind = "info".to_owned();
                    if !trimmed.is_empty() {
                        s.footer_status = "正在连接目录服务器…".to_owned();
                        s.footer_online = false;
                    }
                });
                rt.controlled.reload_presence();
                rt.service.notify_account_sync();
                DispatchResponse::ok_msg(status_msg).to_json()
            }
            Err(err) => {
                rt.state.update(|s| {
                    s.network_status = err.clone();
                    s.network_status_kind = "error".to_owned();
                });
                DispatchResponse::err(err).to_json()
            }
        },
        Command::SetLanDiscovery { enabled } => match save_lan_discovery(&rt.data_dir, enabled) {
            Ok(()) => {
                if enabled {
                    rt.state.update(|s| {
                        s.lan_discovery = true;
                        s.lan_scanning = true;
                    });
                } else {
                    rt.lan_cache.clear_lan_devices();
                    rt.state.update(|s| {
                        s.lan_discovery = false;
                        s.lan_scanning = false;
                    });
                    rt.lan_cache
                        .sync_to_state(&rt.data_dir, &rt.state, &rt.controlling_short_id);
                }
                rt.lan_cache.trigger_refresh();
                rt.controlled.reload_presence();
                DispatchResponse::ok().to_json()
            }
            Err(err) => DispatchResponse::err(format!("保存局域网发现开关失败：{err}")).to_json(),
        },
        Command::SetDirectPhysicalNic { enabled } => {
            match save_direct_physical_nic(&rt.data_dir, enabled) {
                Ok(()) => {
                    rt.state.update(|s| {
                        s.direct_physical_nic = enabled;
                    });
                    rt.controlled.reload_presence();
                    let msg = if enabled {
                        "已开启物理网卡穿透代理直连，新会话将优先绕过 TUN 虚拟路由"
                    } else {
                        "已关闭物理网卡穿透代理直连，恢复系统默认路由"
                    };
                    DispatchResponse::ok_msg(msg).to_json()
                }
                Err(err) => {
                    DispatchResponse::err(format!("保存物理网卡直连设置失败：{err}")).to_json()
                }
            }
        }
        Command::SetNetworkRouteMode { mode } => {
            match save_network_route_mode(&rt.data_dir, &mode) {
                Ok(normalized) => {
                    rt.state.update(|s| {
                        s.network_route_mode = normalized.clone();
                    });
                    rt.service.notify_account_sync();
                    rt.lan_cache
                        .sync_to_state(&rt.data_dir, &rt.state, &rt.controlling_short_id);
                    rt.lan_cache.trigger_refresh();
                    rt.controlled.reload_presence();
                    let msg = match normalized.as_str() {
                        "standard" => "仅使用局域网直连",
                        _ => "同一局域网优先直连，跨网使用 GNB",
                    };
                    DispatchResponse::ok_msg(msg).to_json()
                }
                Err(err) => DispatchResponse::err(format!("保存连接路由策略失败：{err}")).to_json(),
            }
        }
        Command::TriggerGnbHotUpgrade => match rt.controller.trigger_gnb_hot_upgrade() {
            Ok(()) => DispatchResponse::ok_msg("正在检查 OpenGNB 直连路径…").to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::RefreshLan => {
            if rt.state.lock().lan_discovery {
                rt.state.update(|s| s.lan_scanning = true);
                rt.lan_cache.trigger_refresh();
                DispatchResponse::ok_msg("正在扫描局域网设备…").to_json()
            } else {
                rt.state.update(|s| s.lan_scanning = false);
                DispatchResponse::ok_msg("局域网发现已关闭").to_json()
            }
        }
        Command::SetOverlayShow { show } => {
            if !rt.service.is_delegated()
                && let Err(reason) = rt.controlled.set_overlay_show(show)
            {
                return DispatchResponse::err(reason).to_json();
            }
            match save_overlay_show(&rt.data_dir, show) {
                Ok(()) => {
                    rt.state.update(|s| s.overlay_show = show);
                    rt.service.notify_overlay_show(show);
                    DispatchResponse::ok().to_json()
                }
                Err(err) => DispatchResponse::err(format!("保存提示条设置失败：{err}")).to_json(),
            }
        }
        Command::SaveUiPreferences {
            theme_mode,
            default_color_mode,
            default_target_fps,
            default_gamepad_auto_enable,
            prioritize_motion,
            adaptive_text,
        } => {
            let _rmw = crate::auth_store::lock_settings_rmw();
            let res = yq_core::settings::SettingsStore::open(&rt.data_dir).and_then(|store| {
                let mut f = store.load()?;
                if let Some(ref tm) = theme_mode {
                    let norm = match tm.trim().to_ascii_lowercase().as_str() {
                        "light" => "light",
                        "system" => "system",
                        _ => "dark",
                    };
                    f.theme_mode = norm.to_owned();
                }
                if let Some(ref cm) = default_color_mode {
                    f.default_color_mode = if cm.trim().eq_ignore_ascii_case("yuv444") {
                        "yuv444".to_owned()
                    } else {
                        "yuv420".to_owned()
                    };
                }
                if let Some(fps) = default_target_fps
                    && matches!(fps, 60 | 120 | 144)
                {
                    f.default_target_fps = fps;
                }
                if let Some(gp) = default_gamepad_auto_enable {
                    f.default_gamepad_auto_enable = gp;
                }
                if let Some(value) = prioritize_motion {
                    f.prioritize_motion = value;
                }
                if let Some(value) = adaptive_text {
                    f.adaptive_text = value;
                }
                store.save(&f)?;
                Ok(f)
            });
            match res {
                Ok(f) => {
                    rt.state.update(|s| {
                        s.theme_mode = f.theme_mode.clone();
                        s.default_color_mode = if f.default_color_mode == "yuv444" {
                            "yuv444".to_owned()
                        } else {
                            "yuv420".to_owned()
                        };
                        s.default_target_fps = match f.default_target_fps {
                            120 => 120,
                            144 => 144,
                            _ => 60,
                        };
                        s.default_gamepad_auto_enable = f.default_gamepad_auto_enable;
                        s.prioritize_motion = f.prioritize_motion;
                        s.adaptive_text = f.adaptive_text;
                    });
                    DispatchResponse::ok().to_json()
                }
                Err(err) => DispatchResponse::err(format!("保存偏好设置失败：{err}")).to_json(),
            }
        }
        Command::SaveSecurity {
            auth_code,
            auth_prompt,
            auth_dual,
            refresh_mode,
            allow_terminal,
            account_auto_trust,
            account_require_password,
            account_prompt_only,
        } => {
            let refresh = mode_to_refresh(refresh_mode);
            let effective_prompt = auth_prompt || auth_dual;
            let (cur_terminal, cur_auto_trust, cur_require_pw, cur_account_prompt) = {
                let guard = rt.state.lock();
                (
                    guard.security.allow_terminal,
                    guard.security.account_auto_trust,
                    guard.security.account_require_password,
                    guard.security.account_prompt_only,
                )
            };
            let effective_terminal = allow_terminal.unwrap_or(cur_terminal);
            let effective_auto_trust = account_auto_trust.unwrap_or(cur_auto_trust);
            let effective_require_pw = account_require_password.unwrap_or(cur_require_pw);
            let effective_account_prompt = account_prompt_only.unwrap_or(cur_account_prompt);
            let sec = SecuritySettings {
                code: auth_code,
                prompt: effective_prompt,
                dual: auth_dual,
                refresh: refresh.clone(),
                allow_terminal: effective_terminal,
                account_auto_trust: effective_auto_trust,
                account_require_password: effective_require_pw,
                account_prompt_only: effective_account_prompt,
            };
            match save_security(&rt.data_dir, &sec) {
                Ok(()) => {
                    let summary =
                        format_auth_summary(auth_code, effective_prompt, auth_dual, refresh);
                    rt.state.update(|s| {
                        s.security.auth_code = auth_code;
                        s.security.auth_prompt = effective_prompt;
                        s.security.auth_dual = auth_dual;
                        s.security.refresh_mode = refresh_mode.min(2);
                        s.security.allow_terminal = effective_terminal;
                        s.security.account_auto_trust = effective_auto_trust;
                        s.security.account_require_password = effective_require_pw;
                        s.security.account_prompt_only = effective_account_prompt;
                        s.account.auto_trust_peers = effective_auto_trust;
                        s.account.require_password = effective_require_pw;
                        s.auth_summary = summary;
                    });
                    rt.service.notify_account_sync();
                    DispatchResponse::ok().to_json()
                }
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::ChangePassword { password, confirm } => {
            match set_fixed_password(&rt.data_dir, &password, &confirm) {
                Ok(()) => {
                    let msg = "访问密码已更新".to_owned();
                    rt.state
                        .update(|s| s.security.password_status = msg.clone());
                    DispatchResponse::ok_msg(msg).to_json()
                }
                Err(err) => {
                    rt.state
                        .update(|s| s.security.password_status = err.clone());
                    DispatchResponse::err(err).to_json()
                }
            }
        }
        Command::UntrustDevice { key } => match untrust(&rt.data_dir, &key) {
            Ok(()) => {
                let list = list_trusted_devices(&rt.data_dir);
                rt.state.update(|s| s.security.trusted_devices = list);
                DispatchResponse::ok().to_json()
            }
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::Connect {
            target,
            code,
            permission,
            headless_terminal,
            headless_files,
        } => match rt.controller.connect(
            &target,
            code,
            permission.as_deref(),
            headless_terminal,
            headless_files,
        ) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::DisconnectSession => {
            rt.controller.disconnect();
            DispatchResponse::ok().to_json()
        }
        Command::PinAnswer { trust } => {
            rt.controller.pin_answer(trust);
            DispatchResponse::ok().to_json()
        }
        Command::SelectDisplay { id } => match rt.controller.select_display(id) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetAudio { enabled } => match rt.controller.set_audio(enabled) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetRemoteMute { muted } => match rt.controller.set_remote_mute(muted) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetClipboard { enabled } => match rt.controller.set_clipboard(enabled) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetRelativeMouse { enabled } => match rt.controller.set_relative_mouse(enabled) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetQualityTier { tier } => match QualityTier::from_name(tier.trim()) {
            Some(parsed) => match rt.controller.set_quality_tier(parsed) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            },
            None => DispatchResponse::err(format!("未知画质档位：{tier}")).to_json(),
        },
        Command::SetColorMode { mode } => {
            if let Err(err) = check_control_session(&rt.state, "切换色彩模式") {
                return DispatchResponse::err(err).to_json();
            }
            let normalized = mode.trim().to_ascii_lowercase();
            let parsed = match normalized.as_str() {
                "yuv444" | "444" => Some(ColorMode::Yuv444),
                "yuv420" | "420" => Some(ColorMode::Yuv420),
                other => ColorMode::from_name(other),
            };
            match parsed {
                Some(color_mode) => match rt.controller.set_color_mode(color_mode) {
                    Ok(()) => DispatchResponse::ok().to_json(),
                    Err(err) => DispatchResponse::err(err).to_json(),
                },
                None => DispatchResponse::err(format!("未知色彩模式：{mode}")).to_json(),
            }
        }
        Command::SetTargetFps { fps } => {
            if let Err(err) = check_control_session(&rt.state, "调整目标帧率") {
                return DispatchResponse::err(err).to_json();
            }
            match rt.controller.set_target_fps(fps) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::SetGamepadEnabled { enabled } => {
            if let Err(err) = check_control_session(&rt.state, "切换手柄透传") {
                return DispatchResponse::err(err).to_json();
            }
            match rt.controller.set_gamepad_enabled(enabled) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::SetPrivacyMode { enabled } => match rt.controller.set_privacy_mode(enabled) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::RemotePower {
            action,
            power_session_id,
        } => match rt.controller.remote_power(action, power_session_id) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::PortForwardAdd {
            name,
            local_port,
            remote_host,
            remote_port,
        } => match rt
            .controller
            .port_forward
            .add_rule(&name, local_port, &remote_host, remote_port)
        {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::PortForwardRemove { id } => match rt.controller.port_forward.remove_rule(&id) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::PortForwardToggle { id, enabled } => {
            match rt.controller.port_forward.toggle_rule(&id, enabled) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::KeymapSelect { id } => {
            match preset_host::select_keymap(&rt.data_dir, &rt.state, &id) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::KeymapSave { preset } => {
            match preset_host::save_keymap(&rt.data_dir, &rt.state, preset) {
                Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::KeymapDelete { id } => {
            match preset_host::delete_keymap(&rt.data_dir, &rt.state, &id) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::MacroSave { macro_item } => {
            match preset_host::save_macro(&rt.data_dir, &rt.state, macro_item) {
                Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::MacroDelete { id } => {
            match preset_host::delete_macro(&rt.data_dir, &rt.state, &id) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::MacroReplay { id } => match rt.controller.macro_replay.replay(
            &rt.state,
            Arc::clone(&rt.controller.input),
            &id,
        ) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetInputFeedback { enabled } => match rt.controller.set_input_feedback(enabled) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetVideoPaused { paused } => match rt.controller.set_video_paused(paused) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetTouchMode { mode } => match mode.trim() {
            "pointer" | "direct" => {
                let normalized = mode.trim().to_owned();
                rt.state.update(|s| s.session.touch_mode = normalized);
                DispatchResponse::ok().to_json()
            }
            other => DispatchResponse::err(format!("未知触控模式：{other}")).to_json(),
        },
        Command::SetMacKeySwap { enabled } => {
            rt.controller.input.set_mac_key_swap(enabled);
            rt.state.update(|s| s.session.mac_key_swap = enabled);
            DispatchResponse::ok().to_json()
        }
        Command::TerminalOpen { cols, rows } => match rt.controller.terminal_open(cols, rows) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::TerminalInput { data } => match rt.controller.terminal_input(data) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::TerminalClear => match rt.controller.terminal_clear() {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::TerminalClose => match rt.controller.terminal_close() {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::WolBind {
            id,
            name,
            mac,
            broadcast,
        } => match wol_host::bind_wol(&rt.data_dir, &rt.state, &id, &name, &mac, &broadcast) {
            Ok(msg) => {
                if let Ok(parsed_mac) = yq_core::wol::parse_mac(&mac) {
                    rt.account.sync_wol_meta_best_effort(
                        id,
                        yq_core::wol::format_mac(parsed_mac),
                        broadcast.trim().to_owned(),
                    );
                }
                DispatchResponse::ok_msg(msg).to_json()
            }
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::WolUnbind { id } => match wol_host::unbind_wol(&rt.data_dir, &rt.state, &id) {
            Ok(()) => {
                rt.account
                    .sync_wol_meta_best_effort(id, String::new(), String::new());
                DispatchResponse::ok_msg("已解除 MAC 绑定").to_json()
            }
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::WolWake {
            id,
            mac,
            broadcast,
            via_active_session,
        } => match wol_host::resolve_wol_target(&rt.data_dir, &id, &mac, &broadcast) {
            Ok((mac_bytes, _, eff_broadcast)) => {
                let res = if via_active_session {
                    rt.controller.wol_relay(mac_bytes, eff_broadcast)
                } else {
                    wol_host::send_local_wol(mac_bytes, &eff_broadcast)
                };
                match res {
                    Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
                    Err(err) => DispatchResponse::err(err).to_json(),
                }
            }
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SendShortcut { combo } => match rt.controller.input.send_shortcut(&combo) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SendText { text } => match rt.controller.input.send_text(&text) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FileBrowseLocal { path } => match rt
            .controller
            .dispatch_file(FileHostCmd::BrowseLocal { path })
        {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FileBackLocal => match rt.controller.dispatch_file(FileHostCmd::BackLocal) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FileBrowseRemote { path } => match rt
            .controller
            .dispatch_file(FileHostCmd::BrowseRemote { path })
        {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FileBackRemote => match rt.controller.dispatch_file(FileHostCmd::BackRemote) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FileMkdirRemote { name } => match rt
            .controller
            .dispatch_file(FileHostCmd::MkdirRemote { name })
        {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FileSend {
            paths,
            mount_clipboard,
        } => match rt.controller.dispatch_file(FileHostCmd::Send {
            paths,
            mount_clipboard,
        }) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FilePull { paths } => {
            match rt.controller.dispatch_file(FileHostCmd::Pull { paths }) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::FileCancel { id } => {
            match rt.controller.dispatch_file(FileHostCmd::Cancel { id }) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::FilePause { id } => match rt.controller.dispatch_file(FileHostCmd::Pause { id }) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FileResume { id } => {
            match rt.controller.dispatch_file(FileHostCmd::Resume { id }) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::FileRetry { id } => match rt.controller.dispatch_file(FileHostCmd::Retry { id }) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::FileOpenLocation { path } => match file_host::open_location(&path) {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ClipboardConfirmSync => match rt.controller.clipboard_confirm_sync() {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ClipboardCancelSync => match rt.controller.clipboard_cancel_sync() {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ClipboardDismiss => match rt.controller.clipboard_dismiss() {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ClipboardPullResumable => match rt.controller.clipboard_pull_resumable() {
            Ok(()) => DispatchResponse::ok().to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ServiceInstall => match rt.service.dispatch_action(ServiceAction::Install) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ServiceUninstall => match rt.service.dispatch_action(ServiceAction::Uninstall) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ServiceStart => match rt.service.dispatch_action(ServiceAction::Start) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ServiceStop => match rt.service.dispatch_action(ServiceAction::Stop) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ServiceSync => match rt.service.dispatch_action(ServiceAction::Sync) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::AccountRegister {
            server_url,
            registration_code,
            username,
            password,
            bind_this_device,
        } => match rt.account.register(
            server_url,
            registration_code,
            username,
            password,
            bind_this_device,
        ) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::AccountLogin {
            server_url,
            registration_code,
            username,
            password,
            bind_this_device,
        } => match rt.account.login(
            server_url,
            registration_code,
            username,
            password,
            bind_this_device,
        ) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::AccountLogout => match rt.account.logout() {
            Ok(msg) => {
                rt.service.notify_account_logout();
                DispatchResponse::ok_msg(msg).to_json()
            }
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::RefreshDevices => {
            if rt.state.lock().lan_discovery {
                rt.state.update(|s| s.lan_scanning = true);
                rt.lan_cache.trigger_refresh();
            }
            match rt.account.refresh_devices() {
                Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::AccountBindLocal => match rt.account.bind_local() {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::AccountUnbindLocal => match rt.account.unbind_local() {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::AccountUnbindDevice { id } => match rt.account.unbind_device(id) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::AccountRenameDevice { id, alias } => match rt.account.rename_device(id, alias) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::SetDeviceTags { id, tags } => {
            match crate::service_ipc::set_device_tags_and_sync(&rt.data_dir, &rt.state, &id, &tags)
            {
                Ok(_) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::VddRefresh => {
            let snap = crate::vdisplay_host::refresh_local_vdd(&rt.state);
            DispatchResponse::ok_msg(snap.status_message).to_json()
        }
        Command::DisplayRecoveryStatus | Command::RetryDisplayRecovery => {
            #[cfg(windows)]
            {
                let retry = matches!(cmd, Command::RetryDisplayRecovery);
                let runtime = rt.runtime.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(runtime) = runtime.as_ref() else {
                    return DispatchResponse::err("运行时已关闭").to_json();
                };
                rt.display_recovery.dispatch(
                    &rt.data_dir,
                    &rt.state,
                    retry,
                    runtime.handle(),
                    yq_platform_windows::virtual_display::retry_display_recovery,
                )
            }
            #[cfg(not(windows))]
            {
                serde_json::json!({"ok":false,"supported":false,"message":"当前平台不支持显示布局恢复"}).to_string()
            }
        }
        Command::VddInstall => {
            #[cfg(windows)]
            if rt.display_recovery.busy() {
                return DispatchResponse::err("正在恢复显示布局，请稍后再安装驱动").to_json();
            }
            match crate::vdisplay_host::dispatch_vdd_install(&rt.state, &rt.data_dir) {
                Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::SetVirtualDisplay {
            mode,
            width,
            height,
            refresh_hz,
        } => {
            let (parsed_mode, w, h, hz) = match crate::vdisplay_host::parse_virtual_display_request(
                &mode, width, height, refresh_hz,
            ) {
                Ok(v) => v,
                Err(err) => return DispatchResponse::err(err).to_json(),
            };
            if let Err(err) = check_control_session(&rt.state, "切换虚拟显示器") {
                return DispatchResponse::err(err).to_json();
            }
            match rt.controller.set_virtual_display(parsed_mode, w, h, hz) {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        Command::ResizeVirtualDisplay {
            request_id,
            display_id,
            width,
            height,
            refresh_hz,
        } => {
            if let Err(err) = check_control_session(&rt.state, "跟随窗口调整分辨率") {
                return DispatchResponse::err(err).to_json();
            }
            match rt
                .controller
                .resize_virtual_display(request_id, display_id, width, height, refresh_hz)
            {
                Ok(()) => DispatchResponse::ok().to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::ShareCreate { ttl_secs } => match rt.share.create_share(ttl_secs) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ShareRevoke => match rt.share.revoke_share() {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::NetworkDoctorRun => rt.doctor.run().to_json(),
        Command::AiSkillRefresh => {
            let snap = crate::skill_host::refresh_ai_skill_state(&rt.state, &rt.data_dir);
            DispatchResponse::ok_msg(snap.status_message).to_json()
        }
        Command::AiSkillInstall => {
            match crate::skill_host::dispatch_ai_skill_install(&rt.state, &rt.data_dir) {
                Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
        Command::GnbSaveAndToggle {
            enabled,
            mode,
            room_id,
            passcode,
            custom_conf_dir,
            index_addr,
        } => match rt.gnb.save_and_toggle(
            enabled,
            &mode,
            &room_id,
            &passcode,
            &custom_conf_dir,
            &index_addr,
        ) {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::GnbRefresh => match rt.gnb.refresh() {
            Ok(msg) => DispatchResponse::ok_msg(msg).to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        },
        Command::ExportDiagnosticBundle => {
            let snapshot = rt.state.shared_snapshot();
            match crate::diag_bundle::export_diagnostic_bundle(&rt.data_dir, &snapshot) {
                Ok(path) => {
                    DispatchResponse::ok_msg(format!("已导出脱敏诊断包：{}", path.display()))
                        .to_json()
                }
                Err(err) => DispatchResponse::err(err).to_json(),
            }
        }
    }
}

fn check_control_session(state: &AppState, action: &str) -> Result<(), String> {
    let guard = state.lock();
    if guard.session.phase != "connected" {
        return Err(format!("当前没有已连接的远控会话，无法{action}"));
    }
    if guard.session.read_only {
        return Err(format!(
            "仅观看模式下不可{action}（read-only session cannot {action}）"
        ));
    }
    Ok(())
}

fn default_terminal_cols() -> u16 {
    120
}

fn default_terminal_rows() -> u16 {
    32
}

pub fn input_mouse_move(nx: f32, ny: f32) {
    if let Some(rt) = current_runtime() {
        rt.controller.input.mouse_move(nx, ny);
    }
}

pub fn input_mouse_rel(dx: i32, dy: i32) {
    if let Some(rt) = current_runtime() {
        rt.controller.input.mouse_rel(dx, dy);
    }
}

pub fn input_mouse_button(button: u8, down: bool, nx: f32, ny: f32) {
    if let Some(rt) = current_runtime() {
        rt.controller.input.mouse_button(button, down, nx, ny);
    }
}

pub fn input_wheel(dx_120: i32, dy_120: i32, nx: f32, ny: f32) {
    if let Some(rt) = current_runtime() {
        rt.controller.input.wheel(dx_120, dy_120, nx, ny);
    }
}

pub fn input_key(scancode: u16, extended: bool, down: bool) {
    if let Some(rt) = current_runtime() {
        rt.controller.input.key(scancode, extended, down);
    }
}

pub fn input_release_all() {
    if let Some(rt) = current_runtime() {
        rt.controller.input.release_all();
    }
}

#[allow(clippy::too_many_arguments)]
pub fn input_gamepad(
    pad_index: u8,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
) {
    if pad_index >= MAX_GAMEPADS {
        return;
    }
    if let Some(rt) = current_runtime() {
        rt.controller.input.gamepad(GamepadSnapshot {
            pad_index,
            buttons,
            left_trigger,
            right_trigger,
            thumb_lx,
            thumb_ly,
            thumb_rx,
            thumb_ry,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_pools_respect_small_machines_and_bound_idle_workers() {
        for cpus in 1..=3 {
            assert_eq!(io_workers(cpus, false), cpus);
            assert_eq!(io_workers(cpus, true), cpus);
        }
        for cpus in [4, 14, 32, 128] {
            assert_eq!(io_workers(cpus, false), 3);
            assert_eq!(io_workers(cpus, true), 4);
        }
    }

    #[test]
    fn remote_power_requires_bound_session_and_known_action() {
        for (wire, expected) in [
            ("restart", PowerAction::Restart),
            ("shutdown", PowerAction::Shutdown),
        ] {
            let cmd =
                format!(r#"{{"op":"remote_power","action":"{wire}","powerSessionId":"grant"}}"#);
            assert!(matches!(parse_command_json(&cmd),
                Ok(Command::RemotePower { action, power_session_id }) if action == expected && power_session_id == "grant"));
        }
        for bad in [
            r#"{"op":"remote_power","action":"restart"}"#,
            r#"{"op":"remote_power","action":"other","powerSessionId":"grant"}"#,
        ] {
            assert!(parse_command_json(bad).is_err());
        }
    }

    #[test]
    fn parses_local_display_recovery_commands() {
        for op in ["display_recovery_status", "displayRecoveryStatus"] {
            assert!(matches!(
                parse_command_json(&format!(r#"{{"op":"{op}"}}"#)),
                Ok(Command::DisplayRecoveryStatus)
            ));
        }
        for op in ["retry_display_recovery", "retryDisplayRecovery"] {
            assert!(matches!(
                parse_command_json(&format!(r#"{{"op":"{op}"}}"#)),
                Ok(Command::RetryDisplayRecovery)
            ));
        }
    }

    #[test]
    fn parses_network_doctor_run_command_variants() {
        assert!(matches!(
            parse_command_json(r#"{"op":"network_doctor_run"}"#),
            Ok(Command::NetworkDoctorRun)
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"networkDoctorRun"}"#),
            Ok(Command::NetworkDoctorRun)
        ));
        assert!(matches!(
            parse_command_json(r#"{"cmd":"network_doctor_run"}"#),
            Ok(Command::NetworkDoctorRun)
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"set_direct_physical_nic","enabled":true}"#),
            Ok(Command::SetDirectPhysicalNic { enabled: true })
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"setDirectPhysicalNic","enabled":false}"#),
            Ok(Command::SetDirectPhysicalNic { enabled: false })
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"set_network_route_mode","mode":"gnb_first"}"#),
            Ok(Command::SetNetworkRouteMode { mode }) if mode == "gnb_first"
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"setNetworkRouteMode","mode":"standard"}"#),
            Ok(Command::SetNetworkRouteMode { mode }) if mode == "standard"
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"trigger_gnb_hot_upgrade"}"#),
            Ok(Command::TriggerGnbHotUpgrade)
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"triggerGnbHotUpgrade"}"#),
            Ok(Command::TriggerGnbHotUpgrade)
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"ai_skill_install"}"#),
            Ok(Command::AiSkillInstall)
        ));
        assert!(matches!(
            parse_command_json(r#"{"op":"ai_skill_refresh"}"#),
            Ok(Command::AiSkillRefresh)
        ));
    }

    #[test]
    fn gnb_commands_and_snapshot_json_match_flutter_contract_verbatim() {
        let parsed = parse_command_json(
            r#"{"op":"gnb_save_and_toggle","enabled":false,"mode":"room","roomId":"team-42","passcode":"secret123","customConfDir":"","indexAddr":"107.172.127.175/9001"}"#,
        )
        .expect("parse gnb_save_and_toggle");
        match parsed {
            Command::GnbSaveAndToggle {
                enabled,
                mode,
                room_id,
                passcode,
                custom_conf_dir,
                index_addr,
            } => {
                assert!(!enabled);
                assert_eq!(mode, "room");
                assert_eq!(room_id, "team-42");
                assert_eq!(passcode, "secret123");
                assert!(custom_conf_dir.is_empty());
                assert_eq!(index_addr, "107.172.127.175/9001");
            }
            _ => panic!("wrong command variant"),
        }
        assert!(matches!(
            parse_command_json(r#"{"op":"gnb_refresh"}"#),
            Ok(Command::GnbRefresh)
        ));

        let mut snap = AppStateSnapshot::default();
        snap.gnb.enabled = true;
        snap.gnb.running = true;
        snap.gnb.passcode_set = true;
        snap.gnb.local_node_id = 1001;
        snap.gnb.virtual_ip = "10.199.0.1".to_owned();
        snap.gnb.direct_peer_count = 1;
        snap.gnb.peers.push(crate::state::GnbPeerSnapshot {
            node_id: 1002,
            label: "YQ-AMD".to_owned(),
            virtual_ip: "10.199.0.2".to_owned(),
            direct: true,
            latency_ms: 8,
            rx_bytes: 1024,
            tx_bytes: 2048,
        });
        snap.devices.push(crate::state::DeviceSnapshot {
            id: "123456789".to_owned(),
            name: "YQ-AMD".to_owned(),
            alias: String::new(),
            hostname: "YQ-AMD".to_owned(),
            platform: "windows".to_owned(),
            online: true,
            controlled: false,
            is_self: false,
            account_bound: true,
            last_seen_unix_ms: 1000,
            mac: String::new(),
            broadcast: String::new(),
            is_lan: true,
            lan_addr: "10.199.0.2:54321".to_owned(),
            lan_target: "lan:abc".to_owned(),
            tags: Vec::new(),
            health_summary: String::new(),
            gnb_ip: "10.199.0.2".to_owned(),
            gnb_direct: true,
        });
        snap.lan_devices.push(crate::state::LanDeviceSnapshot {
            id: "lan:abc".to_owned(),
            endpoint_id: "pk".to_owned(),
            short_id: "123456789".to_owned(),
            name: "YQ-AMD".to_owned(),
            platform: "windows".to_owned(),
            lan_addr: "10.199.0.2:54321".to_owned(),
            ip: "10.199.0.2".to_owned(),
            account_bound: true,
            last_seen_unix_ms: 1000,
            gnb_ip: "10.199.0.2".to_owned(),
            gnb_direct: true,
        });

        let json_val = serde_json::to_value(&snap).expect("serialize AppStateSnapshot");
        let gnb = &json_val["gnb"];
        assert_eq!(
            gnb["supported"],
            serde_json::json!(cfg!(any(windows, target_os = "macos")))
        );
        assert_eq!(gnb["binaryFound"], serde_json::json!(false));
        assert_eq!(gnb["wintunFound"], serde_json::json!(false));
        assert_eq!(gnb["enabled"], serde_json::json!(true));
        assert_eq!(gnb["running"], serde_json::json!(true));
        assert_eq!(gnb["busy"], serde_json::json!(false));
        assert_eq!(gnb["serviceManaged"], serde_json::json!(false));
        assert_eq!(gnb["mode"], serde_json::json!("account"));
        assert_eq!(gnb["roomId"], serde_json::json!(""));
        assert_eq!(gnb["passcodeSet"], serde_json::json!(true));
        assert!(
            gnb.get("passcode").is_none(),
            "plaintext passcode must never be serialized into AppStateSnapshot"
        );
        assert_eq!(gnb["customConfDir"], serde_json::json!(""));
        assert_eq!(gnb["indexAddr"], serde_json::json!("107.172.127.175/9001"));
        assert_eq!(gnb["localNodeId"], serde_json::json!(1001));
        assert_eq!(gnb["virtualIp"], serde_json::json!("10.199.0.1"));
        assert_eq!(gnb["directPeerCount"], serde_json::json!(1));
        assert_eq!(gnb["peers"][0]["nodeId"], serde_json::json!(1002));
        assert_eq!(gnb["peers"][0]["label"], serde_json::json!("YQ-AMD"));
        assert_eq!(
            gnb["peers"][0]["virtualIp"],
            serde_json::json!("10.199.0.2")
        );
        assert_eq!(gnb["peers"][0]["direct"], serde_json::json!(true));
        assert_eq!(gnb["peers"][0]["latencyMs"], serde_json::json!(8));
        assert_eq!(gnb["peers"][0]["rxBytes"], serde_json::json!(1024));
        assert_eq!(gnb["peers"][0]["txBytes"], serde_json::json!(2048));
        assert_eq!(
            json_val["devices"][0]["gnbIp"],
            serde_json::json!("10.199.0.2")
        );
        assert_eq!(
            json_val["lanDevices"][0]["gnbIp"],
            serde_json::json!("10.199.0.2")
        );
    }

    #[test]
    fn first_state_has_credentials_and_persisted_controls_before_init_returns() {
        use yq_core::settings::{
            KeymapPreset, SavedPortForwardRule, SettingsFile, SettingsStore, ShortcutMacro,
        };

        let _guard = crate::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        shutdown();
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsFile {
            device_alias: "first-snapshot".into(),
            allow_remote: Some(false),
            allow_terminal: false,
            account_auto_trust: false,
            account_require_password: true,
            keymap_presets: vec![KeymapPreset {
                id: "custom-map".into(),
                name: "Custom".into(),
                ..Default::default()
            }],
            active_keymap_id: "custom-map".into(),
            shortcut_macros: vec![ShortcutMacro {
                id: "custom-macro".into(),
                ..Default::default()
            }],
            port_forwards: vec![SavedPortForwardRule {
                id: "saved-rule".into(),
                local_port: 45001,
                remote_port: 45002,
                enabled: false,
                ..Default::default()
            }],
            ..Default::default()
        };
        let store = SettingsStore::open(dir.path()).unwrap();
        store.save(&settings).unwrap();
        init(dir.path().to_str()).unwrap();
        let live = current_runtime().unwrap();
        let first = live.state.snapshot();
        #[cfg(windows)]
        {
            let overlay = live.controlled.overlay.as_ref().expect("GUI overlay");
            assert!(
                !overlay.is_active(),
                "idle startup must not create an overlay window"
            );
            live.controlled.set_overlay_show(true).unwrap();
            assert!(
                !overlay.is_active(),
                "idle preferences must not start the overlay"
            );
        }
        let workers = live
            .runtime
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .metrics()
            .num_workers();
        shutdown();
        assert_eq!(
            workers,
            io_workers(
                std::thread::available_parallelism().map_or(2, usize::from),
                false
            )
        );

        assert_eq!(first.device_code.len(), crate::auth_store::TEMP_CODE_LEN);
        assert_eq!(first.machine_alias, settings.device_alias);
        assert!(!first.needs_access_setup && !first.allow_remote);
        assert!(!first.security.allow_terminal);
        assert!(!first.security.account_auto_trust && first.security.account_require_password);
        assert_eq!(first.active_keymap_id, "custom-map");
        assert_eq!(first.shortcut_macros[0].id, "custom-macro");
        assert_eq!(first.port_forwards[0].id, "saved-rule");
        assert_eq!(first.port_forwards[0].bound_port, 0);
        assert_eq!(store.load().unwrap().allow_remote, Some(false));
    }

    #[test]
    fn shutdown_deterministically_shuts_down_runtime_even_with_concurrent_arc_clone() {
        let _guard = crate::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        shutdown();
        let dir = tempfile::tempdir().unwrap();
        init(Some(&dir.path().to_string_lossy())).unwrap();

        // Simulate a concurrent caller holding a cloned `Arc<FfiRuntime>` across `shutdown()`.
        let concurrent_ref = current_runtime().expect("runtime initialized");
        assert!(concurrent_ref.runtime.lock().unwrap().is_some());

        shutdown();

        // Even while `concurrent_ref` is still alive, `shutdown()` MUST have taken
        // and shut down the Tokio runtime deterministically.
        assert!(
            concurrent_ref.runtime.lock().unwrap().is_none(),
            "shutdown() must deterministically take and shut down tokio runtime despite concurrent Arc clone"
        );
        assert!(current_runtime().is_none());
        drop(concurrent_ref);
    }
}
