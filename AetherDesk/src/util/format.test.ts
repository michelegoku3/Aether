import { describe, expect, it } from 'vitest';
import { cycleFilter, formatKilobytes, formatMegabytes, formatSpeed } from './format';

describe('format helpers', () => {
  it('formats byte sizes and speeds cleanly', () => {
    expect(formatMegabytes(1572864)).toBe('1.5 MB');
    expect(formatKilobytes(512)).toBe('512 B');
    expect(formatKilobytes(2048)).toBe('2.0 KB');
    expect(formatKilobytes(1024 * 1024)).toBe('1.0 MB');
    expect(formatSpeed(400)).toBe('400 B/s');
    expect(formatSpeed(2048)).toBe('2 KB/s');
    expect(formatSpeed(1572864)).toBe('1.5 MB/s');
  });

  it('cycles through filter values and wraps around', () => {
    const cycle = ['all', 'enabled', 'blocked'] as const;
    expect(cycleFilter(cycle, 'all')).toBe('enabled');
    expect(cycleFilter(cycle, 'blocked')).toBe('all');
  });
});
