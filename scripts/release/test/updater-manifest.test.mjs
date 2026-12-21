//   node --test scripts/release/test/*.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { buildManifest } from '../updater-manifest.mjs';

const names = [
  'TokenVane_1.2.3_x64_en-US.msi',
  'TokenVane_1.2.3_x64-setup.exe',
  'TokenVane_1.2.3_universal.app.tar.gz',
];
const input = {
  version: '1.2.3',
  notes: 'notes',
  assets: names.map((name) => ({ name, apiUrl: `https://example.test/${name}` })),
  readSignature: (name) => `signature of ${name}`,
};

test('points every updater platform at its signed bundle', () => {
  const { version, platforms } = buildManifest(input);
  const [msi, nsis, mac] = names;
  assert.equal(version, '1.2.3');
  assert.deepEqual(
    Object.fromEntries(Object.entries(platforms).map(([key, { url }]) => [key, url.split('/').pop()])),
    {
      'windows-x86_64': msi,
      'windows-x86_64-msi': msi,
      'windows-x86_64-nsis': nsis,
      'darwin-aarch64': mac,
      'darwin-aarch64-app': mac,
      'darwin-x86_64': mac,
      'darwin-x86_64-app': mac,
      'darwin-universal': mac,
      'darwin-universal-app': mac,
    },
  );
  for (const { url, signature } of Object.values(platforms)) {
    assert.equal(signature, `signature of ${url.split('/').pop()}.sig`);
  }
});

test('refuses an incomplete or unsigned release', () => {
  for (const name of names) {
    assert.throws(
      () => buildManifest({ ...input, assets: input.assets.filter((asset) => asset.name !== name) }),
      /is not uploaded/,
    );
  }
  assert.throws(() => buildManifest({ ...input, readSignature: () => '\n' }), /\.sig is empty/);
});
