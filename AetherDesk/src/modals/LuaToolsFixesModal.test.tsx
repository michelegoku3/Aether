import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { LuaToolsFixesModal, type LuaToolsFixesResponse } from './LuaToolsFixesModal';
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

const sampleResponse: LuaToolsFixesResponse = {
  appid: '2358720',
  name: 'Black Myth: Wukong',
  headerImage: null,
  fixes: [
    {
      id: 'fix-1',
      title: 'Denuvo Bypass v1.2',
      description: 'Includes matching manifest and bypass files.',
      tags: [
        { id: 'tag-denuvo', name: 'Denuvo', slug: 'denuvo', color: '#ff5500' },
        { id: 'tag-offline', name: 'Offline', slug: 'offline', color: '#3399ff' },
      ],
      hasManifest: true,
      hasFix: true,
      manifestFilename: '2358720_manifest.zip',
      fixFilename: '2358720_fix.zip',
      createdAt: '2026-08-10T12:00:00Z',
    },
    {
      id: 'fix-2',
      title: 'Online Patch',
      description: 'Co-op fix only.',
      tags: [{ id: 'tag-online', name: 'Online', slug: 'online', color: '#00cc88' }],
      hasManifest: false,
      hasFix: true,
      manifestFilename: null,
      fixFilename: 'online_fix.zip',
      createdAt: '2026-08-12T00:00:00Z',
    },
  ],
};

