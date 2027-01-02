import { describe, expect, it } from 'vitest';
import { describeExternalToolProgress, formatToolBytes } from './externalToolProgress';

describe('externalToolProgress', () => {
  it('formats bytes in KB and MB cleanly', () => {
    expect(formatToolBytes(512)).toBe('1 KB');
    expect(formatToolBytes(610_646)).toBe('596 KB');
    expect(formatToolBytes(13_802_820)).toBe('13.2 MB');
  });

  it('describes every install phase with bounded progress percentage', () => {
    expect(describeExternalToolProgress(null)).toEqual({
      label: 'Starting download...',
      percent: 0,
    });
    expect(
      describeExternalToolProgress({
        toolId: 'uco2',
        phase: 'downloading',
        downloadedBytes: 500_000,
        totalBytes: 1_000_000,
      })
    ).toEqual({
      label: 'Downloading... (488 KB / 977 KB)',
      percent: 48,
    });
    expect(
      describeExternalToolProgress({
        toolId: 'uco2',
        phase: 'verifying',
        downloadedBytes: 1_000_000,
        totalBytes: 1_000_000,
      })
    ).toEqual({
      label: 'Verifying SHA-256 checksum...',
      percent: 96,
    });
    expect(
      describeExternalToolProgress({
        toolId: 'uco2',
        phase: 'extracting',
        downloadedBytes: 1_000_000,
        totalBytes: 1_000_000,
      })
    ).toEqual({
      label: 'Extracting into ExternalTools...',
      percent: 98,
    });
    expect(
      describeExternalToolProgress({
        toolId: 'uco2',
        phase: 'finalizing',
        downloadedBytes: 1_000_000,
        totalBytes: 1_000_000,
      })
    ).toEqual({
      label: 'Finalizing...',
      percent: 100,
    });
  });
});
