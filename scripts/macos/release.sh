#!/usr/bin/env bash
# macOS desktop release steps. See scripts/macos/README.md.
#
#   scripts/macos/release.sh check             # preflight only: clean tree, pushed, versions agree, tag free
#   scripts/macos/release.sh signing-check     # check ~/.tokenvane-signing files for local signed builds
#   scripts/macos/release.sh test-build        # local unsigned universal test build to try before releasing
#   scripts/macos/release.sh local-build [--skip-checks] [--allow-unnotarized] [--out <dir>]
#                                              # run macOS checks and build a signed/notarized universal release locally
#   scripts/macos/release.sh publish [--local | --cloud] [--macos-runner <label>] [--yes] [--no-cleanup] [--skip-checks] [--allow-unnotarized]
#                                              # default: --local when ~/.tokenvane-signing has desktop signing files,
#                                              # otherwise --cloud (single-runner GitHub Actions fallback)
#   scripts/macos/release.sh verify [version]  # check a published release's Windows + macOS assets and latest.json
#   scripts/macos/release.sh cleanup [--dry-run] [--keep-build-cache]
#
# publish can be re-run safely: local mode reuses an in-progress cloud Windows run or already-staged
# Windows draft assets for the same commit; cloud mode follows an already-pushed tag.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
MAIN_ROOT="$(dirname "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)")"
WORKFLOW="release-desktop.yml"
REPO="asecond001/TokenVane"
TAURI_CONF="$ROOT/apps/desktop/src-tauri/tauri.conf.json"
SIGNING_DIR="${TOKENVANE_SIGNING_DIR:-$HOME/.tokenvane-signing}"
RELEASE_NOTES="TokenVane desktop release: signed Windows installers, a universal macOS app (Apple Silicon and Intel) and the latest.json updater manifest."

die() { echo "error: $*" >&2; exit 1; }
step() { printf '\n==> %s\n' "$*"; }

CLEANUP_TMP_DIRS=()
cleanup_tmp_dirs() {
  local d
  for d in ${CLEANUP_TMP_DIRS[@]+"${CLEANUP_TMP_DIRS[@]}"}; do
    [[ -n "$d" ]] && rm -rf "$d"
  done
}
trap cleanup_tmp_dirs EXIT

make_temp_dir() {
  local dir
  dir="$(mktemp -d "${TMPDIR:-/tmp}/$1.XXXXXX")"
  CLEANUP_TMP_DIRS+=("$dir")
  printf '%s\n' "$dir"
}

iso_now_minus_30s() {
  node -e 'console.log(new Date(Date.now() - 30_000).toISOString().replace(/\.\d+Z$/, "Z"))'
}

manifest_version() { plutil -extract version raw -o - "$TAURI_CONF"; }
json_get() { plutil -extract "$1" raw -o - - 2>/dev/null || true; } # JSON on stdin, no jq needed
trim_file() { tr -d '\r\n' < "$1"; }

use_local_toolchain() {
  # The repo-local toolchain (node, pnpm, cargo) lives in the main checkout's .tools.
  if ! command -v cargo >/dev/null || ! command -v node >/dev/null || ! command -v pnpm >/dev/null; then
    [[ -f "$MAIN_ROOT/.tools/env.sh" ]] && . "$MAIN_ROOT/.tools/env.sh"
  fi
  command -v node >/dev/null || die "node not found (install it or provide $MAIN_ROOT/.tools/env.sh)"
  command -v pnpm >/dev/null || die "pnpm not found (install it or provide $MAIN_ROOT/.tools/env.sh)"
  command -v cargo >/dev/null || die "cargo not found (install it or provide $MAIN_ROOT/.tools/env.sh)"
}

require_gh() {
  command -v gh >/dev/null || die "GitHub CLI (gh) is required: brew install gh && gh auth login"
  gh auth status >/dev/null 2>&1 || die "gh is not logged in: gh auth login"
}

notary_key_file() {
  if [[ -s "$SIGNING_DIR/tokenvane_notary.p8" ]]; then
    printf '%s\n' "$SIGNING_DIR/tokenvane_notary.p8"
  elif [[ -s "$SIGNING_DIR/tokenvane_appstore.p8" ]]; then
    printf '%s\n' "$SIGNING_DIR/tokenvane_appstore.p8"
  fi
}

