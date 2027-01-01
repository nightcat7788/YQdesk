//! Assembles the real Windows media hardware behind the [`yq_core::platform`]
//! traits: one call per side builds everything a pipeline needs.
//!
//! Both constructors pick the render GPU once and build every component on
//! that same adapter — capture, BGRA→NV12 conversion and encoding on the
//! controlled side, decoding on the controller side — which is the
//! precondition for keeping the frames in GPU memory end to end. The Media
//! Foundation encoder/decoder join the MTA and start MF themselves; the
//! captures initialize their own COM apartment too, so callers need no COM
//! setup of their own.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_NOT_FOUND, IDXGIDevice};
use windows::Win32::Graphics::Gdi::HMONITOR;
use yq_core::platform::{Capture, Decoder, Encoder, PlatformError, RateControl};
use yq_core::protocol::{Codec, DisplayEntry, DisplayInfo};

use crate::capture_dxgi::DxgiCapture;
use crate::capture_wgc::WgcCapture;
use crate::decoder::MfDecoder;
use crate::encoder::MfEncoder;
use crate::gpu::{Gpu, pick_render_gpu};
#[cfg(feature = "testutil")]
use crate::synth_capture::{SynthCapture, SynthDetail};
use crate::true_color::{WinYuv444Decoder, WinYuv444Encoder};

/// Windows 的一百分之一百：96 DPI 是 100 %（缩放 ‰ = dpi × 1000 ÷ 96）。
const BASE_DPI: u32 = 96;

/// The controlled side's media hardware: the render [`Gpu`], the desktop
/// capture erased behind a trait object (`wgc` decides the concrete type),
/// and the hardware [`MfEncoder`].
pub struct ControlledMedia {
    pub gpu: Gpu,
    pub capture: Box<dyn Capture>,
    pub encoder: MfEncoder,
}

/// Builds the controlled side's capture and encoder on one adapter: picks
/// the render GPU once, creates a [`WgcCapture`] when `wgc` is true and a
/// [`DxgiCapture`] otherwise, and configures a hardware [`MfEncoder`] of
/// `codec` at `width` x `height`, `bitrate_kbps` CBR and `gop` GOP on that
/// same GPU. Sharing one `Gpu` is what keeps capture, conversion and
/// encoding on one graphics card (the zero-copy premise).
pub fn controlled_media(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    display_id: u8,
    wgc: bool,
) -> Result<ControlledMedia, PlatformError> {
    controlled_media_with_rate_control(
        codec,
        width,
        height,
        bitrate_kbps,
        gop,
        display_id,
        wgc,
        RateControl::default(),
    )
}

/// [`controlled_media`] with the rate-control mode made explicit (Task 4:
/// CBR pads cheap frames up to the constructed budget, UnconstrainedVBR
/// does not; neither holds rich content to the bitrate). The bench's
/// weak-net scenario is the caller (`--rc`); every other call site keeps
/// [`controlled_media`]'s CBR default.
#[allow(clippy::too_many_arguments)]
pub fn controlled_media_with_rate_control(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    display_id: u8,
    wgc: bool,
    rate_control: RateControl,
) -> Result<ControlledMedia, PlatformError> {
    let gpu = pick_render_gpu()?;
    let capture: Box<dyn Capture> = if wgc {
        Box::new(WgcCapture::new(&gpu, display_id)?)
    } else {
        Box::new(DxgiCapture::new(&gpu, display_id)?)
    };
    let encoder =
        MfEncoder::with_rate_control(&gpu, codec, width, height, bitrate_kbps, gop, rate_control)?;
    Ok(ControlledMedia {
        gpu,
        capture,
        encoder,
    })
}

/// Builds the controlled side's media for a synthetic source (plan C
/// Task 9): the encoder is exactly [`controlled_media`]'s; the "capture"
/// is a [`SynthCapture`] drawing deterministic `width x height` BGRA
/// frames at `fps` with `detail`'s entropy, on the same GPU as the
/// encoder. No desktop session and no window are involved: this is the
/// 4K path a machine without a 4K panel can still measure end to end
/// (design section 8, 验证硬件的限制). The reported display id is 0,
/// matching [`controlled_media`]'s DXGI default.
#[cfg(feature = "testutil")]
pub fn controlled_media_synth(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    detail: SynthDetail,
    fps: u32,
) -> Result<ControlledMedia, PlatformError> {
    controlled_media_synth_with_rate_control(
        codec,
        width,
        height,
        bitrate_kbps,
        gop,
        detail,
        fps,
        RateControl::default(),
    )
}

