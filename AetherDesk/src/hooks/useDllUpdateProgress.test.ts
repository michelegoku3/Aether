import { act, renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { DLL_UPDATE_PROGRESS_EVENT, type DllUpdateProgress } from '../constants/updates';

let listener: ((event: { payload: DllUpdateProgress }) => void) | null = null;
const unlistenMock = vi.fn();

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn((eventName: string, cb: (event: { payload: DllUpdateProgress }) => void) => {
    if (eventName === DLL_UPDATE_PROGRESS_EVENT) {
      listener = cb;
    }
    return Promise.resolve(unlistenMock);
  }),
}));

import { useDllUpdateProgress } from './useDllUpdateProgress';

describe('useDllUpdateProgress', () => {
  beforeEach(() => {
    listener = null;
    unlistenMock.mockReset();
  });

  it('maps looking-up, downloading, verifying, and installing phases to monotonic progress', async () => {
    const { result, rerender } = renderHook(({ active }) => useDllUpdateProgress(active), {
      initialProps: { active: true },
    });

    await act(async () => {
      await Promise.resolve();
    });

    expect(result.current).toBeNull();
    expect(listener).not.toBeNull();

    act(() => {
      listener?.({ payload: { phase: 'looking-up', downloadedBytes: 0, totalBytes: null } });
    });
    expect(result.current?.phase).toBe('looking-up');
    expect(result.current?.progress).toBe(5);

    act(() => {
      listener?.({ payload: { phase: 'downloading', downloadedBytes: 500, totalBytes: 1000 } });
    });
    expect(result.current?.phase).toBe('downloading');
    expect(result.current?.progress).toBe(42);

    act(() => {
      listener?.({ payload: { phase: 'verifying', downloadedBytes: 0, totalBytes: null } });
    });
    expect(result.current?.progress).toBe(82);

    act(() => {
      listener?.({ payload: { phase: 'installing', downloadedBytes: 0, totalBytes: null } });
    });
    expect(result.current?.progress).toBe(92);

    rerender({ active: false });
    expect(result.current).toBeNull();
    expect(unlistenMock).toHaveBeenCalledTimes(1);
  });
});
