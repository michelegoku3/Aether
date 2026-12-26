import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { OnlinePanel } from './OnlinePanel';
import type { LibraryActionGame } from './LibraryGameActionsModal';
import { invokeMock } from '../test/tauriMocks';
import { ToastViewport } from '../ui/ToastViewport';

const CONFIRM_TEXT =
  'No recovery journal found. AetherDesk can remove the known UCOnline2 files, but some legitimate game files may also be removed. You can easily restore them by verifying the game file integrity.\n\nContinue?';
const WARNING_TEXT =
  'UCO2 files were removed. Some legitimate game files may also be removed. You can easily restore them by verifying the game file integrity: Steam > Library > Verify integrity of game files.';

const game: LibraryActionGame = {
  id: 100,
  name: 'Game 100',
  appId: '100',
  installDir: '',
  libraryPath: '',
  gamePath: 'C:\\Game',
  installed: true,
  installing: false,
};

const plan = {
  detection: {
    gameRoot: 'C:\\Game',
    engine: 'unity' as const,
    arch: 'x64' as const,
    gameExe: 'C:\\Game\\Game.exe',
    unityDataDir: null,
    steamApiDir: 'C:\\Game',
    iniDir: 'C:\\Game',
    backends: { photon: 'none' as const, photonVoice: false, eos: false, playfab: false, coherence: false },
    conflicts: [],
    steamlessApplied: false,
    steamstubDetected: false,
    warnings: [],
  },
  prerequisites: { bundleOk: true, bundleVersion: '1.0', steamApiDirWritable: true, errors: [] },
  current: null,
  notices: [],
};

const enabledStatus = {
  state: 'enabled' as const,
  record: {
    appId: 100,
    enabledAt: 0,
    bundleVersion: '1.0',
    ogAppId: 100,
    spoofAppId: 480,
    iniPath: 'C:\\Game\\union-crax.ini',
    steamApiPath: 'C:\\Game\\steam_api64.dll',
    arch: 'x64' as const,
    backendsDeployed: [],
    backupDir: 'C:\\Data\\backup\\100',
    overlayProxyPath: null,
  },
};

const disableCalls: Array<{ confirmCleanup?: boolean }> = [];

beforeEach(() => {
  disableCalls.length = 0;
  invokeMock.mockImplementation(async (cmd: string, args?: { confirmCleanup?: boolean }) => {
    switch (cmd) {
      case 'plan_online':
        return plan;
      case 'get_online_status':
        return enabledStatus;
      case 'get_online_preferences':
        return null;
      case 'disable_online':
        disableCalls.push({ confirmCleanup: args?.confirmCleanup });
        if (args?.confirmCleanup) {
          return {
            success: true,
            message: 'Online disabled: UCOnline2 files removed without a recovery journal.',
            record: null,
            confirmationRequired: false,
            warning: WARNING_TEXT,
          };
        }
        return { success: false, message: CONFIRM_TEXT, record: null, confirmationRequired: true, warning: null };
      default:
        throw new Error(`unexpected command ${cmd}`);
    }
  });
});

const disabledStatus = { state: 'disabled' as const, record: null };

describe('OnlinePanel enable warnings', () => {
  it('reports a presence warning without turning a successful enable into an error', async () => {
    const user = userEvent.setup();
    invokeMock.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'plan_online':
          return plan;
        case 'get_online_status':
          return disabledStatus;
        case 'get_online_preferences':
          return null;
        case 'get_external_tool_status':
          return {
            toolId: 'uco2',
            displayName: 'UCOnline2',
            state: 'ready',
            installedVersion: 'v1.19.8',
            requiredVersion: 'v1.19.8',
            downloadSizeBytes: 1_042_103,
          };
        case 'enable_online':
          return {
            success: true,
            message: 'Online enabled.',
            record: enabledStatus.record,
            confirmationRequired: false,
            warning: 'Online files deployed, presence configuration incomplete: denied',
          };
        default:
          throw new Error(`unexpected command ${cmd}`);
      }
    });
    render(
      <>
        <OnlinePanel game={game} onClose={vi.fn()} />
        <ToastViewport />
      </>
    );

    await user.click(await screen.findByRole('button', { name: 'Enable' }));

    const warning = await screen.findByText(/presence configuration incomplete/);
    // The result is rendered in the global top-center toast viewport.
    expect(warning.closest('.toast-item--warning')).not.toBeNull();
    // The deployment succeeded: the toast reports it and adds the warning.
    expect(screen.getByText(/Online enabled\./)).toBeInTheDocument();
  });
});

