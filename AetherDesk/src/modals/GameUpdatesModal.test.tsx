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

  it('uses landscape header URLs instead of portrait library_600x900 and advances on error to LUA fallback', async () => {
    localStorage.clear();
    const portraitUrl = 'https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/480/library_600x900_2x.jpg';
    const customHeroUrl = 'https://cdn.example.test/steam/apps/730/library_hero.jpg';
    const gamesWithArt: BulkUpdateGame[] = [
      { appId: '480', name: 'Spacewar', imageUrl: portraitUrl },
      { appId: '730', name: 'Counter-Strike 2', imageUrl: portraitUrl, heroImageUrl: customHeroUrl },
    ];
    mockInvokeCommands({
      get_lua_game_update_states: [
        { appId: 480, updatesEnabled: true, hasPins: true },
        { appId: 730, updatesEnabled: false, hasPins: true },
      ],
    });

    const { container } = render(
      <GameUpdatesModal games={gamesWithArt} onStatus={vi.fn()} onRefresh={vi.fn()} onClose={vi.fn()} />
    );

    await screen.findByText('Spacewar');

    const imgs = () => Array.from(container.querySelectorAll('img.dlc-row-thumb')) as HTMLImageElement[];
    expect(imgs()).toHaveLength(2);

    // Row 1 (no heroImageUrl, only portrait imageUrl) skips library_600x900 and starts on landscape library_header.jpg.
    const firstInitialSrc = imgs()[0].getAttribute('src') ?? '';
    expect(firstInitialSrc).not.toContain('library_600x900');
    expect(firstInitialSrc).toContain('/480/library_header.jpg');

    // Row 2 prefers its landscape heroImageUrl.
    expect(imgs()[1].getAttribute('src')).toBe(customHeroUrl);

    // Firing error on Row 1 advances to the next landscape candidate.
    fireEvent.error(imgs()[0]);
    const secondCandidateSrc = imgs()[0].getAttribute('src') ?? '';
    expect(secondCandidateSrc).not.toBe(firstInitialSrc);
    expect(secondCandidateSrc).toContain('/480/');

    // Exhausting all candidates on Row 1 falls back to the LUA placeholder.
    for (let i = 0; i < 20; i += 1) {
      const current = container.querySelector('.dlc-row img.dlc-row-thumb');
      if (!current || current.getAttribute('src') === customHeroUrl) break;
      fireEvent.error(current);
    }

    expect(container.querySelectorAll('.dlc-row-thumb--empty')).toHaveLength(1);
    expect(container.querySelector('.dlc-row-thumb--empty')?.textContent).toBe('LUA');
  });
});
