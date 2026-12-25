//! XInput-compatible gamepad state snapshot and platform injection trait.
//!
//! Pure protocol/core definitions with zero OS dependencies. Platform crates
//! implement [`GamepadInjector`] (e.g. via ViGEmBus or virtual fallback on
//! Windows) and pollers normalize hardware slots `0..MAX_GAMEPADS` into
//! [`GamepadSnapshot`].

use crate::platform::PlatformError;
use crate::protocol::InputKind;

/// Maximum simultaneous XInput-compatible virtual gamepad slots (`0..4`).
pub const MAX_GAMEPADS: u8 = 4;

// XInput-compatible digital button bitmasks (`XINPUT_GAMEPAD_*`).
pub const DPAD_UP: u16 = 0x0001;
pub const DPAD_DOWN: u16 = 0x0002;
pub const DPAD_LEFT: u16 = 0x0004;
pub const DPAD_RIGHT: u16 = 0x0008;
pub const START: u16 = 0x0010;
pub const BACK: u16 = 0x0020;
pub const LEFT_THUMB: u16 = 0x0040;
pub const RIGHT_THUMB: u16 = 0x0080;
pub const LEFT_SHOULDER: u16 = 0x0100;
pub const RIGHT_SHOULDER: u16 = 0x0200;
pub const A: u16 = 0x1000;
pub const B: u16 = 0x2000;
pub const X: u16 = 0x4000;
pub const Y: u16 = 0x8000;

/// XInput-compatible standard gamepad state snapshot for one controller slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GamepadSnapshot {
    pub pad_index: u8,
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

impl GamepadSnapshot {
    /// Neutral (all buttons released, triggers and sticks centered) snapshot for slot 0.
    pub const NEUTRAL: Self = Self {
        pad_index: 0,
        buttons: 0,
        left_trigger: 0,
        right_trigger: 0,
        thumb_lx: 0,
        thumb_ly: 0,
        thumb_rx: 0,
        thumb_ry: 0,
    };

    /// Returns `true` when all buttons, triggers, and thumbsticks are at rest.
    pub const fn is_neutral(&self) -> bool {
        self.buttons == 0
            && self.left_trigger == 0
            && self.right_trigger == 0
            && self.thumb_lx == 0
            && self.thumb_ly == 0
            && self.thumb_rx == 0
            && self.thumb_ry == 0
    }

    /// Returns a neutral snapshot for `pad_index` when `pad_index < MAX_GAMEPADS`,
    /// or `None` if `pad_index` is out of range.
    pub const fn neutral(pad_index: u8) -> Option<Self> {
        if pad_index < MAX_GAMEPADS {
            Some(Self {
                pad_index,
                ..Self::NEUTRAL
            })
        } else {
            None
        }
    }

    /// Converts an [`InputKind::GamepadState`] into a [`GamepadSnapshot`] if
    /// `pad_index < MAX_GAMEPADS`.
    pub const fn from_input(kind: &InputKind) -> Option<Self> {
        match *kind {
            InputKind::GamepadState {
                pad_index,
                buttons,
                left_trigger,
                right_trigger,
                thumb_lx,
                thumb_ly,
                thumb_rx,
                thumb_ry,
            } if pad_index < MAX_GAMEPADS => Some(Self {
                pad_index,
                buttons,
                left_trigger,
                right_trigger,
                thumb_lx,
                thumb_ly,
                thumb_rx,
                thumb_ry,
            }),
            _ => None,
        }
    }

    /// Converts this snapshot into [`InputKind::GamepadState`].
    pub const fn to_input(self) -> InputKind {
        InputKind::GamepadState {
            pad_index: self.pad_index,
            buttons: self.buttons,
            left_trigger: self.left_trigger,
            right_trigger: self.right_trigger,
            thumb_lx: self.thumb_lx,
            thumb_ly: self.thumb_ly,
            thumb_rx: self.thumb_rx,
            thumb_ry: self.thumb_ry,
        }
    }
}

/// Injects [`GamepadSnapshot`] state onto the controlled machine.
///
/// Implementations MUST validate `state.pad_index < MAX_GAMEPADS` and MUST reset
/// all slots `0..MAX_GAMEPADS` to [`GamepadSnapshot::NEUTRAL`] inside
/// [`GamepadInjector::release_all_gamepads`].
pub trait GamepadInjector: Send {
    fn inject_gamepad(&mut self, state: &GamepadSnapshot) -> Result<(), PlatformError>;
    fn release_all_gamepads(&mut self) -> Result<(), PlatformError>;
}

impl<T: GamepadInjector + ?Sized> GamepadInjector for Box<T> {
    fn inject_gamepad(&mut self, state: &GamepadSnapshot) -> Result<(), PlatformError> {
        (**self).inject_gamepad(state)
    }

    fn release_all_gamepads(&mut self) -> Result<(), PlatformError> {
        (**self).release_all_gamepads()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_and_bounds_behave_as_specified() {
        assert!(GamepadSnapshot::NEUTRAL.is_neutral());
        for idx in 0..MAX_GAMEPADS {
            let n = GamepadSnapshot::neutral(idx).expect("valid pad index");
            assert_eq!(n.pad_index, idx);
            assert!(n.is_neutral());
        }
        assert!(GamepadSnapshot::neutral(MAX_GAMEPADS).is_none());
        assert!(GamepadSnapshot::neutral(255).is_none());

        let active = GamepadSnapshot {
            pad_index: 1,
            buttons: A | LEFT_SHOULDER,
            left_trigger: 120,
            right_trigger: 0,
            thumb_lx: -12345,
            thumb_ly: 0,
            thumb_rx: 0,
            thumb_ry: 0,
        };
        assert!(!active.is_neutral());
        assert_eq!(
            GamepadSnapshot::from_input(&active.to_input()),
            Some(active)
        );
        let invalid = InputKind::GamepadState {
            pad_index: MAX_GAMEPADS,
            buttons: A,
            left_trigger: 0,
            right_trigger: 0,
            thumb_lx: 0,
            thumb_ly: 0,
            thumb_rx: 0,
            thumb_ry: 0,
        };
        assert_eq!(GamepadSnapshot::from_input(&invalid), None);
    }

    #[test]
    fn xinput_button_bitmasks_are_distinct_powers_of_two() {
        let masks = [
            DPAD_UP,
            DPAD_DOWN,
            DPAD_LEFT,
            DPAD_RIGHT,
            START,
            BACK,
            LEFT_THUMB,
            RIGHT_THUMB,
            LEFT_SHOULDER,
            RIGHT_SHOULDER,
            A,
            B,
            X,
            Y,
        ];
        let mut seen = 0u16;
        for m in masks {
            assert_eq!(m.count_ones(), 1);
            assert_eq!(seen & m, 0);
            seen |= m;
        }
    }
}
