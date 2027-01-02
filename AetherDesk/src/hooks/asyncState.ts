import { useCallback, useMemo, useRef, useState } from 'react';

/**
 * Explicit lifecycle state for an asynchronous resource so callers never have
 * to infer whether a default value means "still loading", "empty", or "failed".
 */
export type AsyncState<T> =
  | { phase: 'idle' }
  | { phase: 'loading'; data?: T }
  | { phase: 'ready'; data: T }
  | { phase: 'error'; error: string; data?: T };

export interface LatestRequestGate {
  /** Starts a new request epoch and returns its monotonic token. */
  begin: () => number;
  /** Returns true only if `token` belongs to the most recent `begin()` call. */
  isCurrent: (token: number) => boolean;
  /** Invalidates any currently in-flight request without starting a new one. */
  invalidate: () => void;
}

/**
 * Monotonic request-epoch guard that discards stale out-of-order async
 * responses before they can overwrite newer UI state.
 */
export function useLatestRequest(): LatestRequestGate {
  const epochRef = useRef(0);

  const begin = useCallback(() => {
    epochRef.current += 1;
    return epochRef.current;
  }, []);

  const isCurrent = useCallback((token: number) => token === epochRef.current, []);

  const invalidate = useCallback(() => {
    epochRef.current += 1;
  }, []);

  return useMemo(() => ({ begin, isCurrent, invalidate }), [begin, isCurrent, invalidate]);
}

export type SingleFlightResult<T> = { ran: true; value: T } | { ran: false };

export interface SingleFlightGate {
  /** Reactive busy flag for disabling UI controls while the action is running. */
  inFlight: boolean;
  /** Synchronous check for handlers invoked within the same React tick. */
  isInFlight: () => boolean;
  /** Runs `fn` exclusively; returns `{ ran: false }` if already in flight. */
  run: <T>(fn: () => Promise<T>) => Promise<SingleFlightResult<T>>;
}

/**
 * Synchronous re-entrancy guard with guaranteed release in `finally`.
 * Prevents double-click races before React has flushed disabled button state.
 */
export function useSingleFlight(): SingleFlightGate {
  const inFlightRef = useRef(false);
  const [inFlight, setInFlight] = useState(false);

  const isInFlight = useCallback(() => inFlightRef.current, []);

  const run = useCallback(async <T>(fn: () => Promise<T>): Promise<SingleFlightResult<T>> => {
    if (inFlightRef.current) {
      return { ran: false };
    }
    inFlightRef.current = true;
    setInFlight(true);
    try {
      const value = await fn();
      return { ran: true, value };
    } finally {
      inFlightRef.current = false;
      setInFlight(false);
    }
  }, []);

  return useMemo(() => ({ inFlight, isInFlight, run }), [inFlight, isInFlight, run]);
}
