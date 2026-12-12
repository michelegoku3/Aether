import { isPermissionErrorMessage, isRunningElevated, relaunchAsAdmin } from '../util/elevation';
import { toErrorMessage } from '../util/errors';

export type ToastType = 'info' | 'success' | 'warning' | 'error';

export interface ToastAction {
  label: string;
  onClick: () => void;
}

export interface ToastOptions {
  /** Replaces an existing toast with the same key in place (even while exiting). */
  replaceKey?: string;
  /** Auto-dismiss delay in milliseconds. Defaults to a per-type duration. */
  duration?: number;
  /** Optional inline action button rendered inside the toast. */
  action?: ToastAction;
}

export interface ToastItem {
  id: string;
  text: string;
  type: ToastType;
  state: 'visible' | 'exiting';
  replaceKey?: string;
  action?: ToastAction;
  /** Increments when an identical or keyed toast is refreshed in place. */
  bump: number;
}

export const MAX_VISIBLE_TOASTS = 3;
export const TOAST_EXIT_MS = 180;
export const MIN_RESUME_MS = 1_000;

export const DEFAULT_TOAST_DURATIONS: Record<ToastType, number> = {
  info: 4_000,
  success: 4_000,
  warning: 5_500,
  error: 6_500,
};

interface ToastEntry extends ToastItem {
  remainingMs: number;
  startedAt: number | null;
  hovered: boolean;
  autoTimer: ReturnType<typeof setTimeout> | null;
  exitTimer: ReturnType<typeof setTimeout> | null;
}

let nextId = 1;
let entries: ToastEntry[] = [];
let snapshot: ToastItem[] = [];
const listeners = new Set<() => void>();
let visibilityBound = false;

const isDocumentHidden = (): boolean => typeof document !== 'undefined' && document.visibilityState === 'hidden';

const emit = () => {
  snapshot = entries.map(({ id, text, type, state, replaceKey, action, bump }) => ({
    id,
    text,
    type,
    state,
    replaceKey,
    action,
    bump,
  }));
  for (const listener of listeners) {
    listener();
  }
};

const clearAutoTimer = (entry: ToastEntry) => {
  if (entry.autoTimer !== null) {
    clearTimeout(entry.autoTimer);
    entry.autoTimer = null;
  }
  entry.startedAt = null;
};

const clearExitTimer = (entry: ToastEntry) => {
  if (entry.exitTimer !== null) {
    clearTimeout(entry.exitTimer);
    entry.exitTimer = null;
  }
};

const removeEntry = (id: string) => {
  const index = entries.findIndex((entry) => entry.id === id);
  if (index === -1) return;
  const [removed] = entries.splice(index, 1);
  clearAutoTimer(removed);
  clearExitTimer(removed);
  emit();
};

const startExit = (entry: ToastEntry) => {
  if (entry.state === 'exiting') return;
  clearAutoTimer(entry);
  entry.state = 'exiting';
  entry.exitTimer = setTimeout(() => removeEntry(entry.id), TOAST_EXIT_MS);
  emit();
};

const armAutoTimer = (entry: ToastEntry) => {
  clearAutoTimer(entry);
  if (entry.state !== 'visible' || entry.hovered || isDocumentHidden()) return;
  if (entry.remainingMs <= 0) {
    startExit(entry);
    return;
  }
  entry.startedAt = Date.now();
  entry.autoTimer = setTimeout(() => startExit(entry), entry.remainingMs);
};

const pauseEntryClock = (entry: ToastEntry) => {
  if (entry.startedAt !== null) {
    const elapsed = Date.now() - entry.startedAt;
    entry.remainingMs = Math.max(0, entry.remainingMs - elapsed);
  }
  clearAutoTimer(entry);
};

const handleVisibilityChange = () => {
  if (isDocumentHidden()) {
    for (const entry of entries) {
      if (entry.state === 'visible') pauseEntryClock(entry);
    }
    return;
  }
  for (const entry of entries) {
    if (entry.state === 'visible' && !entry.hovered) {
      entry.remainingMs = Math.max(entry.remainingMs, MIN_RESUME_MS);
      armAutoTimer(entry);
    }
  }
};