# Print missing signing files (one per line). Returns 0 when ready for local release.
missing_signing_files() {
  local allow_unnotarized="${1:-0}" missing=0
  for name in tokenvane_developer_id.p12 tokenvane_developer_id_password.txt tauri_signing.key; do
    if [[ ! -s "$SIGNING_DIR/$name" ]]; then
      echo "$SIGNING_DIR/$name"
      missing=1
    fi
  done
  if (( ! allow_unnotarized )); then
    if [[ ! -s "$SIGNING_DIR/apple-api-identifiers.json" ]]; then
      echo "$SIGNING_DIR/apple-api-identifiers.json"
      missing=1
    fi
    if [[ -z "$(notary_key_file)" ]]; then
      echo "$SIGNING_DIR/tokenvane_appstore.p8 (or tokenvane_notary.p8)"
      missing=1
    fi
  fi
  return "$missing"
}

# --- signing-check ----------------------------------------------------------------------------
cmd_signing_check() {
  local allow_unnotarized=0
  for arg in "$@"; do
    case "$arg" in
      --allow-unnotarized) allow_unnotarized=1 ;;
      *) die "unknown option: $arg" ;;
    esac
  done
  use_local_toolchain
  step "Local macOS signing files ($SIGNING_DIR)"
  local ok=1
  for pair in \
    "tokenvane_developer_id.p12:Developer ID Application .p12 (same certificate as GitHub secret APPLE_CERTIFICATE)" \
    "tokenvane_developer_id_password.txt:Password for tokenvane_developer_id.p12 (same as APPLE_CERTIFICATE_PASSWORD)" \
    "tauri_signing.key:Tauri updater private key (same as TAURI_SIGNING_PRIVATE_KEY)"; do
    local name="${pair%%:*}" desc="${pair#*:}"
    if [[ -s "$SIGNING_DIR/$name" ]]; then
      echo "  ok       $name"
    else
      echo "  MISSING  $name  — $desc"
      ok=0
    fi
  done
  if [[ -s "$SIGNING_DIR/tauri_signing_password.txt" ]]; then
    echo "  ok       tauri_signing_password.txt (optional)"
  else
    echo "  info     tauri_signing_password.txt not set (optional; leave absent if key has no password)"
  fi

  local notary_p8
  notary_p8="$(notary_key_file || true)"
  if [[ -s "$SIGNING_DIR/apple-api-identifiers.json" ]] && [[ -n "$notary_p8" ]]; then
    if node -e '
      const d = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
      if (!String(d.keyId || "").trim() || !String(d.issuerId || "").trim()) process.exit(1);
    ' "$SIGNING_DIR/apple-api-identifiers.json" 2>/dev/null; then
      echo "  ok       apple-api-identifiers.json + $(basename "$notary_p8") (notarization)"
    else
      echo "  INVALID  apple-api-identifiers.json (missing keyId or issuerId)"
      ok=0
    fi
  elif (( allow_unnotarized )); then
    echo "  warn     notarization files missing (--allow-unnotarized set)"
  else
    echo "  MISSING  apple-api-identifiers.json and/or tokenvane_appstore.p8 (or tokenvane_notary.p8) — for Apple notarization"
    ok=0
  fi

  (( ok )) || die "local macOS signing setup is incomplete (see scripts/macos/README.md)"
  echo "OK: ready for local signed macOS release builds."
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
  # No updater archives: they need the release signing key, which only CI or ~/.tokenvane-signing has.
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

main_ci_passed_for_sha() {
  local sha="$1" count=0
  count="$(gh api "repos/$REPO/actions/workflows/ci.yml/runs?head_sha=$sha&branch=main&event=push&status=success" --jq '.total_count' 2>/dev/null || echo 0)"
  [[ "${count:-0}" -gt 0 ]]
}