describe('OnlinePanel journal-less disable', () => {
  it('confirms before cleaning and reports the verify-integrity warning', async () => {
    const user = userEvent.setup();
    render(<OnlinePanel game={game} onClose={vi.fn()} />);

    const disable = await screen.findByRole('button', { name: 'Disable' });
    await user.click(disable);

    // First call asks for confirmation and deletes nothing.
    await screen.findByText(/No recovery journal found/);
    expect(disableCalls).toEqual([{ confirmCleanup: false }]);

    await user.click(screen.getByRole('button', { name: 'Continue' }));

    // Second call performs the cleanup and surfaces the warning popup.
    await screen.findByText(WARNING_TEXT);
    expect(disableCalls).toEqual([{ confirmCleanup: false }, { confirmCleanup: true }]);

    await user.click(screen.getByText('Close'));
    await waitFor(() => expect(screen.queryByText(WARNING_TEXT)).not.toBeInTheDocument());
  });

  it('cancelling the confirmation keeps the panel and never cleans up', async () => {
    const user = userEvent.setup();
    render(<OnlinePanel game={game} onClose={vi.fn()} />);

    await user.click(await screen.findByRole('button', { name: 'Disable' }));
    await screen.findByText(/No recovery journal found/);

    await user.click(screen.getByRole('button', { name: 'Cancel' }));

    await waitFor(() => expect(screen.queryByText(/No recovery journal found/)).not.toBeInTheDocument());
    expect(disableCalls).toEqual([{ confirmCleanup: false }]);
    expect(screen.getByRole('button', { name: 'Disable' })).toBeEnabled();
  });

  it('keeps the Disable button visually active when broken even if UCOnline2 bundle is not installed', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'plan_online':
          return {
            ...plan,
            prerequisites: {
              bundleOk: false,
              bundleVersion: null,
              steamApiDirWritable: true,
              errors: ['UCOnline2 (v1.19.8) is not installed.'],
            },
          };
        case 'get_online_status':
          return { state: 'broken' as const, record: null };
        case 'get_online_preferences':
          return null;
        default:
          throw new Error(`unexpected command ${cmd}`);
      }
    });

    render(<OnlinePanel game={game} onClose={vi.fn()} />);

    const disable = await screen.findByRole('button', { name: 'Disable' });
    expect(disable).toBeEnabled();
    expect(disable).not.toHaveClass('op-btn--disabled');
  });

  it('suppresses the Plan unavailable error toast when post-cleanup refresh cannot detect steam_api', async () => {
    const user = userEvent.setup();
    let cleaned = false;
    invokeMock.mockImplementation(async (cmd: string, args?: { confirmCleanup?: boolean }) => {
      switch (cmd) {
        case 'plan_online':
          if (cleaned) {
            throw 'Could not identify the game: found none of steam_api(64).dll';
          }
          return plan;
        case 'get_online_status':
          return cleaned ? disabledStatus : { state: 'broken' as const, record: null };
        case 'get_online_preferences':
          return null;
        case 'disable_online':
          if (args?.confirmCleanup) {
            cleaned = true;
            return {
              success: true,
              message: 'Online disabled: UCOnline2 files removed without a recovery journal.',
              record: null,
              confirmationRequired: false,
              warning: WARNING_TEXT,
            };
          }
          return { success: false, message: CONFIRM_TEXT, record: null, confirmationRequired: true, warning: null };
        default:
          throw new Error(`unexpected command ${cmd}`);
      }
    });

    render(
      <>
        <OnlinePanel game={game} onClose={vi.fn()} />
        <ToastViewport />
      </>
    );

    await user.click(await screen.findByRole('button', { name: 'Disable' }));
    await screen.findByText(/No recovery journal found/);
    await user.click(screen.getByRole('button', { name: 'Continue' }));

    await screen.findByText(WARNING_TEXT);
    expect(screen.queryByText(/Plan unavailable/)).not.toBeInTheDocument();
  });
});

