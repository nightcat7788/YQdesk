//! Cloud/local keymap preset CRUD, shortcut macro CRUD, SettingsStore
//! persistence, and bounded safe macro replay.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use yq_core::settings::{
    KeymapBinding, KeymapPreset, MacroStep, SettingsFile, SettingsStore, ShortcutMacro,
};

use crate::input_sink::LiveInputSink;
use crate::state::{
    AppState, KeymapBindingSnapshot, KeymapPresetSnapshot, MacroStepSnapshot,
    ShortcutMacroSnapshot, unix_ms_now,
};

const MAX_MACRO_STEPS: usize = 256;
const MAX_STEP_DELAY_MS: u32 = 2000;

static NEXT_PRESET_SEQ: AtomicU64 = AtomicU64::new(1);

fn binding_to_core(b: &KeymapBindingSnapshot) -> KeymapBinding {
    KeymapBinding {
        id: b.id.clone(),
        label: b.label.clone(),
        kind: b.kind.clone(),
        scan: b.scancode,
        extended: b.extended,
        mouse_button: if b.mouse_button == 0 {
            String::new()
        } else {
            b.mouse_button.to_string()
        },
        x: b.x.clamp(0.05, 0.95),
        y: b.y.clamp(0.08, 0.92),
        size: b.size.clamp(36.0, 120.0),
    }
}

fn binding_to_snapshot(b: &KeymapBinding) -> KeymapBindingSnapshot {
    let mouse_button = match b.mouse_button.trim().to_ascii_lowercase().as_str() {
        "left" | "1" => 1,
        "right" | "2" => 2,
        "middle" | "3" => 3,
        "x1" | "4" => 4,
        "x2" | "5" => 5,
        other => other.parse::<u8>().unwrap_or(0),
    };
    KeymapBindingSnapshot {
        id: b.id.clone(),
        label: b.label.clone(),
        kind: if b.kind.is_empty() {
            "key".to_owned()
        } else {
            b.kind.clone()
        },
        scancode: b.scan,
        extended: b.extended,
        mouse_button,
        x: b.x.clamp(0.05, 0.95),
        y: b.y.clamp(0.08, 0.92),
        size: if b.size <= 0.0 {
            52.0
        } else {
            b.size.clamp(36.0, 120.0)
        },
    }
}

fn preset_to_core(p: &KeymapPresetSnapshot) -> KeymapPreset {
    KeymapPreset {
        id: p.id.clone(),
        name: p.name.clone(),
        category: p.category.clone(),
        builtin: p.builtin,
        bindings: p.bindings.iter().map(binding_to_core).collect(),
    }
}

fn preset_to_snapshot(p: &KeymapPreset) -> KeymapPresetSnapshot {
    KeymapPresetSnapshot {
        id: p.id.clone(),
        name: p.name.clone(),
        category: if p.category.is_empty() {
            "自定义".to_owned()
        } else {
            p.category.clone()
        },
        builtin: p.builtin,
        bindings: p.bindings.iter().map(binding_to_snapshot).collect(),
    }
}

fn step_to_core(s: &MacroStepSnapshot) -> MacroStep {
    MacroStep {
        scan: s.scancode,
        extended: s.extended,
        down: s.down,
        delay_ms: s.delay_ms.min(MAX_STEP_DELAY_MS),
        label: s.label.clone(),
    }
}

fn step_to_snapshot(s: &MacroStep) -> MacroStepSnapshot {
    MacroStepSnapshot {
        scancode: s.scan,
        extended: s.extended,
        down: s.down,
        delay_ms: s.delay_ms.min(MAX_STEP_DELAY_MS),
        label: s.label.clone(),
    }
}

fn macro_to_core(m: &ShortcutMacroSnapshot) -> ShortcutMacro {
    ShortcutMacro {
        id: m.id.clone(),
        name: m.name.clone(),
        steps: m
            .steps
            .iter()
            .take(MAX_MACRO_STEPS)
            .map(step_to_core)
            .collect(),
    }
}

