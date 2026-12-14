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
});
