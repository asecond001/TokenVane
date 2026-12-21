// Writes latest.json, the manifest the in-app updater reads, for a release whose files are uploaded.
//   node scripts/release/updater-manifest.mjs --version 0.5.21 --notes "..." \
//     --files <dir with the bundles and .sig files> --assets <gh release view --json assets> --out latest.json
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';

// Installed copies look up "<os>-<arch>-<installer>" first, then "<os>-<arch>".
const bundles = (version) => [
  [`TokenVane_${version}_x64_en-US.msi`, ['windows-x86_64', 'windows-x86_64-msi']],
  [`TokenVane_${version}_x64-setup.exe`, ['windows-x86_64-nsis']],
  [
    `TokenVane_${version}_universal.app.tar.gz`,
    ['aarch64', 'x86_64', 'universal'].flatMap((arch) => [`darwin-${arch}`, `darwin-${arch}-app`]),
  ],
];

export function buildManifest({ version, notes, assets, readSignature, now = new Date() }) {
  const platforms = {};
  for (const [name, keys] of bundles(version)) {
    const url = assets.find((asset) => asset.name === name)?.apiUrl;
    if (!url) throw new Error(`${name} is not uploaded to the release`);
    const signature = readSignature(`${name}.sig`);
    if (!signature.trim()) throw new Error(`${name}.sig is empty`);
    for (const key of keys) platforms[key] = { signature, url };
  }
  return { version, notes, pub_date: now.toISOString(), platforms };
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const option = { type: 'string' };
  const { values } = parseArgs({
    options: { version: option, notes: option, files: option, assets: option, out: option },
  });
  const manifest = buildManifest({
    version: values.version,
    notes: values.notes,
    assets: JSON.parse(readFileSync(values.assets, 'utf8')).assets,
    readSignature: (name) => readFileSync(join(values.files, name), 'utf8'),
  });
  writeFileSync(values.out, JSON.stringify(manifest, null, 2));
}
