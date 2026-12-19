//! The display guard: a scenario turns the display on if it is off and
//! keeps it on until it ends.
//!
//! Every stream number says how long a frame takes from the screen to the
//! controller's window, and with the display off that has no honest answer.
//! Windows switches the display off after a couple of idle minutes (the
//! power plan's display timeout), and from then on the desktop stops
//! following the display's refresh: updates arrive at no fixed pace, a
//! swap chain in `Fifo` no longer waits, and a controller window whose own
//! frames are filmed keeps the loop busy at any rate. The numbers measured
//! that way describe a screen nobody can see.
//!
//! So the parent of a scenario turns the display on when it is off and
//! holds it on for the run. Holding is per thread (`SetThreadExecutionState`),
//! hence the guard lives on the parent's main thread for exactly the
//! scenario's length; the children only find the display lit.

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, EXECUTION_STATE, SetThreadExecutionState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SC_MONITORPOWER, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SYSCOMMAND,
};

/// How long the turn-on broadcast may take in one top-level window that
/// does not answer (a hung one is skipped at once).
const WAKE_CALL_TIMEOUT_MS: u32 = 500;

/// `SC_MONITORPOWER`'s request to switch the display on.
const MONITOR_ON: isize = -1;

/// Keeps the display on for as long as it lives.
#[derive(Debug)]
pub(crate) struct DisplayOn {
    /// Whether the hold was granted — the only thing `Drop` has to undo.
    held: bool,
}

impl DisplayOn {
    /// Turns the display on if it is off and holds it on. The note says
    /// what was achieved, for the report.
    pub(crate) fn keep_on() -> (Self, String) {
        let reached = unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SYSCOMMAND,
                WPARAM(SC_MONITORPOWER as usize),
                LPARAM(MONITOR_ON),
                SMTO_ABORTIFHUNG,
                WAKE_CALL_TIMEOUT_MS,
                None,
            ) != LRESULT(0)
        };
        let held = unsafe {
            SetThreadExecutionState(EXECUTION_STATE(ES_CONTINUOUS.0 | ES_DISPLAY_REQUIRED.0)).0 != 0
        };
        (Self { held }, outcome_note(reached, held))
    }
}

impl Drop for DisplayOn {
    fn drop(&mut self) {
        if self.held {
            // `ES_CONTINUOUS` on its own ends the continuous request.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}

/// The report note for the two calls' outcomes. A failure starts with
/// `NOT held`: the report's `--check` fails a run on that prefix (see
/// `crate::report`).
fn outcome_note(reached: bool, held: bool) -> String {
    match (reached, held) {
        (true, true) => "held on by the bench for this run (the turn-on \
                         call was delivered at the start; the display's \
                         idle timeout does not apply)"
            .to_string(),
        (false, true) => "held on by the bench for this run, but the \
                          turn-on call did not reach every window: it may \
                          have started with the display dark"
            .to_string(),
        (true, false) => "NOT held: the display-on request was refused, \
                          so the display may have slept during this run"
            .to_string(),
        (false, false) => "NOT held and the turn-on call failed: the \
                           numbers may come from a dark display"
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::outcome_note;

    /// A report says in one line what the two calls achieved. The success
    /// note reports the turn-on call as delivered, never as "the display
    /// was turned on": whether a display that had gone to sleep lights up
    /// again is not something the calls' return values say.
    #[test]
    fn the_note_names_what_the_two_calls_achieved() {
        let both = outcome_note(true, true);
        assert!(both.starts_with("held on by the bench"), "{both}");
        assert!(both.contains("turn-on call was delivered"), "{both}");
        assert!(!both.contains("turned on"), "{both}");
        assert!(
            outcome_note(false, true).contains("may have started"),
            "wake call lost"
        );
        assert!(
            outcome_note(true, false).starts_with("NOT held"),
            "hold refused"
        );
        assert!(
            outcome_note(false, false).starts_with("NOT held"),
            "both failed"
        );
        assert!(
            outcome_note(false, false).contains("turn-on call failed"),
            "both failed"
        );
    }
}
