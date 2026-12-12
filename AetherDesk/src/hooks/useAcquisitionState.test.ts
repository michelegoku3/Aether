import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ACQUISITION_STATE_EVENT, type AcquisitionSnapshot } from '../constants/library';
import { emitTauriEvent, invokeMock, mockInvokeCommands } from '../test/tauriMocks';
import { useAcquisitionState } from './useAcquisitionState';

const makeSnapshot = (overrides: Partial<AcquisitionSnapshot> = {}): AcquisitionSnapshot => ({
  jobId: 1,
  seq: 1,
  appId: 730,
  kind: 'store-latest',
  provider: 'hubcap',
  phase: 'downloading-package',
  progress: 35,
  message: 'Downloading package from Hubcap...',
  cancellable: true,
  ...overrides,
});

describe('useAcquisitionState', () => {
  it('hydrates an active job on mount and ignores stale out-of-order events', async () => {
    mockInvokeCommands({
      get_acquisition_state: makeSnapshot({ jobId: 2, seq: 3, progress: 60, phase: 'completing-manifests' }),
    });

    const { result } = renderHook(() => useAcquisitionState(730));

    await waitFor(() => expect(result.current.snapshot?.seq).toBe(3));
    expect(result.current.isActive).toBe(true);
    expect(result.current.canCancel).toBe(true);

    // Older job/seq must be ignored.
    act(() => {
      emitTauriEvent(ACQUISITION_STATE_EVENT, makeSnapshot({ jobId: 2, seq: 2, progress: 35 }));
      emitTauriEvent(ACQUISITION_STATE_EVENT, makeSnapshot({ jobId: 1, seq: 99, progress: 100 }));
      emitTauriEvent(ACQUISITION_STATE_EVENT, makeSnapshot({ appId: 440, jobId: 9, seq: 1 }));
    });
    expect(result.current.snapshot?.seq).toBe(3);

    // Point of no return disables cancellation.
    act(() => {
      emitTauriEvent(
        ACQUISITION_STATE_EVENT,
        makeSnapshot({ jobId: 2, seq: 4, phase: 'committing', progress: 88, cancellable: false })
      );
    });
    expect(result.current.snapshot?.phase).toBe('committing');
    expect(result.current.canCancel).toBe(false);

    // Terminal event marks inactive.
    act(() => {
      emitTauriEvent(
        ACQUISITION_STATE_EVENT,
        makeSnapshot({ jobId: 2, seq: 5, phase: 'completed', progress: 100, cancellable: false })
      );
    });
    expect(result.current.isActive).toBe(false);
  });

  it('invokes cancel_acquisition for the active AppID', async () => {
    mockInvokeCommands({
      get_acquisition_state: makeSnapshot({ jobId: 5, seq: 1, cancellable: true }),
      cancel_acquisition: true,
    });

    const { result } = renderHook(() => useAcquisitionState(730));
    await waitFor(() => expect(result.current.canCancel).toBe(true));

    await act(async () => {
      const ok = await result.current.cancel();
      expect(ok).toBe(true);
    });
    expect(invokeMock).toHaveBeenCalledWith('cancel_acquisition', { appId: 730 });
  });
});