# Build, sign, notarize and verify the universal macOS release locally, copying the 3 release files
# into $out_dir.
build_local_signed_macos() {
  local version="$1" out_dir="$2" skip_checks="${3:-0}" allow_unnotarized="${4:-0}"
  local tmp_keys="" notary_p8="" notarizing=0

  cd "$ROOT"
  use_local_toolchain
  local signing_flags=()
  (( allow_unnotarized )) && signing_flags+=(--allow-unnotarized)
  cmd_signing_check ${signing_flags[@]+"${signing_flags[@]}"}

  if (( ! skip_checks )); then
    step "Run macOS Rust checks locally"
    cargo test --workspace
    cargo clippy --workspace --all-targets -- -D warnings
  else
    echo "Skipping local macOS Rust checks."
  fi

  step "Build, sign and notarize universal macOS bundle (v$version)"
  command -v rustup >/dev/null && rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  pnpm install --frozen-lockfile

  tmp_keys="$(make_temp_dir tokenvane-mac-sign)"

  local apple_cert apple_cert_pass tauri_key tauri_key_pass
  apple_cert="$(base64 < "$SIGNING_DIR/tokenvane_developer_id.p12" | tr -d '[:space:]')"
  apple_cert_pass="$(trim_file "$SIGNING_DIR/tokenvane_developer_id_password.txt")"
  tauri_key="$(cat "$SIGNING_DIR/tauri_signing.key")"
  tauri_key_pass=""
  if [[ -s "$SIGNING_DIR/tauri_signing_password.txt" ]]; then
    tauri_key_pass="$(trim_file "$SIGNING_DIR/tauri_signing_password.txt")"
  fi

  local notary_env=()
  notary_p8="$(notary_key_file || true)"
  if [[ -s "$SIGNING_DIR/apple-api-identifiers.json" && -n "$notary_p8" ]]; then
    local api_key_id api_issuer key_path
    api_key_id="$(node -p 'String(JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")).keyId).trim()' "$SIGNING_DIR/apple-api-identifiers.json")"
    api_issuer="$(node -p 'String(JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")).issuerId).trim()' "$SIGNING_DIR/apple-api-identifiers.json")"
    key_path="$tmp_keys/AuthKey_${api_key_id}.p8"
    install -m 600 "$notary_p8" "$key_path"
    notary_env=(
      "APPLE_API_KEY=$api_key_id"
      "APPLE_API_ISSUER=$api_issuer"
      "APPLE_API_KEY_PATH=$key_path"
    )
    notarizing=1
  fi

  env \
    "APPLE_SIGNING_IDENTITY=${APPLE_SIGNING_IDENTITY:-Developer ID Application}" \
    "APPLE_CERTIFICATE=$apple_cert" \
    "APPLE_CERTIFICATE_PASSWORD=$apple_cert_pass" \
    "TAURI_SIGNING_PRIVATE_KEY=$tauri_key" \
    "TAURI_SIGNING_PRIVATE_KEY_PASSWORD=$tauri_key_pass" \
    ${notary_env[@]+"${notary_env[@]}"} \
    pnpm --filter desktop tauri build --ci --target universal-apple-darwin --config src-tauri/tauri.ci.conf.json

  local bundle="$ROOT/target/universal-apple-darwin/release/bundle"
  local app_path="$bundle/macos/TokenVane.app"
  local dmg_path="$bundle/dmg/TokenVane_${version}_universal.dmg"
  [[ -d "$app_path" ]] || die "missing built app bundle: $app_path"
  [[ -f "$dmg_path" ]] || dmg_path="$(ls "$bundle"/dmg/*.dmg 2>/dev/null | head -n1 || true)"
  [[ -f "$dmg_path" ]] || die "missing built DMG under $bundle/dmg"
  [[ -s "$bundle/macos/TokenVane.app.tar.gz" ]] || die "missing updater archive: $bundle/macos/TokenVane.app.tar.gz"
  [[ -s "$bundle/macos/TokenVane.app.tar.gz.sig" ]] || die "missing updater signature: $bundle/macos/TokenVane.app.tar.gz.sig"

  step "Verify Developer ID signature and notarization"
  codesign --verify --deep --strict "$app_path"
  local sign_info
  sign_info="$(codesign -dvv "$app_path" 2>&1)"
  grep -q "Authority=Developer ID Application" <<<"$sign_info" \
    || die "built app is not signed with Developer ID Application"
  echo "  ok  Developer ID signature verified"
  if (( notarizing )); then
    xcrun stapler validate "$app_path" >/dev/null
    echo "  ok  notarization ticket stapled to TokenVane.app"
  fi

  mkdir -p "$out_dir"
  local archive="$out_dir/TokenVane_${version}_universal.app.tar.gz"
  cp "$dmg_path" "$out_dir/TokenVane_${version}_universal.dmg"
  cp "$bundle/macos/TokenVane.app.tar.gz" "$archive"
  cp "$bundle/macos/TokenVane.app.tar.gz.sig" "$archive.sig"
  echo "  ok  staged macOS release files in $out_dir"
}

