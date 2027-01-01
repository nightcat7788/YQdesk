"""Check native GNB compatibility before signing, without launching either tool.

The Mac build extracts and verifies the native architecture with lipo first.
These build markers check compatibility only, not source provenance.
"""
from pathlib import Path
import re
import sys


BANNER = b"GNB version 1.7.0 protocol version 1.7.0"
UTUN_MARKER = b"YQDESK_UTUN_FD_V1\0"
REQUIRED = {
    "gnb": (b"node-detect-worker\0", b"multi-socket\0", b"port-detect\0"),
    "gnb_ctl": (b"GNB Ctl", b"status\0", b"address-secure\0"),
}


def check_pair(directory: Path):
    for name, markers in REQUIRED.items():
        path = directory / name
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"Missing regular executable {name}")
        data = path.read_bytes()
        # Thin little-endian Mach-O 64, MH_EXECUTE (arm64 and x86_64).
        if data[:4] != b"\xcf\xfa\xed\xfe" or data[12:16] != b"\x02\0\0\0":
            raise ValueError(f"{name}: expected a native Mac executable")
        if set(re.findall(rb"GNB version [ -~]+", data)) != {BANNER}:
            raise ValueError(f"{name}: expected {BANNER.decode('ascii')}")
        if not all(marker in data for marker in markers):
            raise ValueError(f"{name}: missing required command-line options")
        if name == "gnb" and UTUN_MARKER not in data:
            raise ValueError("gnb: missing inherited utun support. Rebuild with tools/build_macos_gnb_host.py")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("Usage: check_macos_gnb.py <staged MacOS directory>")
    try:
        check_pair(Path(sys.argv[1]))
    except (OSError, ValueError) as exc:
        sys.exit(str(exc))
    print(f"gnb and gnb_ctl: {BANNER.decode('ascii')} (inherited utun)")
