import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invokeMock } from '../test/tauriMocks';
import { ToastViewport } from './ToastViewport';
import { TOAST_EXIT_MS, toast } from './toastStore';

describe('ToastViewport', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    toast.clear();
  });

  afterEach(() => {
    toast.clear();
    vi.useRealTimers();
  });

  it('renders success and error notifications with matching ARIA roles', () => {
    render(<ToastViewport />);

    act(() => {
      toast.success('Game installed');
      toast.error('Steam path missing');
    });

    expect(screen.getByRole('status')).toHaveTextContent('Game installed');
    expect(screen.getByRole('alert')).toHaveTextContent('Steam path missing');
  });

  it('dismisses a toast when the close button is clicked', () => {
    render(<ToastViewport />);

    act(() => {
      toast.warning('Check manifest pin');
    });

    fireEvent.click(screen.getByRole('button', { name: 'Dismiss notification' }));
    act(() => {
      vi.advanceTimersByTime(TOAST_EXIT_MS);
    });

    expect(screen.queryByText('Check manifest pin')).not.toBeInTheDocument();
  });

  it('pauses auto-dismiss while hovered', () => {
    render(<ToastViewport />);

    act(() => {
      toast.info('Hover me', { duration: 1_500 });
    });

    const item = screen.getByRole('status');
    fireEvent.mouseEnter(item);
    act(() => {
      vi.advanceTimersByTime(5_000);
    });
    expect(screen.getByText('Hover me')).toBeInTheDocument();

    fireEvent.mouseLeave(item);
    act(() => {
      vi.advanceTimersByTime(1_500 + TOAST_EXIT_MS);
    });
    expect(screen.queryByText('Hover me')).not.toBeInTheDocument();
  });

  it('offers Restart as Admin on permission-denied error toasts and invokes relaunch_as_admin', () => {
    invokeMock.mockResolvedValueOnce(undefined);
    render(<ToastViewport />);

    act(() => {
      toast.error('Access denied while writing to Steam folder (os error 5)');
    });

    const action = screen.getByRole('button', { name: 'Restart as Admin' });
    fireEvent.click(action);

    expect(invokeMock).toHaveBeenCalledWith('relaunch_as_admin');
  });

  it('does not offer Restart as Admin when UAC was cancelled by the user', () => {
    render(<ToastViewport />);

    act(() => {
      toast.error('Administrator permission was cancelled.');
    });

    expect(screen.queryByRole('button', { name: 'Restart as Admin' })).not.toBeInTheDocument();
  });
});
