import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ManageCrackModal } from './ManageCrackModal';
import { mockInvokeCommands } from '../test/tauriMocks';
import { ToastViewport } from '../ui/ToastViewport';

const targetGame = { name: 'Alpha', appId: '100' };

const createDeferred = <T,>() => {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

describe('ManageCrackModal', () => {
  beforeEach(() => {
    mockInvokeCommands({
      remove_applied_crack: {
        message: 'Removed 2 crack file(s) from the game and deleted the saved crack backup.',
        warning: null,
      },
    });
  });

  it('removes the applied crack and calls onRemoved', async () => {
    const user = userEvent.setup();
    const onNewCrack = vi.fn();
    const onRemoved = vi.fn();
    const onCancel = vi.fn();

    render(<ManageCrackModal game={targetGame} onNewCrack={onNewCrack} onRemoved={onRemoved} onCancel={onCancel} />);

    await user.click(screen.getByRole('button', { name: 'Remove Crack' }));

    await waitFor(() =>
      expect(onRemoved).toHaveBeenCalledWith(
        'Removed 2 crack file(s) from the game and deleted the saved crack backup.',
        undefined
      )
    );
    expect(onNewCrack).not.toHaveBeenCalled();
    expect(onCancel).not.toHaveBeenCalled();
  });

  it('removes the current crack and calls onNewCrack for a fresh drop flow', async () => {
    const user = userEvent.setup();
    const onNewCrack = vi.fn();
    const onRemoved = vi.fn();

    render(<ManageCrackModal game={targetGame} onNewCrack={onNewCrack} onRemoved={onRemoved} onCancel={vi.fn()} />);

    await user.click(screen.getByRole('button', { name: 'New Crack' }));

    await waitFor(() =>
      expect(onNewCrack).toHaveBeenCalledWith(
        'Removed 2 crack file(s) from the game and deleted the saved crack backup.',
        undefined
      )
    );
    expect(onRemoved).not.toHaveBeenCalled();
  });

  it('styles New Crack as a normal button without primary blue accent', () => {
    render(<ManageCrackModal game={targetGame} onNewCrack={vi.fn()} onRemoved={vi.fn()} onCancel={vi.fn()} />);

    const newCrackBtn = screen.getByRole('button', { name: 'New Crack' });
    expect(newCrackBtn).toHaveClass('uninstall-btn');
    expect(newCrackBtn).not.toHaveClass('uninstall-btn-primary');
  });

  it('forwards the verify-integrity warning when original backups are missing', async () => {
    mockInvokeCommands({
      remove_applied_crack: {
        message: 'Removed 1 crack file(s) from the game and deleted the saved crack backup.',
        warning: 'Verify integrity of game files. Missing originals: steam_api64.dll.',
      },
    });
    const user = userEvent.setup();
    const onRemoved = vi.fn();

    render(<ManageCrackModal game={targetGame} onNewCrack={vi.fn()} onRemoved={onRemoved} onCancel={vi.fn()} />);

    await user.click(screen.getByRole('button', { name: 'Remove Crack' }));

    await waitFor(() =>
      expect(onRemoved).toHaveBeenCalledWith(
        'Removed 1 crack file(s) from the game and deleted the saved crack backup.',
        'Verify integrity of game files. Missing originals: steam_api64.dll.'
      )
    );
  });

  it('locks both actions and close while a removal is in flight', async () => {
    const pending = createDeferred<{ message: string; warning?: string | null }>();
    const removeMock = vi.fn(() => pending.promise);
    mockInvokeCommands({
      remove_applied_crack: removeMock,
    });
    const user = userEvent.setup();
    const onRemoved = vi.fn();

    render(<ManageCrackModal game={targetGame} onNewCrack={vi.fn()} onRemoved={onRemoved} onCancel={vi.fn()} />);

    await user.click(screen.getByRole('button', { name: 'Remove Crack' }));

    expect(screen.getByRole('button', { name: 'New Crack' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Working…' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Close' })).toBeDisabled();

    pending.resolve({ message: 'Done', warning: null });
    await waitFor(() => expect(onRemoved).toHaveBeenCalledWith('Done', undefined));
    expect(removeMock).toHaveBeenCalledTimes(1);
    expect(removeMock).toHaveBeenCalledWith({ appId: 100 });
  });

  it('keeps the modal open and shows an error toast when removal fails', async () => {
    mockInvokeCommands({
      remove_applied_crack: () => Promise.reject(new Error('Target file modified outside Aether')),
    });
    const user = userEvent.setup();
    const onNewCrack = vi.fn();
    const onRemoved = vi.fn();

    render(
      <>
        <ManageCrackModal game={targetGame} onNewCrack={onNewCrack} onRemoved={onRemoved} onCancel={vi.fn()} />
        <ToastViewport />
      </>
    );

    await user.click(screen.getByRole('button', { name: 'New Crack' }));

    await waitFor(() => expect(screen.getByText('Target file modified outside Aether')).toBeInTheDocument());
    expect(onNewCrack).not.toHaveBeenCalled();
    expect(onRemoved).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'New Crack' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Remove Crack' })).toBeEnabled();
  });

  it('cancels without invoking remove_applied_crack', async () => {
    const removeMock = vi.fn();
    mockInvokeCommands({ remove_applied_crack: removeMock });
    const user = userEvent.setup();
    const onCancel = vi.fn();

    render(<ManageCrackModal game={targetGame} onNewCrack={vi.fn()} onRemoved={vi.fn()} onCancel={onCancel} />);

    await user.click(screen.getByRole('button', { name: 'Close' }));
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(removeMock).not.toHaveBeenCalled();
  });
});
