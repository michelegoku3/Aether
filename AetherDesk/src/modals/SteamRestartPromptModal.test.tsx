import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { SteamRestartPromptModal } from './SteamRestartPromptModal';

describe('SteamRestartPromptModal', () => {
  it('explains why a restart is needed and invokes confirm/cancel handlers', () => {
    const onConfirm = vi.fn();
    const onCancel = vi.fn();
    render(<SteamRestartPromptModal busy={false} onConfirm={onConfirm} onCancel={onCancel} />);

    expect(screen.getByText('Some enabled settings require restarting Steam to take effect.')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Restart Steam' }));
    expect(onConfirm).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('disables actions while a restart is in progress', () => {
    render(<SteamRestartPromptModal busy onConfirm={vi.fn()} onCancel={vi.fn()} />);

    const restartBtn = screen.getByRole('button', { name: 'Restarting…' }) as HTMLButtonElement;
    const cancelBtn = screen.getByRole('button', { name: 'Cancel' }) as HTMLButtonElement;
    expect(restartBtn.disabled).toBe(true);
    expect(cancelBtn.disabled).toBe(true);
  });
});