describe('LuaToolsFixesModal', () => {
  beforeEach(() => {
    mockInvokeCommands({
      fetch_luatools_fixes: sampleResponse,
      get_luatools_auth_status: { signedIn: true, displayName: 'Roberto', email: null },
      get_luatools_usage: { signedIn: true, usage: 3, limit: 25, isSupporter: false },
      is_game_running: false,
      apply_luatools_fix: 'LuaTools fix applied: 4 files applied (2 replaced).',
      install_luatools_fix_manifest: 'Installed LuaTools fix manifest for App ID 2358720 (updates locked).',
    });
  });

  it('loads fixes, renders tags/actions, and filters by tag pill', async () => {
    const user = userEvent.setup();
    render(
      <LuaToolsFixesModal
        appId={2358720}
        gameName="Black Myth: Wukong"
        installed={true}
        hasAppliedCrack={false}
        onFixApplied={vi.fn()}
        onClose={vi.fn()}
      />
    );

    expect(await screen.findByText('Denuvo Bypass v1.2')).toBeInTheDocument();
    expect(screen.getByText('Online Patch')).toBeInTheDocument();
    expect(screen.getByText('3 / 25 today')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Online' }));
    expect(screen.queryByText('Denuvo Bypass v1.2')).not.toBeInTheDocument();
    expect(screen.getByText('Online Patch')).toBeInTheDocument();

    // Clicking the active tag again clears the filter.
    await user.click(screen.getByRole('button', { name: 'Online' }));
    expect(screen.getByText('Denuvo Bypass v1.2')).toBeInTheDocument();
  });

  it('shows empty state when LuaTools returns null (404)', async () => {
    mockInvokeCommands({
      fetch_luatools_fixes: null,
      get_luatools_auth_status: { signedIn: false, displayName: null, email: null },
    });

    render(
      <LuaToolsFixesModal
        appId={100}
        gameName="No Fix Game"
        installed={true}
        hasAppliedCrack={false}
        onFixApplied={vi.fn()}
        onClose={vi.fn()}
      />
    );

    expect(await screen.findByText(/no luatools fixes are available/i)).toBeInTheDocument();
  });

  it('disables Apply Fix when game is not installed or already has a crack', async () => {
    const { rerender } = render(
      <LuaToolsFixesModal
        appId={2358720}
        gameName="Black Myth: Wukong"
        installed={false}
        hasAppliedCrack={false}
        onFixApplied={vi.fn()}
        onClose={vi.fn()}
      />
    );

    expect(await screen.findByText('Denuvo Bypass v1.2')).toBeInTheDocument();
    const applyBtns = screen.getAllByRole('button', { name: 'Apply Fix' });
    applyBtns.forEach((btn) => expect(btn).toBeDisabled());
    expect(screen.getByRole('button', { name: 'Install Manifest' })).toBeEnabled();

    rerender(
      <LuaToolsFixesModal
        appId={2358720}
        gameName="Black Myth: Wukong"
        installed={true}
        hasAppliedCrack={true}
        onFixApplied={vi.fn()}
        onClose={vi.fn()}
      />
    );

    screen.getAllByRole('button', { name: 'Apply Fix' }).forEach((btn) => expect(btn).toBeDisabled());
    expect(screen.getByText(/remove it via manage crack/i)).toBeInTheDocument();
  });

  it('opens LuaToolsLoginModal when signed out instead of spending a download', async () => {
    const applyMock = vi.fn();
    mockInvokeCommands({
      fetch_luatools_fixes: sampleResponse,
      get_luatools_auth_status: { signedIn: false, displayName: null, email: null },
      is_game_running: false,
      apply_luatools_fix: applyMock,
    });
    const user = userEvent.setup();

    render(
      <>
        <LuaToolsFixesModal
          appId={2358720}
          gameName="Black Myth: Wukong"
          installed={true}
          hasAppliedCrack={false}
          onFixApplied={vi.fn()}
          onClose={vi.fn()}
        />
        <ToastViewport />
      </>
    );

    expect(await screen.findByText('Denuvo Bypass v1.2')).toBeInTheDocument();
    await user.click(screen.getAllByRole('button', { name: 'Apply Fix' })[0]);

    expect(applyMock).not.toHaveBeenCalled();
    expect(await screen.findByText(/Discord OAuth/i)).toBeInTheDocument();
  });

  it('locks actions while apply_luatools_fix is in flight and calls onFixApplied', async () => {
    const pending = createDeferred<string>();
    const applyMock = vi.fn(() => pending.promise);
    mockInvokeCommands({
      fetch_luatools_fixes: sampleResponse,
      get_luatools_auth_status: { signedIn: true, displayName: 'Roberto', email: null },
      get_luatools_usage: { signedIn: true, usage: 3, limit: 25, isSupporter: false },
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
          installed={true}
          hasAppliedCrack={false}
          onFixApplied={onFixApplied}
          onClose={vi.fn()}
        />
        <ToastViewport />
      </>
    );

    expect(await screen.findByText('Denuvo Bypass v1.2')).toBeInTheDocument();
    const applyBtn = screen.getAllByRole('button', { name: 'Apply Fix' })[0];
    await user.click(applyBtn);

    expect(screen.getByRole('button', { name: 'Applying…' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Close' })).toBeDisabled();
    expect(applyMock).toHaveBeenCalledTimes(1);
    expect(applyMock).toHaveBeenCalledWith({
      appId: 2358720,
      fixId: 'fix-1',
      fixFilename: '2358720_fix.zip',
    });

    pending.resolve('LuaTools fix applied: 4 files applied (2 replaced).');
    await waitFor(() => expect(onFixApplied).toHaveBeenCalledTimes(1));
  });

  it('installs the fix manifest slot with install_luatools_fix_manifest', async () => {
    const manifestMock = vi.fn(() =>
      Promise.resolve('Installed LuaTools fix manifest for App ID 2358720 (updates locked).')
    );
    mockInvokeCommands({
      fetch_luatools_fixes: sampleResponse,
      get_luatools_auth_status: { signedIn: true, displayName: 'Roberto', email: null },
      get_luatools_usage: { signedIn: true, usage: 3, limit: 25, isSupporter: false },
      install_luatools_fix_manifest: manifestMock,
    });
    const user = userEvent.setup();

    render(
      <>
        <LuaToolsFixesModal
          appId={2358720}
          gameName="Black Myth: Wukong"
          installed={true}
          hasAppliedCrack={false}
          onFixApplied={vi.fn()}
          onClose={vi.fn()}
        />
        <ToastViewport />
      </>
    );

    expect(await screen.findByText('Denuvo Bypass v1.2')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Install Manifest' }));

    await waitFor(() =>
      expect(manifestMock).toHaveBeenCalledWith({
        appId: 2358720,
        fixId: 'fix-1',
      })
    );
  });

  it('ignores stale fetch responses after Retry', async () => {
    const first = createDeferred<LuaToolsFixesResponse | null>();
    const second = createDeferred<LuaToolsFixesResponse | null>();
    const fetchMock = vi
      .fn()
      .mockReturnValueOnce(Promise.reject(new Error('network timeout')))
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);

    mockInvokeCommands({
      fetch_luatools_fixes: fetchMock,
      get_luatools_auth_status: { signedIn: false, displayName: null, email: null },
    });
    const user = userEvent.setup();

    render(
      <LuaToolsFixesModal
        appId={2358720}
        gameName="Black Myth: Wukong"
        installed={true}
        hasAppliedCrack={false}
        onFixApplied={vi.fn()}
        onClose={vi.fn()}
      />
    );

    expect(await screen.findByText(/network timeout/i)).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    first.resolve(sampleResponse);
    expect(await screen.findByText('Denuvo Bypass v1.2')).toBeInTheDocument();
  });
});
