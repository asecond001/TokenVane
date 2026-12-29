#!/usr/bin/env bash
# Remove what local macOS release testing leaves behind, without touching the installed app.
#
#   scripts/macos/cleanup-test-artifacts.sh                    # clean up
#   scripts/macos/cleanup-test-artifacts.sh --dry-run          # only print what would happen
#   scripts/macos/cleanup-test-artifacts.sh --keep-build-cache # remove bundle/ outputs only, keeping
#                                                              # compiled universal Rust caches for fast local releases
#
# Removed:
#   - local test builds: target/**/bundle (TokenVane.app, .dmg, updater archives) in every
#     worktree, plus the target/{universal,aarch64,x86_64}-apple-darwin build directories that
#     only the universal test build creates (unregistered from LaunchServices first)
#   - one-off files from local test runs: .tools/*.log, .tools/local.conf.json, .tools/watch-run.sh
#   - empty UserDefaults suites the Swift tests leave behind: ~/Library/Preferences/tokenvane.reset.test.*.plist
#   - downloaded TokenVane_*.dmg / .app.tar.gz in ~/Downloads that are not newer than the
#     installed app (ejected first if mounted, then moved to the Trash, not deleted)
#
# Kept, so everyday use is unaffected:
#   - /Applications/TokenVane.app and everything it owns: ~/Library/Application Support/
#     {com.tokenvane.desktop,TokenVane}, caches, WebKit data, Keychain items, preferences
#   - the open-at-login setting: a LaunchAgent pointing at a test build is repointed to the
#     installed app instead of being deleted
#   - dev caches (target/debug, target/release), the toolchains in .tools, iOS artifacts
#
# If a test build is running it is quit and the installed app is opened in its place. Without an
# installed app the test builds are kept (they may be the only copy in use).
#
# Paths can be overridden for tests: TOKENVANE_HOME, TOKENVANE_INSTALLED_APP, TOKENVANE_REPO_ROOT.
set -euo pipefail

DRY_RUN=0
KEEP_BUILD_CACHE=0
for arg in "$@"; do
  case "$arg" in
    --dry-run|-n) DRY_RUN=1 ;;
    --keep-build-cache) KEEP_BUILD_CACHE=1 ;;
    -h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done

HOME_DIR="${TOKENVANE_HOME:-$HOME}"
INSTALLED_APP="${TOKENVANE_INSTALLED_APP:-/Applications/TokenVane.app}"
EXE_NAME="tokvane-desktop"
LAUNCH_AGENT="$HOME_DIR/Library/LaunchAgents/TokenVane.plist"
LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -n "${TOKENVANE_REPO_ROOT:-}" ]]; then
  MAIN_ROOT="$TOKENVANE_REPO_ROOT"
  WORKTREES=("$MAIN_ROOT")
else
  # The main checkout owns .tools; every worktree may hold its own target/ test build.
  common_dir="$(cd "$SCRIPT_DIR" && git rev-parse --path-format=absolute --git-common-dir)"
  MAIN_ROOT="$(dirname "$common_dir")"
  WORKTREES=()
  while IFS= read -r line; do
    [[ "$line" == worktree\ * ]] && WORKTREES+=("${line#worktree }")
  done < <(git -C "$MAIN_ROOT" worktree list --porcelain)
fi

