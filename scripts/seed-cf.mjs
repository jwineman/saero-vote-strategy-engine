#!/usr/bin/env node
/**
 * Seeds local or remote Cloudflare KV (`WINGMAN_DATA`) with the compacted
 * Aerodrome market history (`snapshot:compacted_v1`) and V3 gauge registry
 * (`registry:v3_gauges`) produced by the native Rust CLI.
 *
 * Usage:
 *   npm run seed:cf -- --dry-run          # Inspect local files without uploading
 *   npm run seed:cf -- --local            # Upload to local `wrangler dev` KV
 *   npm run seed:cf -- --remote           # Upload to remote Cloudflare KV (default)
 *   npm run seed:cf -- --namespace-id ID  # Explicit Cloudflare KV namespace ID
 */

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import {
  isValidRealKvNamespaceId,
  prepareWranglerConfig,
  resolveKvNamespaceId,
  resolveWranglerCommand,
  ROOT_DIR,
} from './wrangler-env.mjs';

function formatBytes(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}

function formatUtcDay(day) {
  if (typeof day === 'number' && Number.isFinite(day)) {
    return new Date(day * 86_400_000).toISOString().slice(0, 10);
  }
  return day ?? 'n/a';
}

function requireFlagValue(argv, idx, flag) {
  const value = argv[idx];
  if (!value || value.startsWith('-')) {
    console.error(`Missing value for ${flag}`);
    process.exit(1);
  }
  return value;
}

function parseNonNegativeInt(raw, flag) {
  if (!/^\d+$/.test(raw)) {
    console.error(`Invalid non-negative integer for ${flag}: ${raw}`);
    process.exit(1);
  }
  return Number.parseInt(raw, 10);
}

function parseArgs(argv) {
  const opts = {
    mode: 'remote',
    dryRun: false,
    binding: 'WINGMAN_DATA',
    namespaceId: null,
    dataDir: path.join(ROOT_DIR, 'data'),
    minMarketDays: 1,
    minVoterDays: 0,
    help: false,
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    switch (arg) {
      case '--remote':
        opts.mode = 'remote';
        break;
      case '--local':
        opts.mode = 'local';
        break;
      case '--dry-run':
        opts.dryRun = true;
        break;
      case '--binding':
        opts.binding = requireFlagValue(argv, ++i, '--binding');
        break;
      case '--namespace-id':
        opts.namespaceId = requireFlagValue(argv, ++i, '--namespace-id');
        break;
      case '--data-dir':
        opts.dataDir = path.resolve(process.cwd(), requireFlagValue(argv, ++i, '--data-dir'));
        break;
      case '--min-market-days':
        opts.minMarketDays = parseNonNegativeInt(
          requireFlagValue(argv, ++i, '--min-market-days'),
          '--min-market-days'
        );
        break;
      case '--min-voter-days':
        opts.minVoterDays = parseNonNegativeInt(
          requireFlagValue(argv, ++i, '--min-voter-days'),
          '--min-voter-days'
        );
        break;
      case '-h':
      case '--help':
        opts.help = true;
        break;
      default:
        console.error(`Unknown argument: ${arg}`);
        process.exit(1);
    }
  }
  return opts;
}

