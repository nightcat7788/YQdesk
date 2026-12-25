//! Controller-side ~120 Hz XInput polling host and controlled-side virtual
//! gamepad injection bridge.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::watch;
use yq_core::gamepad::{GamepadSnapshot, MAX_GAMEPADS};

use crate::input_sink::LiveInputSink;

#[cfg(windows)]
use std::sync::{Mutex, PoisonError};
#[cfg(windows)]
use yq_core::gamepad::GamepadInjector;
#[cfg(windows)]
use yq_core::platform::PlatformError;
#[cfg(windows)]
use yq_core::protocol::ControlMessage;
#[cfg(windows)]
use yq_platform_windows::gamepad::{WinGamepadInjector, XInputPoller};

const XINPUT_POLL_INTERVAL: Duration = Duration::from_millis(8);

fn neutral_slots() -> [GamepadSnapshot; MAX_GAMEPADS as usize] {
    [
        GamepadSnapshot::neutral(0).expect("slot 0 valid"),
        GamepadSnapshot::neutral(1).expect("slot 1 valid"),
        GamepadSnapshot::neutral(2).expect("slot 2 valid"),
        GamepadSnapshot::neutral(3).expect("slot 3 valid"),
    ]
}

/// Computes changed gamepad snapshots across slots `0..4`, delta-filtering
/// unchanged idle or steady-state slots.
pub(crate) fn compute_gamepad_deltas(
    last: &mut [GamepadSnapshot; MAX_GAMEPADS as usize],
    current: &[Option<GamepadSnapshot>; MAX_GAMEPADS as usize],
) -> Vec<GamepadSnapshot> {
    let mut out = Vec::new();
    for idx in 0..usize::from(MAX_GAMEPADS) {
        let pad_index = idx as u8;
        let next = current[idx]
            .filter(|s| s.pad_index == pad_index)
            .unwrap_or_else(|| GamepadSnapshot::neutral(pad_index).expect("valid pad index"));
        if next != last[idx] {
            last[idx] = next;
            out.push(next);
        }
    }
    out
}

/// Emits neutral snapshots for all slots `0..4` and updates `last` to neutral.
fn send_neutral_all(input: &LiveInputSink, last: &mut [GamepadSnapshot; MAX_GAMEPADS as usize]) {
    for (idx, slot) in last.iter_mut().enumerate() {
        let neutral = GamepadSnapshot::neutral(idx as u8).expect("valid pad index");
        *slot = neutral;
        input.gamepad(neutral);
    }
}

/// Controller-side XInput poller task handle. Active ONLY while
/// `gamepad_enabled && connected && !read_only`.
pub struct ControllerGamepadHost {
    enabled: Arc<AtomicBool>,
    read_only: Arc<AtomicBool>,
    stop_tx: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl ControllerGamepadHost {
    pub fn start(
        runtime: &tokio::runtime::Handle,
        input: Arc<LiveInputSink>,
        initial_enabled: bool,
        read_only: bool,
    ) -> Self {
        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let ro = Arc::new(AtomicBool::new(read_only));
        let (stop_tx, stop_rx) = watch::channel(false);

        let task = runtime.spawn(run_gamepad_poll_loop(
            input,
            Arc::clone(&enabled),
            Arc::clone(&ro),
            stop_rx,
        ));

        Self {
            enabled,
            read_only: ro,
            stop_tx,
            task: Some(task),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    pub fn set_read_only(&self, read_only: bool) {
        self.read_only.store(read_only, Ordering::Release);
    }

    pub async fn stop(mut self) {
        self.enabled.store(false, Ordering::Release);
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
        }
    }
}

impl Drop for ControllerGamepadHost {
    fn drop(&mut self) {
        self.enabled.store(false, Ordering::Release);
        let _ = self.stop_tx.send(true);
    }
}

async fn run_gamepad_poll_loop(
    input: Arc<LiveInputSink>,
    enabled: Arc<AtomicBool>,
    read_only: Arc<AtomicBool>,
    mut stop_rx: watch::Receiver<bool>,
) {
    #[cfg(windows)]
    let poller = XInputPoller::new();
    let mut last = neutral_slots();
    let mut was_active = false;
    let mut ticker = tokio::time::interval(XINPUT_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            _ = ticker.tick() => {}
        }
        if *stop_rx.borrow() {
            break;
        }
        let active = enabled.load(Ordering::Acquire) && !read_only.load(Ordering::Acquire);
        if !active {
            if was_active {
                send_neutral_all(&input, &mut last);
                was_active = false;
            }
            continue;
        }
        was_active = true;

        #[cfg(windows)]
        {
            if !poller.is_available() {
                continue;
            }
            let current = [
                poller.poll_slot(0),
                poller.poll_slot(1),
                poller.poll_slot(2),
                poller.poll_slot(3),
            ];
            for snap in compute_gamepad_deltas(&mut last, &current) {
                input.gamepad(snap);
            }
        }
    }

    if was_active || last.iter().any(|s| !s.is_neutral()) {
        send_neutral_all(&input, &mut last);
    }
}

/// Controlled-side shared virtual gamepad state & injector bridge.
#[cfg(windows)]
pub(crate) struct ControlledGamepadBridge {
    inner: Arc<Mutex<WinGamepadInjector>>,
    enabled: Arc<AtomicBool>,
    backend: &'static str,
    reason: String,
}

#[cfg(windows)]
impl ControlledGamepadBridge {
    pub fn new() -> Self {
        let injector = WinGamepadInjector::new();
        let (backend, reason) = injector.backend_info();
        Self {
            inner: Arc::new(Mutex::new(injector)),
            enabled: Arc::new(AtomicBool::new(false)),
            backend,
            reason,
        }
    }

