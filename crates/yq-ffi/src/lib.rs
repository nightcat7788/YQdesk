//! Cross-platform C-ABI bridge (`yq_ffi`) driving `yq-core` and platform
//! hardware adapters for the 5-platform Flutter frontend (`app_flutter`).
//!
//! Every exported `extern "C"` symbol enforces:
//! - Null-pointer checks before dereferencing any raw pointer.
//! - `std::panic::catch_unwind` at the FFI boundary so Rust panics never
//!   unwind across C/Dart/C++ frames.
//! - Heap-allocated UTF-8 NUL-terminated return strings released via
//!   [`yq_ffi_free_string`].

mod account_host;
pub mod agent_host;
mod android_media;
mod auth_store;
mod clipboard_host;
mod clipboard_resumable;
#[cfg(windows)]
mod clipboard_stream_host;
mod connection_trace;
pub use connection_trace::FailureReason;
pub use doctor_host::run_headless_doctor;
pub use state::friendly_connect_error;
mod controlled_host;
mod controller_host;
#[cfg(any(windows, target_os = "macos"))]
mod controller_media;
mod diag_bundle;
mod doctor_host;
mod file_host;
mod file_resume;
mod folder_stage;
mod gamepad_host;
mod gnb_budget;
mod gnb_dial;
pub mod gnb_host;
mod input_sink;
mod intranet;
#[cfg(any(target_os = "macos", test))]
mod mac_controller;
mod mac_desktop;
#[cfg(target_os = "macos")]
mod mac_host;
#[cfg(any(target_os = "macos", test))]
mod macos_gnb;
pub use gnb_dial::checked_reply as checked_directory_target;
pub use intranet::{HeadlessTarget, connect_headless_diagnosed, connect_headless_intranet};
mod p2p_upgrade;
mod port_forward_host;
mod presence_host;
mod preset_host;
#[cfg(test)]
mod relay_resolver;
mod runtime;
pub mod service_host;
pub mod service_ipc;
mod share_host;
pub mod skill_host;
mod state;
mod terminal_host;
mod vdisplay_host;
mod video_surface;
mod wol_host;

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};

pub use gnb_host::build_validated_gnb_cli_args;
pub use service_host::{
    OwnerCodeFile, SERVICE_DESCRIPTION, SERVICE_DISPLAY_NAME, SERVICE_NAME, STATUS_FRESHNESS_MS,
    ScmQueryResult, ServiceGnbStatus, ServiceStatusFile, build_service_action_args_with_owner,
    is_status_fresh, owner_code_path, program_data_root, query_scm_service_status,
    quote_windows_arg, read_owner_code, read_service_gnb_status, read_service_status,
    run_headless_service_agent, run_headless_service_agent_async, service_gnb_dir,
    service_gnb_status_path, service_private_dir, service_status_path, write_owner_code,
    write_preserving_dacl, write_service_gnb_status, write_service_status,
};
pub use service_ipc::{
    OWNER_CONTROL_POLL_INTERVAL, OwnerAccountSync, OwnerControlActions, OwnerControlFile,
    OwnerControlTracker, OwnerGnbSpec, SERVICE_LOCKED_REFUSAL_MSG,
    SERVICE_PRIVATE_PATH_REFUSAL_MSG, current_process_user_sid, ensure_not_reparse_point,
    ensure_tree_no_reparse_points, owner_control_path, read_owner_control,
    record_owner_allow_remote, record_owner_disconnect, record_owner_gnb_spec, record_owner_logout,
    record_owner_overlay_show, sync_owner_account_from_user_dir, update_owner_control,
    write_owner_control,
};
pub use state::{GnbPeerSnapshot, GnbSnapshot};
pub use video_surface::{YqDxgiSurface, YqFrameReadyCallback};

use crate::state::{DispatchResponse, UiFormat};
use crate::video_surface::VideoSurfaceBridge;

/// Converts a Rust string to a heap-allocated C string. Interior NUL bytes
/// (impossible in valid JSON, guarded anyway) are replaced with spaces so
/// `CString::new` never fails.
fn into_c_string(s: String) -> *mut c_char {
    let sanitized = if s.as_bytes().contains(&0) {
        s.replace('\0', " ")
    } else {
        s
    };
    match CString::new(sanitized) {
        Ok(cs) => cs.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Safely borrows a UTF-8 string from a nullable C string pointer.
///
/// # Safety
/// If `ptr` is non-null, it must point to a valid NUL-terminated byte string.
unsafe fn c_str_to_opt<'a>(ptr: *const c_char) -> Result<Option<&'a str>, String> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: caller guarantees `ptr` is a valid NUL-terminated C string.
    let cstr = unsafe { CStr::from_ptr(ptr) };
    cstr.to_str()
        .map(Some)
        .map_err(|e| format!("无效的 UTF-8 字符串：{e}"))
}

// ===========================================================================
// 1. Runtime lifecycle & JSON state / command channel
// ===========================================================================

/// Probes first-run access support without initializing the native runtime.
/// Version 1 exposes needsAccessSetup and defers the GUI host until consent.
#[unsafe(no_mangle)]
pub extern "C" fn yq_ffi_access_setup_version() -> u32 {
    1
}

/// Initializes the YQdesk FFI background runtime idempotently.
/// Returns `0` on success, `-1` on initialization error, `-2` on caught panic.
///
/// # Safety
/// If `data_dir_utf8` is non-null, it must point to a valid NUL-terminated
/// UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_init(data_dir_utf8: *const c_char) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let dir = match unsafe { c_str_to_opt(data_dir_utf8) } {
            Ok(d) => d,
            Err(err) => {
                tracing::error!(error = %err, "yq_ffi_init 收到无效路径");
                return -1;
            }
        };
        match runtime::init(dir) {
            Ok(()) => 0,
            Err(err) => {
                tracing::error!(error = %err, "yq_ffi_init 初始化失败");
                -1
            }
        }
    }))
    .unwrap_or(-2)
}

/// Shuts down active sessions and the background runtime within a bounded
/// timeout. Idempotent and safe to call even if `yq_ffi_init` was never called.
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_shutdown() {
    let _ = catch_unwind(AssertUnwindSafe(runtime::shutdown));
}

/// Frees a UTF-8 C string returned by [`yq_ffi_get_state_json`] or
/// [`yq_ffi_dispatch_json`]. Passing null is a safe no-op.
///
/// # Safety
/// `ptr` must either be null or a pointer previously returned by `yq_ffi_*`
/// and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_free_string(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ptr` was created via `CString::into_raw` by this library.
        unsafe {
            let _ = CString::from_raw(ptr);
        }
    }));
}

/// Returns the aggregated JSON state snapshot. Caller must release the
/// returned pointer with [`yq_ffi_free_string`].
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_get_state_json() -> *mut c_char {
    catch_unwind(AssertUnwindSafe(
        || into_c_string(runtime::get_state_json()),
    ))
    .unwrap_or_else(|_| {
        catch_unwind(AssertUnwindSafe(|| into_c_string("{}".to_owned())))
            .unwrap_or(std::ptr::null_mut())
    })
}

