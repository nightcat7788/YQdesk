//! Mac desktop policy shared by the controller and the native macOS host.
//! Old directories can report 'macos' even for an updated host. Only the
//! authenticated session's feature exchange may enable capture or input.
use yq_core::protocol::{
    FEATURE_MAC_HOST, FEATURE_MAC_INPUT, FEATURE_MAC_SCREEN, FEATURE_MAC_UNAVAILABLE,
};

pub(crate) const READ_ONLY: &str = "Mac 当前仅允许观看。请使用支持远程控制的 Mac 被控端，在该 Mac 的 YQdesk 权限面板中允许辅助功能后重新连接。";

pub(crate) fn desktop_error(known_mac: bool, flags: u64) -> Option<&'static str> {
    if flags & FEATURE_MAC_HOST == 0 {
        return known_mac.then_some(
            "被控 Mac 未声明桌面能力，请升级两端 YQdesk 后重试。文件和终端仍可单独连接。",
        );
    }
    if flags & FEATURE_MAC_UNAVAILABLE != 0 {
        return Some(
            "Mac 桌面采集不可用。请确认 macOS 12.3 或更高版本、主显示器已解锁，且系统支持 H.264 编码。",
        );
    }
    (flags & FEATURE_MAC_SCREEN == 0).then_some(
        "被控 Mac 尚未允许屏幕录制。请在该 Mac 的 YQdesk 权限面板中开启屏幕录制，重启应用后再连接。")
}

pub(crate) fn input_allowed(control_granted: bool, flags: u64) -> bool {
    control_granted
        && (flags & FEATURE_MAC_HOST == 0
            || (desktop_error(true, flags).is_none() && flags & FEATURE_MAC_INPUT != 0))
}

#[cfg(any(target_os = "macos", test))]
pub(super) mod native {
    use yq_core::protocol::MAX_VIDEO_FRAME_BYTES;

    /// Preserve aspect ratio, cap the backing surface and use even NV12 dimensions.
    pub(crate) fn dimensions(width: u32, height: u32) -> Option<(u16, u16)> {
        if width < 2 || height < 2 {
            return None;
        }
        let scale = (1920.0 / width as f64).min(1080.0 / height as f64).min(1.0);
        let w = (width as f64 * scale) as u16 & !1;
        let h = (height as f64 * scale) as u16 & !1;
        (w > 0 && h > 0).then_some((w, h))
    }

