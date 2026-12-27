import { spawnSync } from 'node:child_process';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const root = resolve(scriptDir, '..');
const knipCli = resolve(root, 'node_modules', 'knip', 'bin', 'knip.js');

// Oxc raw transfer reserves a 6 GiB virtual ArrayBuffer. That optimization can
// fail in constrained CI/build environments even for this small project; the
// regular parser path is deterministic and avoids the oversized reservation.
export function runKnip({ args = [], stdio = 'pipe', cwd = root } = {}) {
  return spawnSync(process.execPath, [knipCli, ...args], {
    encoding: stdio === 'pipe' ? 'utf8' : undefined,
    stdio,
    cwd,
    env: { ...process.env, KNIP_DISABLE_RAW_TRANSFER: '1' },
  });
}
