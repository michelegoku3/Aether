import React, { useEffect, useState } from 'react';
import type { OnlineEnableRequest, OnlinePlan } from '../../types/online';

interface OnlineConfigSectionProps {
  plan: OnlinePlan;
  request: OnlineEnableRequest;
  enabled: boolean;
  setRequest: React.Dispatch<React.SetStateAction<OnlineEnableRequest>>;
}

export const OnlineConfigSection: React.FC<OnlineConfigSectionProps> = ({ plan, request, enabled, setRequest }) => {
  const [spoofText, setSpoofText] = useState(String(request.spoofAppId));

  useEffect(() => {
    setSpoofText((prev) => (prev === '' ? prev : String(request.spoofAppId)));
  }, [request.spoofAppId]);

  const set = <K extends keyof OnlineEnableRequest>(key: K, value: OnlineEnableRequest[K]) =>
    setRequest((prev) => ({ ...prev, [key]: value }));

  const setPhoton = <K extends keyof OnlineEnableRequest['photon']>(key: K, value: OnlineEnableRequest['photon'][K]) =>
    setRequest((prev) => ({ ...prev, photon: { ...prev.photon, [key]: value } }));

  const setEos = <K extends keyof OnlineEnableRequest['eos']>(key: K, value: OnlineEnableRequest['eos'][K]) =>
    setRequest((prev) => ({ ...prev, eos: { ...prev.eos, [key]: value } }));

  const setPlayfab = <K extends keyof OnlineEnableRequest['playfab']>(
    key: K,
    value: OnlineEnableRequest['playfab'][K]
  ) => setRequest((prev) => ({ ...prev, playfab: { ...prev.playfab, [key]: value } }));

  const setCoherence = <K extends keyof OnlineEnableRequest['coherence']>(
    key: K,
    value: OnlineEnableRequest['coherence'][K]
  ) => setRequest((prev) => ({ ...prev, coherence: { ...prev.coherence, [key]: value } }));

  const hasBolt = plan.detection.backends.photon === 'bolt' || !!plan.detection.backends.photonBolt;

  const checkboxRow = (checked: boolean, disabled: boolean, onChange: (v: boolean) => void, description: string) => (
    <div className="op-checkbox-row">
      <span className="op-checkbox-desc">{description}</span>
      <label className="crack-checkbox-label op-checkbox-label">
        <input
          type="checkbox"
          className="crack-checkbox-input"
          checked={checked}
          onChange={(e) => onChange(e.target.checked)}
          disabled={disabled}
        />
        <span className="crack-checkbox-box"></span>
      </label>
    </div>
  );

  const lockedCheckboxRow = (checked: boolean, description: string, badge: string, reason: string) => (
    <div className="op-checkbox-row op-checkbox-row--locked" title={reason}>
      <span className="op-checkbox-desc">
        {description}
        <span className="op-lock-badge">{badge}</span>
      </span>
      <label className="crack-checkbox-label op-checkbox-label">
        <input type="checkbox" className="crack-checkbox-input" checked={checked} onChange={() => {}} disabled />
        <span className="crack-checkbox-box"></span>
      </label>
    </div>
  );

  return (
    <>
      {/* AppID */}
      <div className="op-box">
        <div className="op-section-title">AppID</div>
        <div className="op-row">
          <span className="op-label">Spoof</span>
          <input
            className="op-input"
            type="text"
            inputMode="numeric"
            pattern="[0-9]*"
            value={spoofText}
            onChange={(e) => {
              const digits = e.target.value.replace(/\D/g, '');
              setSpoofText(digits);
              if (digits.length > 0) {
                const parsed = Number(digits);
                if (parsed > 0) set('spoofAppId', parsed);
              }
            }}
            onBlur={() => {
              const parsed = Number(spoofText);
              const resolved = parsed > 0 ? parsed : 480;
              set('spoofAppId', resolved);
              setSpoofText(String(resolved));
            }}
            disabled={enabled}
          />
        </div>
        <div className="op-row">
          <span className="op-label">ogAppID</span>
          <input
            className="op-input"
            type="text"
            inputMode="numeric"
            pattern="[0-9]*"
            value={request.ogAppId}
            onChange={(e) => set('ogAppId', Number(e.target.value) || 0)}
            disabled={enabled}
          />
        </div>
        <div className="op-row">
          <span className="op-label">Client (old-SDK)</span>
          <input
            className="op-input"
            type="text"
            value={request.client}
            onChange={(e) => set('client', e.target.value)}
            disabled={enabled}
            placeholder="017"
          />
        </div>
        <div className="op-note-warn">⚠ Write 017 for old-SDK games that crash on startup (e.g. SpeedRunners).</div>
      </div>

      {/* Photon */}
      {plan.detection.backends.photon !== 'none' && (
        <div className="op-box">
          <div className="op-section-title">Photon</div>
          {checkboxRow(request.deployPhoton, enabled, (v) => set('deployPhoton', v), 'Deploy Photon plugin')}
          {request.deployPhoton && (
            <div className="op-sub">
              {hasBolt
                ? lockedCheckboxRow(
                    true,
                    'Keep game Photon app (anonymous auth, no GUIDs needed)',
                    'Required for Bolt',
                    'Photon Bolt does not support AppId replacement; KeepGameApp is required.'
                  )
                : checkboxRow(
                    request.photon.keepGameApp,
                    enabled,
                    (v) => setPhoton('keepGameApp', v),
                    'Keep game Photon app (anonymous auth, no GUIDs needed)'
                  )}
              {!request.photon.keepGameApp &&
                !hasBolt &&
                (plan.detection.backends.photon === 'fusion' ? (
                  <div className="op-row">
                    <span className="op-label">Fusion App GUID</span>
                    <input
                      className="op-input"
                      value={request.photon.fusionGuid}
                      onChange={(e) => setPhoton('fusionGuid', e.target.value)}
                      disabled={enabled}
                      placeholder="app-id-xxxx"
                    />
                  </div>
                ) : (
                  <>
                    <div className="op-row">
                      <span className="op-label">Realtime App GUID</span>
                      <input
                        className="op-input"
                        value={request.photon.realtimeGuid}
                        onChange={(e) => setPhoton('realtimeGuid', e.target.value)}
                        disabled={enabled}
                        placeholder="app-id-xxxx"
                      />
                    </div>
                    {plan.detection.backends.photonVoice && (
                      <div className="op-row">
                        <span className="op-label">Voice App GUID</span>
                        <input
                          className="op-input"
                          value={request.photon.voiceGuid}
                          onChange={(e) => setPhoton('voiceGuid', e.target.value)}
                          disabled={enabled}
                          placeholder="app-id-xxxx"
                        />
                      </div>
                    )}
                  </>
                ))}
              {!request.photon.keepGameApp && (
                <div className="op-row">
                  <span className="op-label">Nickname</span>
                  <input
                    className="op-input"
                    value={request.photon.nickname}
                    onChange={(e) => setPhoton('nickname', e.target.value)}
                    disabled={enabled}
                    placeholder="optional (defaults to Steam name)"
                  />
                </div>
              )}
              {checkboxRow(
                request.photon.verboseLog,
                enabled,
                (v) => setPhoton('verboseLog', v),
                'Verbose Photon logs'
              )}
            </div>
          )}
        </div>
      )}

      {/* EOS */}
      {plan.detection.backends.eos && (
        <div className="op-box">
          <div className="op-section-title">Epic Online Services</div>
          {checkboxRow(request.deployEosCustom, enabled, (v) => set('deployEosCustom', v), 'Deploy EOS_custom')}
          {request.deployEosCustom && (
            <div className="op-sub">
              {checkboxRow(
                request.eos.keepGameApp,
                enabled,
                (v) => setEos('keepGameApp', v),
                "Keep game's own Epic app (Device ID login, no credentials needed)"
              )}
              {!request.eos.keepGameApp &&
                (['productId', 'sandboxId', 'deploymentId', 'clientId', 'clientSecret'] as const).map((key) => (
                  <div className="op-row" key={key}>
                    <span className="op-label">{key}</span>
                    <input
                      className="op-input"
                      value={request.eos[key]}
                      onChange={(e) => setEos(key, e.target.value)}
                      disabled={enabled}
                      placeholder="optional (built-in defaults)"
                    />
                  </div>
                ))}
              <div className="op-row">
                <span className="op-label">Display name</span>
                <input
                  className="op-input"
                  value={request.eos.displayName}
                  onChange={(e) => setEos('displayName', e.target.value)}
                  disabled={enabled}
                  placeholder="optional (defaults to Steam name)"
                />
              </div>
              {checkboxRow(request.eos.anonAuth, enabled, (v) => setEos('anonAuth', v), 'Anonymous auth (AnonAuth)')}
              {checkboxRow(
                request.eos.noPresence,
                enabled,
                (v) => setEos('noPresence', v),
                'Non-presence lobbies (NoPresence)'
              )}
              {checkboxRow(
                request.eos.steamAccounts,
                enabled,
                (v) => setEos('steamAccounts', v),
                'Steam account auth (SteamAccounts)'
              )}
              {checkboxRow(request.eos.verboseLog, enabled, (v) => setEos('verboseLog', v), 'Verbose EOS logs')}
            </div>
          )}
        </div>
      )}

      {/* PlayFab */}
      {plan.detection.backends.playfab && (
        <div className="op-box">
          <div className="op-section-title">PlayFab</div>
          {checkboxRow(
            request.playfab.keepGameTitle,
            enabled,
            (v) => setPlayfab('keepGameTitle', v),
            "Keep game's own PlayFab title (anonymous login, no TitleId needed)"
          )}
          {!request.playfab.keepGameTitle && (
            <>
              <div className="op-row">
                <span className="op-label">TitleId (yours)</span>
                <input
                  className="op-input"
                  value={request.playfab.titleId}
                  onChange={(e) => setPlayfab('titleId', e.target.value)}
                  disabled={enabled || request.playfab.useShared}
                  placeholder="XXXXX or SHARED (empty = inert plugin)"
                />
              </div>
              {checkboxRow(
                request.playfab.useShared,
                enabled,
                (v) => setPlayfab('useShared', v),
                'Use the SHARED community TitleId (1D861F — everyone must match)'
              )}
            </>
          )}
          {checkboxRow(request.playfab.verboseLog, enabled, (v) => setPlayfab('verboseLog', v), 'Verbose PlayFab logs')}
        </div>
      )}

      {/* coherence */}
      {plan.detection.backends.coherence && (
        <div className="op-box">
          <div className="op-section-title">coherence</div>
          <div className="op-row">
            <span className="op-label">Runtime key</span>
            <input
              className="op-input"
              value={request.coherence.runtimeKey}
              onChange={(e) => setCoherence('runtimeKey', e.target.value)}
              disabled={enabled || request.coherence.useShared}
              placeholder="your project (schema uploaded)"
            />
          </div>
          {checkboxRow(
            request.coherence.useShared,
            enabled,
            (v) => setCoherence('useShared', v),
            'Use the SHARED community project (no account, availability not guaranteed)'
          )}
          <div className="op-row">
            <span className="op-label">Project ID</span>
            <input
              className="op-input"
              value={request.coherence.projectId}
              onChange={(e) => setCoherence('projectId', e.target.value)}
              disabled={enabled}
              placeholder="optional"
            />
          </div>
          {checkboxRow(
            request.coherence.launchReplicationServer,
            enabled,
            (v) => setCoherence('launchReplicationServer', v),
            'Launch local replication server'
          )}
        </div>
      )}

      {/* Settings */}
      <div className="op-box">
        <div className="op-section-title">Settings</div>
        {checkboxRow(request.verboseLog, enabled, (v) => set('verboseLog', v), 'Verbose UCO2 logs')}
        {lockedCheckboxRow(
          true,
          'Isolate cloud saves locally (LocalSaves)',
          'Managed by Aether',
          'Always enabled under Aether to prevent Spacewar (480) Steam Cloud collisions across games.'
        )}
        {lockedCheckboxRow(
          true,
          'Force game ownership (ForceOwnership)',
          'Managed by Aether',
          'Always enabled as an in-process ownership safety net on the spoofed Spacewar AppId.'
        )}
        {checkboxRow(
          request.passthroughTicket,
          enabled,
          (v) => set('passthroughTicket', v),
          'Passthrough auth ticket (PassthroughTicket)'
        )}
        {checkboxRow(request.emulateTicket, enabled, (v) => set('emulateTicket', v), 'Emulate auth ticket')}
        {checkboxRow(
          request.warnOverlayDisabled,
          enabled,
          (v) => set('warnOverlayDisabled', v),
          'Warn when Steam overlay is disabled'
        )}
        {lockedCheckboxRow(
          false,
          'Load Steam overlay renderer (LoadOverlay)',
          'Managed by Aether',
          'Disabled under Aether: Steam natively injects the overlay aligned to Spacewar (480).'
        )}
        {checkboxRow(request.logOverlay, enabled, (v) => set('logOverlay', v), 'Write steam_overlay.log (LogOverlay)')}
        {lockedCheckboxRow(
          false,
          'SteamStub runtime hook (GetStubbedLol)',
          'Use Steamless',
          'Disabled under Aether: unpack SteamStub offline with Aether Steamless to avoid runtime hook conflicts.'
        )}
        {checkboxRow(
          request.inventoryAutoGrant,
          enabled,
          (v) => set('inventoryAutoGrant', v),
          'Auto-grant inventory items (InventoryAutoGrant)'
        )}
        {checkboxRow(
          request.realAppIdEnv,
          enabled,
          (v) => set('realAppIdEnv', v),
          'Expose real AppId env var (RealAppIdEnv)'
        )}
        {checkboxRow(
          request.realFriendGame,
          enabled,
          (v) => set('realFriendGame', v),
          'Report friends on spoof AppId as playing this game (RealFriendGame)'
        )}
        {checkboxRow(request.unlockAllDlc, enabled, (v) => set('unlockAllDlc', v), 'Unlock all DLC')}
        <div className="op-row">
          <span className="op-label">Manual DLC</span>
          <input
            className="op-input"
            value={request.manualDlc}
            onChange={(e) => set('manualDlc', e.target.value)}
            disabled={enabled}
            placeholder="appid=name (optional)"
          />
        </div>
        {lockedCheckboxRow(
          false,
          'Steam Datagram Relay (deprecated)',
          'Deprecated',
          'SDR is being phased out in UCOnline2 v1.20.24+.'
        )}
        {plan.detection.arch === 'x64' &&
          (plan.detection.overlayProxyName ??
            (plan.detection.engine === 'unity'
              ? 'version.dll'
              : plan.detection.engine === 'unreal'
                ? 'winmm.dll'
                : null)) &&
          checkboxRow(
            request.deployOverlayProxy,
            enabled,
            (v) => set('deployOverlayProxy', v),
            `Early overlay proxy (${
              plan.detection.overlayProxyName ?? (plan.detection.engine === 'unity' ? 'version.dll' : 'winmm.dll')
            })`
          )}
        {plan.detection.arch === 'x64' &&
          request.deployOverlayProxy &&
          lockedCheckboxRow(
            true,
            'Require Steam running at launch (RequireSteam)',
            'Managed by Aether',
            'Always enabled under Aether because games are launched through Steam.'
          )}
      </div>
    </>
  );
};
