import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Sidebar } from './Sidebar';

const renderSidebar = (overrides: Partial<React.ComponentProps<typeof Sidebar>> = {}) =>
  render(
    <Sidebar
      activeTab="home"
      onTabChange={vi.fn()}
      onSteamAction={vi.fn()}
      steamRunning={false}
      dllUpdateAvailable={false}
      updateIsTest={false}
      {...overrides}
    />
  );

describe('Sidebar', () => {
  it('switches to the backup tab when Backup is clicked and highlights it when active', async () => {
    const user = userEvent.setup();
    const onTabChange = vi.fn();
    const { rerender } = renderSidebar({ onTabChange });

    const backup = screen.getByRole('button', { name: 'Backup' });
    expect(backup).toBeEnabled();
    expect(backup.className).not.toContain('active');

    await user.click(backup);

    expect(onTabChange).toHaveBeenCalledWith('backup');

    rerender(
      <Sidebar
        activeTab="backup"
        onTabChange={onTabChange}
        onSteamAction={vi.fn()}
        steamRunning={false}
        dllUpdateAvailable={false}
        updateIsTest={false}
      />
    );
    expect(screen.getByRole('button', { name: 'Backup' }).className).toContain('active');
  });
});