/// [`controlled_media_synth`] with the rate-control mode made explicit —
/// the same knob as [`controlled_media_with_rate_control`], for the same
/// caller (`--rc`).
#[cfg(feature = "testutil")]
#[allow(clippy::too_many_arguments)]
pub fn controlled_media_synth_with_rate_control(
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    detail: SynthDetail,
    fps: u32,
    rate_control: RateControl,
) -> Result<ControlledMedia, PlatformError> {
    let gpu = pick_render_gpu()?;
    let capture: Box<dyn Capture> = Box::new(SynthCapture::new(
        &gpu,
        u32::from(width),
        u32::from(height),
        fps,
        detail,
    )?);
    let encoder =
        MfEncoder::with_rate_control(&gpu, codec, width, height, bitrate_kbps, gop, rate_control)?;
    Ok(ControlledMedia {
        gpu,
        capture,
        encoder,
    })
}

/// Builds the controller side's decode hardware on the *given* [`Gpu`]: a
/// hardware [`MfDecoder`] of `codec` at `width` x `height` bound to the
/// D3D11 device that `gpu` already carries.
///
/// Sharing the render `Gpu` with the UI thread is safe: the Slint side
/// only reads the adapter LUID from it (`create_wgpu_manual` creates its
/// own wgpu device on that adapter), so the window and the decoder end up
/// on one adapter and the controller holds one D3D11 device instead of
/// two.
pub fn controller_decoder_on(
    gpu: &Gpu,
    codec: Codec,
    width: u16,
    height: u16,
) -> Result<MfDecoder, PlatformError> {
    MfDecoder::new(gpu, codec, width, height)
}

/// Picks the render GPU and builds the controller side's decode hardware
/// on it: see [`controller_decoder_on`].
pub fn controller_decoder(
    codec: Codec,
    width: u16,
    height: u16,
) -> Result<(Gpu, MfDecoder), PlatformError> {
    let gpu = pick_render_gpu()?;
    let decoder = controller_decoder_on(&gpu, codec, width, height)?;
    Ok((gpu, decoder))
}

/// The size a pre-built controller decoder is built for ([`NOMINAL_DECODE_WIDTH`]
/// x [`NOMINAL_DECODE_HEIGHT`]) when the stream's real size is not known yet
/// (before the connect, no welcome message). The size is deliberately
/// **nominal**: since fix F7 (a) the decoder follows the stream — the output
/// type renegotiation on the first keyframe sets the real dimensions — so
/// only the *codec* has to match; the size never has to.
pub const NOMINAL_DECODE_WIDTH: u16 = 1920;
/// See [`NOMINAL_DECODE_WIDTH`].
pub const NOMINAL_DECODE_HEIGHT: u16 = 1080;

/// Builds the controller side's decode hardware ahead of the connect, at
/// the nominal size, on the *given* [`Gpu`] (see [`controller_decoder_on`]
/// for why sharing the render GPU is safe). This is [`controller_decoder_on`]
/// for H.264 at [`NOMINAL_DECODE_WIDTH`] x [`NOMINAL_DECODE_HEIGHT`]; the
/// renegotiation on the first keyframe sets the real dimensions.
///
/// What the pre-build buys: the first decoder of a process pays the
/// first-use MFT enumeration (146 + 40 ms on the start-up diagnostic's
/// machine) plus the D3D-manager attachment — several hundred milliseconds
/// that would otherwise land between the connect and the first frame.
/// Starting this build before the connect (while the window comes up)
/// takes it off that path. Whether the pre-built decoder can actually be
/// used for a session is [`can_reuse_prebuilt`]'s call.
pub fn controller_decoder_prebuilt(gpu: &Gpu) -> Result<MfDecoder, PlatformError> {
    controller_decoder_on(
        gpu,
        Codec::H264,
        NOMINAL_DECODE_WIDTH,
        NOMINAL_DECODE_HEIGHT,
    )
}

