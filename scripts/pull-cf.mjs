#!/usr/bin/env node
/**
 * Pulls the compacted Aerodrome market history (`snapshot:compacted_v1`) and V3 gauge
 * registry (`registry:v3_gauges`) from local or remote Cloudflare KV (`WINGMAN_DATA`)
 * into the local data directory so stateless CI runners can hydrate and append new
 * finalized UTC days without losing prior history.
 *
 * Usage:
 *   npm run pull:cf -- --remote           # Pull from remote Cloudflare KV (default)
 *   npm run pull:cf -- --local            # Pull from local `wrangler dev` KV
 *   npm run pull:cf -- --namespace-id ID  # Explicit Cloudflare KV namespace ID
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

function parseArgs(argv) {
  const opts = {
    mode: 'remote',
    binding: 'WINGMAN_DATA',
    namespaceId: null,
    dataDir: path.join(ROOT_DIR, 'data'),
    allowMissing: false,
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
      case '--binding':
        opts.binding = requireFlagValue(argv, ++i, '--binding');
        break;
      case '--namespace-id':
        opts.namespaceId = requireFlagValue(argv, ++i, '--namespace-id');
        break;
      case '--data-dir':
        opts.dataDir = path.resolve(process.cwd(), requireFlagValue(argv, ++i, '--data-dir'));
        break;
      case '--allow-missing':
        opts.allowMissing = true;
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
  console.log(`Usage: node scripts/pull-cf.mjs [options]

Options:
  --remote              Pull snapshot & gauge registry from remote Cloudflare KV (default)
  --local               Pull from local Wrangler dev KV (.wrangler/state/v3/kv)
  --binding <name>      KV binding name in wrangler.jsonc (default: WINGMAN_DATA)
  --namespace-id <id>   Explicit KV namespace ID (overrides CLOUDFLARE_KV_NAMESPACE_ID)
  --data-dir <path>     Path to local data directory (default: ./data)
  --allow-missing       Warn instead of failing if snapshot:compacted_v1 is not yet in KV
  -h, --help            Show this help message`);
}

function pullKeyToFile({ cmd, prefix, key, destPath, targetArgs }) {
  fs.mkdirSync(path.dirname(destPath), { recursive: true });
  const tmpPath = `${destPath}.pull.${process.pid}.tmp`;
  const outFd = fs.openSync(tmpPath, 'w');
  let res;
  try {
    res = spawnSync(cmd, [...prefix, 'kv', 'key', 'get', key, '--text', ...targetArgs], {
      cwd: ROOT_DIR,
      stdio: ['ignore', outFd, 'pipe'],
      encoding: 'utf8',
    });
  } finally {
    fs.closeSync(outFd);
  }

  if (res.status !== 0) {
    fs.rmSync(tmpPath, { force: true });
    const stderr = (res.stderr ?? '').trim();
    const isNotFound = /404|not found|does not exist|value not found/i.test(stderr);
    return { ok: false, isNotFound, stderr, status: res.status ?? 1 };
  }

  const stat = fs.statSync(tmpPath);
  if (stat.size === 0) {
    fs.rmSync(tmpPath, { force: true });
    return {
      ok: false,
      isNotFound: true,
      stderr: `KV key ${key} returned an empty response.`,
      status: 1,
    };
  }

  const raw = fs.readFileSync(tmpPath, 'utf8');
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (err) {
    fs.rmSync(tmpPath, { force: true });
    return {
      ok: false,
      isNotFound: false,
      stderr: `KV key ${key} did not return valid JSON: ${err.message}`,
      status: 1,
    };
  }

  fs.renameSync(tmpPath, destPath);
  return { ok: true, bytes: stat.size, parsed };
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  const effectiveNamespaceId = resolveKvNamespaceId({
    explicitId: opts.namespaceId,
    binding: opts.binding,
  });

  if (opts.mode === 'remote' && !isValidRealKvNamespaceId(effectiveNamespaceId)) {
    console.error(
      `\nError: CLOUDFLARE_KV_NAMESPACE_ID is not set (and --namespace-id was not provided).\n` +
        `Set CLOUDFLARE_KV_NAMESPACE_ID in .env or GitHub Actions variables/secrets first.`
    );
    process.exit(1);
  }

  const prepared = prepareWranglerConfig({
    requireKvId: opts.mode === 'remote',
    binding: opts.binding,
  });

  const { cmd, prefix } = resolveWranglerCommand();
  const targetArgs =
    opts.mode === 'remote'
      ? ['--namespace-id', effectiveNamespaceId, '--remote']
      : ['--binding', opts.binding, '--local', '--config', prepared.configPath];

  try {
    const snapshotPath = path.join(opts.dataDir, 'index', 'compacted_v1.json');
    console.log(`Pulling snapshot:compacted_v1 from ${opts.mode.toUpperCase()} KV...`);
    const snapRes = pullKeyToFile({
      cmd,
      prefix,
      key: 'snapshot:compacted_v1',
      destPath: snapshotPath,
      targetArgs,
    });

    if (!snapRes.ok) {
      if (snapRes.isNotFound && opts.allowMissing) {
        console.warn(`Warning: snapshot:compacted_v1 not found in ${opts.mode} KV; continuing.`);
      } else {
        console.error(`Failed to pull snapshot:compacted_v1:\n${snapRes.stderr}`);
        process.exit(snapRes.status);
      }
    } else {
      const marketDays = Array.isArray(snapRes.parsed?.market_days)
        ? snapRes.parsed.market_days.length
        : null;
      const voterDays = Array.isArray(snapRes.parsed?.voter_days)
        ? snapRes.parsed.voter_days.length
        : 0;
      if (marketDays === null) {
        console.error('Error: pulled snapshot:compacted_v1 is missing a market_days array.');
        process.exit(1);
      }
      const firstDay = formatUtcDay(snapRes.parsed.market_days[0]?.day);
      const lastDay = formatUtcDay(snapRes.parsed.market_days[marketDays - 1]?.day);
      console.log(
        `  snapshot:compacted_v1    ${formatBytes(snapRes.bytes).padStart(10)}   ` +
          `${marketDays} market days (${firstDay} -> ${lastDay}), ${voterDays} voter days`
      );
    }

    const gaugesPath = path.join(opts.dataDir, 'registry', 'v3_gauges.json');
    console.log(`Pulling registry:v3_gauges from ${opts.mode.toUpperCase()} KV...`);
    const gaugeRes = pullKeyToFile({
      cmd,
      prefix,
      key: 'registry:v3_gauges',
      destPath: gaugesPath,
      targetArgs,
    });
    if (!gaugeRes.ok) {
      console.warn(
        `Warning: could not pull registry:v3_gauges (${gaugeRes.stderr || 'missing'}); ` +
          `sync-latest will refresh gauges from Base RPC.`
      );
    } else {
      const count = Array.isArray(gaugeRes.parsed) ? gaugeRes.parsed.length : 0;
      console.log(
        `  registry:v3_gauges       ${formatBytes(gaugeRes.bytes).padStart(10)}   ${count} V3 gauges`
      );
    }
  } finally {
    prepared.cleanup();
  }
}

main();