/// Returns a newly allocated JSON state snapshot only when the state revision
/// differs from `last_revision` (or `last_revision == 0`); returns null when
/// unchanged so 200ms UI polling incurs zero clone/JSON/rebuild overhead.
/// Writes the current revision into `out_revision` when non-null.
///
/// # Safety
/// If `out_revision` is non-null, it must be a valid writable `*mut u64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_get_state_json_since(
    last_revision: u64,
    out_revision: *mut u64,
) -> *mut c_char {
    match catch_unwind(AssertUnwindSafe(|| {
        let (rev, maybe_json) = runtime::get_state_json_since(last_revision);
        if !out_revision.is_null() {
            // SAFETY: caller guarantees `out_revision` is valid when non-null.
            unsafe {
                *out_revision = rev;
            }
        }
        maybe_json.map_or(std::ptr::null_mut(), into_c_string)
    })) {
        Ok(ptr) => ptr,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Optional polling ABI. Returns either a complete snapshot, a {"hud": ...}
/// patch relative to a previously returned revision, or null for no change.
/// Start at revision zero and reset to zero if a patch cannot be applied.
/// Free non-null results with yq_ffi_free_string.
///
/// # Safety
/// A non-null out_revision must point to a writable u64.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_get_ui_json_since(
    last_revision: u64,
    out_revision: *mut u64,
) -> *mut c_char {
    // SAFETY: the pointer contract is identical to poll_ui_json.
    unsafe { poll_ui_json(last_revision, out_revision, UiFormat::Hud) }
}

/// Like [`yq_ffi_get_ui_json_since`], also accepts transfer row replacements
/// alongside HUD patches. An empty array clears all transfer rows.
///
/// # Safety
/// A non-null out_revision must point to a writable u64.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_get_ui_json_since_v2(
    last_revision: u64,
    out_revision: *mut u64,
) -> *mut c_char {
    // SAFETY: the pointer contract is identical to poll_ui_json.
    unsafe { poll_ui_json(last_revision, out_revision, UiFormat::Transfers) }
}

/// Like [`yq_ffi_get_ui_json_since_v2`], also permits a terminal delta.
/// Match termId and baseSeq before dropping dropUtf16 code units, appending
/// the suffix and advancing outputSeq. Request revision zero on any mismatch.
///
/// # Safety
/// A non-null out_revision must point to a writable u64.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_get_ui_json_since_v3(
    last_revision: u64,
    out_revision: *mut u64,
) -> *mut c_char {
    // SAFETY: the pointer contract is identical to poll_ui_json.
    unsafe { poll_ui_json(last_revision, out_revision, UiFormat::Terminal) }
}

unsafe fn poll_ui_json(
    last_revision: u64,
    out_revision: *mut u64,
    format: UiFormat,
) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        let (rev, json) = runtime::get_ui_json_since(last_revision, format);
        let ptr = json.map_or(std::ptr::null_mut(), into_c_string);
        if !out_revision.is_null() {
            // SAFETY: out_revision satisfies this function's pointer contract.
            unsafe {
                *out_revision = rev;
            }
        }
        ptr
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Executes a JSON command and returns a JSON response string. Caller must
/// release the returned pointer with [`yq_ffi_free_string`].
///
/// # Safety
/// If `cmd_json` is non-null, it must point to a valid NUL-terminated UTF-8
/// string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_dispatch_json(cmd_json: *const c_char) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        let out = match unsafe { c_str_to_opt(cmd_json) } {
            Ok(Some(cmd)) => runtime::dispatch_json(cmd),
            Ok(None) => DispatchResponse::err("cmd_json 不能为空指针").to_json(),
            Err(err) => DispatchResponse::err(err).to_json(),
        };
        into_c_string(out)
    }))
    .unwrap_or_else(|_| {
        catch_unwind(AssertUnwindSafe(|| {
            into_c_string(DispatchResponse::err("FFI 内部发生异常").to_json())
        }))
        .unwrap_or(std::ptr::null_mut())
    })
}

// ===========================================================================
// 2. High-frequency low-latency input C-ABI (zero JSON overhead)
// ===========================================================================

/// Forwards an absolute normalized pointer move (`nx`, `ny` in `0.0..=1.0`).
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_input_mouse_move(nx: f32, ny: f32) {
    let _ = catch_unwind(AssertUnwindSafe(|| runtime::input_mouse_move(nx, ny)));
}

/// Forwards a relative pointer delta (locked/relative mouse mode).
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_input_mouse_rel(dx: i32, dy: i32) {
    let _ = catch_unwind(AssertUnwindSafe(|| runtime::input_mouse_rel(dx, dy)));
}

/// Forwards a mouse button transition (`1`=Left, `2`=Right, `3`=Middle,
/// `4`=X1, `5`=X2) at normalized coordinates `(nx, ny)`.
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_input_mouse_button(button: u8, down: bool, nx: f32, ny: f32) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime::input_mouse_button(button, down, nx, ny)
    }));
}

/// Forwards a mouse wheel scroll (`dx_120`, `dy_120` in `WHEEL_DELTA=120`
/// units) at normalized coordinates `(nx, ny)`.
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_input_wheel(dx_120: i32, dy_120: i32, nx: f32, ny: f32) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime::input_wheel(dx_120, dy_120, nx, ny)
    }));
}

/// Forwards a physical keyboard scan code press/release (`Set 1` scancode).
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_input_key(scancode: u16, extended: bool, down: bool) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime::input_key(scancode, extended, down)
    }));
}

/// Releases all held keys and mouse buttons on the remote host (e.g. on focus
/// loss or session exit).
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_input_release_all() {
    let _ = catch_unwind(AssertUnwindSafe(runtime::input_release_all));
}

/// Forwards an XInput-compatible gamepad state snapshot (`pad_index` in `0..4`).
/// Out-of-range `pad_index >= 4` is safely ignored.
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_input_gamepad(
    pad_index: u8,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
) {
    if pad_index >= 4 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime::input_gamepad(
            pad_index,
            buttons,
            left_trigger,
            right_trigger,
            thumb_lx,
            thumb_ly,
            thumb_rx,
            thumb_ry,
        )
    }));
}

// ===========================================================================
// 3. Windows D3D11 zero-copy GPU texture C-ABI
// ===========================================================================

/// Registers (or clears when `cb` is `None`) the frame-ready notification
/// callback invoked after each decoded frame finishes GPU color conversion.
///
/// # Safety
/// `cb` and `user_data` must remain valid for cross-thread invocation until
/// replaced or cleared via `yq_ffi_set_frame_callback(None, null)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_set_frame_callback(
    cb: YqFrameReadyCallback,
    user_data: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        VideoSurfaceBridge::global().set_frame_callback(cb, user_data);
    }));
}

/// Locks the latest ready triple-buffered DXGI shared BGRA8 texture slot and
/// writes its descriptor into `out`. Returns `false` if `out` is null or no
/// frame is currently ready.
///
/// # Safety
/// If `out` is non-null, it must be properly aligned and valid for writes of
/// [`YqDxgiSurface`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_acquire_dxgi_surface(out: *mut YqDxgiSurface) -> bool {
    if out.is_null() {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        if let Some(surface) = VideoSurfaceBridge::global().acquire_dxgi_surface() {
            // SAFETY: caller guarantees `out` is valid and aligned for write.
            unsafe {
                out.write(surface);
            }
            true
        } else {
            false
        }
    }))
    .unwrap_or_default()
}

/// Releases a previously acquired DXGI texture slot and records its hardware
/// render-confirmation timestamp for glass-to-glass latency telemetry.
///
/// # Safety
/// Safe to call from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_release_dxgi_surface(slot_id: u32, submitted_ns: u64) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        VideoSurfaceBridge::global().release_dxgi_surface(slot_id, submitted_ns);
    }));
}

