import React from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ExternalLinkIcon, EyeIcon, EyeOffIcon } from '../../ui/icons';
import { toast } from '../../ui/toastStore';
import { toErrorMessage } from '../../util/errors';
import type { LuaToolsAuthStatus, LuaToolsUsage } from './types';

type ProviderSiteId = 'hubcap' | 'ryuu' | 'depotbox' | 'luatools';

const openProviderSite = (site: ProviderSiteId) => {
  void invoke('open_provider_site', { site }).catch((err: unknown) => {
    toast.show(`Could not open website: ${toErrorMessage(err)}`, 'error');
  });
};

interface SettingsProvidersSectionProps {
  hubcapUsage: { usage: number; limit: number; hasKey: boolean; active: boolean | null; reason?: string };
  apiKey: string;
  setApiKey: (v: string) => void;
  showApiKey: boolean;
  setShowApiKey: (v: boolean | ((prev: boolean) => boolean)) => void;
  ryuuKey: string;
  setRyuuKey: (v: string) => void;
  showRyuuKey: boolean;
  setShowRyuuKey: (v: boolean | ((prev: boolean) => boolean)) => void;
  depotboxKey: string;
  setDepotboxKey: (v: string) => void;
  showDepotBoxSource: boolean;
  setShowDepotBoxSource: (v: boolean) => void;
  showDepotBoxKey: boolean;
  setShowDepotBoxKey: (v: boolean | ((prev: boolean) => boolean)) => void;
  luaToolsAuth: LuaToolsAuthStatus;
  luaToolsUsage?: LuaToolsUsage | null;
  isLuaToolsAuthBusy: boolean;
  isLuaToolsOAuthBusy: boolean;
  onLuaToolsSignOut: () => Promise<void>;
  onOpenLuaToolsLogin: () => void;
  onCancelLuaToolsOAuth: () => Promise<void>;
}

