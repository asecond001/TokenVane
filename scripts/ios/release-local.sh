#!/usr/bin/env bash
# Tests, signs and ships the iOS app from this Mac.
#
#   release-local.sh test      Rust + script checks and the simulator suite
#   release-local.sh build     test, then a signed and verified IPA
#   release-local.sh upload    build, then upload to TestFlight
#   release-local.sh deliver   hand the processed build to the internal testing group
#
# Signing files live outside the repository (default: ~/.tokenvane-signing).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"
SIGNING_DIR="${TOKENVANE_SIGNING_DIR:-$HOME/.tokenvane-signing}"
CANDIDATE="ci/testflight-candidate.json"
ARTIFACTS_DIR="artifacts/ios"
# Outside release-package, which every build replaces: deliver still needs it afterwards.
HANDOFF="$ARTIFACTS_DIR/upload-handoff.json"
ACTION="${1:-}"
unset TT_RELEASE_COMMIT

case "$ACTION" in
  test | build | upload | deliver) ;;
  *)
    sed -n '2,9p' "${BASH_SOURCE[0]}" >&2
    exit 2
    ;;
esac

if [[ -f .tools/env.sh ]]; then
  # shellcheck disable=SC1091
  source .tools/env.sh
fi
DEVELOPER_DIR="$(node -p 'JSON.parse(require("fs").readFileSync("ci/ios-toolchain.json","utf8")).xcode.developerDir')"
export DEVELOPER_DIR
export PATH="$ROOT_DIR/.tools/bin:$ROOT_DIR/.tools/apple-venv/bin:$PATH"

require_signing_files() {
  local missing=0 name
  for name in "$@"; do
    if [[ ! -s "$SIGNING_DIR/$name" ]]; then
      echo "Missing signing file: $SIGNING_DIR/$name" >&2
      missing=1
    fi
  done
  [[ "$missing" -eq 0 ]] || exit 1
}

# What is uploaded must be exactly what is committed. The first call pins the commit; later calls also catch
# edits, regenerated sources or new commits that appeared during the long test and build steps.
require_clean_head() {
  local changes head
  changes="$(git status --porcelain)"
  head="$(git rev-parse HEAD)"
  if [[ -n "$changes" ]]; then
    echo "Working tree differs from the commit; '$ACTION' needs a clean one:" >&2
    echo "$changes" >&2
    exit 1
  fi
  if [[ -n "${TT_RELEASE_COMMIT:-}" && "$TT_RELEASE_COMMIT" != "$head" ]]; then
    echo "HEAD is $head but this release is pinned to $TT_RELEASE_COMMIT." >&2
    exit 1
  fi
  export TT_RELEASE_COMMIT="$head"
}

BUILD_FILES=(tokenvane_distribution.p12 tokenvane_p12_password.txt tokenvane_app.mobileprovision tokenvane_widgets.mobileprovision)
API_FILES=(tokenvane_appstore.p8 apple-api-identifiers.json)

if [[ "$ACTION" == "deliver" ]]; then
  require_signing_files "${API_FILES[@]}"
  # Deliver only what was uploaded from this very commit.
  TT_RELEASE_COMMIT="$(node -e '
    const handoff = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
    if (!handoff.uploadExecuted) throw new Error("The last handoff did not upload anything");
    process.stdout.write(handoff.candidate.sourceCommit);
  ' "$HANDOFF")"
  export TT_RELEASE_COMMIT
  require_clean_head
  exec node scripts/ios/testflight-owner.mjs \
    --mode deliver \
    --candidate "$CANDIDATE" \
    --api-identifiers "$SIGNING_DIR/apple-api-identifiers.json" \
    --private-key-path "$SIGNING_DIR/tokenvane_appstore.p8" \
    --output "$ARTIFACTS_DIR/testflight-deliver.json"
fi

# Fail on missing inputs before spending time on builds.
if [[ "$ACTION" != "test" ]]; then
  require_signing_files "${BUILD_FILES[@]}"
fi
if [[ "$ACTION" == "upload" ]]; then
  require_signing_files "${API_FILES[@]}"
  require_clean_head
fi

bash scripts/ios/setup-toolchain.sh --with-apple-tools --rust-targets "aarch64-apple-ios aarch64-apple-ios-sim"
node scripts/ios/local-check.mjs --online --require-python
bash scripts/ios/build-xcframework.sh --mode native
bash scripts/ios/native-check.sh
[[ "$ACTION" != "test" ]] || exit 0

bash scripts/ios/build-xcframework.sh --mode release
[[ "$ACTION" != "upload" ]] || require_clean_head
bash scripts/ios/archive-ios.sh \
  --p12 "$SIGNING_DIR/tokenvane_distribution.p12" \
  --p12-password-file "$SIGNING_DIR/tokenvane_p12_password.txt" \
  --app-profile "$SIGNING_DIR/tokenvane_app.mobileprovision" \
  --widgets-profile "$SIGNING_DIR/tokenvane_widgets.mobileprovision"
[[ "$ACTION" == "upload" ]] || exit 0
require_clean_head

# altool only finds the key under its AuthKey_<id>.p8 name.
KEYS_DIR="$(mktemp -d)"
trap 'rm -rf "$KEYS_DIR"' EXIT
KEY_ID="$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")).keyId' "$SIGNING_DIR/apple-api-identifiers.json")"
install -m 600 "$SIGNING_DIR/tokenvane_appstore.p8" "$KEYS_DIR/AuthKey_${KEY_ID}.p8"
node scripts/ios/testflight-handoff.mjs \
  --action upload \
  --candidate "$CANDIDATE" \
  --signing-report "$ARTIFACTS_DIR/device-signing.json" \
  --ipa "$ARTIFACTS_DIR/release-package/TokenVane.ipa" \
  --api-identifiers "$SIGNING_DIR/apple-api-identifiers.json" \
  --private-keys-dir "$KEYS_DIR" \
  --output "$HANDOFF"
echo "Uploaded. Apple usually needs a few minutes to process the build; then run: $0 deliver"
