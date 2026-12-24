/// What the stream window's toolbar and panels show. The glue copies it
/// into the `.slint` properties after every action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelState {
    pub fullscreen: bool,
    pub stats_shown: bool,
    pub about_shown: bool,
    pub clipboard_on: bool,
    /// Whether this session may control the controlled side.
    pub control: bool,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            fullscreen: false,
            stats_shown: false,
            about_shown: false,
            clipboard_on: true,
            control: false,
        }
    }
}

/// Something the user asked for in the toolbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    ToggleFullscreen,
    ToggleStats,
    ShowAbout,
    CloseAbout,
    ToggleClipboard,
    /// Enter in the toolbar's text entry.
    SendText(String),
}

/// What an action changes outside the panel state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Fullscreen(bool),
    ClipboardSync(bool),
    SendText(String),
}

/// Applies one action; returns what it changes outside the panel.
pub fn apply(state: &mut PanelState, action: Action) -> Vec<Effect> {
    match action {
        Action::ToggleFullscreen => {
            state.fullscreen = !state.fullscreen;
            vec![Effect::Fullscreen(state.fullscreen)]
        }
        Action::ToggleStats => {
            state.stats_shown = !state.stats_shown;
            Vec::new()
        }
        Action::ShowAbout => {
            state.about_shown = true;
            Vec::new()
        }
        Action::CloseAbout => {
            state.about_shown = false;
            Vec::new()
        }
        Action::ToggleClipboard => {
            // A view-only session never syncs the clipboard: the controlled
            // side refuses it in the core, so the switch has nothing to do.
            if !state.control {
                return Vec::new();
            }
            state.clipboard_on = !state.clipboard_on;
            vec![Effect::ClipboardSync(state.clipboard_on)]
        }
        Action::SendText(text) => {
            // A view-only session has nowhere to send text, like the clipboard.
            let text = text.trim().to_string();
            if !state.control || text.is_empty() {
                Vec::new()
            } else {
                vec![Effect::SendText(text)]
            }
        }
    }
}

/// The text of the statistics panel.
pub fn format_panel(panel: &PanelNumbers) -> String {
    let ms = |ns: Option<u64>| {
        ns.map_or_else(|| "—".to_string(), |ns| format!("{:.1}", ns as f64 / 1e6))
    };
    let path = match panel.path {
        "" => "—",
        "中继" | "中转" | "relay" | "Relay" => "中转",
        "直连" | "direct" | "Direct" => "直连",
        other => other,
    };
    let rtt = match panel.rtt_ms {
        Some(ms) if ms.is_finite() && ms >= 0.0 => format!("{ms:.2} ms"),
        _ => "—".to_string(),
    };
    let lost = match panel.lost_fraction {
        Some(lost) if lost.is_finite() && lost >= 0.0 => format!("{:.2} %", lost * 100.0),
        _ => "—".to_string(),
    };
    let fps = if panel.fps.is_finite() && panel.fps >= 0.0 {
        panel.fps
    } else {
        0.0
    };
    format!(
        "路径        {}\n往返        {}\n丢包        {}\n接收码率    {:.1} Mbit/s\n帧率        {:.1} fps\n玻璃到玻璃  {} ms\n采集→收到   {} ms\n解码        {} ms\n上屏        {} ms\n迟到/作废   {} / {} 帧\n序号        {}",
        path,
        rtt,
        lost,
        panel.decoded_bytes_per_sec as f64 * 8.0 / 1e6,
        fps,
        ms(panel.glass_to_glass_p50_ns),
        ms(panel.capture_to_recv_p50_ns),
        ms(panel.decode_p50_ns),
        ms(panel.render_p50_ns),
        panel.late,
        panel.dropped_stale,
        panel.last_seq,
    )
}

/// One predefined Windows keyboard shortcut sent to the controlled side over
/// the existing `InputKind::KeyDown` / `KeyUp` wire protocol (pressed in order,
/// released in reverse order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutCombo {
    pub id: &'static str,
    pub label: &'static str,
    /// Windows Set 1 `(scancode, extended)` pairs matching
    /// `yq-platform-windows::input`.
    pub keys: &'static [(u16, bool)],
}

