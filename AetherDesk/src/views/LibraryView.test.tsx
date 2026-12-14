import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { LibraryView } from './LibraryView';

vi.mock('../hooks/useLibraryGames', () => ({
  useLibraryGames: () => ({
    games: [
      {
        id: 1091500,
        name: 'Cyberpunk 2077',
        appId: '1091500',
        installDir: 'Cyberpunk 2077',
        libraryPath: 'C:/Steam',
        gamePath: 'C:/Steam/steamapps/common/Cyberpunk 2077',
        installed: true,
        installing: false,
      },
      {
        id: 1245620,
        name: 'ELDEN RING',
        appId: '1245620',
        installDir: 'ELDEN RING',
        libraryPath: 'C:/Steam',
        gamePath: 'C:/Steam/steamapps/common/ELDEN RING',
        installed: false,
        installing: false,
      },
    ],
    isLoading: false,
    isRefreshing: false,
    loadInstalledGames: vi.fn(),
    queryGameState: vi.fn(),
  }),
}));

describe('LibraryView toolbar', () => {
  it('shows "X games" and hides Repair Workshop and Refresh buttons', async () => {
    render(
      <LibraryView active useAlternativeGameCards={false} alternativeCardsOpacity={100} alternativeCardsFade={0} />
    );

    expect(await screen.findByText('2 games')).toBeInTheDocument();

    const repairBtn = screen.getByLabelText('Repair Steam Workshop manifests');
    const refreshBtn = screen.getByLabelText('Refresh library');
    expect(repairBtn).toHaveAttribute('hidden');
    expect(repairBtn).toHaveClass('library-icon-btn--hidden');
    expect(repairBtn).not.toBeVisible();

    expect(refreshBtn).toHaveAttribute('hidden');
    expect(refreshBtn).toHaveClass('library-icon-btn--hidden');
    expect(refreshBtn).not.toBeVisible();

    expect(screen.getByRole('button', { name: 'Manage game updates' })).toBeVisible();
  });
});