fn macro_to_snapshot(m: &ShortcutMacro) -> ShortcutMacroSnapshot {
    ShortcutMacroSnapshot {
        id: m.id.clone(),
        name: m.name.clone(),
        steps: m
            .steps
            .iter()
            .take(MAX_MACRO_STEPS)
            .map(step_to_snapshot)
            .collect(),
    }
}

fn kb_dpad(id: &str, label: &str, x: f32, y: f32, size: f32) -> KeymapBindingSnapshot {
    KeymapBindingSnapshot {
        id: id.to_owned(),
        label: label.to_owned(),
        kind: "dpad".to_owned(),
        scancode: 0,
        extended: false,
        mouse_button: 0,
        x,
        y,
        size,
    }
}

fn kb_key(
    id: &str,
    label: &str,
    scancode: u16,
    extended: bool,
    x: f32,
    y: f32,
    size: f32,
) -> KeymapBindingSnapshot {
    KeymapBindingSnapshot {
        id: id.to_owned(),
        label: label.to_owned(),
        kind: "key".to_owned(),
        scancode,
        extended,
        mouse_button: 0,
        x,
        y,
        size,
    }
}

fn kb_mouse(
    id: &str,
    label: &str,
    mouse_button: u8,
    x: f32,
    y: f32,
    size: f32,
) -> KeymapBindingSnapshot {
    KeymapBindingSnapshot {
        id: id.to_owned(),
        label: label.to_owned(),
        kind: "mouse".to_owned(),
        scancode: 0,
        extended: false,
        mouse_button,
        x,
        y,
        size,
    }
}

/// Built-in default keymap presets matching `YqKeymapPreset.builtinDefaults()`.
pub fn builtin_keymap_presets() -> Vec<KeymapPresetSnapshot> {
    vec![
        KeymapPresetSnapshot {
            id: "builtin-fps".to_owned(),
            name: "FPS 射击".to_owned(),
            category: "射击".to_owned(),
            builtin: true,
            bindings: vec![
                kb_dpad("fps-wasd", "WASD", 0.16, 0.68, 108.0),
                kb_key("fps-shift", "Shift 冲刺", 0x2A, false, 0.14, 0.42, 52.0),
                kb_key("fps-r", "R 换弹", 0x13, false, 0.72, 0.46, 52.0),
                kb_key("fps-space", "空格 跳跃", 0x39, false, 0.84, 0.74, 52.0),
                kb_mouse("fps-fire", "左键 开火", 1, 0.84, 0.56, 64.0),
                kb_mouse("fps-aim", "右键 开镜", 2, 0.72, 0.64, 52.0),
            ],
        },
        KeymapPresetSnapshot {
            id: "builtin-moba".to_owned(),
            name: "MOBA 轮盘".to_owned(),
            category: "MOBA".to_owned(),
            builtin: true,
            bindings: vec![
                kb_dpad("moba-wasd", "移动", 0.16, 0.70, 108.0),
                kb_key("moba-q", "Q 技能", 0x10, false, 0.66, 0.72, 52.0),
                kb_key("moba-w", "W 技能", 0x11, false, 0.74, 0.58, 52.0),
                kb_key("moba-e", "E 技能", 0x12, false, 0.85, 0.50, 52.0),
                kb_key("moba-r", "R 大招", 0x13, false, 0.86, 0.70, 60.0),
                kb_key("moba-b", "B 回城", 0x30, false, 0.55, 0.78, 52.0),
            ],
        },
        KeymapPresetSnapshot {
            id: "builtin-office".to_owned(),
            name: "办公效率".to_owned(),
            category: "效率".to_owned(),
            builtin: true,
            bindings: vec![
                kb_key("off-esc", "Esc", 0x01, false, 0.14, 0.28, 52.0),
                kb_key("off-tab", "Tab", 0x0F, false, 0.14, 0.44, 52.0),
                kb_key("off-ctrl", "Ctrl", 0x1D, false, 0.14, 0.60, 52.0),
                kb_key("off-enter", "Enter", 0x1C, false, 0.85, 0.62, 52.0),
                kb_key("off-pgup", "PgUp", 0x49, true, 0.85, 0.34, 52.0),
                kb_key("off-pgdn", "PgDn", 0x51, true, 0.85, 0.48, 52.0),
            ],
        },
    ]
}

