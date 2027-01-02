import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ModalShell } from '../ui/ModalShell';
import { toast } from '../ui/toastStore';
import { toErrorMessage } from '../util/errors';
import { checkGameRunning } from '../util/gameGuard';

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

export interface LuaToolsAuthStatus {
  signedIn: boolean;
}

export interface LuaToolsFixesModalProps {
  appId: number;
  gameName: string;
  fixes: LuaToolsFix[];
  installed: boolean;
  hasAppliedCrack: boolean;
  onFixApplied: () => void;
  onClose: () => void;
}

type BusyAction = { fixId: string; slot: 'fix' | 'manifest' } | null;

interface CrackSummary {
  article: 'a' | 'an';
  crackType: string;
  buildId: string | null;
  extraTitle: string | null;
}

const PURE_BUILD_ID_RE = /^\d{5,}$/;
const TRAILING_CRACK_SUFFIX_RE = /\s*(?:\(\s*crack\s*\)|crack)$/i;

function normalizeCrackLabel(raw: string): string {
  const cleaned = raw.trim().replace(TRAILING_CRACK_SUFFIX_RE, '').trim();
  return cleaned || raw.trim();
}

function indefiniteArticle(word: string): 'a' | 'an' {
  return /^[aeiou]/i.test(word.trim()) ? 'an' : 'a';
}

function summarizeFix(fix: LuaToolsFix): CrackSummary {
  const rawTitle = fix.title.trim();
  const tagNames = fix.tags.map((t) => t.name.trim()).filter(Boolean);
  const rawTagLabel = tagNames.join(' / ');

  if (rawTagLabel) {
    const crackType = normalizeCrackLabel(rawTagLabel);
    if (PURE_BUILD_ID_RE.test(rawTitle)) {
      return {
        article: indefiniteArticle(crackType),
        crackType,
        buildId: rawTitle,
        extraTitle: null,
      };
    }
    const normalizedTitle = normalizeCrackLabel(rawTitle);
    const sameAsTag = !normalizedTitle || normalizedTitle.toLowerCase() === crackType.toLowerCase();
    return {
      article: indefiniteArticle(crackType),
      crackType,
      buildId: null,
      extraTitle: sameAsTag ? null : rawTitle,
    };
  }

  if (PURE_BUILD_ID_RE.test(rawTitle)) {
    return {
      article: 'a',
      crackType: 'LuaTools',
      buildId: rawTitle,
      extraTitle: null,
    };
  }

  const crackType = normalizeCrackLabel(rawTitle || 'LuaTools');
  return {
    article: indefiniteArticle(crackType),
    crackType,
    buildId: null,
    extraTitle: null,
  };
}

function actionHint(fix: LuaToolsFix): string {
  if (fix.hasManifest && fix.hasFix) {
    return 'Install the pinned manifest first so Steam locks to this build, then apply the crack.';
  }
  if (fix.hasManifest) {
    return 'Install the pinned manifest to lock Steam to this build.';
  }
  return 'The crack files will be applied directly to the installed game folder.';
}

export function LuaToolsFixesModal({
  appId,
  gameName,
  fixes,
  installed,
  hasAppliedCrack,
  onFixApplied,
  onClose,
}: LuaToolsFixesModalProps) {
  const [busyAction, setBusyAction] = useState<BusyAction>(null);
  const mountedRef = useRef(true);
  const busyRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const isBusy = busyAction !== null;

  const ensureSignedIn = async (): Promise<boolean> => {
    try {
      const status = await invoke<LuaToolsAuthStatus>('get_luatools_auth_status');
      if (!status?.signedIn) {
        toast.error('You must be signed in to LuaTools first.');
        return false;
      }
      return true;
    } catch (err: unknown) {
      toast.error(toErrorMessage(err));
      return false;
    }
  };

  const handleApplyCrack = async (fix: LuaToolsFix) => {
    if (busyRef.current || isBusy) return;
    if (!installed) {
      toast.error('Install the game locally before applying a crack.');
      return;
    }
    if (hasAppliedCrack) {
      toast.error('A crack is already applied. Remove it via Manage Crack first.');
      return;
    }

    busyRef.current = true;
    setBusyAction({ fixId: fix.id, slot: 'fix' });
    try {
      if (!(await ensureSignedIn())) return;
      if (await checkGameRunning(appId, gameName)) return;

      const message = await invoke<string>('apply_luatools_fix', {
        appId,
        fixId: fix.id,
        fixFilename: fix.fixFilename ?? undefined,
      });
      if (!mountedRef.current) return;
      toast.success(message);
      onFixApplied();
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

    busyRef.current = true;
    setBusyAction({ fixId: fix.id, slot: 'manifest' });
    try {
      if (!(await ensureSignedIn())) return;

      const message = await invoke<string>('install_luatools_fix_manifest', {
        appId,
        fixId: fix.id,
      });
      if (!mountedRef.current) return;
      toast.success(message);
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

  return (
    <ModalShell
      title={
        <>
          LuaTools Crack: <strong style={{ color: '#ffffff' }}>{gameName}</strong> ({appId})
        </>
      }
      onClose={onClose}
      closeDisabled={isBusy}
      containerClassName="uninstall-modal"
      bodyClassName="uninstall-modal-body"
    >
      {fixes.map((fix, index) => {
        const applyingThis = busyAction?.fixId === fix.id && busyAction.slot === 'fix';
        const installingManifestThis = busyAction?.fixId === fix.id && busyAction.slot === 'manifest';
        const summary = summarizeFix(fix);

        return (
          <div key={fix.id} className="luatools-fix-entry">
            {index > 0 && <div className="modal-separator" />}
            <p className="uninstall-modal-copy" style={{ color: 'var(--text-strong)' }}>
              This is {summary.article} <strong style={{ color: '#ffffff' }}>{summary.crackType}</strong> crack
              {summary.buildId ? (
                <>
                  {' '}
                  for <strong style={{ color: '#ffffff' }}>Build {summary.buildId}</strong>
                </>
              ) : summary.extraTitle ? (
                <> ({summary.extraTitle})</>
              ) : null}
              .
            </p>
            <p className="uninstall-modal-copy">{actionHint(fix)}</p>
            <div className="uninstall-modal-actions">
              {fix.hasManifest && (
                <button
                  type="button"
                  className="uninstall-btn"
                  disabled={isBusy}
                  onClick={() => void handleInstallManifest(fix)}
                >
                  {installingManifestThis ? 'Installing…' : 'Install Manifest'}
                </button>
              )}
              {fix.hasFix && (
                <button
                  type="button"
                  className="uninstall-btn"
                  disabled={isBusy}
                  onClick={() => void handleApplyCrack(fix)}
                >
                  {applyingThis ? 'Applying…' : 'Apply Crack'}
                </button>
              )}
            </div>
          </div>
        );
      })}
    </ModalShell>
  );
}
