// Exercises scripts/macos/cleanup-test-artifacts.sh against a throwaway home, repo and installed app.
//   node --test scripts/macos/test/cleanup.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync, chmodSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const script = join(dirname(fileURLToPath(import.meta.url)), '..', 'cleanup-test-artifacts.sh');

function fakeApp(path, version) {
  mkdirSync(join(path, 'Contents/MacOS'), { recursive: true });
  const exe = join(path, 'Contents/MacOS/tokvane-desktop');
  writeFileSync(exe, '#!/bin/sh\n');
  chmodSync(exe, 0o755);
  writeFileSync(
    join(path, 'Contents/Info.plist'),
    `<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>CFBundleShortVersionString</key><string>${version}</string></dict></plist>`,
  );
}

function launchAgent(path, program) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(
    path,
    `<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>Label</key><string>TokenVane</string>
<key>ProgramArguments</key><array><string>${program}</string></array>
<key>RunAtLoad</key><true/></dict></plist>`,
  );
}

function sandbox({ installed = true } = {}) {
  const root = mkdtempSync(join(tmpdir(), 'tv-cleanup-'));
  const home = join(root, 'home');
  const repo = join(root, 'repo');
  const app = join(root, 'Applications/TokenVane.app');
  if (installed) fakeApp(app, '0.5.14');

  const testApp = join(repo, 'target/universal-apple-darwin/release/bundle/macos/TokenVane.app');
  fakeApp(testApp, '0.5.14');
  for (const d of ['aarch64-apple-darwin/release', 'x86_64-apple-darwin/release', 'debug/deps', 'release/deps']) {
    mkdirSync(join(repo, 'target', d), { recursive: true });
  }
  mkdirSync(join(repo, '.tools/node'), { recursive: true });
  for (const f of ['build.log', 'rust.log', 'local.conf.json', 'watch-run.sh', 'env.sh']) {
    writeFileSync(join(repo, '.tools', f), 'x');
  }

  const prefs = join(home, 'Library/Preferences');
  mkdirSync(prefs, { recursive: true });
  writeFileSync(join(prefs, 'tokenvane.reset.test.AAAA.plist'), '{}');
  writeFileSync(join(prefs, 'tokenvane.reset.test.BBBB.plist'), '{}');
  writeFileSync(join(prefs, 'com.tokenvane.desktop.plist'), 'real');
  const data = join(home, 'Library/Application Support/com.tokenvane.desktop');
  mkdirSync(data, { recursive: true });
  writeFileSync(join(data, 'tokvane.db'), 'real');

  mkdirSync(join(home, 'Downloads'), { recursive: true });
  writeFileSync(join(home, 'Downloads/TokenVane_0.5.14_universal.dmg'), 'dmg');
  writeFileSync(join(home, 'Downloads/TokenVane_0.5.15_universal.dmg'), 'newer');

  const agent = join(home, 'Library/LaunchAgents/TokenVane.plist');
  launchAgent(agent, join(testApp, 'Contents/MacOS/tokvane-desktop'));
  return { root, home, repo, app, testApp, agent, prefs, data };
}

function run(s, ...args) {
  return execFileSync('bash', [script, ...args], {
    env: {
      ...process.env,
      TOKENVANE_HOME: s.home,
      TOKENVANE_INSTALLED_APP: s.app,
      TOKENVANE_REPO_ROOT: s.repo,
      TOKENVANE_PREFS_MIN_AGE_MIN: '0',
    },
    encoding: 'utf8',
  });
}

const agentTarget = (s) =>
  execFileSync('plutil', ['-extract', 'ProgramArguments.0', 'raw', '-o', '-', s.agent], { encoding: 'utf8' }).trim();

