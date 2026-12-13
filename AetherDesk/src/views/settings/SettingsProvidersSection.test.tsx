import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { invokeMock, mockInvokeCommands } from '../../test/tauriMocks';
import { SettingsProvidersSection } from './SettingsProvidersSection';

describe('SettingsProvidersSection', () => {
  it('opens each provider website via the allowlisted IPC command', () => {
    mockInvokeCommands({ open_provider_site: undefined });

    render(
      <SettingsProvidersSection
        hubcapUsage={{ usage: 0, limit: 100, hasKey: false, active: null }}
        apiKey=""
        setApiKey={vi.fn()}
        showApiKey={false}
        setShowApiKey={vi.fn()}
        ryuuKey=""
        setRyuuKey={vi.fn()}
        showRyuuKey={false}
        setShowRyuuKey={vi.fn()}
        depotboxKey=""
        setDepotboxKey={vi.fn()}
        showDepotBoxSource={false}
        setShowDepotBoxSource={vi.fn()}
        showDepotBoxKey={false}
        setShowDepotBoxKey={vi.fn()}
        luaToolsAuth={{ signedIn: false, displayName: null, email: null }}
        isLuaToolsAuthBusy={false}
        isLuaToolsOAuthBusy={false}
        onLuaToolsSignOut={vi.fn().mockResolvedValue(undefined)}
        onOpenLuaToolsLogin={vi.fn()}
        onCancelLuaToolsOAuth={vi.fn().mockResolvedValue(undefined)}
      />
    );

    fireEvent.click(screen.getByTitle('Open hubcapmanifest.com'));
    fireEvent.click(screen.getByTitle('Open generator.ryuu.lol'));
    fireEvent.click(screen.getByTitle('Open depotbox.lol'));
    fireEvent.click(screen.getByTitle('Open lua.tools'));

    expect(invokeMock).toHaveBeenCalledWith('open_provider_site', { site: 'hubcap' });
    expect(invokeMock).toHaveBeenCalledWith('open_provider_site', { site: 'ryuu' });
    expect(invokeMock).toHaveBeenCalledWith('open_provider_site', { site: 'depotbox' });
    expect(invokeMock).toHaveBeenCalledWith('open_provider_site', { site: 'luatools' });
  });
});
