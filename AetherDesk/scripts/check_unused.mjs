import { runKnip } from './knip_runner.mjs';

const result = runKnip({
  args: process.argv.slice(2),
  stdio: 'inherit',
  cwd: process.cwd(),
});

if (result.error) {
  console.error(`[check:unused] Failed to start Knip: ${result.error.message}`);
  process.exit(1);
}
process.exit(result.status ?? 1);