test('removes test leftovers and keeps the installed app, its data and open-at-login', () => {
  const s = sandbox();
  try {
    run(s);
    for (const gone of [
      'target/universal-apple-darwin', 'target/aarch64-apple-darwin', 'target/x86_64-apple-darwin',
      '.tools/build.log', '.tools/rust.log', '.tools/local.conf.json', '.tools/watch-run.sh',
    ]) {
      assert.ok(!existsSync(join(s.repo, gone)), `${gone} should be removed`);
    }
    for (const kept of ['target/debug/deps', 'target/release/deps', '.tools/node', '.tools/env.sh']) {
      assert.ok(existsSync(join(s.repo, kept)), `${kept} should be kept`);
    }
    assert.deepEqual(readdirSync(s.prefs), ['com.tokenvane.desktop.plist']);
    assert.ok(existsSync(join(s.data, 'tokvane.db')));
    assert.ok(existsSync(join(s.app, 'Contents/MacOS/tokvane-desktop')));
    assert.equal(agentTarget(s), join(s.app, 'Contents/MacOS/tokvane-desktop'));
    assert.deepEqual(readdirSync(join(s.home, 'Downloads')), ['TokenVane_0.5.15_universal.dmg']);
    assert.deepEqual(readdirSync(join(s.home, '.Trash')), ['TokenVane_0.5.14_universal.dmg']);
  } finally {
    rmSync(s.root, { recursive: true, force: true });
  }
});

test('dry run changes nothing', () => {
  const s = sandbox();
  try {
    const out = run(s, '--dry-run');
    assert.match(out, /would remove .*universal-apple-darwin/);
    assert.match(out, /would repoint/);
    assert.ok(existsSync(s.testApp));
    assert.ok(existsSync(join(s.repo, '.tools/build.log')));
    assert.equal(readdirSync(s.prefs).length, 3);
    assert.equal(agentTarget(s), join(s.testApp, 'Contents/MacOS/tokvane-desktop'));
  } finally {
    rmSync(s.root, { recursive: true, force: true });
  }
});

test('without an installed app the test build and its login item stay', () => {
  const s = sandbox({ installed: false });
  try {
    run(s);
    assert.ok(existsSync(s.testApp));
    assert.equal(agentTarget(s), join(s.testApp, 'Contents/MacOS/tokvane-desktop'));
    assert.equal(readdirSync(join(s.home, 'Downloads')).length, 2);
    assert.ok(!existsSync(join(s.repo, '.tools/build.log')));
  } finally {
    rmSync(s.root, { recursive: true, force: true });
  }
});

test('a login item already on the installed app is left alone', () => {
  const s = sandbox();
  try {
    launchAgent(s.agent, join(s.app, 'Contents/MacOS/tokvane-desktop'));
    const out = run(s);
    assert.match(out, /already starts/);
  } finally {
    rmSync(s.root, { recursive: true, force: true });
  }
});

test('--keep-build-cache removes bundle outputs while keeping universal Rust build caches', () => {
  const s = sandbox();
  try {
    mkdirSync(join(s.repo, 'target/universal-apple-darwin/release/local-release-assets'), { recursive: true });
    run(s, '--keep-build-cache');
    assert.ok(!existsSync(s.testApp), 'bundled test app should be removed');
    assert.ok(
      !existsSync(join(s.repo, 'target/universal-apple-darwin/release/bundle')),
      'bundle directory should be removed',
    );
    assert.ok(
      !existsSync(join(s.repo, 'target/universal-apple-darwin/release/local-release-assets')),
      'staged local release assets should be removed',
    );
    for (const kept of [
      'target/aarch64-apple-darwin/release',
      'target/x86_64-apple-darwin/release',
      'target/debug/deps',
      'target/release/deps',
    ]) {
      assert.ok(existsSync(join(s.repo, kept)), `${kept} should be kept for incremental builds`);
    }
    assert.equal(agentTarget(s), join(s.app, 'Contents/MacOS/tokvane-desktop'));
  } finally {
    rmSync(s.root, { recursive: true, force: true });
  }
});
