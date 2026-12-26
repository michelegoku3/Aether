import { act, renderHook } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { invokeMock } from '../test/tauriMocks';
import { useHubcapUsage } from './useHubcapUsage';

describe('useHubcapUsage', () => {
  it('discards stale quota responses when a newer key or empty key refresh settles first', async () => {
    let resolveSlow!: (value: unknown) => void;

    invokeMock.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      if (cmd !== 'get_hubcap_usage') return Promise.resolve(undefined);
      if (args?.apiKey === 'slow-key') {
        return new Promise((resolve) => {
          resolveSlow = resolve;
        });
      }
      return Promise.resolve({
        usage: 5,
        limit: 50,
        active: true,
        keyFingerprint: 'fast-fp',
      });
    });

    const { result } = renderHook(() => useHubcapUsage());

    let slowPromise!: Promise<void>;
    let fastPromise!: Promise<void>;
    act(() => {
      slowPromise = result.current.refresh('slow-key');
      fastPromise = result.current.refresh('fast-key');
    });

    await act(async () => {
      await fastPromise;
    });
    expect(result.current.usage.keyFingerprint).toBe('fast-fp');
    expect(result.current.usage.usage).toBe(5);

    await act(async () => {
      resolveSlow({ usage: 24, limit: 25, active: false, keyFingerprint: 'slow-fp' });
      await slowPromise;
    });
    expect(result.current.usage.keyFingerprint).toBe('fast-fp');
    expect(result.current.usage.usage).toBe(5);

    // Clearing the key while a request is in flight must also invalidate the stale response.
    let staleAfterClear!: Promise<void>;
    act(() => {
      staleAfterClear = result.current.refresh('slow-key');
    });
    await act(async () => {
      await result.current.refresh('');
    });
    expect(result.current.usage.hasKey).toBe(false);

    await act(async () => {
      resolveSlow({ usage: 9, limit: 25, active: true, keyFingerprint: 'stale-fp' });
      await staleAfterClear;
    });
    expect(result.current.usage.hasKey).toBe(false);
  });
});
