#!/usr/bin/env bash
# macOS desktop release steps. See scripts/macos/README.md.
#
#   scripts/macos/release.sh check             # preflight only: clean tree, pushed, versions agree, tag free
#   scripts/macos/release.sh test-build        # local universal test build to try before releasing
#   scripts/macos/release.sh publish [--yes] [--no-cleanup]
#                                              # tag v<version>, push it, follow the Release Desktop run,
#                                              # verify the macOS assets, then clean up test leftovers
#   scripts/macos/release.sh verify [version]  # check a published release's macOS assets and latest.json
#   scripts/macos/release.sh cleanup [--dry-run]
#
# publish can be re-run: if the tag is already on GitHub at HEAD it skips straight to following the run.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
MAIN_ROOT="$(dirname "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)")"
WORKFLOW="release-desktop.yml"
TAURI_CONF="$ROOT/apps/desktop/src-tauri/tauri.conf.json"

die() { echo "error: $*" >&2; exit 1; }
step() { printf '\n==> %s\n' "$*"; }

manifest_version() { plutil -extract version raw -o - "$TAURI_CONF"; }
json_get() { plutil -extract "$1" raw -o - - 2>/dev/null || true; } # JSON on stdin, no jq needed

use_local_toolchain() {
  # The repo-local toolchain (node, pnpm, cargo) lives in the main checkout's .tools.
  if ! command -v cargo >/dev/null || ! command -v node >/dev/null; then
    [[ -f "$MAIN_ROOT/.tools/env.sh" ]] && . "$MAIN_ROOT/.tools/env.sh"
  fi
  command -v node >/dev/null || die "node not found (install it or provide $MAIN_ROOT/.tools/env.sh)"
}

require_gh() {
  command -v gh >/dev/null || die "GitHub CLI (gh) is required: brew install gh && gh auth login"
  gh auth status >/dev/null 2>&1 || die "gh is not logged in: gh auth login"
}

# --- check ------------------------------------------------------------------------------------
cmd_check() {
  local version tag head remote_tag
  version="$(manifest_version)"; tag="v$version"
  step "Preflight for $tag"
  cd "$ROOT"

  use_local_toolchain
  node scripts/bump-version.mjs --check

  [[ -z "$(git status --porcelain)" ]] || die "working tree has uncommitted changes"
  git fetch --quiet origin main --tags
  head="$(git rev-parse HEAD)"
  git merge-base --is-ancestor "$head" origin/main \
    || die "HEAD $head is not on origin/main: merge and push it first"

  remote_tag="$(git ls-remote --tags origin "refs/tags/$tag" | cut -f1)"
  if [[ -n "$remote_tag" && "$remote_tag" != "$head" ]]; then
    die "$tag already exists on GitHub at ${remote_tag:0:7}: bump the version (pnpm version:bump X.Y.Z)"
  fi
  if git rev-parse -q --verify "refs/tags/$tag" >/dev/null && [[ "$(git rev-list -n1 "$tag")" != "$head" ]]; then
    die "local tag $tag points elsewhere: git tag -d $tag"
  fi
  echo "OK: $tag at ${head:0:7}${remote_tag:+ (tag already pushed)}"
}