function printHelp() {
  console.log(`Usage: node scripts/seed-cf.mjs [options]

Options:
  --remote                Upload snapshot & gauge registry to remote Cloudflare KV (default)
  --local                 Upload to local Wrangler dev KV (.wrangler/state/v3/kv)
  --dry-run               Inspect payloads and print summary without calling wrangler
  --binding <name>        KV binding name in wrangler.jsonc (default: WINGMAN_DATA)
  --namespace-id <id>     Explicit KV namespace ID (overrides CLOUDFLARE_KV_NAMESPACE_ID)
  --data-dir <path>       Path to local data directory (default: ./data)
  --min-market-days <n>   Refuse upload if snapshot has fewer than <n> market days (default: 1)
  --min-voter-days <n>    Refuse upload if snapshot has fewer than <n> voter days (default: 0)
  -h, --help              Show this help message`);
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  const snapshotPath = path.join(opts.dataDir, 'index', 'compacted_v1.json');
  const gaugesPath = path.join(opts.dataDir, 'registry', 'v3_gauges.json');

  if (!fs.existsSync(snapshotPath)) {
    console.error(`Missing compacted snapshot at ${snapshotPath}.`);
    console.error('Run `cargo run -p aero-autovoter-cli -- rebuild-index` first.');
    process.exit(1);
  }

  const snapshotRaw = fs.readFileSync(snapshotPath, 'utf8');
  const snapshot = JSON.parse(snapshotRaw);
  const marketDays = snapshot.market_days?.length ?? 0;
  const voterDays = snapshot.voter_days?.length ?? 0;
  const firstDay = formatUtcDay(snapshot.market_days?.[0]?.day);
  const lastDay = formatUtcDay(snapshot.market_days?.[marketDays - 1]?.day);

  if (marketDays < opts.minMarketDays) {
    console.error(
      `Safety abort: compacted snapshot has ${marketDays} market days, below --min-market-days=${opts.minMarketDays}.`
    );
    process.exit(1);
  }
  if (voterDays < opts.minVoterDays) {
    console.error(
      `Safety abort: compacted snapshot has ${voterDays} voter days, below --min-voter-days=${opts.minVoterDays}.`
    );
    process.exit(1);
  }

  const items = [
    {
      key: 'snapshot:compacted_v1',
      filePath: snapshotPath,
      bytes: Buffer.byteLength(snapshotRaw, 'utf8'),
      summary: `${marketDays} market days (${firstDay} -> ${lastDay}), ${voterDays} voter days`,
    },
  ];

  if (fs.existsSync(gaugesPath)) {
    const gaugesRaw = fs.readFileSync(gaugesPath, 'utf8');
    const gauges = JSON.parse(gaugesRaw);
    items.push({
      key: 'registry:v3_gauges',
      filePath: gaugesPath,
      bytes: Buffer.byteLength(gaugesRaw, 'utf8'),
      summary: `${Array.isArray(gauges) ? gauges.length : 0} V3 gauges`,
    });
  } else {
    console.warn(`Warning: ${gaugesPath} not found; skipping registry:v3_gauges.`);
  }

  console.log(`\nPrepared ${items.length} KV object(s) for ${opts.binding}:`);
  for (const item of items) {
    console.log(
      `  ${item.key.padEnd(24)} ${formatBytes(item.bytes).padStart(10)}   ${item.summary}`
    );
  }

  if (opts.dryRun) {
    console.log('\nDry run complete (no KV writes performed).');
    return;
  }

  const effectiveNamespaceId = resolveKvNamespaceId({
    explicitId: opts.namespaceId,
    binding: opts.binding,
  });

  if (opts.mode === 'remote' && !isValidRealKvNamespaceId(effectiveNamespaceId)) {
    console.error(
      `\nError: CLOUDFLARE_KV_NAMESPACE_ID is not set (and --namespace-id was not provided).\n` +
        `Create your Cloudflare KV namespace first:\n\n` +
        `  npx wrangler kv namespace create ${opts.binding}\n\n` +
        `Set CLOUDFLARE_KV_NAMESPACE_ID in .env (see .env.example), then re-run:\n\n` +
        `  npm run seed:cf\n\n` +
        `(Or test locally right now with: npm run seed:cf -- --local)`
    );
    process.exit(1);
  }

  const prepared = prepareWranglerConfig({
    requireKvId: opts.mode === 'remote',
    binding: opts.binding,
  });

  const { cmd, prefix } = resolveWranglerCommand();
  try {
    for (const item of items) {
      const targetArgs =
        opts.mode === 'remote'
          ? ['--namespace-id', effectiveNamespaceId, '--remote']
          : ['--binding', opts.binding, '--local', '--config', prepared.configPath];

      console.log(`\nUploading ${item.key} (${formatBytes(item.bytes)}) to ${opts.mode.toUpperCase()} KV...`);
      const res = spawnSync(
        cmd,
        [...prefix, 'kv', 'key', 'put', item.key, '--path', item.filePath, ...targetArgs],
        { cwd: ROOT_DIR, stdio: 'inherit' }
      );
      if (res.status !== 0) {
        process.exit(res.status ?? 1);
      }
    }
    console.log(`\nSeeded ${items.length} key(s) into ${opts.mode} KV successfully.`);
  } finally {
    prepared.cleanup();
  }
}

main();
