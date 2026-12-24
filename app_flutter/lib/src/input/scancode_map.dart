/// Maps Flutter `PhysicalKeyboardKey.usbHidUsage` (USB HID Usage Page 0x07)
/// to PC AT Set-1 hardware scancodes plus the E0 extended flag expected by
/// `yq_ffi_input_key(scancode, extended, down)`.
class YqScancode {
  const YqScancode(this.code, {this.extended = false});

  final int code;
  final bool extended;
}

class YqScancodeMap {
  YqScancodeMap._();

  static YqScancode? fromUsbHidUsage(int usbHidUsage) {
    final direct = _hidToSet1[usbHidUsage];
    if (direct != null) {
      return direct;
    }
    // Accept raw 16-bit HID usage codes on page 0x07 if high page bits omitted.
    if ((usbHidUsage & 0xFFFF0000) == 0) {
      return _hidToSet1[0x00070000 | usbHidUsage];
    }
    return null;
  }

  static const Map<int, YqScancode> _hidToSet1 = {
    // Letters A-Z
    0x00070004: YqScancode(0x1E), // A
    0x00070005: YqScancode(0x30), // B
    0x00070006: YqScancode(0x2E), // C
    0x00070007: YqScancode(0x20), // D
    0x00070008: YqScancode(0x12), // E
    0x00070009: YqScancode(0x21), // F
    0x0007000A: YqScancode(0x22), // G
    0x0007000B: YqScancode(0x23), // H
    0x0007000C: YqScancode(0x17), // I
    0x0007000D: YqScancode(0x24), // J
    0x0007000E: YqScancode(0x25), // K
    0x0007000F: YqScancode(0x26), // L
    0x00070010: YqScancode(0x32), // M
    0x00070011: YqScancode(0x31), // N
    0x00070012: YqScancode(0x18), // O
    0x00070013: YqScancode(0x19), // P
    0x00070014: YqScancode(0x10), // Q
    0x00070015: YqScancode(0x13), // R
    0x00070016: YqScancode(0x1F), // S
    0x00070017: YqScancode(0x14), // T
    0x00070018: YqScancode(0x16), // U
    0x00070019: YqScancode(0x2F), // V
    0x0007001A: YqScancode(0x11), // W
    0x0007001B: YqScancode(0x2D), // X
    0x0007001C: YqScancode(0x15), // Y
    0x0007001D: YqScancode(0x2C), // Z

    // Number row 1-0
    0x0007001E: YqScancode(0x02), // 1
    0x0007001F: YqScancode(0x03), // 2
    0x00070020: YqScancode(0x04), // 3
    0x00070021: YqScancode(0x05), // 4
    0x00070022: YqScancode(0x06), // 5
    0x00070023: YqScancode(0x07), // 6
    0x00070024: YqScancode(0x08), // 7
    0x00070025: YqScancode(0x09), // 8
    0x00070026: YqScancode(0x0A), // 9
    0x00070027: YqScancode(0x0B), // 0

    // Control & punctuation
    0x00070028: YqScancode(0x1C), // Enter
    0x00070029: YqScancode(0x01), // Escape
    0x0007002A: YqScancode(0x0E), // Backspace
    0x0007002B: YqScancode(0x0F), // Tab
    0x0007002C: YqScancode(0x39), // Space
    0x0007002D: YqScancode(0x0C), // Minus
    0x0007002E: YqScancode(0x0D), // Equal
    0x0007002F: YqScancode(0x1A), // BracketLeft
    0x00070030: YqScancode(0x1B), // BracketRight
    0x00070031: YqScancode(0x2B), // Backslash
    0x00070032: YqScancode(0x2B), // IntlHash
    0x00070033: YqScancode(0x27), // Semicolon
    0x00070034: YqScancode(0x28), // Quote
    0x00070035: YqScancode(0x29), // Backquote
    0x00070036: YqScancode(0x33), // Comma
    0x00070037: YqScancode(0x34), // Period
    0x00070038: YqScancode(0x35), // Slash
    0x00070039: YqScancode(0x3A), // CapsLock

    // Function keys F1-F12
    0x0007003A: YqScancode(0x3B), // F1
    0x0007003B: YqScancode(0x3C), // F2
    0x0007003C: YqScancode(0x3D), // F3
    0x0007003D: YqScancode(0x3E), // F4
    0x0007003E: YqScancode(0x3F), // F5
    0x0007003F: YqScancode(0x40), // F6
    0x00070040: YqScancode(0x41), // F7
    0x00070041: YqScancode(0x42), // F8
    0x00070042: YqScancode(0x43), // F9
    0x00070043: YqScancode(0x44), // F10
    0x00070044: YqScancode(0x57), // F11
    0x00070045: YqScancode(0x58), // F12

    // Navigation & editing cluster
    0x00070046: YqScancode(0x37, extended: true), // PrintScreen
    0x00070047: YqScancode(0x46), // ScrollLock
    0x00070048: YqScancode(0x45), // Pause
    0x00070049: YqScancode(0x52, extended: true), // Insert
    0x0007004A: YqScancode(0x47, extended: true), // Home
    0x0007004B: YqScancode(0x49, extended: true), // PageUp
    0x0007004C: YqScancode(0x53, extended: true), // Delete
    0x0007004D: YqScancode(0x4F, extended: true), // End
    0x0007004E: YqScancode(0x51, extended: true), // PageDown
    0x0007004F: YqScancode(0x4D, extended: true), // ArrowRight
    0x00070050: YqScancode(0x4B, extended: true), // ArrowLeft
    0x00070051: YqScancode(0x50, extended: true), // ArrowDown
    0x00070052: YqScancode(0x48, extended: true), // ArrowUp

    // Numpad
    0x00070053: YqScancode(0x45, extended: true), // NumLock
    0x00070054: YqScancode(0x35, extended: true), // NumpadDivide
    0x00070055: YqScancode(0x37), // NumpadMultiply
    0x00070056: YqScancode(0x4A), // NumpadSubtract
    0x00070057: YqScancode(0x4E), // NumpadAdd
    0x00070058: YqScancode(0x1C, extended: true), // NumpadEnter
    0x00070059: YqScancode(0x4F), // Numpad1
    0x0007005A: YqScancode(0x50), // Numpad2
    0x0007005B: YqScancode(0x51), // Numpad3
    0x0007005C: YqScancode(0x4B), // Numpad4
    0x0007005D: YqScancode(0x4C), // Numpad5
    0x0007005E: YqScancode(0x4D), // Numpad6
    0x0007005F: YqScancode(0x47), // Numpad7
    0x00070060: YqScancode(0x48), // Numpad8
    0x00070061: YqScancode(0x49), // Numpad9
    0x00070062: YqScancode(0x52), // Numpad0
    0x00070063: YqScancode(0x53), // NumpadDecimal
    0x00070064: YqScancode(0x56), // IntlBackslash
    0x00070065: YqScancode(0x5D, extended: true), // ContextMenu

    // Modifiers
    0x000700E0: YqScancode(0x1D), // ControlLeft
    0x000700E1: YqScancode(0x2A), // ShiftLeft
    0x000700E2: YqScancode(0x38), // AltLeft
    0x000700E3: YqScancode(0x5B, extended: true), // MetaLeft
    0x000700E4: YqScancode(0x1D, extended: true), // ControlRight
    0x000700E5: YqScancode(0x36), // ShiftRight
    0x000700E6: YqScancode(0x38, extended: true), // AltRight
    0x000700E7: YqScancode(0x5C, extended: true), // MetaRight
  };
}
