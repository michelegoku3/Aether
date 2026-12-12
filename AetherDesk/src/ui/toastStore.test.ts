import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_TOAST_DURATIONS,
  MAX_VISIBLE_TOASTS,
  MIN_RESUME_MS,
  TOAST_EXIT_MS,
  getToastsSnapshot,
  pauseToast,
  resumeToast,
  toast,
} from './toastStore';

const setVisibilityState = (state: DocumentVisibilityState) => {
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    value: state,
  });
  document.dispatchEvent(new Event('visibilitychange'));
};

describe('toastStore', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    setVisibilityState('visible');
    toast.clear();
  });

  afterEach(() => {
    toast.clear();
    setVisibilityState('visible');
    vi.useRealTimers();
  });

  it('ignores blank messages', () => {
    expect(toast.success('   ')).toBe('');
    expect(getToastsSnapshot()).toHaveLength(0);
  });

  it('auto-dismisses after default duration and removes after exit animation', () => {
    toast.success('Saved!');
    expect(getToastsSnapshot()).toHaveLength(1);
    expect(getToastsSnapshot()[0].state).toBe('visible');

    vi.advanceTimersByTime(DEFAULT_TOAST_DURATIONS.success - 1);
    expect(getToastsSnapshot()[0].state).toBe('visible');

    vi.advanceTimersByTime(1);
    expect(getToastsSnapshot()[0].state).toBe('exiting');

    vi.advanceTimersByTime(TOAST_EXIT_MS);
    expect(getToastsSnapshot()).toHaveLength(0);
  });

  it('deduplicates identical visible toasts and resets their timer', () => {
    const first = toast.error('Select a Lua game first.');
    vi.advanceTimersByTime(3_000);
    const second = toast.error('Select a Lua game first.');

    expect(second).toBe(first);
    expect(getToastsSnapshot()).toHaveLength(1);
    expect(getToastsSnapshot()[0].bump).toBe(1);

    // Timer was reset, so it must still be visible after another 4s.
    vi.advanceTimersByTime(4_000);
    expect(getToastsSnapshot()[0].state).toBe('visible');
  });

  it('revives an exiting toast when updated with the same replaceKey', () => {
    const id = toast.info('Step 1', { replaceKey: 'settings-op', duration: 1_000 });
    vi.advanceTimersByTime(1_000);
    expect(getToastsSnapshot()[0].state).toBe('exiting');

    const revived = toast.success('Settings saved!', { replaceKey: 'settings-op' });
    expect(revived).toBe(id);
    expect(getToastsSnapshot()).toHaveLength(1);
    expect(getToastsSnapshot()[0]).toMatchObject({
      text: 'Settings saved!',
      type: 'success',
      state: 'visible',
      bump: 1,
    });

    // Old exit timer must not remove the revived toast.
    vi.advanceTimersByTime(TOAST_EXIT_MS + 50);
    expect(getToastsSnapshot()).toHaveLength(1);
    expect(getToastsSnapshot()[0].state).toBe('visible');
  });

  it('evicts the oldest visible toast when exceeding MAX_VISIBLE_TOASTS', () => {
    for (let i = 1; i <= MAX_VISIBLE_TOASTS + 1; i += 1) {
      toast.info(`Notice ${i}`);
    }

    const snap = getToastsSnapshot();
    expect(snap.filter((t) => t.state === 'visible')).toHaveLength(MAX_VISIBLE_TOASTS);
    expect(snap[0]).toMatchObject({ text: 'Notice 1', state: 'exiting' });

    vi.advanceTimersByTime(TOAST_EXIT_MS);
    expect(getToastsSnapshot().map((t) => t.text)).toEqual(['Notice 2', 'Notice 3', 'Notice 4']);
  });

  it('pauses on hover and resumes with at least MIN_RESUME_MS remaining', () => {
    const id = toast.success('Installed', { duration: 2_000 });
    vi.advanceTimersByTime(1_800);
    pauseToast(id);

    vi.advanceTimersByTime(10_000);
    expect(getToastsSnapshot()[0].state).toBe('visible');

    resumeToast(id);
    vi.advanceTimersByTime(MIN_RESUME_MS - 1);
    expect(getToastsSnapshot()[0].state).toBe('visible');

    vi.advanceTimersByTime(1);
    expect(getToastsSnapshot()[0].state).toBe('exiting');
  });

  it('pauses timers while the document is hidden and resumes when visible again', () => {
    toast.success('Done in background', { duration: 3_000 });
    vi.advanceTimersByTime(1_000);

    setVisibilityState('hidden');
    vi.advanceTimersByTime(20_000);
    expect(getToastsSnapshot()[0].state).toBe('visible');

    setVisibilityState('visible');
    vi.advanceTimersByTime(1_999);
    expect(getToastsSnapshot()[0].state).toBe('visible');

    vi.advanceTimersByTime(1);
    expect(getToastsSnapshot()[0].state).toBe('exiting');
  });

  it('makes dismiss idempotent when called twice', () => {
    const id = toast.info('Hello');
    toast.dismiss(id);
    vi.advanceTimersByTime(TOAST_EXIT_MS / 2);
    toast.dismiss(id);

    vi.advanceTimersByTime(TOAST_EXIT_MS / 2);
    expect(getToastsSnapshot()).toHaveLength(0);
  });
});
