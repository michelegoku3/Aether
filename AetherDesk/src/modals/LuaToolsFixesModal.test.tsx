import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { LuaToolsFixesModal, type LuaToolsFix } from './LuaToolsFixesModal';
import { mockInvokeCommands } from '../test/tauriMocks';
import { ToastViewport } from '../ui/ToastViewport';

const createDeferred = <T,>() => {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

const sampleFixes: LuaToolsFix[] = [
  {
    id: 'fix-1',
    title: 'Denuvo Bypass v1.2 (Build 15423901)',
    description: 'Requires build 15423901. Includes matching manifest and bypass files.',
    tags: [{ id: 'tag-denuvo', name: 'Denuvo', slug: 'denuvo', color: '#ff5500' }],
    hasManifest: true,
    hasFix: true,
    manifestFilename: '2358720_manifest.zip',
    fixFilename: '2358720_fix.zip',
    createdAt: '2026-08-10T12:00:00Z',
  },
];

describe('LuaToolsFixesModal', () => {
  beforeEach(() => {
    mockInvokeCommands({
      get_luatools_auth_status: { signedIn: true },
      is_game_running: false,
      apply_luatools_fix: 'LuaTools fix applied: 4 files applied (2 replaced).',
      install_luatools_fix_manifest: 'Installed LuaTools fix manifest for App ID 2358720 (updates locked).',
    });
  });

  it('renders readable crack type and build summary without date or markdown instructions', () => {
    render(
      <LuaToolsFixesModal
        appId={3259780}
        gameName="FINAL FANTASY RESONANCE"
        fixes={[
          {
            id: 'fix-ffr',
            title: '24250053',
            description: '# How To Use - voices38 cracks on steamtools',
            tags: [{ id: 't1', name: 'voices38 (crack)', slug: 'voices38-crack', color: '#22c55e' }],
            hasManifest: true,
            hasFix: true,
            manifestFilename: '3259780_24250053.lua',
            fixFilename: 'FINAL FANTASY RESONANCE.zip',
            createdAt: '2026-12-09T16:18:42Z',
          },
          {
            id: 'fix-of',
            title: 'Online Fix',
            description: 'Drop-in replacement files.',
            tags: [{ id: 't2', name: 'Online Fix', slug: 'online-fix', color: '#3b82f6' }],
            hasManifest: false,
            hasFix: true,
            manifestFilename: null,
            fixFilename: '4656000.zip',
            createdAt: '1970-01-01T00:00:00.000Z',
          },
        ]}
        installed={true}
        hasAppliedCrack={false}
        onFixApplied={vi.fn()}
        onClose={vi.fn()}
      />
    );

    expect(
      screen.getByText((_, el) => el?.textContent === 'This is a voices38 crack for Build 24250053.')
    ).toBeInTheDocument();
    expect(screen.getByText((_, el) => el?.textContent === 'This is an Online Fix crack.')).toBeInTheDocument();
    expect(screen.queryByText(/How To Use/i)).not.toBeInTheDocument();
    expect(screen.queryByText(/1970|2026/)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Install Manifest' })).toBeEnabled();
    expect(screen.getAllByRole('button', { name: 'Apply Crack' })).toHaveLength(2);
  });

  it('shows an error toast when trying to apply crack on an uninstalled game', async () => {
    const applyMock = vi.fn();
    mockInvokeCommands({
      get_luatools_auth_status: { signedIn: true },
      is_game_running: false,
      apply_luatools_fix: applyMock,
    });
    const user = userEvent.setup();

    render(
      <>
        <LuaToolsFixesModal
          appId={2358720}
          gameName="Black Myth: Wukong"
          fixes={sampleFixes}
          installed={false}
          hasAppliedCrack={false}
          onFixApplied={vi.fn()}
          onClose={vi.fn()}
        />
        <ToastViewport />
      </>
    );

    await user.click(screen.getByRole('button', { name: 'Apply Crack' }));

    expect(applyMock).not.toHaveBeenCalled();
    expect(await screen.findByText(/install the game locally before applying a crack/i)).toBeInTheDocument();
  });

  it('shows an error toast when not signed in to LuaTools and does not invoke backend actions', async () => {
    const applyMock = vi.fn();
    const manifestMock = vi.fn();
    mockInvokeCommands({
      get_luatools_auth_status: { signedIn: false },
      is_game_running: false,
      apply_luatools_fix: applyMock,
      install_luatools_fix_manifest: manifestMock,
    });
    const user = userEvent.setup();

    render(
      <>
        <LuaToolsFixesModal
          appId={2358720}
          gameName="Black Myth: Wukong"
          fixes={sampleFixes}
          installed={true}
          hasAppliedCrack={false}
          onFixApplied={vi.fn()}
          onClose={vi.fn()}
        />
        <ToastViewport />
      </>
    );

    await user.click(screen.getByRole('button', { name: 'Apply Crack' }));
    expect(applyMock).not.toHaveBeenCalled();
    expect(await screen.findByText(/must be signed in to luatools/i)).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Install Manifest' }));
    expect(manifestMock).not.toHaveBeenCalled();
  });

  it('locks actions while apply_luatools_fix is in flight and calls onFixApplied', async () => {
    const pending = createDeferred<string>();
    const applyMock = vi.fn(() => pending.promise);
    mockInvokeCommands({
      get_luatools_auth_status: { signedIn: true },
      is_game_running: false,
      apply_luatools_fix: applyMock,
    });
    const user = userEvent.setup();
    const onFixApplied = vi.fn();

    render(
      <>
        <LuaToolsFixesModal
          appId={2358720}
          gameName="Black Myth: Wukong"
          fixes={sampleFixes}
          installed={true}
          hasAppliedCrack={false}
          onFixApplied={onFixApplied}
          onClose={vi.fn()}
        />
        <ToastViewport />
      </>
    );

    await user.click(screen.getByRole('button', { name: 'Apply Crack' }));

    await waitFor(() => expect(applyMock).toHaveBeenCalledTimes(1));
    expect(screen.getByRole('button', { name: 'Applying…' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Install Manifest' })).toBeDisabled();

    pending.resolve('LuaTools fix applied: 4 files applied (2 replaced).');

    expect(await screen.findByText('LuaTools fix applied: 4 files applied (2 replaced).')).toBeInTheDocument();
    expect(onFixApplied).toHaveBeenCalledTimes(1);
  });

  it('installs the pinned manifest when Install Manifest is clicked', async () => {
    const manifestMock = vi.fn(() => 'Installed LuaTools fix manifest for App ID 2358720 (updates locked).');
    mockInvokeCommands({
      get_luatools_auth_status: { signedIn: true },
      install_luatools_fix_manifest: manifestMock,
    });
    const user = userEvent.setup();

    render(
      <>
        <LuaToolsFixesModal
          appId={2358720}
          gameName="Black Myth: Wukong"
          fixes={sampleFixes}
          installed={false}
          hasAppliedCrack={false}
          onFixApplied={vi.fn()}
          onClose={vi.fn()}
        />
        <ToastViewport />
      </>
    );

    await user.click(screen.getByRole('button', { name: 'Install Manifest' }));

    await waitFor(() =>
      expect(manifestMock).toHaveBeenCalledWith({
        appId: 2358720,
        fixId: 'fix-1',
      })
    );
    expect(
      await screen.findByText('Installed LuaTools fix manifest for App ID 2358720 (updates locked).')
    ).toBeInTheDocument();
  });
});
