#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TOOLCHAIN_JSON="$ROOT_DIR/ci/ios-toolchain.json"
WITH_APPLE_TOOLS=0
WHEELHOUSE_DIR="${WHEELHOUSE_DIR:-$ROOT_DIR/artifacts/ios/wheelhouse}"
SKIP_RUST_TARGETS=0
RUST_TARGETS_OVERRIDE=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --with-apple-tools)
      WITH_APPLE_TOOLS=1
      shift
      ;;
    --wheelhouse-dir)
      WHEELHOUSE_DIR="$2"
      shift 2
      ;;
    --skip-rust-targets)
      SKIP_RUST_TARGETS=1
      shift
      ;;
    --rust-targets)
      RUST_TARGETS_OVERRIDE="$2"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

eval "$(python3 - "$TOOLCHAIN_JSON" <<'PY'
import json, shlex, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
print(f"EXPECTED_DEV_DIR={shlex.quote(data['xcode']['developerDir'])}")
print(f"EXPECTED_XCODE_VER={shlex.quote(data['xcode']['version'])}")
print(f"EXPECTED_SDK={shlex.quote(data['iosSdk'])}")
print(f"XCODEGEN_VER={shlex.quote(data['xcodegen']['version'])}")
print(f"XCODEGEN_URL={shlex.quote(data['xcodegen']['downloadUrl'])}")
print(f"NODE_VER={shlex.quote(data['nodeVersion'])}")
print(f"RUST_TARGET_DEVICE={shlex.quote(data['rust']['targets']['device'])}")
print(f"RUST_TARGET_SIM_INTEL={shlex.quote(data['rust']['targets']['simIntel'])}")
print(f"RUST_TARGET_SIM_ARM64={shlex.quote(data['rust']['targets']['simArm64'])}")
PY
)"

if [[ ! -d "$EXPECTED_DEV_DIR" ]]; then
  echo "Expected Xcode developer directory not found: $EXPECTED_DEV_DIR" >&2
  exit 1
fi
# Scoped to this process: never changes the machine-wide xcode-select choice.
export DEVELOPER_DIR="$EXPECTED_DEV_DIR"

if ! xcodebuild -checkFirstLaunchStatus; then
  echo "Xcode is not ready. Run: sudo xcodebuild -license accept && sudo xcodebuild -runFirstLaunch" >&2
  exit 1
fi
XCODE_VER="$(xcodebuild -version | awk 'NR==1 {print $2}')"
echo "[setup-toolchain] Xcode version: $XCODE_VER (expected $EXPECTED_XCODE_VER)"
SDK_VER="$(xcrun --sdk iphoneos --show-sdk-version)"
if [[ "$XCODE_VER" != "$EXPECTED_XCODE_VER" || "$SDK_VER" != "$EXPECTED_SDK" ]]; then
  echo "Installed Xcode $XCODE_VER / iOS SDK $SDK_VER differs from ci/ios-toolchain.json; update it after re-testing." >&2
  exit 1
fi
echo "[setup-toolchain] iOS SDK version: $SDK_VER (expected $EXPECTED_SDK)"

echo "[setup-toolchain] Node version: $(node -v) (toolchain target $NODE_VER)"

LOCAL_BIN="$ROOT_DIR/.tools/bin"
mkdir -p "$LOCAL_BIN"
export PATH="$LOCAL_BIN:$PATH"

XCODEGEN_OK=0
if command -v xcodegen >/dev/null 2>&1; then
  CURRENT_XG="$(xcodegen version || true)"
  if [[ "$CURRENT_XG" == *"$XCODEGEN_VER"* ]]; then
    XCODEGEN_OK=1
  fi
fi

if [[ "$XCODEGEN_OK" -eq 0 ]]; then
  echo "[setup-toolchain] Installing pinned XcodeGen $XCODEGEN_VER"
  TMP_XG="$(mktemp -d)"
  curl -fsSL "$XCODEGEN_URL" -o "$TMP_XG/xcodegen.zip"
  echo "a2e905fb68446e9bb4008cdfe2e13e3f176d0cbcca828b71770f8e53fca91b73  $TMP_XG/xcodegen.zip" | shasum -a 256 -c -
  unzip -qo "$TMP_XG/xcodegen.zip" -d "$ROOT_DIR/.tools"
  # Not a symlink: XcodeGen looks for its SettingPresets next to the path it was started from.
  rm -f "$LOCAL_BIN/xcodegen"
  printf '#!/bin/sh\nexec "%s/.tools/xcodegen/bin/xcodegen" "$@"\n' "$ROOT_DIR" > "$LOCAL_BIN/xcodegen"
  chmod +x "$LOCAL_BIN/xcodegen"
  rm -rf "$TMP_XG"
fi
xcodegen version

if [[ "$SKIP_RUST_TARGETS" -eq 0 ]]; then
  if [[ -n "$RUST_TARGETS_OVERRIDE" ]]; then
    # Intentional word-splitting so callers can pass space-separated target triples.
    rustup target add $RUST_TARGETS_OVERRIDE
  else
    rustup target add "$RUST_TARGET_DEVICE" "$RUST_TARGET_SIM_INTEL" "$RUST_TARGET_SIM_ARM64"
  fi
fi
cargo --version

if [[ "$WITH_APPLE_TOOLS" -eq 1 ]]; then
  REQ_FILE="$ROOT_DIR/ci/apple-tools-requirements.txt"
  VENV_DIR="$ROOT_DIR/.tools/apple-venv"
  if [[ ! -x "$VENV_DIR/bin/python3" ]]; then
    python3 -m venv "$VENV_DIR"
  fi
  if [[ -f "$WHEELHOUSE_DIR/manifest.json" ]]; then
    echo "[setup-toolchain] Verifying cached Python wheelhouse at $WHEELHOUSE_DIR"
    "$VENV_DIR/bin/python3" "$ROOT_DIR/scripts/ios/apple-wheelhouse.py" verify \
      --requirements "$REQ_FILE" \
      --wheelhouse-dir "$WHEELHOUSE_DIR"
  else
    echo "[setup-toolchain] Building Python wheelhouse into $WHEELHOUSE_DIR"
    "$VENV_DIR/bin/python3" "$ROOT_DIR/scripts/ios/apple-wheelhouse.py" build \
      --requirements "$REQ_FILE" \
      --wheelhouse-dir "$WHEELHOUSE_DIR"
  fi
  "$VENV_DIR/bin/python3" "$ROOT_DIR/scripts/ios/apple-wheelhouse.py" install \
    --requirements "$REQ_FILE" \
    --wheelhouse-dir "$WHEELHOUSE_DIR" \
    --python-exe "$VENV_DIR/bin/python3"
fi