const ensureVisibilityListener = () => {
  if (visibilityBound || typeof document === 'undefined') return;
  visibilityBound = true;
  document.addEventListener('visibilitychange', handleVisibilityChange);
};

const evictOverflow = () => {
  const visible = entries.filter((entry) => entry.state === 'visible');
  const overflow = visible.length - MAX_VISIBLE_TOASTS;
  for (let i = 0; i < overflow; i += 1) {
    startExit(visible[i]);
  }
};

const show = (rawText: string, type: ToastType, options?: ToastOptions): string => {
  const text = rawText.trim();
  if (!text) return '';

  ensureVisibilityListener();
  const duration = options?.duration ?? DEFAULT_TOAST_DURATIONS[type];
  const replaceKey = options?.replaceKey;
  const action = options?.action;

  // Replace-by-key revives even an exiting toast so fast transitions never
  // leave a stale notification behind or double-stack.
  if (replaceKey) {
    const existing = entries.find((entry) => entry.replaceKey === replaceKey);
    if (existing) {
      clearExitTimer(existing);
      existing.text = text;
      existing.type = type;
      existing.state = 'visible';
      existing.action = action;
      existing.remainingMs = duration;
      existing.bump += 1;
      armAutoTimer(existing);
      emit();
      return existing.id;
    }
  } else {
    // Deduplicate identical visible toasts (e.g. rapid repeated clicks).
    const duplicate = entries.find((entry) => entry.state === 'visible' && entry.type === type && entry.text === text);
    if (duplicate) {
      duplicate.action = action;
      duplicate.remainingMs = duration;
      duplicate.bump += 1;
      armAutoTimer(duplicate);
      emit();
      return duplicate.id;
    }
  }

  const entry: ToastEntry = {
    id: `toast-${nextId++}`,
    text,
    type,
    state: 'visible',
    replaceKey,
    action,
    bump: 0,
    remainingMs: duration,
    startedAt: null,
    hovered: false,
    autoTimer: null,
    exitTimer: null,
  };

  entries.push(entry);
  evictOverflow();
  armAutoTimer(entry);
  emit();
  return entry.id;
};

const dismiss = (idOrKey: string) => {
  const entry = entries.find((item) => item.id === idOrKey || item.replaceKey === idOrKey);
  if (entry) startExit(entry);
};

const clear = () => {
  for (const entry of entries) {
    clearAutoTimer(entry);
    clearExitTimer(entry);
  }
  entries = [];
  emit();
};

export const pauseToast = (id: string) => {
  const entry = entries.find((item) => item.id === id);
  if (!entry || entry.state !== 'visible' || entry.hovered) return;
  entry.hovered = true;
  pauseEntryClock(entry);
};

export const resumeToast = (id: string) => {
  const entry = entries.find((item) => item.id === id);
  if (!entry || !entry.hovered) return;
  entry.hovered = false;
  if (entry.state === 'visible' && !isDocumentHidden()) {
    entry.remainingMs = Math.max(entry.remainingMs, MIN_RESUME_MS);
    armAutoTimer(entry);
  }
};

export const subscribeToasts = (listener: () => void): (() => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};

export const getToastsSnapshot = (): ToastItem[] => snapshot;

const PERMISSION_TOAST_DURATION_MS = 10_000;

const showError = (text: string, options?: ToastOptions): string => {
  if (!options?.action && !isRunningElevated() && isPermissionErrorMessage(text)) {
    return show(text, 'error', {
      ...options,
      duration: options?.duration ?? PERMISSION_TOAST_DURATION_MS,
      action: {
        label: 'Restart as Admin',
        onClick: () => {
          void relaunchAsAdmin().catch((error) => {
            show(toErrorMessage(error), 'warning');
          });
        },
      },
    });
  }
  return show(text, 'error', options);
};

export const toast = {
  show,
  info: (text: string, options?: ToastOptions) => show(text, 'info', options),
  success: (text: string, options?: ToastOptions) => show(text, 'success', options),
  warning: (text: string, options?: ToastOptions) => show(text, 'warning', options),
  error: showError,
  dismiss,
  clear,
};
