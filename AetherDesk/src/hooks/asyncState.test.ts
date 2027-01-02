import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useLatestRequest, useSingleFlight } from './asyncState';

describe('useLatestRequest', () => {
  it('marks only the newest token as current and discards stale tokens', () => {
    const { result } = renderHook(() => useLatestRequest());

    const first = result.current.begin();
    expect(result.current.isCurrent(first)).toBe(true);

    const second = result.current.begin();
    expect(result.current.isCurrent(first)).toBe(false);
    expect(result.current.isCurrent(second)).toBe(true);

    result.current.invalidate();
    expect(result.current.isCurrent(second)).toBe(false);
  });
});

describe('useSingleFlight', () => {
  it('blocks re-entrant calls synchronously and releases on completion or error', async () => {
    let resolveFirst!: (value: string) => void;
    const firstFn = vi.fn(
      () =>
        new Promise<string>((resolve) => {
          resolveFirst = resolve;
        })
    );
    const secondFn = vi.fn(async () => 'second');

    const { result } = renderHook(() => useSingleFlight());
    expect(result.current.inFlight).toBe(false);

    let firstPromise!: Promise<{ ran: true; value: string } | { ran: false }>;
    let secondResult!: { ran: true; value: string } | { ran: false };

    await act(async () => {
      firstPromise = result.current.run(firstFn);
      secondResult = await result.current.run(secondFn);
    });

    expect(secondResult).toEqual({ ran: false });
    expect(secondFn).not.toHaveBeenCalled();
    expect(result.current.inFlight).toBe(true);

    let firstResult!: { ran: true; value: string } | { ran: false };
    await act(async () => {
      resolveFirst('ok');
      firstResult = await firstPromise;
    });

    expect(firstResult).toEqual({ ran: true, value: 'ok' });
    expect(result.current.inFlight).toBe(false);

    // Must also release after a thrown error.
    await act(async () => {
      await expect(
        result.current.run(async () => {
          throw new Error('boom');
        })
      ).rejects.toThrow('boom');
    });
    expect(result.current.inFlight).toBe(false);
  });
});