/// Whether the decoder built by [`controller_decoder_prebuilt`] can be used
/// for a session that negotiated `codec`: true for H.264 (the codec the
/// pre-built decoder is made for), false for every other codec — the caller
/// then builds at the negotiated codec and size as before, and drops the
/// pre-build.
pub fn can_reuse_prebuilt(codec: Codec) -> bool {
    codec == Codec::H264
}

/// Builds a controlled-side [`Capture`] with a 3-tier resilience ladder:
/// 1. `DxgiCapture::new` (zero-copy Desktop Duplication, lowest latency)
/// 2. `WgcCapture::new` (handles Windows HDR non-BGRA & hybrid GPU outputs)
/// 3. `DxgiCapture::new_pending` (keeps locked / monitor-off sessions alive so
///    mouse/keyboard wake events restore frames without dropping the session)
pub fn controlled_capture_for(
    gpu: &Gpu,
    display_id: u8,
    fallback_size: (u32, u32),
) -> Result<Box<dyn Capture>, PlatformError> {
    match DxgiCapture::new(gpu, display_id) {
        Ok(cap) => Ok(Box::new(cap)),
        Err(e @ PlatformError::DeviceLost(_)) => Err(e),
        Err(dxgi_err) => {
            tracing::warn!(
                display_id,
                error = %dxgi_err,
                "DXGI 采集初始化失败（可能开启 HDR/锁屏/息屏），自动降级尝试 WGC 采集"
            );
            match crate::capture_wgc::WgcCapture::new(gpu, display_id) {
                Ok(wgc) => Ok(Box::new(wgc)),
                Err(e @ PlatformError::DeviceLost(_)) => Err(e),
                Err(wgc_err) => {
                    tracing::warn!(
                        display_id,
                        error = %wgc_err,
                        "WGC 采集初始化失败，进入 DXGI 延迟恢复模式（保持会话存活等待亮屏/解锁）"
                    );
                    Ok(Box::new(DxgiCapture::new_pending(
                        gpu,
                        display_id,
                        fallback_size,
                    )?))
                }
            }
        }
    }
}

/// Builds a controlled-side [`Encoder`] on `gpu` for `codec` (`H264`/`Hevc`/`Av1`
/// via Media Foundation at `fps`, with automatic fallback to Windows inbox
/// software H.264 MFT when hardware `H264` initialization fails; or `Yuv444`
/// via [`WinYuv444Encoder`]).
pub fn controlled_encoder_for(
    gpu: &Gpu,
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    fps: u32,
) -> Result<Box<dyn Encoder>, PlatformError> {
    match codec {
        Codec::H264 => match MfEncoder::with_options(
            gpu,
            Codec::H264,
            width,
            height,
            bitrate_kbps,
            gop,
            RateControl::default(),
            fps,
        ) {
            Ok(hw) => Ok(Box::new(hw)),
            Err(hw_err) => {
                tracing::warn!(
                    error = %hw_err,
                    "硬件 H.264 编码器初始化失败，自动降级至 Windows 内置软件 H.264 编码器"
                );
                Ok(Box::new(crate::encoder_sw::SwMfH264Encoder::new(
                    gpu,
                    width,
                    height,
                    bitrate_kbps,
                    gop,
                    fps,
                )?))
            }
        },
        Codec::Hevc | Codec::Av1 => Ok(Box::new(MfEncoder::with_options(
            gpu,
            codec,
            width,
            height,
            bitrate_kbps,
            gop,
            RateControl::default(),
            fps,
        )?)),
        Codec::Yuv444 => Ok(Box::new(WinYuv444Encoder::new(gpu, width, height)?)),
    }
}

/// Builds a controller-side [`Decoder`] on `gpu` for `codec` (`H264`/`Hevc`/`Av1`
/// via Media Foundation, or `Yuv444` via [`WinYuv444Decoder`]).
pub fn controller_decoder_for(
    gpu: &Gpu,
    codec: Codec,
    width: u16,
    height: u16,
) -> Result<Box<dyn Decoder>, PlatformError> {
    match codec {
        Codec::H264 | Codec::Hevc | Codec::Av1 => {
            Ok(Box::new(MfDecoder::new(gpu, codec, width, height)?))
        }
        Codec::Yuv444 => Ok(Box::new(WinYuv444Decoder::new(gpu, width, height)?)),
    }
}

// ===== 2C Task 9：多显示器清单 =====

