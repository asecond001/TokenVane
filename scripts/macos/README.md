# macOS desktop release

macOS ships in the same GitHub release as Windows, with two modes:

- **Local macOS + Cloud Windows (recommended, 0s macOS queue)**: run `pnpm mac:release` on a Mac
  that has desktop signing files in `~/.tokenvane-signing`. GitHub Actions verifies and builds
  Windows into a **draft** release (`macos-build=local`, zero GitHub macOS runners), while the Mac
  runs macOS checks (unless `main` CI already passed), builds/signs/notarizes the universal bundle
  locally, uploads the macOS assets, generates `latest.json` and publishes the release atomically.
- **Cloud fallback (single macOS runner)**: when `~/.tokenvane-signing` is not configured locally,
  or when passing `--cloud` / pushing a `v*` tag directly, `.github/workflows/release-desktop.yml`
  runs Windows and macOS in parallel on GitHub Actions using **at most one** macOS runner
  (`macos-15` by default; override with `--macos-runner macos-15-intel` or `macos-latest`). If
  `main` CI did not pass for the commit, macOS Rust checks run inside `build-macos` on that same
  runner instead of queuing a second macOS runner.

`warm-release-cache.yml` only warms release Cargo caches on `main` when external Rust dependencies
or the build setup actually change (ignoring version-only bumps and iOS-only commits), plus on a
weekly off-peak schedule.

## One-time local signing setup (`~/.tokenvane-signing`)

Place these files in `~/.tokenvane-signing` (outside the repository, `chmod 600`; override with
`TOKENVANE_SIGNING_DIR`):

| File | Value |
| --- | --- |
| `tokenvane_developer_id.p12` | **Developer ID Application** `.p12` (same certificate as GitHub secret `APPLE_CERTIFICATE`) |
| `tokenvane_developer_id_password.txt` | Password for that `.p12` (same as `APPLE_CERTIFICATE_PASSWORD`) |
| `tauri_signing.key` | Tauri updater private key (same as `TAURI_SIGNING_PRIVATE_KEY`) |
| `tauri_signing_password.txt` | Optional; only needed if `tauri_signing.key` has a password (`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`) |
| `apple-api-identifiers.json` | App Store Connect API `{"keyId":"...","issuerId":"..."}` (shared with iOS releases) |
| `tokenvane_appstore.p8` (or `tokenvane_notary.p8`) | App Store Connect API `.p8` key for Apple notarization (shared with iOS releases) |

Verify the setup without printing any secret values:

```sh
pnpm mac:signing-check
```

## Steps

1. **Bump the version** (all manifests at once), commit and push to `main`:

   ```sh
   pnpm version:bump 0.5.35
   git commit -am "chore: bump version to 0.5.35" && git push origin main
   ```

2. **Optional local test build** (unsigned universal `.app` + `.dmg`, no updater archives):

   ```sh
   pnpm mac:test-build
   open target/universal-apple-darwin/release/bundle/macos/TokenVane.app
   ```

   To test a full signed + notarized build locally without touching GitHub:

   ```sh
   pnpm mac:local-build
   ```

3. **Publish**: preflight → local macOS build + cloud Windows build in parallel (or cloud fallback) →
   verify all Windows + macOS assets and `latest.json` → clean up:

   ```sh
   pnpm mac:release                         # auto: --local if signing files exist, else --cloud
   pnpm mac:release:local -- --yes          # force local macOS + cloud Windows (0s macOS queue)
   pnpm mac:release:cloud -- --yes          # force cloud fallback (single macos-15 runner)
   bash scripts/macos/release.sh publish --cloud --macos-runner macos-15-intel --yes
   ```

   - Preflight fails if the tree is dirty, HEAD is not on `origin/main`, manifest versions disagree
     or the tag already exists on GitHub at another commit.
   - Local mode requires `HEAD` to match `origin/main` so GitHub Actions builds the exact same
     Windows commit, and can be re-run safely: it reuses an in-progress cloud Windows run or
     already-staged Windows draft assets for the same commit.
   - If the run fails, nothing is published and nothing is cleaned up.
   - Verification checks the release is public and has all Windows (`.msi`, `-setup.exe`, `.sig`)
     and macOS (`_universal.dmg`, `_universal.app.tar.gz`, `.sig`) assets plus a matching
     `latest.json`.

4. **Update your own copy** through the in-app updater (or the new `.dmg`).

## Cloud signing secrets

GitHub Actions cloud fallback signs with a Developer ID when these repository secrets are set:

| Secret | Value |
| --- | --- |
| `APPLE_CERTIFICATE` | Base64 of a `.p12` with the **Developer ID Application** certificate and its private key |
| `APPLE_CERTIFICATE_PASSWORD` | Password of the `.p12` |
| `APPLE_API_KEY`, `APPLE_API_ISSUER`, `APPLE_API_KEY_P8` | Optional, for notarization: App Store Connect key ID, issuer ID and the content of the `.p8` |

Only the account holder of the Apple Developer team can create the certificate; the Apple Distribution
certificate used for iOS does not work here. `scripts/ios/bootstrap-apple-csr.py` makes the signing
request (`generate-csr`) and the `.p12` (`pack-p12`) without a Mac; pass its path options so the files
do not overwrite the iOS ones.

The first Developer ID version asks one last time for each saved secret: choose **Always Allow**.

## Post-release cleanup

`pnpm mac:cleanup` runs on its own too; `pnpm mac:cleanup -- --dry-run` only lists what it would do.
Local release mode invokes cleanup with `--keep-build-cache` so test `.app`/`.dmg` bundles are
unregistered and deleted while compiled universal Rust caches stay warm for the next release.

| Removed | Kept |
| --- | --- |
| `target/**/bundle` test builds in every worktree (and `target/{universal,aarch64,x86_64}-apple-darwin` unless `--keep-build-cache`) | `/Applications/TokenVane.app` |
| `.tools/*.log`, `.tools/local.conf.json`, `.tools/watch-run.sh` | App data: `~/Library/Application Support/{com.tokenvane.desktop,TokenVane}`, caches, WebKit, Keychain |
| Empty `~/Library/Preferences/tokenvane.reset.test.*.plist` left by the Swift tests | Open at login: a LaunchAgent pointing at a test build is **repointed** to the installed app |
| `~/Downloads/TokenVane_*.dmg` / `.app.tar.gz` no newer than the installed app (ejected, then moved to the Trash) | `target/debug`, `target/release`, `.tools` toolchains, `artifacts/ios` |

A running test build is quit and the installed app opened in its place. Without an installed app
the test builds are kept.