# --- test-build -------------------------------------------------------------------------------
cmd_test_build() {
  step "Local universal test build"
  cd "$ROOT"
  use_local_toolchain
  command -v rustup >/dev/null && rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  pnpm install --frozen-lockfile
  # No updater archives: they need the release signing key, which only CI has.
  pnpm --filter desktop tauri build --target universal-apple-darwin \
    --config '{"bundle":{"createUpdaterArtifacts":false}}'
  local bundle="$ROOT/target/universal-apple-darwin/release/bundle"
  echo
  echo "Test build ready (removed again by the post-release cleanup):"
  echo "  open \"$bundle/macos/TokenVane.app\""
  ls "$bundle"/dmg/*.dmg 2>/dev/null | sed 's/^/  /'
  echo "It shares data and settings with /Applications/TokenVane.app (same bundle id)."
  echo "Enabling 'open at login' in the test build points login at it; the cleanup repoints it."
}

# --- verify -----------------------------------------------------------------------------------
cmd_verify() {
  local version="${1:-$(manifest_version)}" tag assets manifest missing=0
  tag="v$version"
  require_gh
  step "Verify $tag on GitHub"
  cd "$ROOT"
  gh release view "$tag" --json isDraft,isPrerelease --jq 'if .isDraft then error("release is a draft") else empty end' \
    || die "release $tag not found or still a draft"
  assets="$(gh release view "$tag" --json assets --jq '.assets[].name')"
  for name in "TokenVane_${version}_universal.dmg" \
              "TokenVane_${version}_universal.app.tar.gz" \
              "TokenVane_${version}_universal.app.tar.gz.sig" \
              "latest.json"; do
    if grep -qxF "$name" <<<"$assets"; then echo "  ok  $name"; else echo "  MISSING  $name"; missing=1; fi
  done
  manifest="$(gh release download "$tag" -p latest.json -O - 2>/dev/null || true)"
  [[ "$(json_get version <<<"$manifest")" == "$version" ]] \
    || { echo "  MISSING  latest.json version $version"; missing=1; }
  for platform in darwin-aarch64 darwin-x86_64; do
    if [[ -n "$(json_get "platforms.$platform.signature" <<<"$manifest")" ]]; then
      echo "  ok  latest.json $platform"
    else
      echo "  MISSING  latest.json $platform"; missing=1
    fi
  done
  (( ! missing )) || die "release $tag is incomplete for macOS"
  echo "Release $tag is complete for macOS: https://github.com/asecond001/TokenVane/releases/tag/$tag"
}

# --- publish ----------------------------------------------------------------------------------
cmd_publish() {
  local yes=0 cleanup=1 version tag head run_id=""
  for arg in "$@"; do
    case "$arg" in
      --yes|-y) yes=1 ;;
      --no-cleanup) cleanup=0 ;;
      *) die "unknown option: $arg" ;;
    esac
  done
  require_gh
  cmd_check
  version="$(manifest_version)"; tag="v$version"; head="$(git -C "$ROOT" rev-parse HEAD)"
  cd "$ROOT"

  if [[ -z "$(git ls-remote --tags origin "refs/tags/$tag")" ]]; then
    if (( ! yes )); then
      read -r -p "Push tag $tag at ${head:0:7} and publish the release? [y/N] " answer
      [[ "$answer" == [yY]* ]] || die "cancelled"
    fi
    step "Push $tag"
    git rev-parse -q --verify "refs/tags/$tag" >/dev/null || git tag "$tag" "$head"
    git push origin "refs/tags/$tag"
  fi

  step "Follow the $WORKFLOW run for $tag"
  for _ in $(seq 1 30); do
    run_id="$(gh run list --workflow "$WORKFLOW" --branch "$tag" --event push --limit 5 \
      --json databaseId,headSha --jq "map(select(.headSha == \"$head\"))[0].databaseId // empty")"
    [[ -n "$run_id" ]] && break
    sleep 10
  done
  [[ -n "$run_id" ]] || die "no $WORKFLOW run started for $tag: check https://github.com/asecond001/TokenVane/actions"
  echo "Run: https://github.com/asecond001/TokenVane/actions/runs/$run_id"
  echo "Waiting for CI, Windows and macOS jobs (usually 20-30 minutes)..."
  if ! gh run watch "$run_id" --exit-status --interval 30 >/dev/null; then
    gh run view "$run_id" --log-failed | tail -n 60 || true
    die "release run failed; test builds were kept. Fix, then re-run with a new version or 'gh run rerun $run_id --failed'"
  fi
  echo "Run succeeded."

  cmd_verify "$version"

  if (( cleanup )); then
    step "Clean up local test leftovers"
    "$SCRIPT_DIR/cleanup-test-artifacts.sh"
  fi
  echo
  echo "Done. Installed copies update through the in-app updater."
}

sub="${1:-}"; shift || true
case "$sub" in
  check) cmd_check ;;
  test-build) cmd_test_build ;;
  publish) cmd_publish "$@" ;;
  verify) cmd_verify "$@" ;;
  cleanup) "$SCRIPT_DIR/cleanup-test-artifacts.sh" "$@" ;;
  -h|--help|help|"") sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//' ;;
  *) die "unknown command: $sub (try --help)" ;;
esac
