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
//!
//! The guard's word is not the last one. The power setting can keep
//! reporting the display on while nothing scans it out, and the bench's
//! own controller window, visible and presenting without the vertical
//! blank, can drive the compositor over the display's refresh. Measured on
//! this machine on a 60 Hz display with that window visible, the guard's
//! calls delivered and every display sample reading "on": at 07:34 on
//! 2026-12-19, 121 compositions in one second; earlier that morning, before
//! the report counted compositions, 89 and 108 traced frames a second —
//! which says neither that the panel was lit nor which of the two did it.
//! The controller's report
//! therefore also counts the compositor's output
//! (`crate::controller::compositor_note`): more compositions in one second
//! than the display refreshes means nothing paced the compositor, and
//! `--check` fails that run too. A count inside the refresh proves nothing
//! about the display — the guard stays. The bench's own window is taken
//! out of the question since fix F13 (`crate::capture_exclude`): it is
//! cloaked, and a run whose window could not be cloaked fails the check
//! on that note.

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

/// How the controller's report note begins when the bench could not keep
/// the display on; the report's `--check` fails a run on it (see
/// `crate::report`). A run whose turn-on call was lost but whose hold was
/// granted does not begin with it — the hold keeps the display from going
/// to sleep mid-run, so such a run is judged on its stages, and on whether
/// its compositor outpaced the display's refresh
/// (`crate::controller::UNPACED_NOTE`).
pub(crate) const NOT_HELD_NOTE: &str = "display: NOT held";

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

/// The note the controller puts into its report, one `display:` line that
/// says what the two calls achieved. The two failures begin with
/// [`NOT_HELD_NOTE`].
fn outcome_note(reached: bool, held: bool) -> String {
    match (reached, held) {
        (true, true) => "display: held on by the bench for this run (the turn-on \
                         call was delivered at the start; the display's \
                         idle timeout does not apply)"
            .to_string(),
        (false, true) => "display: held on by the bench for this run, but the \
                          turn-on call did not reach every window: it may \
                          have started with the display dark"
            .to_string(),
        (true, false) => format!(
            "{NOT_HELD_NOTE}: the display-on request was refused, so the \
             display may have slept during this run"
        ),
        (false, false) => format!(
            "{NOT_HELD_NOTE} and the turn-on call failed: the numbers may \
             come from a dark display"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{NOT_HELD_NOTE, outcome_note};

    /// The note is the report's whole `display:` line and says in it what
    /// the two calls achieved. The success note reports the turn-on call as
    /// delivered, never as "the display was turned on": whether a display
    /// that had gone to sleep lights up again is not something the calls'
    /// return values say. A lost turn-on call with a granted hold is not a
    /// failure note; a refused hold always is one the report's check can
    /// recognise.
    #[test]
    fn the_note_names_what_the_two_calls_achieved() {
        let both = outcome_note(true, true);
        assert!(both.starts_with("display: held on by the bench"), "{both}");
        assert!(both.contains("turn-on call was delivered"), "{both}");
        assert!(!both.contains("turned on"), "{both}");
        let wake_lost = outcome_note(false, true);
        assert!(
            wake_lost.starts_with("display: held on by the bench"),
            "{wake_lost}"
        );
        assert!(wake_lost.contains("may have started"), "{wake_lost}");
        assert!(
            outcome_note(true, false).starts_with(NOT_HELD_NOTE),
            "hold refused"
        );
        let neither = outcome_note(false, false);
        assert!(neither.starts_with(NOT_HELD_NOTE), "both failed: {neither}");
        assert!(neither.contains("turn-on call failed"), "{neither}");
    }
}