/// Polls the next encoded Android Annex-B video frame into `out_buf`.
///
/// Writes `[codec, flags, width, height, pts_us_lo, pts_us_hi]` into
/// `out_meta[0..6]`. Returns bytes written (`> 0`), `0` when empty, or
/// `-(required_len as i32)` when `buf_cap` is too small (keeping the frame
/// queued for retry with a larger buffer).
///
/// # Safety
/// `out_meta` must point to at least 6 `u32` slots and `out_buf` to at least
/// `buf_cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_android_poll_video_frame(
    out_meta: *mut u32,
    out_buf: *mut u8,
    buf_cap: usize,
) -> i32 {
    if out_meta.is_null() || out_buf.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        match android_media::AndroidMediaBridge::global().pop_video_if_fits(buf_cap) {
            Ok(Some(frame)) => {
                let len = frame.payload.len();
                let meta = [
                    u32::from(frame.codec),
                    if frame.keyframe { 1 } else { 0 },
                    u32::from(frame.width),
                    u32::from(frame.height),
                    (frame.pts_us & 0xFFFF_FFFF) as u32,
                    (frame.pts_us >> 32) as u32,
                ];
                // SAFETY: caller guarantees `out_meta` has 6 u32 slots and `out_buf` has >= len bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(meta.as_ptr(), out_meta, 6);
                    std::ptr::copy_nonoverlapping(frame.payload.as_ptr(), out_buf, len);
                }
                i32::try_from(len).unwrap_or(0)
            }
            Ok(None) => 0,
            Err(required) => -(i32::try_from(required).unwrap_or(i32::MAX)),
        }
    }))
    .unwrap_or(0)
}

