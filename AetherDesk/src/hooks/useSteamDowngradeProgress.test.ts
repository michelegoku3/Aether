import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { STEAM_DOWNGRADE_PROGRESS_EVENT, type SteamDowngradeProgress } from '../constants/updates';
import { emitTauriEvent, listenMock } from '../test/tauriMocks';
import { useSteamDowngradeProgress } from './useSteamDowngradeProgress';

describe('useSteamDowngradeProgress', () => {
  beforeEach(() => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.setSystemTime(new Date('2026-01-01T00:00:00Z'));
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('maps download progress into the overall bar and anchors phases', async () => {
    const { result } = renderHook(() => useSteamDowngradeProgress(true));
    await waitFor(() => expect(listenMock).toHaveBeenCalledWith(STEAM_DOWNGRADE_PROGRESS_EVENT, expect.any(Function)));

    act(() =>
      emitTauriEvent<SteamDowngradeProgress>(STEAM_DOWNGRADE_PROGRESS_EVENT, {
        phase: 'downloading',
        completedPackages: 2,
        totalPackages: 4,
        targetBuild: 123456,
      })
    );
    expect(result.current?.progress).toBe(40);
    expect(result.current?.targetBuild).toBe(123456);

    act(() => {
      vi.advanceTimersByTime(3000);
    });
    expect(result.current?.elapsedSeconds).toBe(3);

    act(() =>
      emitTauriEvent<SteamDowngradeProgress>(STEAM_DOWNGRADE_PROGRESS_EVENT, {
        phase: 'verifying',
        completedPackages: 4,
        totalPackages: 4,
        targetBuild: 123456,
      })
    );
    expect(result.current?.progress).toBe(92);
  });

  it('resets and unsubscribes when inactive', async () => {
    const unlisten = vi.fn();
    listenMock.mockResolvedValueOnce(unlisten);

    const { result, rerender } = renderHook(({ active }) => useSteamDowngradeProgress(active), {
      initialProps: { active: true },
    });
    await waitFor(() => expect(listenMock).toHaveBeenCalled());

    rerender({ active: false });
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(result.current).toBeNull();
  });
});