fn merged_presets(custom: &[KeymapPreset]) -> Vec<KeymapPresetSnapshot> {
    let mut out = builtin_keymap_presets();
    for preset in custom {
        let snap = preset_to_snapshot(preset);
        if let Some(slot) = out.iter_mut().find(|p| p.id == snap.id) {
            *slot = snap;
        } else {
            out.push(snap);
        }
    }
    out
}

/// Loads keymap presets, active preset id, and shortcut macros from disk into
/// `AppState`.
#[cfg(test)]
fn sync_presets_and_macros_from_disk(data_dir: &Path, state: &Arc<AppState>) {
    let settings = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    sync_presets_and_macros(&settings, state);
}

pub(crate) fn sync_presets_and_macros(settings: &SettingsFile, state: &AppState) {
    let presets = merged_presets(&settings.keymap_presets);
    let active_id = if !settings.active_keymap_id.is_empty()
        && presets.iter().any(|p| p.id == settings.active_keymap_id)
    {
        settings.active_keymap_id.clone()
    } else {
        presets.first().map(|p| p.id.clone()).unwrap_or_default()
    };
    let macros: Vec<ShortcutMacroSnapshot> = settings
        .shortcut_macros
        .iter()
        .map(macro_to_snapshot)
        .collect();

    state.update(|s| {
        s.keymap_presets = presets;
        s.active_keymap_id = active_id;
        s.shortcut_macros = macros;
    });
}

pub fn select_keymap(data_dir: &Path, state: &Arc<AppState>, id: &str) -> Result<(), String> {
    let id = id.trim().to_owned();
    let store = SettingsStore::open(data_dir).map_err(|e| format!("打开键位配置失败：{e}"))?;
    let mut file = store.load().map_err(|e| format!("读取键位配置失败：{e}"))?;
    if !id.is_empty() {
        let presets = merged_presets(&file.keymap_presets);
        if !presets.iter().any(|p| p.id == id) {
            return Err("未找到指定的云键位方案".to_owned());
        }
    }
    file.active_keymap_id = id.clone();
    store
        .save(&file)
        .map_err(|e| format!("保存键位配置失败：{e}"))?;
    state.update(|s| s.active_keymap_id = id);
    Ok(())
}

pub fn save_keymap(
    data_dir: &Path,
    state: &Arc<AppState>,
    mut preset: KeymapPresetSnapshot,
) -> Result<String, String> {
    if preset.id.trim().is_empty() {
        let seq = NEXT_PRESET_SEQ.fetch_add(1, Ordering::Relaxed);
        preset.id = format!("km-{}-{seq}", unix_ms_now());
    } else {
        preset.id = preset.id.trim().to_owned();
    }
    if preset.name.trim().is_empty() {
        preset.name = "自定义方案".to_owned();
    } else {
        preset.name = preset.name.trim().to_owned();
    }

    let store = SettingsStore::open(data_dir).map_err(|e| format!("打开键位配置失败：{e}"))?;
    let mut file = store.load().map_err(|e| format!("读取键位配置失败：{e}"))?;
    let core_preset = preset_to_core(&preset);
    if let Some(slot) = file
        .keymap_presets
        .iter_mut()
        .find(|p| p.id == core_preset.id)
    {
        *slot = core_preset;
    } else {
        file.keymap_presets.push(core_preset);
    }
    file.active_keymap_id = preset.id.clone();
    store
        .save(&file)
        .map_err(|e| format!("保存键位配置失败：{e}"))?;

    let merged = merged_presets(&file.keymap_presets);
    state.update(|s| {
        s.keymap_presets = merged;
        s.active_keymap_id = preset.id.clone();
    });
    Ok("已保存云键位方案".to_owned())
}