    /// Translate VideoToolbox AVCC into the same Annex B byte stream used by
    /// the Windows receiver. Every random-access frame carries SPS and PPS.
    pub(crate) fn annex_b(
        mut data: &[u8],
        length_size: i32,
        sps: &[u8],
        pps: &[u8],
    ) -> Option<Vec<u8>> {
        const MAX: usize = MAX_VIDEO_FRAME_BYTES as usize;
        if !matches!(length_size, 1 | 2 | 4) || data.is_empty() || sps.is_empty() != pps.is_empty()
        {
            return None;
        }
        let mut out = Vec::with_capacity(data.len().saturating_add(128).min(MAX));
        let mut append = |nal: &[u8]| {
            if nal.is_empty() || out.len().checked_add(4)?.checked_add(nal.len())? > MAX {
                return None;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
            Some(())
        };
        if !sps.is_empty() {
            append(sps)?;
            append(pps)?;
        }
        while !data.is_empty() {
            let (header, body) = data.split_at_checked(length_size as usize)?;
            let len = header
                .iter()
                .fold(0usize, |n, &byte| (n << 8) | usize::from(byte));
            let (nal, rest) = body.split_at_checked(len)?;
            append(nal)?;
            data = rest;
        }
        Some(out)
    }

    /// A non-contiguous CMBlockBuffer cannot be borrowed as a slice. With
    /// four-byte AVCC lengths the payload can land in its final allocation:
    /// only the lengths have to change, even for multi-slice keyframes.
    pub(crate) fn segmented_annex_b(
        size: usize,
        length_size: i32,
        sps: &[u8],
        pps: &[u8],
        copy: impl FnOnce(&mut [u8]) -> bool,
    ) -> Option<Vec<u8>> {
        if !matches!(length_size, 1 | 2 | 4) || size == 0 || sps.is_empty() != pps.is_empty() {
            return None;
        }
        let prefix = if sps.is_empty() {
            0
        } else {
            sps.len().checked_add(pps.len())?.checked_add(8)?
        };
        let total = prefix.checked_add(size)?;
        if total > MAX_VIDEO_FRAME_BYTES as usize {
            return None;
        }
        if length_size != 4 {
            let mut scratch = vec![0; size];
            return copy(&mut scratch).then(|| annex_b(&scratch, length_size, sps, pps))?;
        }
        let mut out = Vec::with_capacity(total);
        for parameter in [sps, pps] {
            if !parameter.is_empty() {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(parameter);
            }
        }
        out.resize(total, 0);
        let mut data = &mut out[prefix..];
        if !copy(data) {
            return None;
        }
        while !data.is_empty() {
            let (length, body) = data.split_at_mut_checked(4)?;
            let count = u32::from_be_bytes(length[..].try_into().ok()?) as usize;
            if count == 0 {
                return None;
            }
            length.copy_from_slice(&[0, 0, 0, 1]);
            data = body.get_mut(count..)?;
        }
        Some(out)
    }

    /// The wire uses 120 units per wheel detent. Rounding every trackpad
    /// fragment up to one Quartz line makes slow scrolling jump.
    #[derive(Default)]
    pub(crate) struct WheelRemainder {
        x: i32,
        y: i32,
    }

    impl WheelRemainder {
        pub(crate) fn lines(&mut self, dx: i16, dy: i16) -> Option<(i32, i32)> {
            self.x -= i32::from(dx);
            self.y += i32::from(dy);
            let lines = (self.x / 120, self.y / 120);
            self.x %= 120;
            self.y %= 120;
            (lines != (0, 0)).then_some(lines)
        }
    }

    /// PC set-1 scancodes → macOS virtual keycodes (ANSI physical layout).
    /// E0-prefixed keys must never alias their unprefixed equivalents.
    pub(crate) fn keycode(scan: u16, extended: bool) -> Option<u16> {
        if extended {
            return Some(match scan {
                0x1c => 76,
                0x1d => 62,
                0x35 => 75,
                0x38 => 61,
                0x47 => 115,
                0x48 => 126,
                0x49 => 116,
                0x4b => 123,
                0x4d => 124,
                0x4f => 119,
                0x50 => 125,
                0x51 => 121,
                0x52 => 114,
                0x53 => 117,
                0x5b => 55,
                0x5c => 54,
                _ => return None,
            });
        }
        #[rustfmt::skip]
        const ANSI: &[u8] = &[
            255, 53, 18, 19, 20, 21, 23, 22, 26, 28, 25, 29, 27, 24, 51, 48,
            12, 13, 14, 15, 17, 16, 32, 34, 31, 35, 33, 30, 36, 59, 0, 1,
            2, 3, 5, 4, 38, 40, 37, 41, 39, 50, 56, 42, 6, 7, 8, 9,
            11, 45, 46, 43, 47, 44, 60, 67, 58, 49, 57, 122, 120, 99, 118, 96,
            97, 98, 100, 101, 109, 71, 255, 89, 91, 92, 78, 86, 87, 88, 69, 83,
            84, 85, 82, 65, 255, 255, 10, 103, 111,
        ];
        ANSI.get(scan as usize)
            .copied()
            .filter(|v| *v != 255)
            .map(u16::from)
    }
}

#[cfg(test)]
mod tests {
    use super::native::*;
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_host_advertises_desktop_capability_to_directory_and_lan() {
        assert_eq!(crate::state::current_platform(), "macos-desktop");
    }

    #[test]
    fn legacy_mac_hint_needs_real_host_and_screen_features() {
        assert!(desktop_error(true, FEATURE_MAC_SCREEN | FEATURE_MAC_INPUT).is_some());
        assert!(desktop_error(true, FEATURE_MAC_HOST).is_some());
        let view_only = FEATURE_MAC_HOST | FEATURE_MAC_SCREEN;
        assert!(desktop_error(true, view_only).is_none());
        assert!(!input_allowed(true, view_only));
        assert!(!input_allowed(false, view_only | FEATURE_MAC_INPUT));
    }

    #[test]
    fn mac_input_requires_control_screen_and_accessibility() {
        let all = FEATURE_MAC_HOST | FEATURE_MAC_SCREEN | FEATURE_MAC_INPUT;
        assert!(input_allowed(true, all));
        assert!(!input_allowed(false, all));
        assert!(!input_allowed(true, all & !FEATURE_MAC_INPUT));
        assert!(!input_allowed(true, all & !FEATURE_MAC_SCREEN));
        assert!(!input_allowed(true, all | FEATURE_MAC_UNAVAILABLE));
        assert!(desktop_error(true, all & !FEATURE_MAC_INPUT).is_none());
        assert!(desktop_error(true, 0).unwrap().contains("升级"));
        assert!(
            desktop_error(false, FEATURE_MAC_HOST)
                .unwrap()
                .contains("屏幕录制")
        );
        assert!(
            desktop_error(false, all | FEATURE_MAC_UNAVAILABLE)
                .unwrap()
                .contains("12.3")
        );
        assert!(desktop_error(false, 0).is_none());
        assert!(input_allowed(true, 0));
    }

