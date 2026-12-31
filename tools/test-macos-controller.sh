#!/usr/bin/env bash
# Run with bash tools/test-macos-controller.sh on the Mac under test.
# Uses synthetic video. No second computer or host permissions are required.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(uname -s)" != Darwin ]]; then
  echo "Run on a Mac with Xcode 16+, Rust and Flutter installed." >&2
  exit 2
fi
arch="$(uname -m)"
case "$arch" in
  arm64) target=aarch64-apple-darwin ;;
  x86_64) target=x86_64-apple-darwin ;;
  *) echo "Unsupported Mac architecture" >&2; exit 2 ;;
esac
export MACOSX_DEPLOYMENT_TARGET=12.0
export CMAKE_POLICY_VERSION_MINIMUM=3.5
work="$(mktemp -d "${TMPDIR:-/tmp}/yqdesk-mac-controller.XXXXXX")"
trap 'rm -f "$work/decoder-smoke" "$work/rust.log"; rmdir "$work"' EXIT

xcrun --sdk macosx clang -arch "$arch" -fobjc-arc -fblocks \
  scripts/mac_decoder_smoke.m \
  -framework Foundation -framework VideoToolbox -framework CoreMedia \
  -framework CoreVideo -framework CoreFoundation -o "$work/decoder-smoke"
"$work/decoder-smoke"

cargo test --locked -p yq-ffi --target "$target" --lib mac_controller::tests:: \
  -- --color never | tee "$work/rust.log"
grep -Eq '^test result: ok\. [1-9][0-9]* passed;' "$work/rust.log" || {
  echo "No passing mac_controller tests were discovered." >&2
  exit 1
}

(
  cd app_flutter
  flutter pub get
  for control in false true; do
    flutter test --no-pub "--dart-define=YQ_MAC_CONTROL=$control" \
      test/device_overview_test.dart test/mobile_keyboard_test.dart test/device_directory_test.dart
  done
  # Flutter prepares generated files, Swift packages and any required pods.
  # This project has no unconditional Podfile or manual pod install step.
  flutter build macos --debug --config-only --no-pub
  cd macos
  xcrun xcodebuild test -workspace Runner.xcworkspace -scheme Runner \
    -configuration Debug -destination "platform=macOS,arch=$arch" \
    -parallel-testing-enabled NO -only-testing:RunnerTests
)