# --- local-build ------------------------------------------------------------------------------
cmd_local_build() {
  local skip_checks=0 allow_unnotarized=0 out_dir="" version
  while (( $# > 0 )); do
    case "$1" in
      --skip-checks) skip_checks=1; shift ;;
      --allow-unnotarized) allow_unnotarized=1; shift ;;
      --out)
        (( $# >= 2 )) || die "--out requires a directory"
        out_dir="$2"; shift 2
        ;;
      *) die "unknown option: $1" ;;
    esac
  done
  version="$(manifest_version)"
  out_dir="${out_dir:-$ROOT/target/universal-apple-darwin/release/local-release-assets}"
  rm -rf "$out_dir"
  build_local_signed_macos "$version" "$out_dir" "$skip_checks" "$allow_unnotarized"
  ls -lh "$out_dir"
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
  for name in \
    "TokenVane_${version}_x64_en-US.msi" \
    "TokenVane_${version}_x64_en-US.msi.sig" \
    "TokenVane_${version}_x64-setup.exe" \
    "TokenVane_${version}_x64-setup.exe.sig" \
    "TokenVane_${version}_universal.dmg" \
    "TokenVane_${version}_universal.app.tar.gz" \
    "TokenVane_${version}_universal.app.tar.gz.sig" \
    "latest.json"; do
    if grep -qxF "$name" <<<"$assets"; then echo "  ok  $name"; else echo "  MISSING  $name"; missing=1; fi
  done
  manifest="$(gh release download "$tag" -p latest.json -O - 2>/dev/null || true)"
  [[ "$(json_get version <<<"$manifest")" == "$version" ]] \
    || { echo "  MISSING  latest.json version $version"; missing=1; }
  for platform in windows-x86_64 windows-x86_64-nsis darwin-aarch64 darwin-x86_64; do
    if [[ -n "$(json_get "platforms.$platform.signature" <<<"$manifest")" ]]; then
      echo "  ok  latest.json $platform"
    else
      echo "  MISSING  latest.json $platform"; missing=1
    fi
  done
  (( ! missing )) || die "release $tag is incomplete"
  echo "Release $tag is complete: https://github.com/$REPO/releases/tag/$tag"
}

draft_has_windows_assets() {
  local tag="$1" version="$2" expected_sha="$3" info is_draft target assets
  info="$(gh release view "$tag" --json isDraft,targetCommitish,assets 2>/dev/null || true)"
  [[ -n "$info" ]] || return 1
  is_draft="$(node -e 'const d = JSON.parse(require("fs").readFileSync(0,"utf8")); console.log(d.isDraft ? "true" : "false");' <<<"$info")"
  target="$(node -e 'const d = JSON.parse(require("fs").readFileSync(0,"utf8")); console.log(d.targetCommitish || "");' <<<"$info")"
  [[ "$is_draft" == "true" && "$target" == "$expected_sha" ]] || return 1
  assets="$(node -e 'const d = JSON.parse(require("fs").readFileSync(0,"utf8")); for (const a of d.assets || []) console.log(a.name);' <<<"$info")"
  for name in \
    "TokenVane_${version}_x64_en-US.msi" \
    "TokenVane_${version}_x64_en-US.msi.sig" \
    "TokenVane_${version}_x64-setup.exe" \
    "TokenVane_${version}_x64-setup.exe.sig"; do
    grep -qxF "$name" <<<"$assets" || return 1
  done
  return 0
}

find_workflow_dispatch_run() {
  local sha="$1" min_created="$2" only_active="${3:-0}" filter
  filter=".headSha == \"$sha\" and .createdAt >= \"$min_created\""
  if (( only_active )); then
    filter="$filter and (.status == \"queued\" or .status == \"in_progress\")"
  fi
  gh run list --workflow "$WORKFLOW" --branch main --event workflow_dispatch --limit 10 \
    --json databaseId,headSha,status,createdAt \
    --jq "map(select($filter))[0].databaseId // empty"
}