pub fn delete_keymap(data_dir: &Path, state: &Arc<AppState>, id: &str) -> Result<(), String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("键位方案 ID 不能为空".to_owned());
    }
    if builtin_keymap_presets()
        .iter()
        .any(|b| b.id == id && b.builtin)
    {
        return Err("内置键位方案不可删除".to_owned());
    }

    let store = SettingsStore::open(data_dir).map_err(|e| format!("打开键位配置失败：{e}"))?;
    let mut file = store.load().map_err(|e| format!("读取键位配置失败：{e}"))?;
    file.keymap_presets.retain(|p| p.id != id);
    let merged = merged_presets(&file.keymap_presets);
    if file.active_keymap_id == id {
        file.active_keymap_id = merged.first().map(|p| p.id.clone()).unwrap_or_default();
    }
    let next_active = file.active_keymap_id.clone();
    store
        .save(&file)
        .map_err(|e| format!("保存键位配置失败：{e}"))?;

    state.update(|s| {
        s.keymap_presets = merged;
        s.active_keymap_id = next_active;
    });
    Ok(())
}

pub fn save_macro(
    data_dir: &Path,
    state: &Arc<AppState>,
    mut macro_snap: ShortcutMacroSnapshot,
) -> Result<String, String> {
    if macro_snap.id.trim().is_empty() {
        let seq = NEXT_PRESET_SEQ.fetch_add(1, Ordering::Relaxed);
        macro_snap.id = format!("macro-{}-{seq}", unix_ms_now());
    } else {
        macro_snap.id = macro_snap.id.trim().to_owned();
    }
    if macro_snap.name.trim().is_empty() {
        macro_snap.name = "快捷键宏".to_owned();
    } else {
        macro_snap.name = macro_snap.name.trim().to_owned();
    }
    macro_snap.steps.truncate(MAX_MACRO_STEPS);

    let store = SettingsStore::open(data_dir).map_err(|e| format!("打开快捷键宏配置失败：{e}"))?;
    let mut file = store
        .load()
        .map_err(|e| format!("读取快捷键宏配置失败：{e}"))?;
    let core_macro = macro_to_core(&macro_snap);
    if let Some(slot) = file
        .shortcut_macros
        .iter_mut()
        .find(|m| m.id == core_macro.id)
    {
        *slot = core_macro;
    } else {
        file.shortcut_macros.push(core_macro);
    }
    store
        .save(&file)
        .map_err(|e| format!("保存快捷键宏配置失败：{e}"))?;

    let snaps: Vec<ShortcutMacroSnapshot> =
        file.shortcut_macros.iter().map(macro_to_snapshot).collect();
    state.update(|s| s.shortcut_macros = snaps);
    Ok("已保存快捷键宏".to_owned())
}

pub fn delete_macro(data_dir: &Path, state: &Arc<AppState>, id: &str) -> Result<(), String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("快捷键宏 ID 不能为空".to_owned());
    }
    let store = SettingsStore::open(data_dir).map_err(|e| format!("打开快捷键宏配置失败：{e}"))?;
    let mut file = store
        .load()
        .map_err(|e| format!("读取快捷键宏配置失败：{e}"))?;
    file.shortcut_macros.retain(|m| m.id != id);
    store
        .save(&file)
        .map_err(|e| format!("保存快捷键宏配置失败：{e}"))?;

    let snaps: Vec<ShortcutMacroSnapshot> =
        file.shortcut_macros.iter().map(macro_to_snapshot).collect();
    state.update(|s| s.shortcut_macros = snaps);
    Ok(())
}

/// Manages bounded safe shortcut macro replay with cancellation and
/// `release_all` cleanup on abort, disconnect, or error.
pub struct MacroReplayCoordinator {
    runtime: tokio::runtime::Handle,
    active_cancel: Mutex<Option<watch::Sender<bool>>>,
}

impl MacroReplayCoordinator {
    pub fn new(runtime: tokio::runtime::Handle) -> Self {
        Self {
            runtime,
            active_cancel: Mutex::new(None),
        }
    }

