import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { invokeMock, mockInvokeCommands } from '../test/tauriMocks';
import { GameUpdatesModal, type BulkUpdateGame } from './GameUpdatesModal';

const games: BulkUpdateGame[] = [
  { appId: '480', name: 'Spacewar' },
  { appId: '730', name: 'Counter-Strike 2' },
  { appId: '570', name: 'Dota 2' },
];

describe('GameUpdatesModal', () => {
  it('loads update states, filters by search/status, and toggles only selected games', async () => {
    mockInvokeCommands({
      get_lua_game_update_states: [
        { appId: 480, updatesEnabled: true, hasPins: true },
        { appId: 730, updatesEnabled: false, hasPins: true },
        { appId: 570, updatesEnabled: false, hasPins: false },
      ],
      set_lua_game_updates_enabled: 'ok',
    });
    const onStatus = vi.fn();
    const onRefresh = vi.fn();
    const onClose = vi.fn();

    render(<GameUpdatesModal games={games} onStatus={onStatus} onRefresh={onRefresh} onClose={onClose} />);

    await screen.findByText('Spacewar');
    expect(screen.getByText('LUA LIBRARY, 1/2 UPDATES ON')).toBeInTheDocument();
    expect(screen.getByLabelText('Select Dota 2')).toBeDisabled();

    // Filter to Blocked only -> Counter-Strike 2 remains, Spacewar hidden.
    fireEvent.click(screen.getByRole('button', { name: 'All' }));
    expect(screen.getByRole('button', { name: 'Updates On' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Updates On' }));
    expect(screen.getByRole('button', { name: 'Blocked' })).toBeInTheDocument();
    expect(screen.getByText('Counter-Strike 2')).toBeInTheDocument();
    expect(screen.queryByText('Spacewar')).toBeNull();

    // Select Counter-Strike 2 and unblock only it.
    fireEvent.click(screen.getByLabelText('Select Counter-Strike 2'));
    fireEvent.click(screen.getByRole('button', { name: 'Unblock Selected (1)' }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('set_lua_game_updates_enabled', {
        appId: 730,
        enabled: true,
      })
    );
    expect(onRefresh).toHaveBeenCalledTimes(1);
    expect(onStatus).toHaveBeenCalledWith('Unblocked updates for 1 of 1 game.', 'success');
  });
});