/// 一台显示器：线上清单的一条 [`DisplayEntry`] 加上它的 HMONITOR（WGC 配对
/// 用，见 `capture_wgc`——两条采集路径由此对同一 `display_id` 指同一台
/// 显示器）。
pub struct DesktopDisplay {
    pub entry: DisplayEntry,
    /// HMONITOR（裸值，`HMONITOR(值)` 可还原），供 WGC 配对。
    pub monitor: isize,
}

/// 捕获适配器上 desktop-attached 的输出，`EnumOutputs` 序——这个序就是
/// `display_id` 的定义序，与 `capture_dxgi::DxgiCapture::new` 和（配对后的）
/// `capture_wgc::WgcCapture::new` 共用。只读枚举：不开窗口、不改显示模式、
/// 不碰任何捕获会话。几何（桌面坐标）与 HMONITOR 来自 DXGI 的输出描述；
/// 有效 DPI 来自 `GetDpiForMonitor(MDT_EFFECTIVE_DPI)`（缩放 ‰）；友好名与
/// 刷新率来自 `QueryDisplayConfig` 的活动路径（名字取
/// `DISPLAYCONFIG_TARGET_DEVICE_NAME::monitorFriendlyDeviceName`，按路径源
/// 的 GDI 设备名配到 HMONITOR 上）。名字与刷新率查询失败只降级那一项
/// （名字空、刷新 0——都是 UI 显示用的字段），不让整份清单失败。
pub fn enumerate_displays(gpu: &Gpu) -> Result<Vec<DesktopDisplay>, PlatformError> {
    use windows::Win32::Graphics::Dxgi::IDXGIAdapter;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFOEXW};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::core::Interface;

    unsafe {
        let dxgi_device: IDXGIDevice = gpu
            .device
            .cast()
            .map_err(|e| PlatformError::Other(format!("cast to IDXGIDevice: {e}")))?;
        let adapter: IDXGIAdapter = dxgi_device
            .GetAdapter()
            .map_err(|e| PlatformError::Other(format!("GetAdapter: {e}")))?;

        // 活动路径一次查全：每条的源 GDI 设备名、目标友好名与刷新率。
        let path_infos = active_display_infos();

        // EnumOutputs 序走一遍，desktop-attached 的才进清单（与
        // capture_dxgi::attached_output 同一条纪律）。
        let mut displays = Vec::new();
        let mut output_index = 0u32;
        loop {
            let output = match adapter.EnumOutputs(output_index) {
                Ok(output) => output,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => {
                    return Err(PlatformError::Other(format!("EnumOutputs: {e}")));
                }
            };
            output_index += 1;
            let desc = output
                .GetDesc()
                .map_err(|e| PlatformError::Other(format!("output GetDesc: {e}")))?;
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let display_id = u8::try_from(displays.len())
                .map_err(|_| PlatformError::Other("more than 255 desktop outputs".into()))?;

            // 有效 DPI：进程是 PER_MONITOR_AWARE_V2（dpi.rs 在启动即设）时
            // 拿到的是这台显示器的真实 DPI。失败按 0 传下去（装配降级
            // 1000 ‰ = 100 %，并在这里记一句）。
            let mut dpi_x = 0u32;
            let mut dpi_y = 0u32;
            if let Err(error) =
                GetDpiForMonitor(desc.Monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
            {
                tracing::warn!(
                    error = %error,
                    display_id,
                    "GetDpiForMonitor 没拿到有效 DPI，标记为未知"
                );
                dpi_x = 0;
            }

            // GDI 设备名（\\.\DISPLAY1）：把活动路径配到这块 HMONITOR 上的
            // 钥匙。
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(desc.Monitor, &mut info as *mut _ as *mut _).as_bool() {
                tracing::warn!(display_id, "GetMonitorInfoW 失败：名字与刷新率将留空");
            }
            let gdi_device = wide_to_string_lossy(&info.szDevice);

            // 源 GDI 名相同的活动路径：带出这台显示器的名字与刷新率。任一
            // 侧的名字为空就不配（空配空会把没有名字的路径错配给这块
            // HMONITOR——Task 9 评审 N-1）。
            let matched = path_infos.iter().find(|path| {
                !gdi_device.is_empty()
                    && !path.source_gdi.is_empty()
                    && path.source_gdi.eq_ignore_ascii_case(&gdi_device)
            });
            let (refresh_num, refresh_den, friendly_name) = match matched {
                Some(path) => (
                    path.refresh_num,
                    path.refresh_den,
                    path.name_wide.as_slice(),
                ),
                None => {
                    tracing::warn!(
                        display_id,
                        gdi_device = %gdi_device,
                        "DisplayConfig 没有配到活动路径：刷新率按 0、名字留空"
                    );
                    (0, 0, &[] as &[u16])
                }
            };

            displays.push(assemble_entry(
                display_id,
                desc.DesktopCoordinates,
                desc.Monitor,
                dpi_x,
                refresh_num,
                refresh_den,
                friendly_name,
            ));
        }
        Ok(displays)
    }
}

