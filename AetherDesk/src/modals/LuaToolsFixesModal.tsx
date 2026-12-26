import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ModalShell } from '../ui/ModalShell';
import { toast } from '../ui/toastStore';
import { toErrorMessage } from '../util/errors';
import { checkGameRunning } from '../util/gameGuard';
import { LuaToolsLoginModal } from '../views/settings/LuaToolsLoginModal';
import { useLuaToolsAuth } from '../views/settings/useLuaToolsAuth';

export interface LuaToolsFixTag {
  id: string;
  name: string;
  slug: string;
  color: string | null;
}

export interface LuaToolsFix {
  id: string;
  title: string;
  description: string | null;
  tags: LuaToolsFixTag[];
  hasManifest: boolean;
  hasFix: boolean;
  manifestFilename: string | null;
  fixFilename: string | null;
  createdAt: string | null;
}

export interface LuaToolsFixesResponse {
  appid: string;
  name: string;
  headerImage: string | null;
  fixes: LuaToolsFix[];
}

export interface LuaToolsFixesModalProps {
  appId: number;
  gameName: string;
  installed: boolean;
  hasAppliedCrack: boolean;
  onFixApplied: () => void;
  onClose: () => void;
}

type LoadState = { phase: 'loading' } | { phase: 'error'; message: string } | { phase: 'ready'; fixes: LuaToolsFix[] };

type BusyAction = { fixId: string; slot: 'fix' | 'manifest' } | null;

const HEX_COLOR_RE = /^#[0-9a-fA-F]{3,8}$/;

function formatFixDate(iso: string | null): string {
  if (!iso) return '';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleDateString('en-GB', {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    timeZone: 'UTC',
  });
}

function safeTagColor(color: string | null): string | undefined {
  if (!color) return undefined;
  const trimmed = color.trim();
  return HEX_COLOR_RE.test(trimmed) ? trimmed : undefined;
}

