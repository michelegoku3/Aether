import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { SteamPathWarningModal } from './SteamPathWarningModal';

describe('SteamPathWarningModal', () => {
  it('renders a single Go to Settings action without Later or close chrome', () => {
    const onGoToSettings = vi.fn();
    render(<SteamPathWarningModal onGoToSettings={onGoToSettings} />);

    const buttons = screen.getAllByRole('button');
    expect(buttons).toHaveLength(1);
    expect(buttons[0]).toHaveTextContent('Go to Settings');
    expect(screen.queryByText('Later')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Close' })).toBeNull();

    // Escape and backdrop clicks do not dismiss the mandatory prompt.
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.click(screen.getByRole('presentation'));
    expect(onGoToSettings).not.toHaveBeenCalled();

    fireEvent.click(buttons[0]);
    expect(onGoToSettings).toHaveBeenCalledTimes(1);
  });
});
