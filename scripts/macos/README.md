# macOS desktop release

macOS ships in the same GitHub release as Windows: pushing a `v*` tag runs
`.github/workflows/release-desktop.yml` (CI gate → Windows → universal macOS app + `latest.json`).
`scripts/macos/release.sh` wraps the local side of it.

## Steps

1. **Bump the version** (all manifests at once), commit and push to `main`:

   ```sh
   pnpm version:bump 0.5.15
   git commit -am "chore: release v0.5.15" && git push origin main
   ```

2. **Optional local test build** (universal `.app` + `.dmg`, no updater archives):

   ```sh
   pnpm mac:test-build
   open target/universal-apple-darwin/release/bundle/macos/TokenVane.app
   ```

   The test build has the same bundle id as the installed app, so it shares its data and settings.

3. **Publish**: preflight → push tag → follow the run → verify macOS assets → clean up:

   ```sh
   pnpm mac:release            # asks before pushing the tag; add -- --yes to skip the prompt
   ```

   - Preflight fails if the tree is dirty, HEAD is not on `origin/main`, manifest versions disagree
     or the tag already exists on GitHub at another commit.
   - It can be re-run: with the tag already pushed at HEAD it just follows the run again.
   - If the run fails nothing is cleaned up, so the test build is still there for debugging.
   - Verification checks the release has `TokenVane_<v>_universal.dmg`, `.app.tar.gz`, `.sig` and a
     `latest.json` at this version with signed `darwin-aarch64` / `darwin-x86_64` entries.

4. **Update your own copy** through the in-app updater (or the new `.dmg`).

## Post-release cleanup

`pnpm mac:cleanup` runs on its own too; `pnpm mac:cleanup -- --dry-run` only lists what it would do.

| Removed | Kept |
| --- | --- |
| `target/**/bundle` test builds in every worktree, and `target/{universal,aarch64,x86_64}-apple-darwin` | `/Applications/TokenVane.app` |
| `.tools/*.log`, `.tools/local.conf.json`, `.tools/watch-run.sh` | App data: `~/Library/Application Support/{com.tokenvane.desktop,TokenVane}`, caches, WebKit, Keychain |
| Empty `~/Library/Preferences/tokenvane.reset.test.*.plist` left by the Swift tests | Open at login: a LaunchAgent pointing at a test build is **repointed** to the installed app |
| `~/Downloads/TokenVane_*.dmg` / `.app.tar.gz` no newer than the installed app (ejected, then moved to the Trash) | `target/debug`, `target/release`, `.tools` toolchains, `artifacts/ios` |

A running test build is quit and the installed app opened in its place. Without an installed app
the test builds are kept.
