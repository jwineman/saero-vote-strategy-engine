#!/usr/bin/env node
/**
 * Runs Wrangler with `wrangler.jsonc`, injecting `CLOUDFLARE_KV_NAMESPACE_ID`
 * and optional `CLOUDFLARE_WORKER_NAME` (from process env or local `.env`)
 * so real Cloudflare resource IDs stay out of version control.
 */

import { spawn } from 'node:child_process';
import { prepareWranglerConfig, resolveWranglerCommand, ROOT_DIR } from './wrangler-env.mjs';

const args = process.argv.slice(2);
if (args.length === 0) {
  console.error('Usage: node scripts/run-wrangler.mjs <dev|deploy|...> [wrangler args]');
  process.exit(1);
}

const subcommand = args[0];
const isDryRun = args.includes('--dry-run');
const requireKvId = subcommand === 'deploy' && !isDryRun;

let prepared;
try {
  prepared = prepareWranglerConfig({ requireKvId });
} catch (err) {
  console.error(`\nError: ${err.message}\n`);
  process.exit(1);
}

const { cmd, prefix } = resolveWranglerCommand();
const finalArgs = [...prefix, ...args, '--config', prepared.configPath];

const child = spawn(cmd, finalArgs, { cwd: ROOT_DIR, stdio: 'inherit' });

const handleSignal = (signal) => {
  child.kill(signal);
};
process.on('SIGINT', handleSignal);
process.on('SIGTERM', handleSignal);

child.on('exit', (code, signal) => {
  prepared.cleanup();
  if (signal) {
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code ?? 1);
});

child.on('error', (err) => {
  prepared.cleanup();
  console.error(err);
  process.exit(1);
});