export const SettingsProvidersSection: React.FC<SettingsProvidersSectionProps> = ({
  hubcapUsage,
  apiKey,
  setApiKey,
  showApiKey,
  setShowApiKey,
  ryuuKey,
  setRyuuKey,
  showRyuuKey,
  setShowRyuuKey,
  depotboxKey,
  setDepotboxKey,
  showDepotBoxSource,
  setShowDepotBoxSource,
  showDepotBoxKey,
  setShowDepotBoxKey,
  luaToolsAuth,
  luaToolsUsage = null,
  isLuaToolsAuthBusy,
  isLuaToolsOAuthBusy,
  onLuaToolsSignOut,
  onOpenLuaToolsLogin,
  onCancelLuaToolsOAuth,
}) => {
  return (
    // One group so the three provider panels use the sections' internal 6px
    // rhythm instead of the 20px gap that separates top-level sections.
    <div className="settings-group settings-providers">
      {/* Hubcap API Key Section */}
      <div className="settings-group">
        <div className="settings-provider-label-row">
          <label className="settings-label">Hubcap API Key</label>
          <button
            type="button"
            className="settings-provider-link-btn"
            title="Open hubcapmanifest.com"
            onClick={() => openProviderSite('hubcap')}
          >
            <span>Website</span>
            <ExternalLinkIcon size={12} />
          </button>
        </div>
        <div className="settings-provider-head">
          <p className="settings-desc">
            Enter your hubcapmanifest.com API key to unlock database lookups and downloads.
          </p>
          {hubcapUsage.hasKey &&
            (hubcapUsage.active === false ? (
              <span className="settings-provider-badge settings-provider-badge--expired">Expired</span>
            ) : (
              <span className="settings-provider-badge">
                {hubcapUsage.usage}/{hubcapUsage.limit}
              </span>
            ))}
        </div>
        <div className="settings-input-wrap">
          <input
            type={showApiKey ? 'text' : 'password'}
            placeholder="Enter Hubcap key (e.g. smm_...)"
            value={apiKey}
            onChange={(e) => setApiKey(e.target.value)}
            className="settings-input"
            autoComplete="off"
            spellCheck={false}
          />
          <button
            type="button"
            className="settings-input-eye"
            title={showApiKey ? 'Hide API key' : 'Show API key'}
            aria-label={showApiKey ? 'Hide API key' : 'Show API key'}
            onClick={() => setShowApiKey((v) => !v)}
          >
            {showApiKey ? <EyeOffIcon size={16} /> : <EyeIcon size={16} />}
          </button>
        </div>
      </div>

      {/* Ryuu API Key Section */}
      <div className="settings-group">
        <div className="settings-provider-label-row">
          <label className="settings-label">Ryuu API Key</label>
          <button
            type="button"
            className="settings-provider-link-btn"
            title="Open generator.ryuu.lol"
            onClick={() => openProviderSite('ryuu')}
          >
            <span>Website</span>
            <ExternalLinkIcon size={12} />
          </button>
        </div>
        <div className="settings-provider-head">
          <p className="settings-desc">Enter your generator.ryuu.lol API key to unlock downloads via Ryuu.</p>
          {ryuuKey.trim() !== '' && <span className="settings-provider-badge">50/day</span>}
        </div>
        <div className="settings-input-wrap">
          <input
            type={showRyuuKey ? 'text' : 'password'}
            placeholder="Enter Ryuu key (e.g. V1nr...)"
            value={ryuuKey}
            onChange={(e) => setRyuuKey(e.target.value)}
            className="settings-input"
            autoComplete="off"
            spellCheck={false}
          />
          <button
            type="button"
            className="settings-input-eye"
            title={showRyuuKey ? 'Hide API key' : 'Show API key'}
            aria-label={showRyuuKey ? 'Hide API key' : 'Show API key'}
            onClick={() => setShowRyuuKey((v) => !v)}
          >
            {showRyuuKey ? <EyeOffIcon size={16} /> : <EyeIcon size={16} />}
          </button>
        </div>
      </div>

      {/* DepotBox Source Toggle & API Key Section */}
      <div className="settings-group">
        <div className="settings-provider-label-row">
          <label className="settings-label">DepotBox</label>
          <button
            type="button"
            className="settings-provider-link-btn"
            title="Open depotbox.lol"
            onClick={() => openProviderSite('depotbox')}
          >
            <span>Website</span>
            <ExternalLinkIcon size={12} />
          </button>
        </div>
        <div
          className="settings-toggle-row settings-toggle-row--flush"
          title="Show DepotBox as a download source in the Store (requires a paid depotbox.lol API key)"
        >
          <span className="settings-toggle-text">Show DepotBox source in Store</span>
          <label className="version-switch">
            <input
              type="checkbox"
              checked={showDepotBoxSource}
              onChange={(e) => setShowDepotBoxSource(e.target.checked)}
            />
            <span></span>
          </label>
        </div>
        {showDepotBoxSource && (
          <div className="settings-sub-options">
            <div className="settings-provider-head">
              <p className="settings-desc">DepotBox API Key</p>
              {depotboxKey.trim() !== '' && <span className="settings-provider-badge">30/day</span>}
            </div>
            <div className="settings-input-wrap">
              <input
                type={showDepotBoxKey ? 'text' : 'password'}
                placeholder="Enter DepotBox key (e.g. dpb_live_...)"
                value={depotboxKey}
                onChange={(e) => setDepotboxKey(e.target.value)}
                className="settings-input"
                autoComplete="off"
                spellCheck={false}
              />
              <button
                type="button"
                className="settings-input-eye"
                title={showDepotBoxKey ? 'Hide API key' : 'Show API key'}
                aria-label={showDepotBoxKey ? 'Hide API key' : 'Show API key'}
                onClick={() => setShowDepotBoxKey((v) => !v)}
              >
                {showDepotBoxKey ? <EyeOffIcon size={16} /> : <EyeIcon size={16} />}
              </button>
            </div>
          </div>
        )}
      </div>

      {/* LuaTools account */}
      <div className="settings-group">
        <div className="settings-provider-label-row">
          <label className="settings-label">LuaTools Account</label>
          <button
            type="button"
            className="settings-provider-link-btn"
            title="Open lua.tools"
            onClick={() => openProviderSite('luatools')}
          >
            <span>Website</span>
            <ExternalLinkIcon size={12} />
          </button>
        </div>
        <div className="settings-provider-head">
          <p className="settings-desc">
            Log in to your lua.tools account to download from its available manifest sources.
          </p>
          {luaToolsAuth.signedIn && (
            <span className="settings-provider-badge">
              {luaToolsUsage?.signedIn
                ? `${luaToolsUsage.isSupporter ? '★ ' : ''}${luaToolsUsage.usage}/${luaToolsUsage.limit}`
                : '25/day'}
            </span>
          )}
        </div>
        <div className="settings-toggle-row settings-toggle-row--flush">
          <span className="settings-toggle-text">
            {luaToolsAuth.signedIn
              ? `Connected${
                  luaToolsAuth.displayName
                    ? ` as ${luaToolsAuth.displayName}`
                    : luaToolsAuth.email
                      ? ` as ${luaToolsAuth.email}`
                      : ''
                }`
              : 'Not connected'}
          </span>
          <button
            type="button"
            className="settings-small-btn"
            style={{
              width: '96px',
              minWidth: '96px',
              maxWidth: '96px',
              height: '33px',
              padding: '0',
              display: 'inline-flex',
              alignItems: 'center',
              justifyContent: 'center',
              boxSizing: 'border-box',
            }}
            disabled={isLuaToolsAuthBusy && !isLuaToolsOAuthBusy}
            onClick={() =>
              void (isLuaToolsOAuthBusy
                ? onCancelLuaToolsOAuth()
                : luaToolsAuth.signedIn
                  ? onLuaToolsSignOut()
                  : onOpenLuaToolsLogin())
            }
          >
            {isLuaToolsOAuthBusy ? 'Cancel' : isLuaToolsAuthBusy ? '...' : luaToolsAuth.signedIn ? 'Logout' : 'Login'}
          </button>
        </div>
      </div>
    </div>
  );
};