describe('OnlinePanel v1.20.23 controls', () => {
  it('renders dynamic overlay proxy name (winmm.dll for Unreal) and v1.20.23 settings', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'plan_online':
          return {
            ...plan,
            detection: {
              ...plan.detection,
              engine: 'unreal' as const,
              steamApiPaths: ['C:\\Game\\steam_api64.dll', 'C:\\Game\\ThirdParty\\steam_api64.dll'],
              overlayProxyName: 'winmm.dll',
            },
          };
        case 'get_online_status':
          return disabledStatus;
        case 'get_online_preferences':
          return null;
        default:
          throw new Error(`unexpected command ${cmd}`);
      }
    });

    render(<OnlinePanel game={game} onClose={vi.fn()} />);

    expect(await screen.findByText('Early overlay proxy (winmm.dll)')).toBeInTheDocument();
    expect(screen.getByText('Isolate cloud saves locally (LocalSaves)')).toBeInTheDocument();
    expect(screen.getByText('Force game ownership (ForceOwnership)')).toBeInTheDocument();
    expect(screen.getByText(/\+1 more copy/)).toBeInTheDocument();
  });

  it('locks Aether-managed flags and exposes RealFriendGame and Photon Bolt controls', async () => {
    const user = userEvent.setup();
    invokeMock.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'plan_online':
          return {
            ...plan,
            detection: {
              ...plan.detection,
              backends: {
                photon: 'bolt' as const,
                photonRealtime: true,
                photonFusion: false,
                photonBolt: true,
                photonVoice: false,
                eos: false,
                playfab: false,
                coherence: false,
              },
            },
          };
        case 'get_online_status':
          return disabledStatus;
        case 'get_online_preferences':
          return null;
        default:
          throw new Error(`unexpected command ${cmd}`);
      }
    });

    render(<OnlinePanel game={game} onClose={vi.fn()} />);

    expect(await screen.findByText('Photon Bolt')).toBeInTheDocument();

    const checkboxFor = (text: string) => {
      const desc = screen.getByText(text);
      const row = desc.closest('.op-checkbox-row');
      return row?.querySelector('input[type="checkbox"]') as HTMLInputElement;
    };

    // Locked Aether-managed flags must be disabled with enforced values.
    expect(checkboxFor('Isolate cloud saves locally (LocalSaves)')).toBeDisabled();
    expect(checkboxFor('Isolate cloud saves locally (LocalSaves)')).toBeChecked();
    expect(checkboxFor('Force game ownership (ForceOwnership)')).toBeDisabled();
    expect(checkboxFor('Force game ownership (ForceOwnership)')).toBeChecked();
    expect(checkboxFor('Load Steam overlay renderer (LoadOverlay)')).toBeDisabled();
    expect(checkboxFor('Load Steam overlay renderer (LoadOverlay)')).not.toBeChecked();
    expect(checkboxFor('SteamStub runtime hook (GetStubbedLol)')).toBeDisabled();
    expect(checkboxFor('SteamStub runtime hook (GetStubbedLol)')).not.toBeChecked();
    expect(checkboxFor('Steam Datagram Relay (deprecated)')).toBeDisabled();
    expect(checkboxFor('Steam Datagram Relay (deprecated)')).not.toBeChecked();
    expect(checkboxFor('Require Steam running at launch (RequireSteam)')).toBeDisabled();
    expect(checkboxFor('Require Steam running at launch (RequireSteam)')).toBeChecked();

    // RealFriendGame is user-configurable.
    const realFriend = checkboxFor('Report friends on spoof AppId as playing this game (RealFriendGame)');
    expect(realFriend).toBeEnabled();
    expect(realFriend).not.toBeChecked();
    await user.click(realFriend);
    expect(realFriend).toBeChecked();

    // Deploying Photon on a Bolt game locks KeepGameApp on.
    const deployPhoton = checkboxFor('Deploy Photon plugin');
    await user.click(deployPhoton);
    const keepGameApp = checkboxFor('Keep game Photon app (anonymous auth, no GUIDs needed)');
    expect(keepGameApp).toBeChecked();
    expect(keepGameApp).toBeDisabled();
  });
});
