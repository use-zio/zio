// Build-time symbol map export: runs tools/zio/export-symbol-map.zio through
// a zio-cli binary, parses the JSON line, and writes it where the function-map
// page fetches it from. The zio binary comes from --cli, ZIO_CLI, or a
// repo-relative target/release/zio-cli.
//
// Usage: node scripts/build-symbol-map.mjs [--cli PATH] [--out PATH]

import { spawnSync } from 'node:child_process';
import { mkdirSync, writeFileSync, existsSync } from 'node:fs';
import { dirname, isAbsolute, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const siteRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const repoRoot = resolve(siteRoot, '..', '..');

const args = process.argv.slice(2);
function argValue(name) {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

const cli = argValue('--cli')
  ?? process.env.ZIO_CLI
  ?? join(repoRoot, 'target', 'release', 'zio-cli');
if (!existsSync(cli)) {
  console.error(`zio-cli not found at ${cli}; build it first: cargo build -p zio-cli --release`);
  process.exit(1);
}

const script = join(repoRoot, 'tools', 'zio', 'export-symbol-map.zio');
const run = spawnSync(cli, [script], { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (run.error || run.status !== 0) {
  console.error(`export failed (exit ${run.status}): ${run.stderr || run.error}`);
  process.exit(1);
}

// The script prints one JSON array as its last line; earlier lines are
// bootstrap noise (module load reports), which JSON.parse would reject.
const line = run.stdout.split('\n').reverse().find((l) => l.startsWith('['));
if (!line) {
  console.error('no JSON array found on stdout');
  process.exit(1);
}
let symbols;
try {
  symbols = JSON.parse(line);
} catch (error) {
  console.error(`JSON parse failed: ${error}`);
  process.exit(1);
}

const out = resolve(siteRoot, argValue('--out') ?? 'public/data/symbols.json');
mkdirSync(dirname(out), { recursive: true });
writeFileSync(out, JSON.stringify(symbols));
console.log(`symbols: ${symbols.length} → ${out}`);
