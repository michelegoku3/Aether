import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const invokeMock = vi.fn();

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import { logSm } from './smLogger';

describe('smLogger', () => {
  const originalWindow = globalThis.window;

  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockResolvedValue(undefined);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    if (originalWindow === undefined) {
      delete (globalThis as { window?: unknown }).window;
    } else {
      delete (originalWindow as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    }
  });

  it('writes to console and skips IPC when not inside Tauri runtime', () => {
    const infoSpy = vi.spyOn(console, 'info').mockImplementation(() => {});
    logSm('info', 'cloud_saves', 'event=OP_START from=idle to=running', 'ui-cloud');

    expect(infoSpy).toHaveBeenCalledWith('[sm=cloud_saves] event=OP_START from=idle to=running');
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it('forwards structured SM events to log_frontend_event inside Tauri runtime', () => {
    const debugSpy = vi.spyOn(console, 'debug').mockImplementation(() => {});
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};

    logSm('debug', 'hubcap_usage', 'event=applied token=2', 'ui-runtime');

    expect(debugSpy).toHaveBeenCalledWith('[sm=hubcap_usage] event=applied token=2');
    expect(invokeMock).toHaveBeenCalledWith('log_frontend_event', {
      level: 'debug',
      module: 'ui-runtime',
      message: 'sm=hubcap_usage event=applied token=2',
    });
  });

  it('swallows IPC rejections without throwing', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    invokeMock.mockRejectedValueOnce(new Error('ipc unavailable'));

    expect(() => logSm('warn', 'appearance_runtime', 'event=error token=1')).not.toThrow();
    await Promise.resolve();
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });
});