export function LuaToolsFixesModal({
  appId,
  gameName,
  installed,
  hasAppliedCrack,
  onFixApplied,
  onClose,
}: LuaToolsFixesModalProps) {
  const [loadState, setLoadState] = useState<LoadState>({ phase: 'loading' });
  const [selectedTagId, setSelectedTagId] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<BusyAction>(null);

  const fetchSeqRef = useRef(0);
  const mountedRef = useRef(true);
  const busyRef = useRef(false);

  const showAuthStatus = useCallback((text: string, kind: 'info' | 'success' | 'error') => {
    toast.show(text, kind);
  }, []);

  const luaToolsAuth = useLuaToolsAuth(showAuthStatus);

  useEffect(() => {
    mountedRef.current = true;
    void luaToolsAuth.refresh();
    return () => {
      mountedRef.current = false;
      fetchSeqRef.current += 1;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const loadFixes = useCallback(async () => {
    const seq = ++fetchSeqRef.current;
    setLoadState({ phase: 'loading' });
    setSelectedTagId(null);
    try {
      const response = await invoke<LuaToolsFixesResponse | null>('fetch_luatools_fixes', { appId });
      if (!mountedRef.current || seq !== fetchSeqRef.current) return;
      setLoadState({ phase: 'ready', fixes: response?.fixes ?? [] });
    } catch (err: unknown) {
      if (!mountedRef.current || seq !== fetchSeqRef.current) return;
      setLoadState({ phase: 'error', message: toErrorMessage(err) });
    }
  }, [appId]);

  useEffect(() => {
    void loadFixes();
  }, [loadFixes]);

  const distinctTags = useMemo(() => {
    if (loadState.phase !== 'ready') return [];
    const seen = new Map<string, LuaToolsFixTag>();
    for (const fix of loadState.fixes) {
      for (const tag of fix.tags) {
        if (!seen.has(tag.id)) {
          seen.set(tag.id, tag);
        }
      }
    }
    return Array.from(seen.values()).sort((a, b) => a.name.localeCompare(b.name));
  }, [loadState]);

  const visibleFixes = useMemo(() => {
    if (loadState.phase !== 'ready') return [];
    if (!selectedTagId) return loadState.fixes;
    return loadState.fixes.filter((fix) => fix.tags.some((t) => t.id === selectedTagId));
  }, [loadState, selectedTagId]);

  const isBusy = busyAction !== null || luaToolsAuth.busy;

  const ensureSignedIn = (): boolean => {
    if (luaToolsAuth.auth.signedIn) return true;
    toast.info('Sign in to LuaTools to download fixes.');
    luaToolsAuth.open();
    return false;
  };

  const handleApplyFix = async (fix: LuaToolsFix) => {
    if (busyRef.current || isBusy) return;
    if (!installed) {
      toast.error('Install the game locally before applying a LuaTools fix.');
      return;
    }
    if (hasAppliedCrack) {
      toast.error('A crack is already applied. Remove it via Manage Crack first.');
      return;
    }
    if (!ensureSignedIn()) return;
    if (await checkGameRunning(appId, gameName)) return;

    busyRef.current = true;
    setBusyAction({ fixId: fix.id, slot: 'fix' });
    try {
      const message = await invoke<string>('apply_luatools_fix', {
        appId,
        fixId: fix.id,
        fixFilename: fix.fixFilename ?? undefined,
      });
      if (!mountedRef.current) return;
      toast.success(message);
      onFixApplied();
      void luaToolsAuth.refresh();
    } catch (err: unknown) {
      if (!mountedRef.current) return;
      toast.error(toErrorMessage(err));
    } finally {
      busyRef.current = false;
      if (mountedRef.current) {
        setBusyAction(null);
      }
    }
  };

  const handleInstallManifest = async (fix: LuaToolsFix) => {
    if (busyRef.current || isBusy) return;
    if (!ensureSignedIn()) return;

    busyRef.current = true;
    setBusyAction({ fixId: fix.id, slot: 'manifest' });
    try {
      const message = await invoke<string>('install_luatools_fix_manifest', {
        appId,
        fixId: fix.id,
      });
      if (!mountedRef.current) return;
      toast.success(message);
      void luaToolsAuth.refresh();
    } catch (err: unknown) {
      if (!mountedRef.current) return;
      toast.error(toErrorMessage(err));
    } finally {
      busyRef.current = false;
      if (mountedRef.current) {
        setBusyAction(null);
      }
    }
  };

  const applyDisabledReason = !installed
    ? 'Install the game locally first to apply this fix.'
    : hasAppliedCrack
      ? 'A crack is already applied. Remove it via Manage Crack first.'
      : undefined;

  return (
    <>
      <ModalShell
        title={
          <>
            LuaTools Fixes — <strong style={{ color: '#ffffff' }}>{gameName}</strong> ({appId})
          </>
        }
        onClose={onClose}
        closeDisabled={isBusy || luaToolsAuth.modalOpen}
        containerClassName="luatools-fixes-modal"
      >
        <div className="luatools-fixes-toolbar">
          <span className="luatools-fixes-auth-status">
            {luaToolsAuth.auth.signedIn ? (
              <>
                Connected{luaToolsAuth.auth.displayName ? ` as ${luaToolsAuth.auth.displayName}` : ''}
                {luaToolsAuth.usage && (
                  <span className="luatools-fixes-quota">
                    {luaToolsAuth.usage.isSupporter
                      ? 'Supporter'
                      : `${luaToolsAuth.usage.usage} / ${luaToolsAuth.usage.limit} today`}
                  </span>
                )}
              </>
            ) : (
              <>
                Not signed in to LuaTools
                <button
                  type="button"
                  className="panel-btn luatools-fixes-inline-btn"
                  disabled={isBusy}
                  onClick={luaToolsAuth.open}
                >
                  Sign in
                </button>
              </>
            )}
          </span>
          <button
            type="button"
            className="panel-btn luatools-fixes-inline-btn"
            disabled={isBusy || loadState.phase === 'loading'}
            onClick={() => void loadFixes()}
          >
            Refresh
          </button>
        </div>

        {hasAppliedCrack && installed && (
          <div className="settings-alert warning" style={{ marginBottom: '10px' }}>
            A crack is already applied to this game. Remove it via Manage Crack before applying a LuaTools fix.
          </div>
        )}

        {loadState.phase === 'loading' && (
          <p className="settings-desc" style={{ textAlign: 'center', padding: '24px 0' }}>
            Checking LuaTools Fixes…
          </p>
        )}

        {loadState.phase === 'error' && (
          <div className="luatools-fixes-empty">
            <div className="settings-alert error">{loadState.message}</div>
            <button type="button" className="panel-btn" onClick={() => void loadFixes()}>
              Retry
            </button>
          </div>
        )}

        {loadState.phase === 'ready' && loadState.fixes.length === 0 && (
          <p className="settings-desc" style={{ textAlign: 'center', padding: '24px 0' }}>
            No LuaTools fixes are available for this game.
          </p>
        )}

        {loadState.phase === 'ready' && loadState.fixes.length > 0 && (
          <>
            {distinctTags.length > 1 && (
              <div className="luatools-fixes-filter-bar">
                {distinctTags.map((tag) => {
                  const active = selectedTagId === tag.id;
                  return (
                    <button
                      key={tag.id}
                      type="button"
                      className={`luatools-fix-tag-pill ${active ? 'active' : ''}`}
                      onClick={() => setSelectedTagId(active ? null : tag.id)}
                    >
                      {tag.name}
                    </button>
                  );
                })}
              </div>
            )}

            <div className="luatools-fixes-list">
              {visibleFixes.map((fix) => {
                const dateLabel = formatFixDate(fix.createdAt);
                const applyingThis = busyAction?.fixId === fix.id && busyAction.slot === 'fix';
                const installingManifestThis = busyAction?.fixId === fix.id && busyAction.slot === 'manifest';

                return (
                  <div key={fix.id} className="luatools-fix-card">
                    <div className="luatools-fix-card-head">
                      <span className="luatools-fix-title">{fix.title}</span>
                      {dateLabel && <span className="luatools-fix-date">{dateLabel}</span>}
                    </div>

                    {fix.tags.length > 0 && (
                      <div className="luatools-fix-tags">
                        {fix.tags.map((tag) => {
                          const accent = safeTagColor(tag.color);
                          return (
                            <span
                              key={tag.id}
                              className="luatools-fix-tag"
                              style={accent ? { borderColor: accent, color: accent } : undefined}
                            >
                              {tag.name}
                            </span>
                          );
                        })}
                      </div>
                    )}

                    {fix.description && <p className="luatools-fix-desc">{fix.description}</p>}

                    <div className="luatools-fix-actions">
                      {fix.hasManifest && (
                        <button
                          type="button"
                          className="panel-btn"
                          disabled={isBusy}
                          title="Install this fix's pinned manifest (updates locked)"
                          onClick={() => void handleInstallManifest(fix)}
                        >
                          {installingManifestThis ? 'Installing…' : 'Install Manifest'}
                        </button>
                      )}
                      {fix.hasFix && (
                        <button
                          type="button"
                          className="panel-btn"
                          disabled={isBusy || !installed || hasAppliedCrack}
                          title={applyDisabledReason ?? 'Download and apply this fix through AetherDesk'}
                          onClick={() => void handleApplyFix(fix)}
                        >
                          {applyingThis ? 'Applying…' : 'Apply Fix'}
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          </>
        )}
      </ModalShell>

      <LuaToolsLoginModal
        open={luaToolsAuth.modalOpen}
        busy={luaToolsAuth.busy}
        mode={luaToolsAuth.mode}
        code={luaToolsAuth.code}
        error={luaToolsAuth.error}
        onClose={luaToolsAuth.close}
        onSetMode={luaToolsAuth.changeMode}
        onCodeChange={luaToolsAuth.changeCode}
        onOAuthSignIn={() => void luaToolsAuth.signIn()}
        onCodeSignIn={() => void luaToolsAuth.codeSignIn()}
      />
    </>
  );
}