/// Predefined Windows shortcuts exposed in the stream HUD shortcut popover.
pub const WINDOWS_SHORTCUTS: &[ShortcutCombo] = &[
    ShortcutCombo {
        id: "win",
        label: "Win",
        keys: &[(0x5B, true)],
    },
    ShortcutCombo {
        id: "alt-tab",
        label: "Alt+Tab",
        keys: &[(0x38, false), (0x0F, false)],
    },
    ShortcutCombo {
        id: "win-d",
        label: "Win+D",
        keys: &[(0x5B, true), (0x20, false)],
    },
    ShortcutCombo {
        id: "win-e",
        label: "Win+E",
        keys: &[(0x5B, true), (0x12, false)],
    },
    ShortcutCombo {
        id: "win-r",
        label: "Win+R",
        keys: &[(0x5B, true), (0x13, false)],
    },
    ShortcutCombo {
        id: "ctrl-shift-esc",
        label: "Ctrl+Shift+Esc",
        keys: &[(0x1D, false), (0x2A, false), (0x01, false)],
    },
    ShortcutCombo {
        id: "alt-f4",
        label: "Alt+F4",
        keys: &[(0x38, false), (0x3E, false)],
    },
    ShortcutCombo {
        id: "prtsc",
        label: "PrtSc",
        keys: &[(0x37, true)],
    },
];

/// Looks up a predefined shortcut in [`WINDOWS_SHORTCUTS`] by its stable `id`.
pub fn shortcut_by_id(id: &str) -> Option<&'static ShortcutCombo> {
    WINDOWS_SHORTCUTS.iter().find(|combo| combo.id == id)
}

/// Compact one-line monospace telemetry string for the floating stream HUD,
/// e.g. `"12 ms · 4.2 Mbps · 1920×1080 · 60 fps · 直连"`.
pub fn format_hud_telemetry(panel: &PanelNumbers, width: u16, height: u16) -> String {
    let rtt = match panel.rtt_ms {
        Some(ms) if ms.is_finite() && ms >= 0.0 => format!("{ms:.0} ms"),
        _ => "—".to_string(),
    };
    let mbps = panel.decoded_bytes_per_sec as f64 * 8.0 / 1e6;
    let resolution = if width > 0 && height > 0 {
        format!("{width}×{height}")
    } else {
        "—".to_string()
    };
    let fps = if panel.fps.is_finite() && panel.fps >= 0.0 {
        panel.fps
    } else {
        0.0
    };
    let path = match panel.path {
        "" => "—",
        "中继" | "中转" | "relay" | "Relay" => "中转",
        "直连" | "direct" | "Direct" => "直连",
        other => other,
    };
    format!("{rtt} · {mbps:.1} Mbps · {resolution} · {fps:.0} fps · {path}")
}

/// The numbers the statistics panel shows (filled in by the glue from the
/// receiver snapshot and the connection info).
#[derive(Clone, Debug, Default)]
pub struct PanelNumbers {
    pub path: &'static str,
    pub rtt_ms: Option<f64>,
    pub lost_fraction: Option<f32>,
    pub decoded_bytes_per_sec: u64,
    pub fps: f32,
    pub glass_to_glass_p50_ns: Option<u64>,
    pub capture_to_recv_p50_ns: Option<u64>,
    pub decode_p50_ns: Option<u64>,
    pub render_p50_ns: Option<u64>,
    /// From the receiver report (`u64` there, as here).
    pub late: u64,
    pub dropped_stale: u64,
    pub last_seq: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_actions_toggle_their_flag_and_name_their_effect() {
        let mut state = PanelState {
            control: true,
            ..PanelState::default()
        };
        assert_eq!(
            apply(&mut state, Action::ToggleFullscreen),
            [Effect::Fullscreen(true)]
        );
        assert!(state.fullscreen);
        assert_eq!(
            apply(&mut state, Action::ToggleFullscreen),
            [Effect::Fullscreen(false)]
        );
        assert_eq!(
            apply(&mut state, Action::ToggleClipboard),
            [Effect::ClipboardSync(false)]
        );
        assert!(!state.clipboard_on);
        assert!(apply(&mut state, Action::ToggleStats).is_empty());
        assert!(state.stats_shown);
        assert!(apply(&mut state, Action::ShowAbout).is_empty());
        assert!(state.about_shown);
        assert!(apply(&mut state, Action::CloseAbout).is_empty());
        assert!(!state.about_shown);
    }

