import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { CloudConflictModal } from './CloudConflictModal';
import type { CloudConflictInfo } from '../types/cloud';

const sampleConflict: CloudConflictInfo = {
  appId: 620,
  localSha256: 'aaaa1111bbbb2222cccc3333',
  localUpdatedAt: 1_700_000_100,
  localMachineId: 'pc-desktop',
  remoteSha256: 'dddd4444eeee5555ffff6666',
  remoteUpdatedAt: 1_700_000_200,
  remoteMachineId: 'pc-laptop',
};

describe('CloudConflictModal', () => {
  it('renders local and remote machine metadata and invokes KeepLocal or UseRemote', () => {
    const onResolve = vi.fn();
    const onClose = vi.fn();

    render(
      <CloudConflictModal gameName="Portal 2" conflict={sampleConflict} onResolve={onResolve} onClose={onClose} />
    );

    expect(screen.getByText(/pc-desktop/)).toBeTruthy();
    expect(screen.getByText(/pc-laptop/)).toBeTruthy();
    expect(screen.getByText(/aaaa1111bbbb/)).toBeTruthy();
    expect(screen.getByText(/dddd4444eeee/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Keep local' }));
    expect(onResolve).toHaveBeenCalledWith('keepLocal');

    fireEvent.click(screen.getByRole('button', { name: 'Use remote' }));
    expect(onResolve).toHaveBeenCalledWith('useRemote');
  });

  it('shows live transfer progress and disables dismissal while busy', () => {
    const onResolve = vi.fn();
    const onClose = vi.fn();

    const { container } = render(
      <CloudConflictModal
        gameName="Portal 2"
        conflict={sampleConflict}
        busy
        resolvingChoice="useRemote"
        progress={{
          appId: 620,
          transferredBytes: 5 * 1024 * 1024,
          totalBytes: 10 * 1024 * 1024,
          speedBps: 2 * 1024 * 1024,
          etaSecs: 2,
          currentFile: 'saves/slot1.sav',
        }}
        onResolve={onResolve}
        onClose={onClose}
      />
    );

    expect(screen.getByText(/Restoring remote saves… \(50%\)/)).toBeTruthy();
    expect(screen.getByText(/5\.0 MB \/ 10\.0 MB · 2\.0 MB\/s/)).toBeTruthy();
    expect(screen.getByText('saves/slot1.sav')).toBeTruthy();
    expect(screen.getByRole('progressbar').getAttribute('aria-valuenow')).toBe('50');
    expect(screen.getByRole('button', { name: 'Restoring remote…' })).toBeDisabled();

    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    fireEvent.keyDown(window, { key: 'Escape' });
    const overlay = container.querySelector('.modal-overlay');
    if (overlay) fireEvent.click(overlay);
    expect(onClose).not.toHaveBeenCalled();
  });

  it('shows indeterminate progress when busy before byte totals arrive', () => {
    render(
      <CloudConflictModal
        gameName="Portal 2"
        conflict={sampleConflict}
        busy
        resolvingChoice="keepLocal"
        progress={null}
        onResolve={vi.fn()}
        onClose={vi.fn()}
      />
    );

    expect(screen.getByText('Keeping local saves…')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Keeping local…' })).toBeDisabled();
    expect(screen.getByRole('progressbar').getAttribute('aria-valuenow')).toBeNull();
  });

  it('renders friendly machine names, file counts and formatted sizes when provided', () => {
    render(
      <CloudConflictModal
        gameName="Portal 2"
        conflict={{
          ...sampleConflict,
          localMachineName: 'DESKTOP-ROBERTO',
          localFileCount: 1,
          localTotalBytes: 2048,
          remoteMachineName: 'LAPTOP-ROBERTO',
          remoteFileCount: 4,
          remoteTotalBytes: 9420,
        }}
        onResolve={vi.fn()}
        onClose={vi.fn()}
      />
    );

    expect(screen.getByText('This PC (DESKTOP-ROBERTO)')).toBeTruthy();
    expect(screen.getByText('Cloud (LAPTOP-ROBERTO)')).toBeTruthy();
    expect(screen.getByText('1 file · 2.0 KB')).toBeTruthy();
    expect(screen.getByText('4 files · 9.2 KB')).toBeTruthy();
  });
});
