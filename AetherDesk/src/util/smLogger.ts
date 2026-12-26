import { invoke } from '@tauri-apps/api/core';
import type { FrontendLogArgs } from '../types/ui';

type SmLogLevel = FrontendLogArgs['level'];

function hasTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/**
 * Emits a structured frontend state-machine log line to both the WebView
 * console and `desk.log` (via `log_frontend_event` when running inside Tauri).
 *
 * Forwarding is fire-and-forget and silently ignored if IPC is unavailable so
 * logging never interferes with UI state transitions or unit tests.
 */
export function logSm(level: SmLogLevel, machine: string, body: string, module = 'ui'): void {
  const consoleLine = `[sm=${machine}] ${body}`;
  switch (level) {
    case 'debug':
      console.debug(consoleLine);
      break;
    case 'info':
      console.info(consoleLine);
      break;
    case 'warn':
      console.warn(consoleLine);
      break;
    case 'error':
      console.error(consoleLine);
      break;
  }

  if (!hasTauriRuntime()) return;

  const args: FrontendLogArgs = {
    level,
    module,
    message: `sm=${machine} ${body}`,
  };
  void Promise.resolve(invoke('log_frontend_event', args)).catch(() => {});
}