/// 一次活动路径查询里带出的显示信息：路径源的 GDI 设备名（配 HMONITOR 的
/// 钥匙）、目标显示器的友好名（`monitorFriendlyDeviceName` 的宽字节）与
/// 刷新率（`targetInfo.refreshRate` 的分子/分母）。
struct DisplayPathInfo {
    source_gdi: String,
    name_wide: Vec<u16>,
    refresh_num: u32,
    refresh_den: u32,
}

/// `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` 一次查全（三个 `WIN32_ERROR`
/// 返回值里 0 = 成功；`DisplayConfigGetDeviceInfo` 的 i32 HRESULT 同理）。
/// 单条路径的名字查询失败只丢那一条的名字（宽名留空），不失败整份。
fn active_display_infos() -> Vec<DisplayPathInfo> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    unsafe {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count).0
            != 0
        {
            tracing::warn!("GetDisplayConfigBufferSizes 失败：显示器名字与刷新率将留空");
            return Vec::new();
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        // 模式数组按查询要求给足长度（QDC_ONLY_ACTIVE_PATHS 不消费它，但
        // QueryDisplayConfig 的契约要求缓冲与计数配套）。
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
        .0 != 0
        {
            tracing::warn!("QueryDisplayConfig 失败：显示器名字与刷新率将留空");
            return Vec::new();
        }
        paths.truncate(path_count as usize);

        let mut out = Vec::with_capacity(paths.len());
        for path in &paths {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            let source_gdi = if DisplayConfigGetDeviceInfo(&mut source.header) == 0 {
                wide_to_string_lossy(&source.viewGdiDeviceName)
            } else {
                String::new()
            };
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            let name_wide = if DisplayConfigGetDeviceInfo(&mut target.header) == 0 {
                target.monitorFriendlyDeviceName.to_vec()
            } else {
                Vec::new()
            };
            let rate = path.targetInfo.refreshRate;
            out.push(DisplayPathInfo {
                source_gdi,
                name_wide,
                refresh_num: rate.Numerator,
                refresh_den: rate.Denominator,
            });
        }
        out
    }
}

/// 显示器清单的纯装配：EnumOutputs 序里的 `display_id`、`DXGI_OUTPUT_DESC`
/// 形状的输入（桌面坐标 [`RECT`] 与 [`HMONITOR`]）、有效 DPI、刷新率的
/// 有理数（分子/分母）与 UTF-16 宽名 → [`DesktopDisplay`]。名字经 UTF-16
/// 到 NUL 后交给 [`DisplayEntry::new`]（32 字符上界在那里落）；缩放 ‰ =
/// dpi × 1000 ÷ 96（dpi 为 0 表示未知，不能当作 100 %）；刷新 mHz =
/// 分子 × 1000 ÷ 分母。测试直接打它。
fn assemble_entry(
    display_id: u8,
    coords: RECT,
    monitor: HMONITOR,
    dpi_x: u32,
    refresh_num: u32,
    refresh_den: u32,
    friendly_name: &[u16],
) -> DesktopDisplay {
    let scale_permille = u16::try_from(dpi_x.saturating_mul(1000) / BASE_DPI).unwrap_or(0);
    // 分母 0（查询没配到）按 0 mHz；checked 链一路兜住溢出。
    let refresh_mhz = refresh_num
        .checked_mul(1000)
        .and_then(|mhz| mhz.checked_div(refresh_den))
        .unwrap_or(0);
    let entry = DisplayEntry::new(
        DisplayInfo {
            display_id,
            width: desktop_extent(coords.right, coords.left),
            height: desktop_extent(coords.bottom, coords.top),
        },
        wide_to_string_lossy(friendly_name),
        coords.left,
        coords.top,
        refresh_mhz,
        scale_permille,
    );
    DesktopDisplay {
        entry,
        monitor: monitor.0 as isize,
    }
}

