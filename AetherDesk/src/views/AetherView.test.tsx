import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { emitTauriEvent, invokeMock, mockInvokeCommands } from '../test/tauriMocks';
import { DESK_UPDATE_PROGRESS_EVENT } from '../constants/updates';
import { EXTERNAL_TOOL_PROGRESS_EVENT, type ExternalToolStatus } from '../types/externalTools';
import type { SteamUpdateAdvisory } from '../types/steam';
import { AetherView } from './AetherView';
import { ToastViewport } from '../ui/ToastViewport';

const baseProps = () => ({
  isUpdateAvailable: false,
  isDeskUpdateAvailable: false,
  deskVersion: '1.4.3',
  isDllUpdateTest: false,
  isDeskUpdateTest: false,
  onUpdateComplete: vi.fn(),
  dllStatus: { isInstalled: true, installedVersion: '1.0.0', isSteamBlocked: false },
  onDllStatusChange: vi.fn().mockResolvedValue(undefined),
});

/** Opens the confirm popup (deleteUserData unchecked) and advances until the
 *  residuals probe has decided the next step. */
const openUninstallConfirmAndConfirm = async (residualCount: number, extraCommands: Record<string, unknown> = {}) => {
  mockInvokeCommands({
    get_settings: {},
    probe_aether_steam_residuals: residualCount,
    // Steam closed by default: only the tests that open the Steam gate pass true.
    probe_steam_running: false,
    ...extraCommands,
  });
  render(<AetherView {...baseProps()} />);

  const deskPanel = screen.getByText('AetherDesk', { selector: '.panel-title' }).closest('.aether-panel');
  expect(deskPanel).not.toBeNull();
  await act(async () => {}); // let getSettings resolve

  fireEvent.click(within(deskPanel as HTMLElement).getByRole('button', { name: 'Uninstall' }));
  expect(screen.getByText('Are you sure you want to uninstall AetherDesk?')).toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'Yes' }));
  await act(async () => {}); // flush the residuals probe
};

