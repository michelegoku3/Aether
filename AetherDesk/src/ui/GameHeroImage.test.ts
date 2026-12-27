import { beforeEach, describe, expect, it } from 'vitest';
import { buildHeroUrls, clearCachedHeroes } from './GameHeroImage';

const putEnvelope = (appId: string, url: string, cachedAt: number) => {
  localStorage.setItem(`aether_hero_${appId}`, JSON.stringify({ v: 2, url, cachedAt }));
};

describe('GameHeroImage cache', () => {
  beforeEach(() => {
    localStorage.clear();
    clearCachedHeroes();
  });

  it('reuses a fresh persisted landscape hero URL and clears on reset', () => {
    const url = 'https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/730/header.jpg';
    putEnvelope('730', url, Date.now());
    expect(buildHeroUrls('730')[0]).toBe(url);

    clearCachedHeroes();
    expect(localStorage.getItem('aether_hero_730')).toBeNull();
  });

  it('sweeps expired and legacy plain-string cache entries', () => {
    const oldUrl = 'https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/10/library_header.jpg';
    const legacyUrl = 'https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/20/header.jpg';
    const thirtyOneDaysAgo = Date.now() - 31 * 24 * 60 * 60 * 1000;
    putEnvelope('10', oldUrl, thirtyOneDaysAgo);
    localStorage.setItem('aether_hero_20', legacyUrl);

    expect(buildHeroUrls('10')).toContain(oldUrl);
    expect(localStorage.getItem('aether_hero_10')).toBeNull();
    expect(localStorage.getItem('aether_hero_20')).toBeNull();
  });

  it('sweeps the oldest entries when exceeding the persisted cap', () => {
    const base = Date.now() - 10_000;
    for (let i = 0; i < 155; i += 1) {
      putEnvelope(
        String(i),
        `https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/${i}/header.jpg`,
        base + i
      );
    }
    buildHeroUrls('154');
    const keys = Object.keys(localStorage).filter((key) => key.startsWith('aether_hero_'));
    expect(keys.length).toBeLessThanOrEqual(150);
    expect(localStorage.getItem('aether_hero_0')).toBeNull();
    expect(localStorage.getItem('aether_hero_154')).not.toBeNull();
  });
});
