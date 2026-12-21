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
    format!(
        "路径        {}\n往返        {}\n丢包        {}\n接收码率    {:.1} Mbit/s\n帧率        {:.1} fps\n玻璃到玻璃  {} ms\n采集→收到   {} ms\n解码        {} ms\n上屏        {} ms\n迟到/作废   {} / {} 帧\n序号        {}",
        panel.path,
        panel
            .rtt_ms
            .map_or_else(|| "—".to_string(), |ms| format!("{ms:.2} ms")),
        panel
            .lost_fraction
            .map_or_else(|| "—".to_string(), |lost| format!("{:.2} %", lost * 100.0)),
        panel.decoded_bytes_per_sec as f64 * 8.0 / 1e6,
        panel.fps,
        ms(panel.glass_to_glass_p50_ns),
        ms(panel.capture_to_recv_p50_ns),
        ms(panel.decode_p50_ns),
        ms(panel.render_p50_ns),
        panel.late,
        panel.dropped_stale,
        panel.last_seq,
    )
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
}