describe('AetherView desk update progress', () => {
  it('shows one bar for the whole update and no percentage in the text', async () => {
    mockInvokeCommands({
      get_settings: {},
      // Stays pending on purpose: a successful update exits the app, so the
      // promise never resolves in real life either.
      install_aether_desk_update: new Promise(() => {}),
    });
    const { container } = render(<AetherView {...baseProps()} isDeskUpdateAvailable />);
    await act(async () => {}); // let getSettings resolve

    const deskPanel = screen
      .getByText('AetherDesk', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    fireEvent.click(within(deskPanel).getByRole('button', { name: 'Update' }));
    await act(async () => {}); // listener attached

    act(() => {
      emitTauriEvent(DESK_UPDATE_PROGRESS_EVENT, {
        phase: 'downloading',
        downloadedBytes: 45,
        totalBytes: 180,
      });
    });

    expect(screen.getByText('Downloading AetherDesk (0s)')).toBeInTheDocument();
    expect(screen.queryByText(/%/)).not.toBeInTheDocument();
    // A quarter of the download fills the 3-75 band: 21 % of the single bar.
    expect(container.querySelector('.version-progress-fill')).toHaveStyle({ width: '21%' });
    // The bar, not the text, is what assistive tech reads for progress.
    expect(screen.getByRole('progressbar', { name: 'AetherDesk update' })).toHaveAttribute('aria-valuenow', '21');
    // The label sits above the bar; the column order follows the DOM.
    expect(container.querySelector('.aether-update-progress')?.firstElementChild).toHaveClass('version-progress-label');
  });

  it('keeps a preparing line after the status alert expires', async () => {
    vi.useFakeTimers();
    mockInvokeCommands({
      get_settings: {},
      install_aether_desk_update: new Promise(() => {}),
    });
    render(<AetherView {...baseProps()} isDeskUpdateAvailable />);
    await act(async () => {});

    const deskPanel = screen
      .getByText('AetherDesk', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    fireEvent.click(within(deskPanel).getByRole('button', { name: 'Update' }));
    await act(async () => {});

    // The status alert clears after 6 s; the update is still running.
    act(() => {
      vi.advanceTimersByTime(7_000);
    });

    expect(screen.getAllByText('Preparing AetherDesk portable update...')).toHaveLength(1);
    vi.useRealTimers();
  });
});

describe('AetherView uninstall flow', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('shows the Reset Steam path confirm when Steam residuals exist, then resets and uninstalls', async () => {
    await openUninstallConfirmAndConfirm(3, {
      reset_aether_steam_path: 'ok',
      uninstall_aether_desk: 'ok',
    });

    // The Steam-clean prompt is not used by this flow: its title must not be
    // reachable.
    expect(screen.queryByText('Clean Steam first?')).not.toBeInTheDocument();

    // The same gate used by the Reset Path button takes over, countdown included.
    expect(screen.getByText('Resetting the Steam path cannot be undone.')).toBeInTheDocument();
    const yesButton = screen.getByRole('button', { name: /Yes, clean Steam/ });
    expect(yesButton).toBeDisabled();
    expect(yesButton).toHaveTextContent('Yes, clean Steam (10)');

    for (let elapsed = 0; elapsed < 10; elapsed += 1) {
      act(() => {
        vi.advanceTimersByTime(1000);
      });
    }
    expect(yesButton).toBeEnabled();

    await act(async () => {
      fireEvent.click(yesButton);
    });
    await act(async () => {}); // drain the reset + uninstall chain

    expect(invokeMock).toHaveBeenCalledWith('probe_aether_steam_residuals');
    expect(invokeMock).toHaveBeenCalledWith('reset_aether_steam_path', { allowSteamKill: false });
    expect(invokeMock).toHaveBeenCalledWith('uninstall_aether_desk', { deleteUserData: false });
    // The reset already removes steam.cfg: no second IPC has to unblock it.
    expect(invokeMock.mock.calls.filter(([command]) => command === 'unblock_steam_updates')).toHaveLength(0);
  });

  it('lets NO on the reset confirm skip the Steam clean and just uninstall', async () => {
    await openUninstallConfirmAndConfirm(3, { uninstall_aether_desk: 'ok' });

    // In the uninstall flow NO means "skip the clean, still remove AetherDesk".
    fireEvent.click(screen.getByRole('button', { name: 'No, just uninstall' }));
    await act(async () => {}); // drain the uninstall chain

    expect(invokeMock).not.toHaveBeenCalledWith('reset_aether_steam_path');
    expect(invokeMock).toHaveBeenCalledWith('uninstall_aether_desk', { deleteUserData: false });
  });

  it('lets the X dismiss abort the whole uninstall without touching disk', async () => {
    await openUninstallConfirmAndConfirm(3);

    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    await act(async () => {});

    expect(screen.queryByText(/Reset Steam path/)).not.toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith('reset_aether_steam_path');
    expect(invokeMock).not.toHaveBeenCalledWith('uninstall_aether_desk', { deleteUserData: false });
  });
});

const STEAM_CLOSE_LEAD = 'This operation will close Steam. Are you sure?';

describe('AetherView Steam close confirm', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  const aetherDllPanel = () =>
    screen.getByText('AetherDLL', { selector: '.panel-title' }).closest('.aether-panel') as HTMLElement;

  const renderView = async (commands: Record<string, unknown>, dllInstalled = true, isSteamBlocked = false) => {
    mockInvokeCommands({ get_settings: {}, ...commands });
    render(
      <AetherView
        {...baseProps()}
        dllStatus={{
          isInstalled: dllInstalled,
          installedVersion: dllInstalled ? '1.0.0' : 'N/A',
          isSteamBlocked,
        }}
      />
    );
    await act(async () => {}); // let getSettings resolve
  };

  it('asks before closing Steam and leaves the DLLs alone on NO', async () => {
    await renderView({ probe_steam_running: true }, false);

    fireEvent.click(within(aetherDllPanel()).getByRole('button', { name: 'Install' }));
    await act(async () => {});

    expect(screen.getByText(STEAM_CLOSE_LEAD)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'No' }));
    await act(async () => {});

    expect(screen.queryByText(STEAM_CLOSE_LEAD)).not.toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith('install_aether_dll', expect.anything());
  });

  it('installs with the Steam kill allowed after YES', async () => {
    await renderView({ probe_steam_running: true, install_aether_dll: 'installed' }, false);

    fireEvent.click(within(aetherDllPanel()).getByRole('button', { name: 'Install' }));
    await act(async () => {});
    fireEvent.click(screen.getByRole('button', { name: 'Yes' }));
    await act(async () => {});

    expect(invokeMock).toHaveBeenCalledWith('install_aether_dll', { allowSteamKill: true });
    expect(screen.queryByText(STEAM_CLOSE_LEAD)).not.toBeInTheDocument();
  });

  it('skips the popup when Steam is closed', async () => {
    await renderView({ probe_steam_running: false, install_aether_dll: 'installed' }, false);

    fireEvent.click(within(aetherDllPanel()).getByRole('button', { name: 'Install' }));
    await act(async () => {});

    expect(screen.queryByText(STEAM_CLOSE_LEAD)).not.toBeInTheDocument();
    expect(invokeMock).toHaveBeenCalledWith('install_aether_dll', { allowSteamKill: false });
  });

  it('closes Steam before removing the DLLs', async () => {
    await renderView({ probe_steam_running: true, uninstall_aether_dll: 'removed' });

    fireEvent.click(within(aetherDllPanel()).getByRole('button', { name: 'Uninstall' }));
    await act(async () => {});
    expect(screen.getByText(STEAM_CLOSE_LEAD)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Yes' }));
    await act(async () => {});

    expect(invokeMock).toHaveBeenCalledWith('uninstall_aether_dll', { allowSteamKill: true });
  });

  it('closes Steam only after the Reset Path countdown and its own YES', async () => {
    await renderView({ probe_steam_running: true, reset_aether_steam_path: 'ok' });

    fireEvent.click(screen.getByRole('button', { name: 'Reset Path' }));
    for (let elapsed = 0; elapsed < 10; elapsed += 1) {
      act(() => {
        vi.advanceTimersByTime(1000);
      });
    }
    fireEvent.click(screen.getByRole('button', { name: 'Yes, clean Steam' }));
    await act(async () => {});

    expect(screen.getByText(STEAM_CLOSE_LEAD)).toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith('reset_aether_steam_path', expect.anything());

    fireEvent.click(screen.getByRole('button', { name: 'Yes' }));
    await act(async () => {});

    expect(invokeMock).toHaveBeenCalledWith('reset_aether_steam_path', { allowSteamKill: true });
    // The reset deletes steam.cfg itself, so the old extra unblock IPC is gone.
    expect(invokeMock.mock.calls.filter(([command]) => command === 'unblock_steam_updates')).toHaveLength(0);
  });

  it('skips the Steam clean but still uninstalls AetherDesk on NO', async () => {
    await openUninstallConfirmAndConfirm(3, { probe_steam_running: true, uninstall_aether_desk: 'ok' });

    for (let elapsed = 0; elapsed < 10; elapsed += 1) {
      act(() => {
        vi.advanceTimersByTime(1000);
      });
    }
    fireEvent.click(screen.getByRole('button', { name: 'Yes, clean Steam' }));
    await act(async () => {});
    expect(screen.getByText(STEAM_CLOSE_LEAD)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'No' }));
    await act(async () => {});

    expect(invokeMock).not.toHaveBeenCalledWith('reset_aether_steam_path', expect.anything());
    expect(invokeMock).toHaveBeenCalledWith('uninstall_aether_desk', { deleteUserData: false });
  });

  it('closes Steam, cleans the path and uninstalls on YES', async () => {
    await openUninstallConfirmAndConfirm(3, {
      probe_steam_running: true,
      reset_aether_steam_path: 'ok',
      uninstall_aether_desk: 'ok',
    });

    for (let elapsed = 0; elapsed < 10; elapsed += 1) {
      act(() => {
        vi.advanceTimersByTime(1000);
      });
    }
    fireEvent.click(screen.getByRole('button', { name: 'Yes, clean Steam' }));
    await act(async () => {});
    expect(screen.getByText(STEAM_CLOSE_LEAD)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Yes' }));
    await act(async () => {});

    expect(invokeMock).toHaveBeenCalledWith('reset_aether_steam_path', { allowSteamKill: true });
    expect(invokeMock.mock.calls.filter(([command]) => command === 'unblock_steam_updates')).toHaveLength(0);
    expect(invokeMock).toHaveBeenCalledWith('uninstall_aether_desk', { deleteUserData: false });
    expect(screen.queryByText(STEAM_CLOSE_LEAD)).not.toBeInTheDocument();
  });

  it('lets X on the Steam popup abort and re-enable the panel', async () => {
    await renderView({ probe_steam_running: true, install_aether_dll: 'installed' }, false);
    const installButton = within(aetherDllPanel()).getByRole('button', { name: 'Install' });

    fireEvent.click(installButton);
    await act(async () => {});
    expect(screen.getByText(STEAM_CLOSE_LEAD)).toBeInTheDocument();
    expect(installButton).toBeEnabled();

    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    await act(async () => {});

    expect(screen.queryByText(STEAM_CLOSE_LEAD)).not.toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith('install_aether_dll', expect.anything());
    expect(installButton).toBeEnabled();
  });

  it('starts a single operation when the click is repeated during the probe', async () => {
    let answer: ((value: boolean) => void) | undefined;
    const pendingProbe = new Promise<boolean>((resolve) => {
      answer = resolve;
    });
    await renderView({ probe_steam_running: pendingProbe, install_aether_dll: 'installed' }, false);
    const installButton = within(aetherDllPanel()).getByRole('button', { name: 'Install' });

    // Both clicks land before React can re-render the disabled state: the guard
    // has to hold on its own.
    await act(async () => {
      installButton.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      installButton.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      answer?.(false);
    });
    await act(async () => {});

    expect(invokeMock.mock.calls.filter(([command]) => command === 'install_aether_dll')).toHaveLength(1);
  });

  it('asks before closing Steam when Block Update is clicked', async () => {
    await renderView({ probe_steam_running: true, block_steam_updates: 'blocked' });

    fireEvent.click(screen.getByRole('button', { name: 'Block Update' }));
    await act(async () => {});

    expect(screen.getByText(STEAM_CLOSE_LEAD)).toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith('block_steam_updates', expect.anything());

    fireEvent.click(screen.getByRole('button', { name: 'Yes' }));
    await act(async () => {});

    expect(invokeMock).toHaveBeenCalledWith('block_steam_updates', { allowSteamKill: true });
  });

  it('unblocks without a popup when Steam is closed', async () => {
    await renderView({ probe_steam_running: false, unblock_steam_updates: 'unblocked' }, true, true);

    fireEvent.click(screen.getByRole('button', { name: 'Unlock Update' }));
    await act(async () => {});

    expect(screen.queryByText(STEAM_CLOSE_LEAD)).not.toBeInTheDocument();
    expect(invokeMock).toHaveBeenCalledWith('unblock_steam_updates', { allowSteamKill: false });
  });

  it('leaves the update block untouched on NO', async () => {
    await renderView({ probe_steam_running: true, unblock_steam_updates: 'unblocked' }, true, true);

    fireEvent.click(screen.getByRole('button', { name: 'Unlock Update' }));
    await act(async () => {});
    fireEvent.click(screen.getByRole('button', { name: 'No' }));
    await act(async () => {});

    expect(invokeMock.mock.calls.filter(([command]) => command === 'unblock_steam_updates')).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Unlock Update' })).toBeEnabled();
  });

  it('runs one update-block toggle at a time while the probe is pending', async () => {
    let answer: ((value: boolean) => void) | undefined;
    const pendingProbe = new Promise<boolean>((resolve) => {
      answer = resolve;
    });
    await renderView({ probe_steam_running: pendingProbe, block_steam_updates: 'blocked' });
    const toggle = screen.getByRole('button', { name: 'Block Update' });

    await act(async () => {
      toggle.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      toggle.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      answer?.(false);
    });
    await act(async () => {});

    expect(invokeMock.mock.calls.filter(([command]) => command === 'block_steam_updates')).toHaveLength(1);
  });
});