    pub fn cancel_and_release(&self, input: &LiveInputSink) {
        if let Some(tx) = self
            .active_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(true);
        }
        input.release_all();
    }

    pub fn replay(
        &self,
        state: &Arc<AppState>,
        input: Arc<LiveInputSink>,
        id: &str,
    ) -> Result<String, String> {
        let id = id.trim();
        let (phase, read_only, found) = {
            let guard = state.lock();
            (
                guard.session.phase.clone(),
                guard.session.read_only,
                guard.shortcut_macros.iter().find(|m| m.id == id).cloned(),
            )
        };
        if phase != "connected" {
            return Err("当前没有已连接的远控会话，无法回放快捷键宏".to_owned());
        }
        if read_only {
            return Err("仅观看模式下不可回放快捷键宏".to_owned());
        }
        let Some(macro_item) = found else {
            return Err("未找到指定快捷键宏".to_owned());
        };

        // Cancel any previous in-flight replay and release held keys first.
        self.cancel_and_release(&input);

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        *self
            .active_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(cancel_tx);

        let steps: Vec<MacroStepSnapshot> =
            macro_item.steps.into_iter().take(MAX_MACRO_STEPS).collect();
        let state_ref = Arc::clone(state);

        self.runtime.spawn(async move {
            let mut aborted = false;
            for step in steps {
                if *cancel_rx.borrow() {
                    aborted = true;
                    break;
                }
                let connected_ok = {
                    let s = state_ref.lock();
                    s.session.phase == "connected" && !s.session.read_only
                };
                if !connected_ok {
                    aborted = true;
                    break;
                }
                if step.delay_ms > 0 {
                    let delay =
                        Duration::from_millis(u64::from(step.delay_ms.min(MAX_STEP_DELAY_MS)));
                    tokio::select! {
                        _ = cancel_rx.changed() => {
                            aborted = true;
                            break;
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                input.key(step.scancode, step.extended, step.down);
            }
            if aborted {
                input.release_all();
            } else {
                // Always balance any trailing held keys at macro completion.
                input.release_all();
            }
        });

        Ok(format!("已回放快捷键宏「{}」", macro_item.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_and_macro_crud_round_trip_and_protect_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());
        sync_presets_and_macros_from_disk(dir.path(), &state);

        let init_snap = state.snapshot();
        assert_eq!(init_snap.keymap_presets.len(), 3);
        assert_eq!(init_snap.active_keymap_id, "builtin-fps");

        // Builtin cannot be deleted.
        assert!(delete_keymap(dir.path(), &state, "builtin-fps").is_err());

        // Save custom preset and select.
        save_keymap(
            dir.path(),
            &state,
            KeymapPresetSnapshot {
                id: "custom-1".to_owned(),
                name: "我的配置".to_owned(),
                category: "自定义".to_owned(),
                builtin: false,
                bindings: vec![kb_key("b1", "Space", 0x39, false, 0.5, 0.5, 52.0)],
            },
        )
        .unwrap();
        assert_eq!(state.snapshot().keymap_presets.len(), 4);
        assert_eq!(state.snapshot().active_keymap_id, "custom-1");

        select_keymap(dir.path(), &state, "builtin-moba").unwrap();
        assert_eq!(state.snapshot().active_keymap_id, "builtin-moba");

        // Save and delete macro.
        save_macro(
            dir.path(),
            &state,
            ShortcutMacroSnapshot {
                id: "m1".to_owned(),
                name: "复制".to_owned(),
                steps: vec![
                    MacroStepSnapshot {
                        scancode: 0x1D,
                        extended: false,
                        down: true,
                        delay_ms: 0,
                        label: "Ctrl".to_owned(),
                    },
                    MacroStepSnapshot {
                        scancode: 0x1D,
                        extended: false,
                        down: false,
                        delay_ms: 10,
                        label: "Ctrl".to_owned(),
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(state.snapshot().shortcut_macros.len(), 1);

        // Read-only / disconnected macro replay refused.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let replay_coord = MacroReplayCoordinator::new(rt.handle().clone());
        let input = Arc::new(LiveInputSink::default());
        assert!(
            replay_coord
                .replay(&state, Arc::clone(&input), "m1")
                .is_err()
        );

        state.update(|s| {
            s.session.phase = "connected".to_owned();
            s.session.read_only = true;
        });
        assert!(
            replay_coord
                .replay(&state, Arc::clone(&input), "m1")
                .is_err()
        );

        delete_macro(dir.path(), &state, "m1").unwrap();
        assert!(state.snapshot().shortcut_macros.is_empty());

        delete_keymap(dir.path(), &state, "custom-1").unwrap();
        assert_eq!(state.snapshot().keymap_presets.len(), 3);
    }
}