    #[test]
    fn mac_nv12_keeps_aspect_ratio_and_even_dimensions() {
        assert_eq!(dimensions(3840, 2160), Some((1920, 1080)));
        assert_eq!(dimensions(2560, 1600), Some((1728, 1080)));
        assert_eq!(dimensions(1281, 721), Some((1280, 720)));
        assert_eq!(dimensions(0, 0), None);
    }

    #[test]
    fn mac_parameter_sets_and_all_slices_survive_conversion() {
        assert_eq!(
            annex_b(&[0, 2, 101, 1, 0, 1, 102], 2, &[103], &[104]),
            Some(vec![
                0, 0, 0, 1, 103, 0, 0, 0, 1, 104, 0, 0, 0, 1, 101, 1, 0, 0, 0, 1, 102
            ])
        );
        assert_eq!(
            annex_b(&[0, 0, 0, 1, 65], 4, &[], &[]),
            Some(vec![0, 0, 0, 1, 65])
        );
        for bad in [&[][..], &[0, 1], &[0, 0, 0, 0], &[0, 0, 0, 2, 65]] {
            assert_eq!(annex_b(bad, 4, &[], &[]), None);
        }
        assert_eq!(annex_b(&[1, 65], 1, &[103], &[]), None);
        assert_eq!(annex_b(&[1, 65], 0, &[], &[]), None);
    }

    #[test]
    fn mac_segmented_keyframe_uses_one_payload_and_matches_contiguous_slices() {
        for (width, data) in [
            (1, &[2, 101, 1, 1, 102][..]),
            (2, &[0, 2, 101, 1, 0, 1, 102]),
            (4, &[0, 0, 0, 2, 101, 1, 0, 0, 0, 1, 102]),
        ] {
            for (sps, pps) in [(&[103][..], &[104][..]), (&[][..], &[][..])] {
                let mut copied_to = std::ptr::null();
                let out = segmented_annex_b(data.len(), width, sps, pps, |dst| {
                    copied_to = dst.as_ptr();
                    dst.copy_from_slice(data);
                    true
                })
                .unwrap();
                assert_eq!(out, annex_b(data, width, sps, pps).unwrap());
                if width == 4 {
                    assert_eq!(copied_to, out[out.len() - data.len()..].as_ptr());
                }
            }
        }
    }

    #[test]
    fn mac_segmented_sample_rejects_truncation_and_checks_limits_before_copying() {
        for data in [
            &[0, 0][..],
            &[0, 0, 0, 0],
            &[0, 0, 0, 2, 65],
            &[0, 0, 0, 1, 65, 0],
        ] {
            assert!(
                segmented_annex_b(data.len(), 4, &[], &[], |dst| {
                    dst.copy_from_slice(data);
                    true
                })
                .is_none()
            );
        }
        assert!(segmented_annex_b(5, 4, &[], &[], |_| false).is_none());
        let max = yq_core::protocol::MAX_VIDEO_FRAME_BYTES as usize;
        for size in [0, max, usize::MAX] {
            assert!(
                segmented_annex_b(size, 4, &[103], &[104], |_| panic!("unexpected copy")).is_none()
            );
        }
    }

    #[test]
    fn mac_wheel_accumulates_fractional_detents_independently() {
        let mut wheel = WheelRemainder::default();
        assert_eq!(wheel.lines(10, 70), None);
        assert_eq!(wheel.lines(30, 60), Some((0, 1)));
        assert_eq!(wheel.lines(80, -10), Some((-1, 0)));
        assert_eq!(wheel.lines(-240, -121), Some((2, -1)));
        assert_eq!(wheel.lines(0, -119), Some((0, -1)));
        assert_eq!(wheel.lines(i16::MIN, i16::MAX), Some((273, 273)));
    }

    #[test]
    fn mac_extended_scans_are_not_keypad_or_regular_keys() {
        assert_eq!(keycode(0x48, true), Some(126));
        assert_eq!(keycode(0x48, false), Some(91));
        assert_eq!(keycode(0x5b, true), Some(55));
        assert_eq!(keycode(0x1e, false), Some(0));
        assert_eq!(keycode(0x1e, true), None);
        assert_eq!(keycode(u16::MAX, false), None);
    }
}