removed=0
log() { printf '%s\n' "$*"; }
act() { # act <description> <command...>
  local what="$1"; shift
  if (( DRY_RUN )); then log "  would $what"; else log "  $what"; "$@"; fi
  removed=$((removed + 1))
}
human_size() { du -sh "$1" 2>/dev/null | cut -f1 | tr -d ' '; }
unregister() { "$LSREGISTER" -u "$1" >/dev/null 2>&1 || true; } # best effort: it may never have been registered
app_version() { /usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$1/Contents/Info.plist" 2>/dev/null || true; }
version_le() { [[ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | head -n1)" == "$1" ]]; }
trash() { # move into the Trash under a unique name so nothing outside the repo is lost for good
  local src="$1" base dest
  base="$(basename "$src")"
  dest="$HOME_DIR/.Trash/$base"
  [[ -e "$dest" ]] && dest="$HOME_DIR/.Trash/${base%.*} $(date +%H.%M.%S).${base##*.}"
  mkdir -p "$HOME_DIR/.Trash"
  mv "$src" "$dest"
}

installed_ok=0
installed_version=""
if [[ -x "$INSTALLED_APP/Contents/MacOS/$EXE_NAME" ]]; then
  installed_ok=1
  installed_version="$(app_version "$INSTALLED_APP")"
  # Never treat a test build as the installed app (e.g. a symlink into target/).
  real_installed="$(cd "$INSTALLED_APP" && pwd -P)"
  for wt in "${WORKTREES[@]}"; do
    if [[ "$real_installed" == "$wt"/* ]]; then
      echo "Refusing to run: $INSTALLED_APP resolves into $wt" >&2
      exit 1
    fi
  done
fi

(( DRY_RUN )) && log "Dry run, nothing will be changed."
if (( installed_ok )); then
  log "Installed app: $INSTALLED_APP (${installed_version:-unknown version}), kept as is."
else
  log "No installed app at $INSTALLED_APP: test builds will be kept."
fi

# --- 1. Test builds ---------------------------------------------------------------------------
log ""
log "Test builds"
test_apps=()
test_dirs=()
for wt in "${WORKTREES[@]}"; do
  [[ -d "$wt/target" ]] || continue
  if (( KEEP_BUILD_CACHE )); then
    for d in \
      "$wt"/target/universal-apple-darwin/{debug,release}/bundle \
      "$wt"/target/universal-apple-darwin/release/local-release-assets \
      "$wt"/target/{aarch64-apple-darwin,x86_64-apple-darwin,debug,release}/bundle; do
      [[ -d "$d" ]] && test_dirs+=("$d")
    done
  else
    for d in "$wt"/target/{universal-apple-darwin,aarch64-apple-darwin,x86_64-apple-darwin}; do
      [[ -d "$d" ]] && test_dirs+=("$d")
    done
    for d in "$wt"/target/{debug,release}/bundle; do
      [[ -d "$d" ]] && test_dirs+=("$d")
    done
  fi
  while IFS= read -r app; do test_apps+=("$app"); done < <(
    find "$wt/target" -maxdepth 5 -type d -name '*.app' -path '*/bundle/macos/*' 2>/dev/null
  )
done

if (( ${#test_dirs[@]} == 0 )); then
  log "  none"
elif (( ! installed_ok )); then
  for d in "${test_dirs[@]}"; do log "  kept $d"; done
else
  # Quit test builds that are running and bring the installed app up in their place.
  running_pids=()
  for app in ${test_apps[@]+"${test_apps[@]}"}; do
    while IFS= read -r pid; do running_pids+=("$pid"); done < <(pgrep -f "^$app/Contents/MacOS/" || true)
  done
  if (( ${#running_pids[@]} )); then
    act "quit running test build (pid ${running_pids[*]})" kill -TERM "${running_pids[@]}"
    if (( ! DRY_RUN )); then
      for _ in $(seq 1 20); do
        alive=0
        for pid in "${running_pids[@]}"; do kill -0 "$pid" 2>/dev/null && alive=1; done
        (( alive )) || break
        sleep 0.5
      done
      (( alive )) && kill -KILL "${running_pids[@]}" 2>/dev/null || true
    fi
    act "open $INSTALLED_APP" open -g "$INSTALLED_APP"
  fi
  for app in ${test_apps[@]+"${test_apps[@]}"}; do
    [[ -x "$LSREGISTER" ]] && act "unregister $app from LaunchServices" unregister "$app"
  done
  for d in "${test_dirs[@]}"; do
    act "remove $d ($(human_size "$d"))" rm -rf "$d"
  done
fi

# --- 2. Open at login -------------------------------------------------------------------------
log ""
log "Open at login"
if [[ -f "$LAUNCH_AGENT" ]]; then
  target="$(plutil -extract ProgramArguments.0 raw -o - "$LAUNCH_AGENT" 2>/dev/null || true)"
  wanted="$INSTALLED_APP/Contents/MacOS/$EXE_NAME"
  points_into_repo=0
  for wt in "${WORKTREES[@]}"; do [[ "$target" == "$wt"/* ]] && points_into_repo=1; done
  if [[ "$target" == "$wanted" ]]; then
    log "  already starts $INSTALLED_APP"
  elif (( installed_ok )) && { (( points_into_repo )) || [[ ! -e "$target" ]]; }; then
    # Only the file changes: launchd reads it at the next login, so nothing is launched now.
    act "repoint $LAUNCH_AGENT from $target to $wanted" \
      plutil -replace ProgramArguments -json "[\"$wanted\"]" "$LAUNCH_AGENT"
  else
    log "  left as is ($target)"
  fi
else
  log "  not enabled"
fi

# --- 3. One-off files from local test runs ----------------------------------------------------
log ""
log "One-off test files"
before=$removed
for f in "$MAIN_ROOT"/.tools/*.log "$MAIN_ROOT/.tools/local.conf.json" "$MAIN_ROOT/.tools/watch-run.sh"; do
  [[ -f "$f" ]] && act "remove $f" rm -f "$f"
done
shopt -s nullglob
reset_suites=()
# Skip suites touched in the last few minutes: a Swift test run may still be using them.
min_age="${TOKENVANE_PREFS_MIN_AGE_MIN:-10}"
age_filter=()
(( min_age > 0 )) && age_filter=(-mmin "+$min_age")
while IFS= read -r f; do reset_suites+=("$f"); done < <(
  find "$HOME_DIR/Library/Preferences" -maxdepth 1 -name 'tokenvane.reset.test.*.plist' \
    ${age_filter[@]+"${age_filter[@]}"} 2>/dev/null
)
shopt -u nullglob
if (( ${#reset_suites[@]} )); then
  act "remove ${#reset_suites[@]} test preference files ~/Library/Preferences/tokenvane.reset.test.*.plist" \
    rm -f "${reset_suites[@]}"
fi
(( removed == before )) && log "  none"

# --- 4. Downloaded installers -----------------------------------------------------------------
log ""
log "Downloaded installers"
shopt -s nullglob
downloads=("$HOME_DIR"/Downloads/TokenVane_*.dmg "$HOME_DIR"/Downloads/TokenVane_*.app.tar.gz)
shopt -u nullglob
for file in ${downloads[@]+"${downloads[@]}"}; do
  name="$(basename "$file")"
  version="${name#TokenVane_}"; version="${version%%_*}"
  if (( ! installed_ok )) || [[ -z "$installed_version" ]] || ! version_le "$version" "$installed_version"; then
    log "  kept $name (not installed yet)"
    continue
  fi
  if [[ "$file" == *.dmg ]]; then
    real_file="$(cd "$(dirname "$file")" && pwd -P)/$name"
    # Mount points of this image, from `hdiutil info`.
    while IFS= read -r mount; do
      [[ -n "$mount" ]] || continue
      if pgrep -f "^$mount/" >/dev/null 2>&1; then
        log "  kept $name (an app is running from $mount)"
        continue 2
      fi
      act "eject $mount" hdiutil detach -quiet "$mount"
    done < <(hdiutil info | awk -v img="$real_file" '
      /^image-path/ { sub(/^image-path *: */, ""); cur = $0 }
      /^=+$/ { cur = "" }
      cur == img && /\/Volumes\// { sub(/^.*\t/, ""); print }')
  fi
  act "move $name to the Trash" trash "$file"
done
(( ${#downloads[@]} )) || log "  none"

log ""
if (( DRY_RUN )); then
  log "Dry run done: $removed action(s) pending."
else
  log "Done: $removed action(s)."
fi