/// 桌面坐标的宽/高（右-左、下-上），钳到 u16——负值与超界都按 0/上限收口。
fn desktop_extent(end: i32, start: i32) -> u16 {
    (end.saturating_sub(start)).clamp(0, u16::MAX as i32) as u16
}

/// NUL 结尾的 UTF-16 宽字符 → String（到第一个 NUL，损失式解码）。
fn wide_to_string_lossy(wide: &[u16]) -> String {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..len])
}

#[cfg(test)]
mod tests {
    use super::can_reuse_prebuilt;
    use yq_core::protocol::Codec;

    /// 显示器清单的纯装配：合成 `DXGI_OUTPUT_DESC` 形状的输入（桌面坐标、
    /// HMONITOR、有效 DPI、刷新率的有理数、UTF-16 宽名），`DisplayEntry`
    /// 的每个字段逐个断言——名字在 32 个字符处截断、缩放以 ‰ 计、刷新率
    /// 以 mHz 计。
    #[test]
    fn display_entries_assemble_from_desktop_coordinates() {
        use super::{HMONITOR, RECT, assemble_entry};

        // 第二块输出（display_id 1）：3072×1920 @150 %，60 Hz，位于 (3072,0)。
        let full_name = "DeLL U2723QE (DisplayPort) — 测试用的超长友好名";
        let mut wide = [0u16; 64];
        let encoded: Vec<u16> = full_name.encode_utf16().collect();
        assert!(
            encoded.len() < 64,
            "测试名字本身要装得进 DISPLAYCONFIG 的 64"
        );
        wide[..encoded.len()].copy_from_slice(&encoded);
        let display = assemble_entry(
            1,
            RECT {
                left: 3072,
                top: 0,
                right: 6144,
                bottom: 1920,
            },
            HMONITOR(4321 as *mut core::ffi::c_void),
            144,
            60_000,
            1000,
            &wide,
        );
        assert_eq!(display.monitor, 4321, "HMONITOR 原样带出（WGC 配对用）");
        let entry = &display.entry;
        assert_eq!(entry.info.display_id, 1);
        assert_eq!(entry.info.width, 3072);
        assert_eq!(entry.info.height, 1920);
        assert_eq!(entry.x, 3072);
        assert_eq!(entry.y, 0);
        assert_eq!(entry.refresh_mhz, 60_000, "60000/1000 = 60 Hz = 60000 mHz");
        assert_eq!(entry.scale_permille, 1500, "144 dpi ÷ 96 = 150 % = 1500 ‰");
        // 名字截断在 32 个字符（DisplayEntry::new 的上界）。
        assert_eq!(
            entry.name,
            full_name.chars().take(32).collect::<String>(),
            "名字截断在 32 个字符"
        );
        assert_eq!(entry.name.chars().count(), 32);

        // 59.94 Hz（NTSC，60000/1001）折成 59940 mHz：有理数不丢小数部分。
        let ntsc = assemble_entry(
            0,
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            HMONITOR(std::ptr::null_mut()),
            96,
            60_000,
            1001,
            &[0u16],
        );
        assert_eq!(ntsc.entry.refresh_mhz, 59_940, "60000/1001 → 59.94 Hz");
        assert_eq!(ntsc.entry.scale_permille, 1000, "96 dpi = 100 % = 1000 ‰");
        assert_eq!(ntsc.entry.x, 0);
        assert_eq!(ntsc.entry.y, 0);
        assert_eq!(ntsc.entry.name, "", "空名字原样是空");
        let unknown = assemble_entry(0, RECT::default(), HMONITOR::default(), 0, 0, 0, &[]);
        assert_eq!(unknown.entry.scale_permille, 0);
    }

    #[test]
    fn can_reuse_prebuilt_is_true_only_for_h264() {
        // 预建解码器是按 H.264 建的：只有 H.264 能复用；其余编解码器必须
        // 按协商结果现建。
        assert!(can_reuse_prebuilt(Codec::H264));
        assert!(!can_reuse_prebuilt(Codec::Hevc));
        assert!(!can_reuse_prebuilt(Codec::Av1));
        assert!(!can_reuse_prebuilt(Codec::Yuv444));
    }
}