publish_local() {
  local yes="$1" cleanup="$2" skip_checks="$3" allow_unnotarized="$4"
  local version tag head origin_main run_id="" need_windows=1 work_dir="" staging_dir=""

  version="$(manifest_version)"; tag="v$version"; head="$(git -C "$ROOT" rev-parse HEAD)"
  origin_main="$(git -C "$ROOT" rev-parse origin/main)"
  [[ "$head" == "$origin_main" ]] \
    || die "local mode requires HEAD (${head:0:7}) to match origin/main (${origin_main:0:7}) so GitHub Actions builds the exact same Windows commit; push/pull main or use --cloud"

  local signing_flags=()
  (( allow_unnotarized )) && signing_flags+=(--allow-unnotarized)
  cmd_signing_check ${signing_flags[@]+"${signing_flags[@]}"}

  # Already published publicly? Just verify and clean up.
  if gh api "repos/$REPO/releases/tags/$tag" --jq '.draft' 2>/dev/null | grep -qx "false"; then
    echo "Release $tag is already published; running verification."
    cmd_verify "$version"
    return 0
  fi

  if (( ! yes )); then
    read -r -p "Release $tag at ${head:0:7} (Windows on GitHub Actions + macOS locally on this Mac)? [y/N] " answer
    [[ "$answer" == [yY]* ]] || die "cancelled"
  fi

  if draft_has_windows_assets "$tag" "$version" "$head"; then
    echo "Draft release $tag already has Windows assets for ${head:0:7}; reusing them."
    need_windows=0
  else
    run_id="$(find_workflow_dispatch_run "$head" "1970-01-01T00:00:00Z" 1 || true)"
    if [[ -n "$run_id" ]]; then
      echo "Attaching to in-progress Release Desktop run: https://github.com/$REPO/actions/runs/$run_id"
    else
      step "Dispatch Windows build & verify on GitHub Actions (macos-build=local)"
      local dispatch_ts
      dispatch_ts="$(iso_now_minus_30s)"
      gh workflow run "$WORKFLOW" --ref main -f "tag=$tag" -f macos-build=local
      for _ in $(seq 1 30); do
        run_id="$(find_workflow_dispatch_run "$head" "$dispatch_ts" 0 || true)"
        [[ -n "$run_id" ]] && break
        sleep 5
      done
      [[ -n "$run_id" ]] || die "no $WORKFLOW dispatch run appeared for $tag: check https://github.com/$REPO/actions"
      echo "Cloud Windows run: https://github.com/$REPO/actions/runs/$run_id"
    fi
  fi

  local effective_skip_checks="$skip_checks"
  if (( ! effective_skip_checks )) && main_ci_passed_for_sha "$head"; then
    echo "CI already passed on main for ${head:0:7}; skipping duplicate local Rust checks."
    effective_skip_checks=1
  fi

  work_dir="$(make_temp_dir tokenvane-local-release)"
  staging_dir="$work_dir/assets"

  # Build macOS locally while GitHub Actions builds Windows in parallel.
  build_local_signed_macos "$version" "$staging_dir" "$effective_skip_checks" "$allow_unnotarized"

  if (( need_windows )); then
    step "Wait for GitHub Actions Windows build and verification"
    echo "Watching https://github.com/$REPO/actions/runs/$run_id ..."
    if ! gh run watch "$run_id" --exit-status --interval 15 >/dev/null; then
      gh run view "$run_id" --log-failed | tail -n 60 || true
      die "cloud Windows run failed; nothing was published. Fix or re-run once resolved."
    fi
    echo "Cloud Windows run succeeded."
  fi

  # Guard against accidental edits or checkouts while building.
  [[ -z "$(git -C "$ROOT" status --porcelain)" ]] || die "working tree became dirty during release build"
  [[ "$(git -C "$ROOT" rev-parse HEAD)" == "$head" ]] || die "HEAD moved during release build"
  draft_has_windows_assets "$tag" "$version" "$head" \
    || die "draft release $tag does not contain all expected Windows assets for ${head:0:7}"

  step "Upload macOS assets, generate latest.json and publish $tag"
  gh release upload "$tag" \
    "$staging_dir/TokenVane_${version}_universal.dmg" \
    "$staging_dir/TokenVane_${version}_universal.app.tar.gz" \
    "$staging_dir/TokenVane_${version}_universal.app.tar.gz.sig" \
    --clobber
  gh release download "$tag" \
    -p "TokenVane_${version}_x64_en-US.msi.sig" \
    -p "TokenVane_${version}_x64-setup.exe.sig" \
    -D "$staging_dir" --clobber
  gh release view "$tag" --json assets > "$work_dir/assets.json"
  node "$ROOT/scripts/release/updater-manifest.mjs" \
    --version "$version" \
    --notes "$RELEASE_NOTES" \
    --files "$staging_dir" \
    --assets "$work_dir/assets.json" \
    --out "$work_dir/latest.json"
  gh release upload "$tag" "$work_dir/latest.json" --clobber
  gh release edit "$tag" --draft=false --latest

  cmd_verify "$version"

  if (( cleanup )); then
    step "Clean up local release bundles (keeping Rust build cache for fast next release)"
    "$SCRIPT_DIR/cleanup-test-artifacts.sh" --keep-build-cache
  fi
  echo
  echo "Done (local macOS + cloud Windows). Installed copies update through the in-app updater."
}