/// Polls the next decoded s16le PCM audio chunk for Android `AudioTrack`.
///
/// # Safety
/// `out_rate`, `out_channels`, and `out_buf` (`buf_cap` bytes) must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yq_ffi_android_poll_audio_pcm(
    out_rate: *mut u32,
    out_channels: *mut u16,
    out_buf: *mut u8,
    buf_cap: usize,
) -> i32 {
    if out_rate.is_null() || out_channels.is_null() || out_buf.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        match android_media::AndroidMediaBridge::global().pop_audio_if_fits(buf_cap) {
            Ok(Some(chunk)) => {
                let len = chunk.pcm_le.len();
                // SAFETY: caller guarantees valid writable buffers.
                unsafe {
                    *out_rate = chunk.sample_rate;
                    *out_channels = chunk.channels;
                    std::ptr::copy_nonoverlapping(chunk.pcm_le.as_ptr(), out_buf, len);
                }
                i32::try_from(len).unwrap_or(0)
            }
            Ok(None) => 0,
            Err(required) => -(i32::try_from(required).unwrap_or(i32::MAX)),
        }
    }))
    .unwrap_or(0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    // Serialize tests that touch the process-wide `GLOBAL_RUNTIME` singleton.
    pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn take_c_string(ptr: *mut c_char) -> String {
        assert!(!ptr.is_null(), "returned C string must not be null");
        // SAFETY: `ptr` was returned by `yq_ffi_*` and is freed right below.
        let s = unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .expect("valid UTF-8")
            .to_owned();
        unsafe { yq_ffi_free_string(ptr) };
        s
    }

    fn dispatch_val(cmd: &serde_json::Value) -> serde_json::Value {
        let c = CString::new(cmd.to_string()).unwrap();
        let raw = unsafe { yq_ffi_dispatch_json(c.as_ptr()) };
        let text = take_c_string(raw);
        serde_json::from_str(&text).expect("valid JSON response")
    }

    #[test]
    fn c_abi_null_pointers_and_idle_inputs_are_safe() {
        let _guard = TEST_LOCK.lock().unwrap();
        unsafe {
            yq_ffi_shutdown();
            yq_ffi_free_string(std::ptr::null_mut());
            assert!(!yq_ffi_acquire_dxgi_surface(std::ptr::null_mut()));
            yq_ffi_release_dxgi_surface(999, 0);
            assert_eq!(
                yq_ffi_android_poll_video_frame(std::ptr::null_mut(), std::ptr::null_mut(), 0),
                0
            );
            assert_eq!(
                yq_ffi_android_poll_audio_pcm(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0
                ),
                0
            );
            yq_ffi_set_frame_callback(None, std::ptr::null_mut());

            // High-frequency inputs are no-ops when idle.
            yq_ffi_input_mouse_move(f32::NAN, 1.5);
            yq_ffi_input_mouse_rel(-100_000, 100_000);
            yq_ffi_input_mouse_button(99, true, 0.5, 0.5);
            yq_ffi_input_wheel(0, 120, 0.5, 0.5);
            yq_ffi_input_key(0x1E, false, true);
            yq_ffi_input_release_all();
            yq_ffi_input_gamepad(0, 0x1000, 128, 0, 1000, -1000, 0, 0);
            yq_ffi_input_gamepad(4, 0x1000, 0, 0, 0, 0, 0, 0);
            yq_ffi_input_gamepad(255, 0xFFFF, 255, 255, i16::MAX, i16::MIN, 0, 0);

            // Null dispatch returns structured error JSON.
            let resp_text = take_c_string(yq_ffi_dispatch_json(std::ptr::null()));
            let resp: serde_json::Value = serde_json::from_str(&resp_text).unwrap();
            assert_eq!(resp["ok"], false);
        }
    }

    #[test]
    fn parse_share_text_and_generate_password_work_via_dispatch_json() {
        let _guard = TEST_LOCK.lock().unwrap();

        let r1 = dispatch_val(&serde_json::json!({
            "op": "parse_share_text",
            "text": "本设备ID：123 456 789\n本设备验证码：ABCD5678"
        }));
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["id"], "123456789");
        assert_eq!(r1["code"], "ABCD5678");
        assert_eq!(r1["isTicket"], false);

        // Thin spaces (U+2009) and non-breaking spaces (U+00A0) from Slint desktop copy also parse.
        let r_thin = dispatch_val(&serde_json::json!({
            "op": "parse_share_text",
            "text": "本设备ID：293\u{2009}874\u{2009}622\n本设备验证码：XY98\u{00A0}ZK12"
        }));
        assert_eq!(r_thin["ok"], true);
        assert_eq!(r_thin["id"], "293874622");
        assert_eq!(r_thin["isTicket"], false);

        let r_thin_bare = dispatch_val(&serde_json::json!({
            "op": "parse_share_text",
            "text": "293\u{2009}874\u{2009}622"
        }));
        assert_eq!(r_thin_bare["ok"], true);
        assert_eq!(r_thin_bare["id"], "293874622");
        assert_eq!(r_thin_bare["isTicket"], false);

        let r2 = dispatch_val(&serde_json::json!({
            "op": "parse_share_text",
            "text": "连接票据：YQ1.abcDEF_123-456"
        }));
        assert_eq!(r2["ok"], true);
        assert_eq!(r2["id"], "YQ1.abcDEF_123-456");
        assert_eq!(r2["isTicket"], true);

        let r3 = dispatch_val(&serde_json::json!({
            "op": "parse_share_text",
            "text": "hello world"
        }));
        assert_eq!(r3["ok"], false);

        let pw = dispatch_val(&serde_json::json!({ "op": "generate_password" }));
        assert_eq!(pw["ok"], true);
        let generated = pw["password"].as_str().expect("password string");
        assert_eq!(generated.len(), 16);
    }

    #[test]
    fn init_state_schema_and_settings_persistence_round_trip() {
        let _guard = TEST_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();

        unsafe {
            yq_ffi_shutdown();
            assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
            // Idempotent second init succeeds.
            assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
        }

        // Verify exact camelCase schema fields required by Section 2.
        let state_str = take_c_string(unsafe { yq_ffi_get_state_json() });
        let state: serde_json::Value = serde_json::from_str(&state_str).unwrap();
        for key in [
            "deviceName",
            "deviceId",
            "deviceCode",
            "deviceHealth",
            "allowRemote",
            "needsAccessSetup",
            "beingControlled",
            "ticket",
            "authSummary",
            "footerStatus",
            "footerOnline",
            "assistHint",
            "serverUrl",
            "registrationCode",
            "lanDiscovery",
            "discoveryStatus",
            "networkStatus",
            "networkStatusKind",
            "machineAlias",
            "aliasStatus",
            "overlayShow",
            "security",
            "devices",
            "recentDevices",
            "prompt",
            "session",
            "service",
            "vdd",
            "share",
        ] {
            assert!(state.get(key).is_some(), "missing top-level key {key}");
        }
        assert_eq!(state["share"]["active"], false);
        assert_eq!(state["share"]["busy"], false);
        assert_eq!(state["share"]["shareId"], "");
        assert_eq!(state["share"]["shareUrl"], "");
        assert_eq!(state["share"]["expiresUnixMs"], 0);
        assert_eq!(state["share"]["statusKind"], "none");
        for key in [
            "authCode",
            "authPrompt",
            "authDual",
            "refreshMode",
            "passwordStatus",
            "trustedDevices",
        ] {
            assert!(
                state["security"].get(key).is_some(),
                "missing security key {key}"
            );
        }
        for key in [
            "phase",
            "peerLabel",
            "notice",
            "error",
            "readOnly",
            "signal",
            "sessionTime",
            "hudTelemetry",
            "hudRelay",
            "width",
            "height",
            "frameSeq",
            "clipboardOn",
            "audioOn",
            "remoteMuted",
            "relativeMouse",
            "rttMs",
            "fps",
            "bitrateKbps",
            "qualityTier",
            "qualitySupported",
            "privacyMode",
            "privacySupported",
            "fileSupported",
            "fileTransfer",
            "headlessTerminal",
            "headlessFiles",
            "displays",
            "pinAlert",
            "virtualDisplayMode",
            "virtualDisplaySupported",
            "virtualDisplayFollowSupported",
            "remoteVddReady",
        ] {
            assert!(
                state["session"].get(key).is_some(),
                "missing session key {key}"
            );
        }
        assert_eq!(state["session"]["qualityTier"], "hd");
        assert_eq!(state["session"]["qualitySupported"], false);
        assert_eq!(state["session"]["privacyMode"], false);
        assert_eq!(state["session"]["privacySupported"], false);
        assert_eq!(state["session"]["fileSupported"], false);
        assert_eq!(state["session"]["virtualDisplayMode"], "off");
        assert_eq!(state["session"]["virtualDisplaySupported"], false);
        assert_eq!(state["session"]["virtualDisplayFollowSupported"], false);
        assert_eq!(state["session"]["displayReport"]["requestId"], 0);
        assert_eq!(state["session"]["displayReport"]["accepted"], false);
        assert_eq!(state["session"]["remoteVddReady"], false);
        for key in ["supported", "installed", "backend", "statusMessage"] {
            assert!(state["vdd"].get(key).is_some(), "missing vdd key {key}");
        }
        for key in [
            "receiveDir",
            "localPath",
            "localCanBack",
            "localError",
            "localEntries",
            "remotePath",
            "remoteCanBack",
            "remoteError",
            "remoteLoading",
            "remoteEntries",
            "transfers",
        ] {
            assert!(
                state["session"]["fileTransfer"].get(key).is_some(),
                "missing fileTransfer key {key}"
            );
        }
        assert_eq!(state["session"]["phase"], "idle");
        assert_eq!(state["deviceId"], "");
        assert_eq!(state["devices"].as_array().unwrap().len(), 0);
        assert_eq!(state["deviceCode"].as_str().unwrap().len(), 8);

        // Save alias, network, LAN discovery, overlay show, security, password.
        let initial_prefs = take_c_string(unsafe { yq_ffi_get_state_json() });
        let prefs: serde_json::Value = serde_json::from_str(&initial_prefs).unwrap();
        assert_eq!(prefs["prioritizeMotion"], false);
        assert_eq!(prefs["adaptiveText"], false);
        for patch in [
            serde_json::json!({"op":"save_ui_preferences","prioritizeMotion":true}),
            serde_json::json!({"op":"save_ui_preferences","adaptiveText":true}),
            serde_json::json!({"op":"save_ui_preferences","themeMode":"dark"}),
        ] {
            assert_eq!(dispatch_val(&patch)["ok"], true);
        }
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "save_alias", "alias": "Studio-PC" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "save_network",
                "serverUrl": "invalid-url",
                "registrationCode": "abc"
            }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "save_network",
                "serverUrl": "http://127.0.0.1:8710",
                "registrationCode": "reg-123"
            }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_lan_discovery", "enabled": false }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_overlay_show", "show": false }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "save_security",
                "authCode": true,
                "authPrompt": false,
                "authDual": true,
                "refreshMode": 1
            }))["ok"],
            true
        );
        // Short password rejected.
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "change_password",
                "password": "short",
                "confirm": "short"
            }))["ok"],
            false
        );
        // Mismatched password rejected.
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "change_password",
                "password": "LongEnoughPassword123",
                "confirm": "DifferentPassword123"
            }))["ok"],
            false
        );
        // Valid password persisted.
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "change_password",
                "password": "LongEnoughPassword123",
                "confirm": "LongEnoughPassword123"
            }))["ok"],
            true
        );
        // New profiles require an explicit choice before the usual toggle.
        assert_eq!(state["allowRemote"], false);
        assert_eq!(state["needsAccessSetup"], true);
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_allow_remote", "enabled": true }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "toggle_allow_remote" }))["ok"],
            true
        );

        let updated_str = take_c_string(unsafe { yq_ffi_get_state_json() });
        let updated: serde_json::Value = serde_json::from_str(&updated_str).unwrap();
        assert_eq!(updated["machineAlias"], "Studio-PC");
        assert_eq!(updated["deviceName"], "Studio-PC");
        assert_eq!(updated["serverUrl"], "http://127.0.0.1:8710");
        assert_eq!(updated["lanDiscovery"], false);
        assert_eq!(updated["overlayShow"], false);
        assert_eq!(updated["allowRemote"], false);
        assert_eq!(updated["needsAccessSetup"], false);
        assert_eq!(updated["security"]["authDual"], true);
        // Dual mode enforces authPrompt = true invariant.
        assert_eq!(updated["security"]["authPrompt"], true);
        assert_eq!(updated["security"]["refreshMode"], 1);

        // Verify disk persistence on settings.json & password.json.
        let disk_settings = yq_core::settings::SettingsStore::open(tmp.path())
            .unwrap()
            .load()
            .unwrap();
        assert_eq!(disk_settings.device_alias, "Studio-PC");
        assert_eq!(disk_settings.server_url, "http://127.0.0.1:8710");
        assert!(!disk_settings.lan_discovery);
        assert!(!disk_settings.overlay_show);
        assert!(disk_settings.auth_dual);
        let disk_pw = yq_core::settings::PasswordStoreFile::open(tmp.path())
            .unwrap()
            .load()
            .unwrap();
        assert!(disk_pw.fixed.is_some());
        assert_eq!(disk_pw.refresh, Some(yq_core::settings::CodeRefresh::Daily));

        // Shortcut lookup & validation.
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "send_shortcut", "combo": "ctrl_alt_del" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "send_shortcut", "combo": "win_l" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "send_shortcut", "combo": "task_mgr" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "send_shortcut", "combo": "unknown_combo" }))["ok"],
            false
        );

        // Additional dispatch operations: invalid connect target, prompt/pin/disconnect/text/untrust.
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "connect",
                "target": "not-a-valid-target",
                "code": "",
                "permission": "control"
            }))["ok"],
            false
        );
        // There is no pending prompt. A legacy or stale answer must not be queued.
        for (request_id, decision) in [("", "reject"), ("stale", "control")] {
            assert_eq!(
                dispatch_val(&serde_json::json!({
                    "op": "prompt_answer", "requestId": request_id, "decision": decision,
                    "trust": false
                }))["ok"],
                false
            );
        }
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "pin_answer", "trust": false }))["ok"],
            true
        );
        let rejected = dispatch_val(&serde_json::json!({ "op": "send_text", "text": "你好" }));
        assert_eq!(rejected["ok"], false);
        assert!(rejected["message"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "new_ticket" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "disconnect_session" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "disconnect_all" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "untrust_device", "key": "nonexistent" }))["ok"],
            true
        );

        // Phase 1 quality / privacy / file commands parse cleanly and reject invalid input or idle session.
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_quality_tier", "tier": "ultra" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_quality_tier", "tier": "smooth" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_privacy_mode", "enabled": true }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_browse_local", "path": "" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_back_local" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_browse_remote", "path": "" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_back_remote" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_mkdir_remote", "name": "test" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_send", "paths": [] }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_pull", "paths": [] }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_cancel", "id": "abc" }))["ok"],
            false
        );

        // Stage 2B/3A/3B: allowTerminal, touchMode, macKeySwap, terminal, and WOL commands.
        assert_eq!(updated["security"]["allowTerminal"], true);
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "save_security",
                "authCode": true,
                "authPrompt": false,
                "authDual": true,
                "refreshMode": 1,
                "allowTerminal": false
            }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_touch_mode", "mode": "direct" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_touch_mode", "mode": "bad" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_mac_key_swap", "enabled": true }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_video_paused", "paused": true }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "terminal_open", "cols": 120, "rows": 32 }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "terminal_input", "data": "ls\n" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "terminal_clear" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "terminal_close" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "wol_bind",
                "id": "222 333 444",
                "name": "Lab-PC",
                "mac": "aa-bb-cc-dd-ee-ff",
                "broadcast": "192.168.1.255"
            }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "wol_bind",
                "id": "222333444",
                "mac": "not-a-mac"
            }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "wol_wake",
                "id": "222333444",
                "viaActiveSession": true
            }))["ok"],
            false
        );

        let stage2_str = take_c_string(unsafe { yq_ffi_get_state_json() });
        let stage2: serde_json::Value = serde_json::from_str(&stage2_str).unwrap();
        assert_eq!(stage2["security"]["allowTerminal"], false);
        assert_eq!(stage2["session"]["touchMode"], "direct");
        assert_eq!(stage2["session"]["macKeySwap"], true);
        assert_eq!(stage2["session"]["headlessTerminal"], false);
        assert_eq!(stage2["session"]["headlessFiles"], false);
        assert_eq!(stage2["session"]["terminalSupported"], false);
        assert_eq!(stage2["session"]["terminal"]["phase"], "closed");
        assert_eq!(stage2["wolTargets"].as_array().unwrap().len(), 1);
        assert_eq!(stage2["wolTargets"][0]["id"], "222333444");
        assert_eq!(stage2["wolTargets"][0]["mac"], "AA:BB:CC:DD:EE:FF");
        assert_eq!(stage2["wolTargets"][0]["broadcast"], "192.168.1.255");

        // Shutdown and re-initialize on the same data directory to verify persisted reload.
        unsafe {
            yq_ffi_shutdown();
            assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
        }
        let reloaded_str = take_c_string(unsafe { yq_ffi_get_state_json() });
        let reloaded: serde_json::Value = serde_json::from_str(&reloaded_str).unwrap();
        assert_eq!(reloaded["machineAlias"], "Studio-PC");
        assert_eq!(reloaded["deviceName"], "Studio-PC");
        assert_eq!(reloaded["serverUrl"], "http://127.0.0.1:8710");
        assert_eq!(reloaded["lanDiscovery"], false);
        assert_eq!(reloaded["overlayShow"], false);
        assert_eq!(reloaded["prioritizeMotion"], true);
        assert_eq!(reloaded["adaptiveText"], true);
        assert_eq!(reloaded["allowRemote"], false);
        assert_eq!(reloaded["needsAccessSetup"], false);
        assert_eq!(reloaded["security"]["authDual"], true);
        assert_eq!(reloaded["security"]["refreshMode"], 1);
        assert_eq!(reloaded["security"]["allowTerminal"], false);
        assert_eq!(reloaded["wolTargets"].as_array().unwrap().len(), 1);
        assert_eq!(reloaded["wolTargets"][0]["mac"], "AA:BB:CC:DD:EE:FF");

        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "wol_unbind", "id": "222333444" }))["ok"],
            true
        );
        let after_unbind_str = take_c_string(unsafe { yq_ffi_get_state_json() });
        let after_unbind: serde_json::Value = serde_json::from_str(&after_unbind_str).unwrap();
        assert!(after_unbind["wolTargets"].as_array().unwrap().is_empty());

        unsafe { yq_ffi_shutdown() };
    }

    #[test]
    fn mac_key_swap_remaps_ctrl_and_win_symmetrically() {
        // Off: identity.
        assert_eq!(
            controller_host::remap_mac_key(0x1D, false, false),
            (0x1D, false)
        );
        assert_eq!(
            controller_host::remap_mac_key(0x5B, true, false),
            (0x5B, true)
        );
        // On: Left/Right Ctrl <-> Left/Right Win(Cmd).
        assert_eq!(
            controller_host::remap_mac_key(0x1D, false, true),
            (0x5B, true)
        );
        assert_eq!(
            controller_host::remap_mac_key(0x1D, true, true),
            (0x5C, true)
        );
        assert_eq!(
            controller_host::remap_mac_key(0x5B, true, true),
            (0x1D, false)
        );
        assert_eq!(
            controller_host::remap_mac_key(0x5C, true, true),
            (0x1D, true)
        );
        // Unrelated keys unchanged.
        assert_eq!(
            controller_host::remap_mac_key(0x1E, false, true),
            (0x1E, false)
        );
    }

    #[test]
    fn input_helpers_clamp_coordinates_and_map_buttons() {
        assert_eq!(controller_host::norm_coord(-0.5), 0);
        assert_eq!(controller_host::norm_coord(0.0), 0);
        assert_eq!(controller_host::norm_coord(1.0), 65535);
        assert_eq!(controller_host::norm_coord(2.0), 65535);
        assert_eq!(controller_host::norm_coord(f32::NAN), 0);

        assert_eq!(
            controller_host::map_mouse_button(1),
            Some(yq_core::protocol::MouseButton::Left)
        );
        assert_eq!(
            controller_host::map_mouse_button(2),
            Some(yq_core::protocol::MouseButton::Right)
        );
        assert_eq!(
            controller_host::map_mouse_button(3),
            Some(yq_core::protocol::MouseButton::Middle)
        );
        assert_eq!(
            controller_host::map_mouse_button(4),
            Some(yq_core::protocol::MouseButton::X1)
        );
        assert_eq!(
            controller_host::map_mouse_button(5),
            Some(yq_core::protocol::MouseButton::X2)
        );
        assert_eq!(controller_host::map_mouse_button(0), None);
        assert_eq!(controller_host::map_mouse_button(6), None);
    }

    #[test]
    fn directory_devices_exclude_local_and_self_short_id() {
        let app_state = std::sync::Arc::new(state::AppState::default());
        assert!(app_state.snapshot().devices.is_empty());
        assert_eq!(app_state.snapshot().device_id, "");

        let controlling = std::sync::Arc::new(Mutex::new(Some("222333444".to_owned())));
        controlled_host::apply_directory_devices(
            &app_state,
            &controlling,
            Some("111222333"),
            vec![
                yq_core::directory::DeviceRow {
                    short_id: "111222333".to_owned(),
                    name: "ThisPC".to_owned(),
                    online: true,
                    ..Default::default()
                },
                yq_core::directory::DeviceRow {
                    short_id: "222333444".to_owned(),
                    name: "RemotePC".to_owned(),
                    online: true,
                    ..Default::default()
                },
            ],
        );

        let devices = app_state.snapshot().devices;
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, "222333444");
        assert!(devices[0].controlled);
        assert!(
            devices
                .iter()
                .all(|d| d.id != "local" && d.id != "111222333")
        );
    }

    #[test]
    fn quality_tier_params_match_frozen_bitrates_and_relay_cap() {
        use yq_core::media::send::AdaptMode;
        use yq_core::protocol::QualityTier;
        use yq_core::transport::PathKind;

        assert_eq!(
            controlled_host::quality_tier_params(QualityTier::Smooth, PathKind::Direct),
            (4_000, AdaptMode::V2, 0)
        );
        assert_eq!(
            controlled_host::quality_tier_params(QualityTier::Smooth, PathKind::Relay),
            (4_000, AdaptMode::V2, 0)
        );
        assert_eq!(
            controlled_host::quality_tier_params(QualityTier::Hd, PathKind::Direct),
            (8_000, AdaptMode::Off, 0)
        );
        assert_eq!(
            controlled_host::quality_tier_params(QualityTier::Hd, PathKind::Relay),
            (8_000, AdaptMode::Off, 0)
        );
        assert_eq!(
            controlled_host::quality_tier_params(QualityTier::Original, PathKind::Direct),
            (24_000, AdaptMode::Off, 0)
        );
        assert_eq!(
            controlled_host::quality_tier_params(QualityTier::Original, PathKind::Relay),
            (20_000, AdaptMode::Off, 0)
        );
        assert_eq!(controlled_host::initial_stream_dims(), (1920, 1080));

        // Quality-tier transition guards: identical tier avoids redundant rebuild;
        // differing tier triggers receiver rebuild so seq=0 frames are accepted.
        assert!(!controller_host::should_send_quality_tier(
            QualityTier::Hd,
            QualityTier::Hd
        ));
        assert!(controller_host::should_send_quality_tier(
            QualityTier::Hd,
            QualityTier::Smooth
        ));
        assert!(!controller_host::should_rebuild_receiver_for_quality(
            QualityTier::Hd,
            QualityTier::Hd
        ));
        assert!(controller_host::should_rebuild_receiver_for_quality(
            QualityTier::Hd,
            QualityTier::Original
        ));
    }

    #[test]
    fn state_json_exposes_frozen_service_object_contract() {
        let state_str = take_c_string(unsafe { yq_ffi_get_state_json() });
        let parsed: serde_json::Value = serde_json::from_str(&state_str).unwrap();
        let svc = parsed
            .get("service")
            .and_then(|v| v.as_object())
            .expect("top-level `service` object must exist in state JSON");

        for key in [
            "supported",
            "installed",
            "running",
            "busy",
            "state",
            "activeDesktop",
            "consoleSessionId",
            "binaryFound",
            "statusMessage",
            "statusKind",
        ] {
            assert!(
                svc.contains_key(key),
                "missing frozen service JSON field `{key}`"
            );
        }
        #[cfg(windows)]
        assert_eq!(svc["supported"], true);
        #[cfg(not(windows))]
        assert_eq!(svc["supported"], false);
    }

    #[test]
    fn stage4a_and_uu_features_schema_commands_and_pipeline_invariants() {
        let _guard = TEST_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();

        unsafe {
            yq_ffi_shutdown();
            assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
        }

        let state_str = take_c_string(unsafe { yq_ffi_get_state_json() });
        let state: serde_json::Value = serde_json::from_str(&state_str).unwrap();

        // Top-level persisted fields.
        for key in [
            "portForwards",
            "keymapPresets",
            "activeKeymapId",
            "shortcutMacros",
        ] {
            assert!(state.get(key).is_some(), "missing top-level key {key}");
        }
        assert_eq!(state["keymapPresets"].as_array().unwrap().len(), 3);
        assert_eq!(state["activeKeymapId"], "builtin-fps");

        // Session fields.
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
            assert!(
                state["session"].get(key).is_some(),
                "missing session key {key}"
            );
        }
        assert_eq!(state["session"]["colorMode"], "yuv420");
        assert_eq!(state["session"]["targetFps"], 0);

        // Idle session rejects live session media/gamepad commands cleanly.
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_color_mode", "mode": "yuv444" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_color_mode", "mode": "bad" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_target_fps", "fps": 120 }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_target_fps", "fps": 75 }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_gamepad_enabled", "enabled": true }))["ok"],
            false
        );

        // Port forward CRUD works idle and persists across disconnect_session and restart.
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "port_forward_add",
                "name": "Dev HTTP",
                "localPort": 18080,
                "remoteHost": "127.0.0.1",
                "remotePort": 8080
            }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "disconnect_session" }))["ok"],
            true
        );
        let after_dc: serde_json::Value =
            serde_json::from_str(&take_c_string(unsafe { yq_ffi_get_state_json() })).unwrap();
        assert_eq!(after_dc["portForwards"].as_array().unwrap().len(), 1);
        let pf_id = after_dc["portForwards"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(after_dc["portForwards"][0]["boundPort"], 0);
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "port_forward_toggle",
                "id": pf_id,
                "enabled": false
            }))["ok"],
            true
        );

        // Keymap and macro CRUD.
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "keymap_save",
                "preset": {
                    "id": "custom-test",
                    "name": "测试方案",
                    "category": "自定义",
                    "builtin": false,
                    "bindings": [
                        {
                            "id": "k1",
                            "label": "Space",
                            "kind": "key",
                            "scancode": 57,
                            "extended": false,
                            "mouseButton": 0,
                            "x": 0.5,
                            "y": 0.5,
                            "size": 52.0
                        }
                    ]
                }
            }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "macro_save",
                "macro": {
                    "id": "m-test",
                    "name": "测试宏",
                    "steps": [
                        { "scancode": 29, "extended": false, "down": true, "delayMs": 10, "label": "Ctrl" },
                        { "scancode": 29, "extended": false, "down": false, "delayMs": 10, "label": "Ctrl" }
                    ]
                }
            }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "macro_replay", "id": "m-test" }))["ok"],
            false
        );

        // YUV 4:4:4 preserves Codec::Yuv444 and AdaptMode::Off across Smooth tier and 144Hz.
        {
            use yq_core::media::send::AdaptMode;
            use yq_core::protocol::{Codec, ColorMode, QualityTier};
            use yq_core::transport::PathKind;

            assert_eq!(
                controlled_host::effective_sender_params(
                    ColorMode::Yuv444,
                    QualityTier::Smooth,
                    PathKind::Direct,
                    144
                ),
                (Codec::Yuv444, 4_000, AdaptMode::Off, 144, false)
            );
            assert_eq!(
                controlled_host::effective_sender_params(
                    ColorMode::Yuv420,
                    QualityTier::Smooth,
                    PathKind::Direct,
                    120
                ),
                (Codec::H264, 4_000, AdaptMode::V2, 120, true)
            );
        }

        // Shutdown & reload preserves port_forwards, keymap_presets, shortcut_macros.
        unsafe {
            yq_ffi_shutdown();
            assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
        }
        let reloaded: serde_json::Value =
            serde_json::from_str(&take_c_string(unsafe { yq_ffi_get_state_json() })).unwrap();
        assert_eq!(reloaded["portForwards"].as_array().unwrap().len(), 1);
        assert_eq!(reloaded["portForwards"][0]["enabled"], false);
        assert_eq!(reloaded["keymapPresets"].as_array().unwrap().len(), 4);
        assert_eq!(reloaded["activeKeymapId"], "custom-test");
        assert_eq!(reloaded["shortcutMacros"].as_array().unwrap().len(), 1);

        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "port_forward_remove", "id": pf_id }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "keymap_delete", "id": "custom-test" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "macro_delete", "id": "m-test" }))["ok"],
            true
        );

        // LAN discovery contract: camelCase fields, refresh_lan command, and lan:<id_b64> target.
        assert!(state["lanScanning"].is_boolean());
        assert!(state["lanDevices"].is_array());
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "refresh_lan" }))["ok"],
            true
        );
        let sample_id = iroh::SecretKey::from([77u8; 32]).public();
        let lan_target = format!("lan:{}", yq_core::discovery::txt_id(&sample_id));
        assert_eq!(
            state::classify_target(&lan_target),
            state::TargetKind::LanDirect
        );
        assert_eq!(
            state::classify_target("lan:not-a-valid-key"),
            state::TargetKind::Invalid
        );

        // Rich clipboard sync contract: exact camelCase schema & FFI dispatch commands.
        let clip_sync = &reloaded["session"]["clipboardSync"];
        assert_eq!(clip_sync["phase"], "idle");
        assert_eq!(clip_sync["direction"], "none");
        assert_eq!(clip_sync["kind"], "none");
        assert_eq!(clip_sync["batchId"], 0);
        assert_eq!(clip_sync["fileCount"], 0);
        assert_eq!(clip_sync["doneCount"], 0);
        assert_eq!(clip_sync["totalBytes"], 0);
        assert_eq!(clip_sync["transferredBytes"], 0);
        assert_eq!(clip_sync["message"], "");
        assert_eq!(clip_sync["primaryPath"], "");
        assert_eq!(clip_sync["canPullResumable"], false);
        assert_eq!(clip_sync["truncated"], false);
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "clipboard_dismiss" }))["ok"],
            true
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "clipboard_cancel_sync" }))["ok"],
            true
        );
        // Without an active session, confirm_sync, clipboard_pull_resumable, pause/resume/retry
        // and file_send(mountClipboard:true) parse cleanly and report no active session.
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "clipboard_confirm_sync" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "clipboard_pull_resumable" }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_pause", "id": "00".repeat(16) }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_resume", "id": "00".repeat(16) }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "file_retry", "id": "00".repeat(16) }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "file_send",
                "paths": ["nonexistent.txt"],
                "mountClipboard": true
            }))["ok"],
            false
        );

        unsafe { yq_ffi_shutdown() };
    }

    #[test]
    fn v3_phase1_cursor_state_snapshot_and_startup_mute_recovery() {
        use yq_core::protocol::CursorShape;

        let _guard = TEST_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let recovery_file = tmp.path().join("mute_recovery.json");

        #[cfg(windows)]
        let current_sys_muted = {
            use yq_core::platform::SpeakerMute;
            yq_platform_windows::audio_mute::EndpointMute::new()
                .ok()
                .and_then(|d| d.get_muted().ok())
                .unwrap_or(false)
        };
        #[cfg(not(windows))]
        let current_sys_muted = false;

        std::fs::write(
            &recovery_file,
            serde_json::json!({ "originalMuted": current_sys_muted }).to_string(),
        )
        .unwrap();
        assert!(recovery_file.exists());

        let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();
        unsafe {
            yq_ffi_shutdown();
            assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
        }

        #[cfg(windows)]
        assert!(
            !recovery_file.exists(),
            "yq_ffi_init must self-heal and remove stale mute_recovery.json on startup"
        );

        let state_str = take_c_string(unsafe { yq_ffi_get_state_json() });
        let parsed: serde_json::Value = serde_json::from_str(&state_str).unwrap();
        assert_eq!(parsed["session"]["cursorShape"], "default");
        assert_eq!(parsed["session"]["remoteCursorLocked"], false);

        unsafe { yq_ffi_shutdown() };

        // Direct unit check on controller_host cursor state apply + disconnect/reconnect reset.
        let app_state = state::AppState::default();
        controller_host::apply_remote_cursor_state(&app_state, CursorShape::Pointer, false);
        assert_eq!(app_state.snapshot().session.cursor_shape, "pointer");
        assert!(!app_state.snapshot().session.remote_cursor_locked);

        controller_host::apply_remote_cursor_state(&app_state, CursorShape::Hidden, true);
        assert_eq!(app_state.snapshot().session.cursor_shape, "hidden");
        assert!(app_state.snapshot().session.remote_cursor_locked);

        app_state.update(|s| controller_host::reset_remote_cursor_state(&mut s.session));
        assert_eq!(app_state.snapshot().session.cursor_shape, "default");
        assert!(!app_state.snapshot().session.remote_cursor_locked);
    }

    #[test]
    fn v3_phase2a_headless_files_session_forces_control_pauses_video_and_switches_to_desktop() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};
        use yq_core::protocol::{Codec, ControlMessage, DisplayInfo, our_features};
        use yq_core::ticket::{TICKET_TTL, new_ticket};
        use yq_core::transport::controlled::{AcceptOutcome, VideoOffer, accept_controller_within};
        use yq_core::transport::{EndpointConfig, build_endpoint};

        let _guard = TEST_LOCK.lock().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (stop_srv, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let saw_pause_true = Arc::new(AtomicBool::new(false));
        let saw_pause_false = Arc::new(AtomicBool::new(false));
        let saw_pause_true_c = Arc::clone(&saw_pause_true);
        let saw_pause_false_c = Arc::clone(&saw_pause_false);
        let (features_tx, features_rx) = std::sync::mpsc::channel();
        let (ticket_tx, ticket_rx) = std::sync::mpsc::channel::<String>();

        let srv = rt.spawn(async move {
            let ep = build_endpoint(&EndpointConfig {
                relay: yq_core::transport::RelayOpt::Disabled,
                bind: Some("127.0.0.1:0".parse().unwrap()),
                accept: true,
                ..Default::default()
            })
            .await
            .unwrap();
            let token = [0x7Au8; 32];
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
                // Poll for shutdown without periodically cancelling a handshake.
                let result = tokio::select! {
                    _ = &mut stopped => break,
                    result = accept_controller_within(
                        &ep, token, offer.clone(), false, Duration::from_secs(5), our_features(),
                    ) => result,
                };
                if let Ok(AcceptOutcome::Session(s)) = result {
                    let sess = Arc::new(s);
                    let mut sub = sess.subscribe_control();
                    let _ = features_tx.send(sess.subscribe_peer_features());
                    let p_true = Arc::clone(&saw_pause_true_c);
                    let p_false = Arc::clone(&saw_pause_false_c);
                    tokio::spawn(async move {
                        while let Ok(msg) = sub.recv().await {
                            match msg {
                                ControlMessage::SetVideoPaused { paused: true } => {
                                    p_true.store(true, Ordering::Release);
                                }
                                ControlMessage::SetVideoPaused { paused: false } => {
                                    p_false.store(true, Ordering::Release);
                                }
                                _ => {}
                            }
                        }
                    });
                    sessions.push(sess);
                }
            }
            let _ = ep.endpoint.close().await;
        });

        let ticket = ticket_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        // An empty directory would seed the public server and spend the
        // loopback handshake deadline on an unrelated relay lookup.
        yq_core::settings::SettingsStore::open(tmp.path())
            .unwrap()
            .save(&yq_core::settings::SettingsFile {
                lan_discovery: false,
                network_route_mode: "standard".into(),
                ..Default::default()
            })
            .unwrap();
        let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();
        unsafe {
            yq_ffi_shutdown();
            assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
        }

        // Even when permission: "view" is passed, headlessFiles: true forces CONTROL!
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "connect",
                "target": ticket,
                "permission": "view",
                "headlessFiles": true
            }))["ok"],
            true
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let st: serde_json::Value =
                serde_json::from_str(&take_c_string(unsafe { yq_ffi_get_state_json() })).unwrap();
            if st["session"]["phase"] == "connected"
                && st["session"]["fileSupported"] == true
                && saw_pause_true.load(Ordering::Acquire)
            {
                assert_eq!(st["session"]["headlessFiles"], true);
                assert_eq!(st["session"]["readOnly"], false);
                assert_ne!(
                    st["session"]["notice"].as_str().unwrap_or(""),
                    "画面中断，等待恢复…"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "headlessFiles session connect timed out"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        // Switching to remote desktop (`set_video_paused(false)`) clears `headlessFiles` and unpauses video.
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "set_video_paused", "paused": false }))["ok"],
            true
        );
        let resume_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let st: serde_json::Value =
                serde_json::from_str(&take_c_string(unsafe { yq_ffi_get_state_json() })).unwrap();
            if st["session"]["headlessFiles"] == false && saw_pause_false.load(Ordering::Acquire) {
                assert_eq!(st["session"]["headlessTerminal"], false);
                break;
            }
            assert!(
                Instant::now() < resume_deadline,
                "set_video_paused(false) never cleared headlessFiles"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        if cfg!(any(windows, target_os = "macos")) {
            let mut flags = features_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let initial = flags.borrow().bits();
            let echo = yq_core::protocol::FEATURE_INPUT_ECHO;
            assert_eq!(initial & echo, 0);
            for enabled in [true, false] {
                assert_eq!(
                    dispatch_val(
                        &serde_json::json!({ "op": "set_input_feedback", "enabled": enabled })
                    )["ok"],
                    true
                );
                let expected = if enabled { initial | echo } else { initial };
                rt.block_on(async {
                    tokio::time::timeout(
                        Duration::from_secs(3),
                        flags.wait_for(|f| f.bits() == expected),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                });
            }
        }

        // A background pause is reversible without relabeling an existing
        // desktop as a file-only session or changing its permission.
        for (paused, seen) in [(true, &saw_pause_true), (false, &saw_pause_false)] {
            seen.store(false, Ordering::Release);
            assert_eq!(
                dispatch_val(&serde_json::json!({ "op": "set_video_paused", "paused": paused }))["ok"],
                true
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            while !seen.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline, "remote missed pause={paused}");
                std::thread::sleep(Duration::from_millis(20));
            }
            let st: serde_json::Value =
                serde_json::from_str(&take_c_string(unsafe { yq_ffi_get_state_json() })).unwrap();
            assert_eq!(st["session"]["phase"], "connected");
            assert_eq!(st["session"]["headlessFiles"], false);
            assert_eq!(st["session"]["headlessTerminal"], false);
            assert_eq!(st["session"]["fileSupported"], true);
            assert_eq!(st["session"]["readOnly"], false);
            if paused {
                assert_eq!(st["session"]["frameSeq"], 0);
            }
        }

        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "disconnect_session" }))["ok"],
            true
        );
        let dc_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let st: serde_json::Value =
                serde_json::from_str(&take_c_string(unsafe { yq_ffi_get_state_json() })).unwrap();
            if st["session"]["phase"] == "idle" {
                assert_eq!(st["session"]["headlessFiles"], false);
                break;
            }
            assert!(Instant::now() < dc_deadline, "disconnect_session timed out");
            std::thread::sleep(Duration::from_millis(20));
        }

        unsafe { yq_ffi_shutdown() };
        let _ = stop_srv.send(());
        let _ = rt.block_on(srv);
    }

    #[test]
    fn set_device_tags_persists_sanitized_tags_and_exposes_device_health() {
        let _guard = TEST_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir_c = CString::new(tmp.path().to_str().unwrap()).unwrap();

        unsafe {
            yq_ffi_shutdown();
            assert_eq!(yq_ffi_init(dir_c.as_ptr()), 0);
        }

        let init_state: serde_json::Value =
            serde_json::from_str(&take_c_string(unsafe { yq_ffi_get_state_json() })).unwrap();
        let health_str = init_state["deviceHealth"]
            .as_str()
            .expect("deviceHealth string");
        assert!(health_str.contains("核"), "unexpected health: {health_str}");

        // Empty device id is rejected.
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "set_device_tags",
                "id": "   ",
                "tags": ["公司"]
            }))["ok"],
            false
        );

        // Valid tags sanitize (trim, dedup, <=16 chars, <=6 tags) and persist to settings.json.
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "set_device_tags",
                "id": "123 456 789",
                "tags": [" 公司 ", "服务器", "公司", "客户", "开发机", "家里", "备用机", "第七个超限"]
            }))["ok"],
            true
        );

        // v3 Phase 3: vdd_refresh, vdd_install (missing inf), and set_virtual_display validation.
        assert_eq!(
            dispatch_val(&serde_json::json!({ "op": "vdd_refresh" }))["ok"],
            true
        );
        #[cfg(any(windows, target_os = "macos"))]
        {
            let follow = dispatch_val(&serde_json::json!({
                "op": "resize_virtual_display",
                "requestId": 12,
                "displayId": 1,
                "width": 1920,
                "height": 1080,
                "refreshHz": 60,
            }));
            assert_eq!(follow["ok"], false);
            assert!(follow["message"].as_str().unwrap().contains("跟随窗口"));
        }
        let vdd_inst = dispatch_val(&serde_json::json!({ "op": "vdd_install" }));
        assert_eq!(vdd_inst["ok"], false);
        assert!(
            vdd_inst["message"]
                .as_str()
                .unwrap_or("")
                .contains("drivers\\vdd")
                || !cfg!(windows)
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "set_virtual_display",
                "mode": "invalid_mode",
                "width": 1920,
                "height": 1080,
                "refreshHz": 60
            }))["ok"],
            false
        );
        assert_eq!(
            dispatch_val(&serde_json::json!({
                "op": "set_virtual_display",
                "mode": "extend",
                "width": 2560,
                "height": 1600,
                "refreshHz": 120
            }))["ok"],
            false
        );

        let disk = yq_core::settings::SettingsStore::open(tmp.path())
            .unwrap()
            .load()
            .unwrap();
        assert_eq!(
            disk.device_tags.get("123456789").cloned().unwrap(),
            vec!["公司", "服务器", "客户", "开发机", "家里", "备用机"]
        );

        unsafe { yq_ffi_shutdown() };
    }
}
