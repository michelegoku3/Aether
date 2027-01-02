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

interface LuaToolsAuthStatus {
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
        const dateLabel = formatFixDate(fix.createdAt);
        const applyingThis = busyAction?.fixId === fix.id && busyAction.slot === 'fix';
        const installingManifestThis = busyAction?.fixId === fix.id && busyAction.slot === 'manifest';

        return (
          <div key={fix.id} className="luatools-fix-entry">
            {index > 0 && <div className="modal-separator" />}
            <p className="uninstall-modal-lead">
              <strong style={{ color: '#ffffff' }}>{fix.title}</strong>
              {dateLabel && <span className="luatools-fix-date"> ({dateLabel})</span>}
            </p>
            {fix.description && (
              <p className="uninstall-modal-copy" style={{ whiteSpace: 'pre-wrap' }}>
                {fix.description}
              </p>
            )}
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