publish_cloud() {
  local yes="$1" cleanup="$2" macos_runner="$3"
  local version tag head run_id=""
  version="$(manifest_version)"; tag="v$version"; head="$(git -C "$ROOT" rev-parse HEAD)"
  cd "$ROOT"

  if [[ -n "$macos_runner" ]]; then
    local origin_main
    origin_main="$(git -C "$ROOT" rev-parse origin/main)"
    [[ "$head" == "$origin_main" ]] \
      || die "--macos-runner uses workflow_dispatch on main, so HEAD must match origin/main"
    if (( ! yes )); then
      read -r -p "Dispatch cloud release $tag at ${head:0:7} on $macos_runner? [y/N] " answer
      [[ "$answer" == [yY]* ]] || die "cancelled"
    fi
    step "Dispatch $WORKFLOW for $tag (macos-runner=$macos_runner)"
    local dispatch_ts
    dispatch_ts="$(iso_now_minus_30s)"
    gh workflow run "$WORKFLOW" --ref main -f "tag=$tag" -f macos-build=cloud -f "macos-runner=$macos_runner"
    for _ in $(seq 1 30); do
      run_id="$(find_workflow_dispatch_run "$head" "$dispatch_ts" 0 || true)"
      [[ -n "$run_id" ]] && break
      sleep 5
    done
  else
    if [[ -z "$(git ls-remote --tags origin "refs/tags/$tag")" ]]; then
      if (( ! yes )); then
        read -r -p "Push tag $tag at ${head:0:7} and publish via GitHub Actions (cloud)? [y/N] " answer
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
  fi

  [[ -n "$run_id" ]] || die "no $WORKFLOW run started for $tag: check https://github.com/$REPO/actions"
  echo "Run: https://github.com/$REPO/actions/runs/$run_id"
  echo "Waiting for CI, Windows and macOS builds, then publishing..."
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

# --- publish ----------------------------------------------------------------------------------
cmd_publish() {
  local mode="auto" yes=0 cleanup=1 skip_checks=0 allow_unnotarized=0 macos_runner=""
  while (( $# > 0 )); do
    case "$1" in
      --local) mode="local"; shift ;;
      --cloud) mode="cloud"; shift ;;
      --yes|-y) yes=1; shift ;;
      --no-cleanup) cleanup=0; shift ;;
      --skip-checks) skip_checks=1; shift ;;
      --allow-unnotarized) allow_unnotarized=1; shift ;;
      --macos-runner)
        (( $# >= 2 )) || die "--macos-runner requires a runner label (e.g. macos-15, macos-latest, macos-15-intel)"
        macos_runner="$2"; shift 2
        ;;
      *) die "unknown option: $1" ;;
    esac
  done
  if [[ "$mode" == "local" && -n "$macos_runner" ]]; then
    die "--macos-runner only applies to --cloud mode"
  fi
  if [[ -n "$macos_runner" && "$mode" == "auto" ]]; then
    mode="cloud"
  fi

  require_gh
  cmd_check

  if [[ "$mode" == "auto" ]]; then
    if missing_signing_files "$allow_unnotarized" >/dev/null; then
      echo "Mode: local macOS build + cloud Windows build (0s macOS queue; use --cloud to force GitHub macOS)."
      mode="local"
    else
      echo "Mode: cloud fallback (local signing files not yet set up in $SIGNING_DIR; run 'pnpm mac:signing-check' to enable 0-queue local macOS builds)."
      mode="cloud"
    fi
  fi

  if [[ "$mode" == "local" ]]; then
    publish_local "$yes" "$cleanup" "$skip_checks" "$allow_unnotarized"
  else
    publish_cloud "$yes" "$cleanup" "$macos_runner"
  fi
}

sub="${1:-}"; shift || true
case "$sub" in
  check) cmd_check ;;
  signing-check) cmd_signing_check "$@" ;;
  test-build) cmd_test_build ;;
  local-build) cmd_local_build "$@" ;;
  publish) cmd_publish "$@" ;;
  verify) cmd_verify "$@" ;;
  cleanup) "$SCRIPT_DIR/cleanup-test-artifacts.sh" "$@" ;;
  -h|--help|help|"") sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//' ;;
  *) die "unknown command: $sub (try --help)" ;;
esac
