// Fails unless the given release tag matches the desktop manifest version.
//   node scripts/release/check-tag.mjs v0.5.21
import { readFileSync } from 'node:fs';

const manifest = new URL('../../apps/desktop/src-tauri/tauri.conf.json', import.meta.url);
const expected = `v${JSON.parse(readFileSync(manifest, 'utf8')).version}`;
const tag = process.argv[2];
if (tag !== expected) {
  console.error(`Tag ${tag} does not match manifest version ${expected}`);
  process.exit(1);
}