    #[test]
    fn a_view_only_session_ignores_the_clipboard_switch_and_the_text_entry() {
        let mut state = PanelState::default();
        assert!(apply(&mut state, Action::ToggleClipboard).is_empty());
        assert!(
            state.clipboard_on,
            "the switch moved for a view-only session"
        );
        assert!(apply(&mut state, Action::SendText("  你好 ".into())).is_empty());
        state.control = true;
        assert!(apply(&mut state, Action::SendText("  \n".into())).is_empty());
        assert_eq!(
            apply(&mut state, Action::SendText("  你好 \n".into())),
            [Effect::SendText("你好".into())]
        );
    }

    #[test]
    fn the_panel_shows_every_number_and_a_dash_where_there_is_none() {
        let mut numbers = PanelNumbers {
            path: "直连",
            decoded_bytes_per_sec: 5_000_000,
            fps: 60.0,
            late: 2,
            dropped_stale: 3,
            last_seq: 1234,
            ..PanelNumbers::default()
        };
        let text = format_panel(&numbers);
        assert!(text.contains("路径        直连"));
        assert!(text.contains("接收码率    40.0 Mbit/s"));
        assert!(text.contains("玻璃到玻璃  — ms"));
        assert!(text.contains("迟到/作废   2 / 3 帧"));
        assert!(text.contains("序号        1234"));
        numbers.rtt_ms = Some(0.75);
        numbers.lost_fraction = Some(0.0);
        numbers.glass_to_glass_p50_ns = Some(10_870_000);
        let text = format_panel(&numbers);
        assert!(text.contains("往返        0.75 ms"));
        assert!(text.contains("丢包        0.00 %"));
        assert!(text.contains("玻璃到玻璃  10.9 ms"));
    }

    #[test]
    fn windows_shortcuts_table_and_lookup_cover_expected_scancodes() {
        let expected_ids = [
            "win",
            "alt-tab",
            "win-d",
            "win-e",
            "win-r",
            "ctrl-shift-esc",
            "alt-f4",
            "prtsc",
        ];
        assert_eq!(WINDOWS_SHORTCUTS.len(), expected_ids.len());
        for id in expected_ids {
            let combo = shortcut_by_id(id).expect("shortcut id must exist");
            assert_eq!(combo.id, id);
            assert!(!combo.keys.is_empty());
        }
        assert_eq!(
            shortcut_by_id("ctrl-shift-esc").unwrap().keys,
            &[(0x1D, false), (0x2A, false), (0x01, false)]
        );
        assert_eq!(shortcut_by_id("prtsc").unwrap().keys, &[(0x37, true)]);
        assert_eq!(shortcut_by_id("win").unwrap().keys, &[(0x5B, true)]);
        assert_eq!(
            shortcut_by_id("alt-f4").unwrap().keys,
            &[(0x38, false), (0x3E, false)]
        );
        assert!(shortcut_by_id("nonexistent").is_none());
    }

    #[test]
    fn format_hud_telemetry_formats_direct_relay_and_missing_fields() {
        let direct = PanelNumbers {
            path: "直连",
            rtt_ms: Some(12.2),
            decoded_bytes_per_sec: 525_000,
            fps: 59.8,
            ..PanelNumbers::default()
        };
        assert_eq!(
            format_hud_telemetry(&direct, 1920, 1080),
            "12 ms · 4.2 Mbps · 1920×1080 · 60 fps · 直连"
        );

        let relay = PanelNumbers {
            path: "中继",
            rtt_ms: None,
            decoded_bytes_per_sec: 250_000,
            fps: 30.0,
            ..PanelNumbers::default()
        };
        assert_eq!(
            format_hud_telemetry(&relay, 1280, 720),
            "— · 2.0 Mbps · 1280×720 · 30 fps · 中转"
        );

        let empty = PanelNumbers::default();
        assert_eq!(
            format_hud_telemetry(&empty, 0, 0),
            "— · 0.0 Mbps · — · 0 fps · —"
        );
    }

    #[test]
    fn format_panel_guards_non_finite_metrics_and_normalizes_relay_path() {
        let numbers = PanelNumbers {
            path: "中继",
            rtt_ms: Some(f64::NAN),
            lost_fraction: Some(f32::INFINITY),
            fps: f32::NAN,
            ..PanelNumbers::default()
        };
        let text = format_panel(&numbers);
        assert!(text.contains("路径        中转"), "{text}");
        assert!(text.contains("往返        —"), "{text}");
        assert!(text.contains("丢包        —"), "{text}");
        assert!(text.contains("帧率        0.0 fps"), "{text}");
    }
}