const makeAdvisory = (overrides: Partial<SteamUpdateAdvisory> = {}): SteamUpdateAdvisory => ({
  state: 'update-safe',
  channel: 'stable',
  localBuild: 1700000000,
  latestBuild: 1794536281,
  approvedBuild: 1794536281,
  isBlocked: true,
  minDll: '1.1.1',
  dllUpdateRecommended: false,
  updateAvailable: false,
  downgradeAvailable: false,
  downgradeTargetBuild: null,
  ...overrides,
});

describe('AetherView Steam update advisory indicator', () => {
  it('replaces Block/Unlock with Update + pulsing green dot when updateAvailable is true and invokes downgrade_steam_client', async () => {
    mockInvokeCommands({
      get_settings: {},
      probe_steam_running: false,
      downgrade_steam_client: 'Steam updated to build 1794536281.',
    });
    const onRefreshSteamAdvisory = vi.fn().mockResolvedValue(undefined);
    const { container } = render(
      <AetherView
        {...baseProps()}
        dllStatus={{ isInstalled: true, installedVersion: '1.1.1', isSteamBlocked: true }}
        steamUpdateAdvisory={makeAdvisory({ state: 'update-safe', isBlocked: true, updateAvailable: true })}
        onRefreshSteamAdvisory={onRefreshSteamAdvisory}
      />
    );
    await act(async () => {});

    const steamPanel = screen.getByText('Steam', { selector: '.panel-title' }).closest('.aether-panel') as HTMLElement;
    const buttons = within(steamPanel).getAllByRole('button');
    expect(buttons).toHaveLength(2);
    const updateBtn = within(steamPanel).getByRole('button', { name: 'Update' });
    const dot = container.querySelector('.btn-update-dot.steam-safe');
    expect(dot).not.toBeNull();
    expect(updateBtn.contains(dot)).toBe(true);

    fireEvent.click(updateBtn);
    await act(async () => {});

    expect(invokeMock).toHaveBeenCalledWith('downgrade_steam_client', { allowSteamKill: false });
    expect(onRefreshSteamAdvisory).toHaveBeenCalledWith(true);
  });

  it('shows normal Block/Unlock Update with no dots when neither updateAvailable nor downgradeAvailable is true', async () => {
    mockInvokeCommands({ get_settings: {} });

    for (const advisory of [
      makeAdvisory({ state: 'up-to-date', updateAvailable: false, downgradeAvailable: false }),
      makeAdvisory({ state: 'update-pending-review', updateAvailable: false, downgradeAvailable: false }),
      makeAdvisory({ channel: 'beta', state: 'up-to-date', updateAvailable: false, downgradeAvailable: false }),
    ]) {
      const { container, unmount } = render(
        <AetherView
          {...baseProps()}
          dllStatus={{ isInstalled: true, installedVersion: '1.1.1', isSteamBlocked: true }}
          steamUpdateAdvisory={advisory}
        />
      );
      await act(async () => {});
      const steamPanel = screen
        .getByText('Steam', { selector: '.panel-title' })
        .closest('.aether-panel') as HTMLElement;
      expect(within(steamPanel).getAllByRole('button')).toHaveLength(2);
      expect(within(steamPanel).getByRole('button', { name: 'Unlock Update' })).toBeTruthy();
      expect(container.querySelector('.btn-update-dot.steam-safe')).toBeNull();
      expect(container.querySelector('.btn-update-dot.steam-downgrade')).toBeNull();
      unmount();
    }
  });

  it('refreshes the steam advisory after toggling the update block', async () => {
    mockInvokeCommands({
      get_settings: {},
      probe_steam_running: false,
      unblock_steam_updates: 'unblocked',
    });
    const onRefreshSteamAdvisory = vi.fn().mockResolvedValue(undefined);
    render(
      <AetherView
        {...baseProps()}
        dllStatus={{ isInstalled: true, installedVersion: '1.1.1', isSteamBlocked: true }}
        steamUpdateAdvisory={makeAdvisory({ state: 'up-to-date', updateAvailable: false })}
        onRefreshSteamAdvisory={onRefreshSteamAdvisory}
      />
    );
    await act(async () => {});

    fireEvent.click(screen.getByRole('button', { name: 'Unlock Update' }));
    await act(async () => {});

    expect(onRefreshSteamAdvisory).toHaveBeenCalledWith(false);
  });

  it('replaces Block/Unlock with Downgrade + pulsing red dot when downgradeAvailable is true and keeps 2 buttons', async () => {
    mockInvokeCommands({
      get_settings: {},
      probe_steam_running: false,
      downgrade_steam_client: 'Steam downgraded to build 1794536281.',
    });
    const onRefreshSteamAdvisory = vi.fn().mockResolvedValue(undefined);
    const { container } = render(
      <AetherView
        {...baseProps()}
        dllStatus={{ isInstalled: true, installedVersion: '1.1.1', isSteamBlocked: true }}
        steamUpdateAdvisory={makeAdvisory({
          state: 'local-ahead',
          localBuild: 1800000000,
          downgradeAvailable: true,
          downgradeTargetBuild: 1794536281,
        })}
        onRefreshSteamAdvisory={onRefreshSteamAdvisory}
      />
    );
    await act(async () => {});

    const steamPanel = screen.getByText('Steam', { selector: '.panel-title' }).closest('.aether-panel') as HTMLElement;
    expect(within(steamPanel).getAllByRole('button')).toHaveLength(2);
    const downgradeBtn = within(steamPanel).getByRole('button', { name: 'Downgrade' });
    const redDot = container.querySelector('.btn-update-dot.steam-downgrade');
    expect(redDot).not.toBeNull();
    expect(downgradeBtn.contains(redDot)).toBe(true);

    fireEvent.click(downgradeBtn);
    await act(async () => {});

    expect(invokeMock).toHaveBeenCalledWith('downgrade_steam_client', { allowSteamKill: false });
    expect(onRefreshSteamAdvisory).toHaveBeenCalledWith(true);
  });

  it('enables Update with an update dot when AetherDLL is installed with N/A version', async () => {
    mockInvokeCommands({ get_settings: {} });
    render(
      <AetherView
        {...baseProps()}
        dllStatus={{ isInstalled: true, installedVersion: 'N/A', isSteamBlocked: false }}
        isUpdateAvailable={true}
      />
    );
    await act(async () => {});

    const dllPanel = screen
      .getByText('AetherDLL', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    expect(dllPanel.querySelector('.panel-meta')?.textContent).toBe('N/A');
    const updateBtn = within(dllPanel).getByRole('button', { name: 'Update' });
    expect(updateBtn).not.toBeDisabled();
    expect(updateBtn.querySelector('.btn-update-dot')).not.toBeNull();
  });
});

describe('AetherView Steam build badge', () => {
  const steamMetaText = () => {
    const steamPanel = screen.getByText('Steam', { selector: '.panel-title' }).closest('.aether-panel') as HTMLElement;
    return steamPanel.querySelector('.panel-meta')?.textContent ?? null;
  };

  it('shows s<build> for stable channel and b<build> for beta channel', async () => {
    mockInvokeCommands({ get_settings: {} });
    const { rerender } = render(
      <AetherView {...baseProps()} steamUpdateAdvisory={makeAdvisory({ channel: 'stable', localBuild: 1794536281 })} />
    );
    await act(async () => {});
    expect(steamMetaText()).toBe('s1794536281');

    rerender(
      <AetherView {...baseProps()} steamUpdateAdvisory={makeAdvisory({ channel: 'beta', localBuild: 1797035034 })} />
    );
    await act(async () => {});
    expect(steamMetaText()).toBe('b1797035034');
  });

  it('shows ellipsis while resolving and N/A when channel or build is unknown', async () => {
    mockInvokeCommands({ get_settings: {} });
    const { rerender } = render(<AetherView {...baseProps()} steamUpdateAdvisory={null} />);
    await act(async () => {});
    expect(steamMetaText()).toBe('…');

    rerender(
      <AetherView {...baseProps()} steamUpdateAdvisory={makeAdvisory({ channel: 'unknown', localBuild: 1794536281 })} />
    );
    await act(async () => {});
    expect(steamMetaText()).toBe('N/A');

    rerender(
      <AetherView {...baseProps()} steamUpdateAdvisory={makeAdvisory({ channel: 'stable', localBuild: null })} />
    );
    await act(async () => {});
    expect(steamMetaText()).toBe('N/A');
  });
});

describe('AetherView full UI lock during updates', () => {
  it('locks all buttons and reports activeUpdate during Steam update, then unlocks on completion', async () => {
    let resolveSync!: (value: string) => void;
    const syncPromise = new Promise<string>((resolve) => {
      resolveSync = resolve;
    });
    mockInvokeCommands({
      get_settings: {},
      probe_steam_running: false,
      downgrade_steam_client: () => syncPromise,
    });
    const onUiLockChange = vi.fn();
    const onActiveUpdateChange = vi.fn();

    render(
      <AetherView
        {...baseProps()}
        isDeskUpdateAvailable={true}
        isUpdateAvailable={true}
        steamUpdateAdvisory={makeAdvisory({
          state: 'update-safe',
          updateAvailable: true,
          approvedBuild: 1797451042,
        })}
        onUiLockChange={onUiLockChange}
        onActiveUpdateChange={onActiveUpdateChange}
      />
    );
    await act(async () => {});

    const steamPanel = screen.getByText('Steam', { selector: '.panel-title' }).closest('.aether-panel') as HTMLElement;
    const updateBtn = within(steamPanel).getByRole('button', { name: 'Update' });
    fireEvent.click(updateBtn);

    await waitFor(() => expect(onActiveUpdateChange).toHaveBeenCalledWith('steam-update'));
    expect(onUiLockChange).toHaveBeenCalledWith(true);
    expect(updateBtn).toBeDisabled();
    expect(within(steamPanel).getByRole('button', { name: 'Reset Path' })).toBeEnabled();

    await act(async () => {
      resolveSync('Steam updated to build 1797451042');
      await syncPromise;
    });

    await waitFor(() => expect(onUiLockChange).toHaveBeenLastCalledWith(false));
    expect(onActiveUpdateChange).toHaveBeenLastCalledWith(null);
  });

  it('locks all buttons during AetherDesk update and releases lock on failure', async () => {
    let rejectUpdate!: (err: string) => void;
    const updatePromise = new Promise<string>((_resolve, reject) => {
      rejectUpdate = reject;
    });
    mockInvokeCommands({
      get_settings: {},
      install_aether_desk_update: () => updatePromise,
    });
    const onUiLockChange = vi.fn();
    const onActiveUpdateChange = vi.fn();

    render(
      <>
        <AetherView
          {...baseProps()}
          isDeskUpdateAvailable={true}
          onUiLockChange={onUiLockChange}
          onActiveUpdateChange={onActiveUpdateChange}
        />
        <ToastViewport />
      </>
    );
    await act(async () => {});

    const deskPanel = screen
      .getByText('AetherDesk', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    const deskUpdateBtn = within(deskPanel).getByRole('button', { name: 'Update' });
    fireEvent.click(deskUpdateBtn);

    await waitFor(() => expect(onActiveUpdateChange).toHaveBeenCalledWith('desk-update'));
    expect(onUiLockChange).toHaveBeenCalledWith(true);
    expect(deskUpdateBtn).toBeDisabled();

    // Non-active buttons stay clickable and show an explanatory toast.
    const deskUninstallBtn = within(deskPanel).getByRole('button', { name: 'Uninstall' });
    expect(deskUninstallBtn).toBeEnabled();
    fireEvent.click(deskUninstallBtn);
    expect(await screen.findByText('Wait for the current operation to finish.')).toBeInTheDocument();

    await act(async () => {
      rejectUpdate('network error');
      await updatePromise.catch(() => {});
    });

    await waitFor(() => expect(onUiLockChange).toHaveBeenLastCalledWith(false));
    expect(onActiveUpdateChange).toHaveBeenLastCalledWith(null);
  });

  it('releases UI lock when Steam close confirmation modal is cancelled', async () => {
    mockInvokeCommands({
      get_settings: {},
      probe_steam_running: true,
    });
    const onUiLockChange = vi.fn();
    const onActiveUpdateChange = vi.fn();

    render(
      <AetherView
        {...baseProps()}
        isUpdateAvailable={true}
        onUiLockChange={onUiLockChange}
        onActiveUpdateChange={onActiveUpdateChange}
      />
    );
    await act(async () => {});

    const dllPanel = screen
      .getByText('AetherDLL', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    fireEvent.click(within(dllPanel).getByRole('button', { name: 'Update' }));

    await waitFor(() => expect(screen.getByRole('button', { name: 'No' })).toBeInTheDocument());
    expect(onUiLockChange).toHaveBeenCalledWith(true);
    expect(onActiveUpdateChange).not.toHaveBeenCalledWith('dll-update');

    fireEvent.click(screen.getByRole('button', { name: 'No' }));
    await waitFor(() => expect(onUiLockChange).toHaveBeenLastCalledWith(false));
  });
});

const makeExternalTools = (
  overrides: Partial<Record<ExternalToolStatus['toolId'], Partial<ExternalToolStatus>>> = {}
): ExternalToolStatus[] => {
  const base: ExternalToolStatus[] = [
    {
      toolId: 'steamless',
      displayName: 'Steamless',
      state: 'ready',
      installedVersion: 'v3.1.0.5',
      requiredVersion: 'v3.1.0.5',
      downloadSizeBytes: 610_646,
    },
    {
      toolId: 'uco2',
      displayName: 'UCOnline2',
      state: 'missing',
      installedVersion: null,
      requiredVersion: 'v1.19.8',
      downloadSizeBytes: 1_107_149,
    },
    {
      toolId: 'ludusavi',
      displayName: 'Ludusavi',
      state: 'ready',
      installedVersion: 'v0.31.0',
      requiredVersion: 'v0.31.0',
      downloadSizeBytes: 13_802_820,
    },
    {
      toolId: 'rclone',
      displayName: 'rclone',
      state: 'missing',
      installedVersion: null,
      requiredVersion: 'v1.76.1',
      downloadSizeBytes: 31_728_496,
    },
  ];
  return base.map((item) => ({ ...item, ...(overrides[item.toolId] ?? {}) }));
};

describe('AetherView carousel and external tools', () => {
  it('starts centered on Core without section subtitles and navigates circularly across 3 pages', async () => {
    mockInvokeCommands({
      get_settings: {},
      get_all_external_tools_status: makeExternalTools(),
    });
    const { container } = render(<AetherView {...baseProps()} />);
    await act(async () => {});

    // Starts on center page (index 1: Core) with fixed progress slot mounted and no subtitle.
    expect(container.querySelector('.aether-subtitle')).toBeNull();
    expect(container.querySelector('.aether-progress-slot')).not.toBeNull();
    expect(screen.getByText('AetherDesk', { selector: '.panel-title' })).toBeInTheDocument();
    const tabs = screen.getAllByRole('tab');
    expect(tabs).toHaveLength(3);
    expect(tabs[1]).toHaveAttribute('aria-label', 'Core');
    expect(tabs[1]).toHaveAttribute('aria-selected', 'true');

    // Left arrow from Core (1) -> Game Tools (0)
    fireEvent.click(screen.getByRole('button', { name: 'Previous page' }));
    expect(screen.getByText('Steamless', { selector: '.panel-title' })).toBeInTheDocument();
    expect(screen.getByText('UCOnline2', { selector: '.panel-title' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Game Tools' })).toHaveAttribute('aria-selected', 'true');

    // Circular wrap: Left arrow from Game Tools (0) -> Backup & Cloud (2)
    fireEvent.click(screen.getByRole('button', { name: 'Previous page' }));
    expect(screen.getByText('Ludusavi', { selector: '.panel-title' })).toBeInTheDocument();
    expect(screen.getByText('rclone', { selector: '.panel-title' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Backup & Cloud' })).toHaveAttribute('aria-selected', 'true');

    // Circular wrap: Right arrow from Backup & Cloud (2) -> Game Tools (0)
    fireEvent.click(screen.getByRole('button', { name: 'Next page' }));
    expect(screen.getByText('Steamless', { selector: '.panel-title' })).toBeInTheDocument();

    // Keyboard navigation right -> Core (1), right -> Backup & Cloud (2), direct dot jump -> Core (1)
    fireEvent.keyDown(window, { key: 'ArrowRight' });
    expect(screen.getByText('AetherDesk', { selector: '.panel-title' })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'ArrowRight' });
    expect(screen.getByText('Ludusavi', { selector: '.panel-title' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('tab', { name: 'Core' }));
    expect(screen.getByText('AetherDesk', { selector: '.panel-title' })).toBeInTheDocument();
  });

  it('shows cyan update dot on the arrow pointing to an outdated tool page and clears it upon navigating there', async () => {
    mockInvokeCommands({
      get_settings: {},
      get_all_external_tools_status: makeExternalTools({
        uco2: { state: 'outdated', installedVersion: 'v1.19.3' },
        rclone: { state: 'outdated', installedVersion: 'v1.70.0' },
      }),
    });
    render(<AetherView {...baseProps()} />);
    await act(async () => {});

    const prevBtn = screen.getByRole('button', { name: 'Previous page' });
    const nextBtn = screen.getByRole('button', { name: 'Next page' });

    // On Core (center, page 1): Prev -> Game Tools (outdated UCOnline2), Next -> Backup & Cloud (outdated rclone).
    expect(prevBtn.querySelector('.btn-update-dot')).not.toBeNull();
    expect(nextBtn.querySelector('.btn-update-dot')).not.toBeNull();

    // Move to Game Tools (page 0): Prev -> Backup & Cloud (outdated), Next -> Core (no update).
    fireEvent.click(prevBtn);
    expect(prevBtn.querySelector('.btn-update-dot')).not.toBeNull();
    expect(nextBtn.querySelector('.btn-update-dot')).toBeNull();
    // Outdated tool meta shows only the installed version (matching Core panels).
    const ucoPanel = screen
      .getByText('UCOnline2', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    expect(ucoPanel.querySelector('.panel-meta')?.textContent).toBe('v1.19.3');
    expect(within(ucoPanel).getByRole('button', { name: 'Update' })).toHaveAttribute(
      'title',
      'Update UCOnline2 to v1.19.8'
    );

    // Move to Backup & Cloud (page 2): Prev -> Core (no update), Next -> Game Tools (outdated).
    fireEvent.click(prevBtn);
    expect(prevBtn.querySelector('.btn-update-dot')).toBeNull();
    expect(nextBtn.querySelector('.btn-update-dot')).not.toBeNull();
  });

  it('renders inline progress bar while AetherDLL is installing', async () => {
    let resolveInstall!: (value: string) => void;
    const installPromise = new Promise<string>((resolve) => {
      resolveInstall = resolve;
    });
    mockInvokeCommands({
      get_settings: {},
      get_all_external_tools_status: makeExternalTools(),
      probe_steam_running: false,
      install_aether_dll: () => installPromise,
    });
    const { container } = render(
      <>
        <AetherView
          {...baseProps()}
          dllStatus={{ isInstalled: false, installedVersion: 'N/A', isSteamBlocked: false }}
        />
        <ToastViewport />
      </>
    );
    await act(async () => {});

    const dllPanel = screen
      .getByText('AetherDLL', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    fireEvent.click(within(dllPanel).getByRole('button', { name: 'Install' }));
    await act(async () => {});

    expect(screen.getByText('Preparing AetherDLL install...')).toBeInTheDocument();

    act(() => {
      emitTauriEvent('dll-update://progress', {
        phase: 'downloading',
        downloadedBytes: 500_000,
        totalBytes: 1_000_000,
      });
    });

    expect(screen.getByText(/Downloading AetherDLL/i)).toBeInTheDocument();
    expect(container.querySelector('.version-progress-fill')).toHaveStyle({ width: '42%' });

    await act(async () => {
      resolveInstall('AetherDLL dll-1.2.0 installed into Steam.');
      await installPromise;
    });

    expect(container.querySelector('.version-progress')).toBeNull();
  });

  it('installs with inline progress bar and uninstalls an external tool', async () => {
    let resolveInstall!: (status: ExternalToolStatus) => void;
    const installPromise = new Promise<ExternalToolStatus>((resolve) => {
      resolveInstall = resolve;
    });
    const updatedUco2: ExternalToolStatus = {
      toolId: 'uco2',
      displayName: 'UCOnline2',
      state: 'ready',
      installedVersion: 'v1.19.8',
      requiredVersion: 'v1.19.8',
      downloadSizeBytes: 1_107_149,
    };
    const removedUco2: ExternalToolStatus = {
      ...updatedUco2,
      state: 'missing',
      installedVersion: null,
    };

    mockInvokeCommands({
      get_settings: {},
      get_all_external_tools_status: makeExternalTools(),
      install_external_tool: () => installPromise,
      uninstall_external_tool: () => removedUco2,
    });

    const { container } = render(
      <>
        <AetherView {...baseProps()} />
        <ToastViewport />
      </>
    );
    await act(async () => {});

    fireEvent.click(screen.getByRole('tab', { name: 'Game Tools' }));

    const ucoPanel = screen
      .getByText('UCOnline2', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    fireEvent.click(within(ucoPanel).getByRole('button', { name: 'Install' }));
    await act(async () => {});

    act(() => {
      emitTauriEvent(EXTERNAL_TOOL_PROGRESS_EVENT, {
        toolId: 'uco2',
        phase: 'downloading',
        downloadedBytes: 553_574,
        totalBytes: 1_107_149,
      });
    });

    expect(screen.getByText(/UCOnline2: Downloading/i)).toBeInTheDocument();
    expect(container.querySelector('.version-progress-fill')).toHaveStyle({ width: '47%' });

    await act(async () => {
      resolveInstall(updatedUco2);
      await installPromise;
    });

    expect(invokeMock).toHaveBeenCalledWith('install_external_tool', { toolId: 'uco2' });
    expect(within(ucoPanel).getByRole('button', { name: 'Installed' })).toBeDisabled();
    expect(within(ucoPanel).getByText('v1.19.8')).toBeInTheDocument();

    // Now uninstall UCOnline2.
    fireEvent.click(within(ucoPanel).getByRole('button', { name: 'Uninstall' }));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('uninstall_external_tool', { toolId: 'uco2' }));
    expect(within(ucoPanel).getByRole('button', { name: 'Install' })).toBeEnabled();
    expect(within(ucoPanel).getByText('N/A')).toBeInTheDocument();
  });

  it('ignores keyboard page switching while a confirmation modal is open', async () => {
    mockInvokeCommands({
      get_settings: {},
      get_all_external_tools_status: makeExternalTools(),
    });
    render(<AetherView {...baseProps()} />);
    await act(async () => {});

    const deskPanel = screen
      .getByText('AetherDesk', { selector: '.panel-title' })
      .closest('.aether-panel') as HTMLElement;
    fireEvent.click(within(deskPanel).getByRole('button', { name: 'Uninstall' }));
    expect(screen.getByText('Are you sure you want to uninstall AetherDesk?')).toBeInTheDocument();

    fireEvent.keyDown(window, { key: 'ArrowRight' });
    expect(screen.getByRole('tab', { name: 'Core' })).toHaveAttribute('aria-selected', 'true');
  });
});
