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

  it('shows the green steam-safe dot when no Desk/DLL update is pending and respects priority', () => {
    const { container, rerender } = renderSidebar({
      dllUpdateAvailable: false,
      updateIsTest: false,
      steamSafeUpdateAvailable: true,
    });
    expect(container.querySelector('.sidebar-update-dot.steam-safe')).not.toBeNull();

    rerender(
      <Sidebar
        activeTab="home"
        onTabChange={vi.fn()}
        onSteamAction={vi.fn()}
        steamRunning={false}
        dllUpdateAvailable={true}
        updateIsTest={false}
        steamSafeUpdateAvailable={true}
      />
    );
    expect(container.querySelector('.sidebar-update-dot.steam-safe')).toBeNull();
    expect(container.querySelector('.sidebar-update-dot')).not.toBeNull();

    rerender(
      <Sidebar
        activeTab="home"
        onTabChange={vi.fn()}
        onSteamAction={vi.fn()}
        steamRunning={false}
        dllUpdateAvailable={true}
        updateIsTest={true}
        steamSafeUpdateAvailable={true}
      />
    );
    expect(container.querySelector('.sidebar-update-dot.test')).not.toBeNull();
  });

  it('shows the red steam-downgrade dot when downgrade is required and no Desk/DLL update is pending', () => {
    const { container, rerender } = renderSidebar({
      dllUpdateAvailable: false,
      updateIsTest: false,
      steamDowngradeAvailable: true,
    });
    const dot = container.querySelector('.sidebar-update-dot.steam-downgrade');
    expect(dot).not.toBeNull();
    expect(dot?.getAttribute('title')).toMatch(/downgrade/i);

    rerender(
      <Sidebar
        activeTab="home"
        onTabChange={vi.fn()}
        onSteamAction={vi.fn()}
        steamRunning={false}
        dllUpdateAvailable={true}
        updateIsTest={false}
        steamDowngradeAvailable={true}
      />
    );
    expect(container.querySelector('.sidebar-update-dot.steam-downgrade')).toBeNull();
    expect(container.querySelector('.sidebar-update-dot')).not.toBeNull();
  });

  it('disables all navigation buttons and the Steam button when locked', async () => {
    const user = userEvent.setup();
    const onTabChange = vi.fn();
    const onSteamAction = vi.fn();
    renderSidebar({ onTabChange, onSteamAction, locked: true });

    for (const label of ['Home', 'Store', 'Library', 'Backup', 'Aether', 'Settings', 'Logs', 'Start Steam']) {
      const btn = screen.getByRole('button', { name: label });
      expect(btn).toBeDisabled();
      await user.click(btn);
    }

    expect(onTabChange).not.toHaveBeenCalled();
    expect(onSteamAction).not.toHaveBeenCalled();
  });
});