    pub fn injector(&self) -> Box<dyn yq_core::gamepad::GamepadInjector> {
        Box::new(SharedGamepadInjector {
            inner: Arc::clone(&self.inner),
            enabled: Arc::clone(&self.enabled),
        })
    }

    pub fn set_enabled(
        &self,
        requested: bool,
        can_control: bool,
        peer_supported: bool,
    ) -> ControlMessage {
        if !can_control || !peer_supported {
            self.enabled.store(false, Ordering::Release);
            let _ = self
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .release_all_gamepads();
            return ControlMessage::GamepadBackendState {
                enabled: false,
                backend: self.backend.to_owned(),
                reason: if !can_control {
                    "仅查看会话不允许手柄透传".to_owned()
                } else {
                    "对端未开启手柄透传能力".to_owned()
                },
            };
        }

        self.enabled.store(requested, Ordering::Release);
        if !requested {
            let _ = self
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .release_all_gamepads();
        }
        ControlMessage::GamepadBackendState {
            enabled: requested,
            backend: self.backend.to_owned(),
            reason: self.reason.clone(),
        }
    }
}

#[cfg(windows)]
struct SharedGamepadInjector {
    inner: Arc<Mutex<WinGamepadInjector>>,
    enabled: Arc<AtomicBool>,
}

#[cfg(windows)]
impl GamepadInjector for SharedGamepadInjector {
    fn inject_gamepad(&mut self, state: &GamepadSnapshot) -> Result<(), PlatformError> {
        if !self.enabled.load(Ordering::Acquire) {
            return Ok(());
        }
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .inject_gamepad(state)
    }

    fn release_all_gamepads(&mut self) -> Result<(), PlatformError> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .release_all_gamepads()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yq_core::gamepad::A;

    #[test]
    fn delta_filter_skips_unchanged_idle_and_emits_transitions() {
        let mut last = neutral_slots();
        let idle = [None, None, None, None];
        assert!(compute_gamepad_deltas(&mut last, &idle).is_empty());

        let active_pad0 = GamepadSnapshot {
            pad_index: 0,
            buttons: A,
            left_trigger: 128,
            ..GamepadSnapshot::NEUTRAL
        };
        let frame1 = [Some(active_pad0), None, None, None];
        assert_eq!(
            compute_gamepad_deltas(&mut last, &frame1),
            vec![active_pad0]
        );
        // Holding identical state emits nothing.
        assert!(compute_gamepad_deltas(&mut last, &frame1).is_empty());
        // Disconnecting / returning to idle emits neutral once.
        assert_eq!(
            compute_gamepad_deltas(&mut last, &idle),
            vec![GamepadSnapshot::neutral(0).unwrap()]
        );
        assert!(compute_gamepad_deltas(&mut last, &idle).is_empty());
    }
}
