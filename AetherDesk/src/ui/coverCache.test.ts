import { beforeEach, describe, expect, it } from 'vitest';
import { clearCachedCovers, getCachedCover, saveCachedCover } from './coverCache';

const cover = {
  url: 'https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/10/library_capsule.jpg',
  fit: 'portrait' as const,
};

describe('clearCachedCovers', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('drops the memory LRU and the persisted entries', () => {
    saveCachedCover('10', cover);
    expect(getCachedCover('10')).toEqual(cover);
    expect(localStorage.getItem('aether_cover_v4_10')).toContain('library_capsule');

    clearCachedCovers();

    // A surviving memory hit would still answer here, so this also proves the
    // LRU was cleared and not just localStorage.
    expect(getCachedCover('10')).toBeNull();
    expect(localStorage.getItem('aether_cover_v4_10')).toBeNull();
  });

  it('leaves unrelated storage keys alone', () => {
    localStorage.setItem('aether_library_filter', 'installed');
    saveCachedCover('11', cover);

    clearCachedCovers();

    expect(localStorage.getItem('aether_library_filter')).toBe('installed');
  });

  it('evicts the oldest persisted entries when over MAX_PERSISTED_ENTRIES', () => {
    clearCachedCovers();
    const baseTime = Date.now() - 10_000;
    for (let i = 0; i < 205; i++) {
      localStorage.setItem(
        `aether_cover_v4_${i}`,
        JSON.stringify({
          v: 4,
          url: `https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/${i}/library_capsule.jpg`,
          fit: 'portrait',
          cachedAt: baseTime + i,
        })
      );
    }

    // Trigger lazy sweep via getCachedCover on the newest entry.
    expect(getCachedCover('204')).not.toBeNull();

    // Oldest 5 entries (0..4) must be evicted; newest entries (5..204) kept.
    for (let i = 0; i < 5; i++) {
      expect(localStorage.getItem(`aether_cover_v4_${i}`)).toBeNull();
    }
    for (let i = 5; i < 205; i++) {
      expect(localStorage.getItem(`aether_cover_v4_${i}`)).not.toBeNull();
    }
  });
});
