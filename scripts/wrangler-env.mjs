import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

export const ROOT_DIR = path.resolve(__dirname, '..');
const WRANGLER_CONFIG_PATH = path.join(ROOT_DIR, 'wrangler.jsonc');
const PLACEHOLDER_KV_NAMESPACE_ID = '00000000000000000000000000000000';
const KV_ID_PATTERN = /^[a-f0-9]{32}$/i;
const WORKER_NAME_PATTERN = /^[a-z0-9][a-z0-9-]{0,62}$/;

export function resolveWranglerCommand() {
  const localBin = path.join(
    ROOT_DIR,
    'node_modules',
    '.bin',
    process.platform === 'win32' ? 'wrangler.cmd' : 'wrangler'
  );
  if (fs.existsSync(localBin)) {
    return { cmd: localBin, prefix: [] };
  }
  return { cmd: process.platform === 'win32' ? 'npx.cmd' : 'npx', prefix: ['--yes', 'wrangler'] };
}

function readEnvValue(key) {
  const fromProcess = process.env[key]?.trim();
  if (fromProcess) return fromProcess;

  const envPath = path.join(ROOT_DIR, '.env');
  if (!fs.existsSync(envPath)) return null;

  const content = fs.readFileSync(envPath, 'utf8');
  for (const rawLine of content.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith('#')) continue;
    const eq = line.indexOf('=');
    if (eq <= 0) continue;
    const k = line.slice(0, eq).trim();
    if (k !== key) continue;
    let val = line.slice(eq + 1).trim();
    if (
      (val.startsWith('"') && val.endsWith('"')) ||
      (val.startsWith("'") && val.endsWith("'"))
    ) {
      val = val.slice(1, -1).trim();
    }
    if (val) return val;
  }
  return null;
}

function stripJsoncComments(source) {
  let out = '';
  let inString = false;
  let escape = false;

  for (let i = 0; i < source.length; i++) {
    const ch = source[i];
    const next = source[i + 1];

    if (inString) {
      out += ch;
      if (escape) {
        escape = false;
      } else if (ch === '\\') {
        escape = true;
      } else if (ch === '"') {
        inString = false;
      }
      continue;
    }

    if (ch === '"') {
      inString = true;
      out += ch;
      continue;
    }

    if (ch === '/' && next === '/') {
      i += 2;
      while (i < source.length && source[i] !== '\n') i++;
      if (i < source.length) out += '\n';
      continue;
    }

    if (ch === '/' && next === '*') {
      i += 2;
      while (i < source.length && !(source[i] === '*' && source[i + 1] === '/')) i++;
      i += 1;
      continue;
    }

    out += ch;
  }

  return out;
}

export function isValidRealKvNamespaceId(id) {
  return Boolean(id && KV_ID_PATTERN.test(id) && id !== PLACEHOLDER_KV_NAMESPACE_ID);
}

export function resolveKvNamespaceId({ explicitId = null, binding = 'WINGMAN_DATA' } = {}) {
  if (explicitId) return explicitId.trim();

  const fromEnv = readEnvValue('CLOUDFLARE_KV_NAMESPACE_ID');
  if (fromEnv) return fromEnv;

  if (fs.existsSync(WRANGLER_CONFIG_PATH)) {
    try {
      const parsed = JSON.parse(stripJsoncComments(fs.readFileSync(WRANGLER_CONFIG_PATH, 'utf8')));
      const entry = (parsed.kv_namespaces ?? []).find((ns) => ns.binding === binding);
      if (entry?.id && isValidRealKvNamespaceId(entry.id)) {
        return entry.id;
      }
    } catch {
      // Fall through to null; Wrangler will report config syntax errors directly.
    }
  }
  return null;
}

export function resolveWorkerNameOverride() {
  const name = readEnvValue('CLOUDFLARE_WORKER_NAME');
  if (!name) return null;
  if (!WORKER_NAME_PATTERN.test(name)) {
    throw new Error(
      `CLOUDFLARE_WORKER_NAME ("${name}") must be 1-63 lowercase letters, digits, or hyphens.`
    );
  }
  return name;
}

/**
 * Creates a PID-scoped temporary resolved Wrangler JSON config in `os.tmpdir()` with absolute
 * paths pointing back to `ROOT_DIR`, injecting `CLOUDFLARE_KV_NAMESPACE_ID` and optional
 * `CLOUDFLARE_WORKER_NAME` so real Cloudflare resource IDs stay out of version control.
 */
export function prepareWranglerConfig({ requireKvId = false, binding = 'WINGMAN_DATA' } = {}) {
  const kvId = resolveKvNamespaceId({ binding });
  const workerName = resolveWorkerNameOverride();

  if (requireKvId && !isValidRealKvNamespaceId(kvId)) {
    const detail = kvId
      ? `CLOUDFLARE_KV_NAMESPACE_ID ("${kvId}") must be a real 32-character Cloudflare KV namespace ID.`
      : 'CLOUDFLARE_KV_NAMESPACE_ID is not set.';
    throw new Error(
      `${detail}\n` +
        `Create a namespace once with:\n\n` +
        `  npx wrangler kv namespace create ${binding}\n\n` +
        `Then set CLOUDFLARE_KV_NAMESPACE_ID in your local .env (see .env.example) or in GitHub Actions Variables/Secrets.`
    );
  }

  const hasKvOverride = isValidRealKvNamespaceId(kvId);
  if (!hasKvOverride && !workerName) {
    return { configPath: WRANGLER_CONFIG_PATH, cleanup: () => {} };
  }

  const parsed = JSON.parse(stripJsoncComments(fs.readFileSync(WRANGLER_CONFIG_PATH, 'utf8')));
  delete parsed.$schema;

  if (workerName) {
    parsed.name = workerName;
  }

  if (hasKvOverride) {
    let matched = false;
    parsed.kv_namespaces = (parsed.kv_namespaces ?? []).map((ns) => {
      if (ns.binding === binding) {
        matched = true;
        return { ...ns, id: kvId };
      }
      return ns;
    });

    if (!matched) {
      throw new Error(`KV binding "${binding}" not found in wrangler.jsonc.`);
    }
  }

  if (typeof parsed.main === 'string') {
    parsed.main = path.resolve(ROOT_DIR, parsed.main);
  }
  if (parsed.assets && typeof parsed.assets.directory === 'string') {
    parsed.assets.directory = path.resolve(ROOT_DIR, parsed.assets.directory);
  }
  if (parsed.build) {
    parsed.build.cwd = ROOT_DIR;
    if (Array.isArray(parsed.build.watch_dir)) {
      parsed.build.watch_dir = parsed.build.watch_dir.map((dir) => path.resolve(ROOT_DIR, dir));
    } else if (typeof parsed.build.watch_dir === 'string') {
      parsed.build.watch_dir = path.resolve(ROOT_DIR, parsed.build.watch_dir);
    }
  }

  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'wingman-wrangler-'));
  const resolvedConfigPath = path.join(tempDir, 'wrangler.json');
  fs.writeFileSync(resolvedConfigPath, `${JSON.stringify(parsed, null, 2)}\n`, {
    mode: 0o600,
    flag: 'wx',
  });

  const cleanup = () => {
    try {
      fs.rmSync(tempDir, { recursive: true, force: true });
    } catch {
      // Best-effort cleanup on exit
    }
  };

  return { configPath: resolvedConfigPath, cleanup };
}
