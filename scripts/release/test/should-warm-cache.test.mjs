//   node --test scripts/release/test/should-warm-cache.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { shouldWarmFromChanges } from '../should-warm-cache.mjs';

const baseCargoToml = `[workspace]
members = ["crates/tokvane-core"]

[workspace.package]
version = "0.5.34"
edition = "2021"

[workspace.dependencies]
serde = "1.0"
`;

const baseCargoLock = `version = 4

[[package]]
name = "serde"
version = "1.0.210"

[[package]]
name = "tokvane-core"
version = "0.5.34"

[[package]]
name = "tokvane-desktop"
version = "0.5.34"
`;

test('skips warming on pure source edits', () => {
  const res = shouldWarmFromChanges({
    changedFiles: ['apps/desktop/src/App.tsx', 'crates/tokvane-core/src/lib.rs'],
    readAt: () => null,
  });
  assert.equal(res.shouldWarm, false);
});

test('skips warming on workspace version bump commits', () => {
  const headToml = baseCargoToml.replace('0.5.34', '0.5.35');
  const headLock = baseCargoLock.replaceAll('0.5.34', '0.5.35');
  const res = shouldWarmFromChanges({
    changedFiles: ['package.json', 'Cargo.toml', 'Cargo.lock'],
    readAt: (which, file) => {
      if (file === 'Cargo.toml') return which === 'base' ? baseCargoToml : headToml;
      if (file === 'Cargo.lock') return which === 'base' ? baseCargoLock : headLock;
      return null;
    },
  });
  assert.equal(res.shouldWarm, false);
});

test('warms when an external dependency changes in Cargo.lock', () => {
  const headLock = baseCargoLock.replace('1.0.210', '1.0.211');
  const res = shouldWarmFromChanges({
    changedFiles: ['Cargo.lock'],
    readAt: (which) => (which === 'base' ? baseCargoLock : headLock),
  });
  assert.equal(res.shouldWarm, true);
  assert.match(res.reason, /Cargo\.lock/);
});

test('warms when Cargo.toml changes beyond workspace version', () => {
  const headToml = baseCargoToml.replace('serde = "1.0"', 'serde = "1.0.211"');
  const res = shouldWarmFromChanges({
    changedFiles: ['Cargo.toml'],
    readAt: (which) => (which === 'base' ? baseCargoToml : headToml),
  });
  assert.equal(res.shouldWarm, true);
  assert.match(res.reason, /Cargo\.toml/);
});

test('warms when a crate manifest or build action changes', () => {
  assert.equal(
    shouldWarmFromChanges({ changedFiles: ['crates/tokvane-core/Cargo.toml'], readAt: () => null }).shouldWarm,
    true,
  );
  assert.equal(
    shouldWarmFromChanges({
      changedFiles: ['.github/actions/setup-desktop-build/action.yml'],
      readAt: () => null,
    }).shouldWarm,
    true,
  );
});
