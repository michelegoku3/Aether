import { useEffect, useMemo, useState } from 'react';

const HERO_CACHE_PREFIX = 'aether_hero_';
const HERO_CACHE_VERSION = 2;
const HERO_CACHE_TTL_MS = 30 * 24 * 60 * 60 * 1000;
const HERO_CACHE_MAX_FUTURE_SKEW_MS = 60 * 1000;
const MAX_PERSISTED_HEROES = 150;
const MIN_HERO_WIDTH = 300;
const MIN_HERO_HEIGHT = 120;
const MIN_LANDSCAPE_RATIO = 1.35;

const HERO_TEMPLATES = [
  // Landscape-only assets. Do not use library_600x900 here: that is the
  // vertical card poster and does not fit the action modal hero.
  'https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{id}/library_header.jpg',
  'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/library_header.jpg',
  'https://shared.steamstatic.com/store_item_assets/steam/apps/{id}/library_header.jpg',
  'https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg',
  'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg',
  'https://shared.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg',
  'https://cdn.akamai.steamstatic.com/steam/apps/{id}/header.jpg',
  'https://cdn.cloudflare.steamstatic.com/steam/apps/{id}/header.jpg',
  'https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{id}/capsule_616x353.jpg',
  'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/capsule_616x353.jpg',
  'https://shared.steamstatic.com/store_item_assets/steam/apps/{id}/capsule_616x353.jpg',
];

interface GameHeroImageProps {
  appId: string | number;
  name: string;
  canonicalUrl?: string;
}

interface PersistedHeroEnvelope {
  v: number;
  url: string;
  cachedAt: number;
}

let haveSweptHeroes = false;

const isValidHeroCachedAt = (cachedAt: unknown, now: number): cachedAt is number =>
  typeof cachedAt === 'number' &&
  Number.isFinite(cachedAt) &&
  now - cachedAt <= HERO_CACHE_TTL_MS &&
  cachedAt <= now + HERO_CACHE_MAX_FUTURE_SKEW_MS;

const parseHeroEnvelope = (raw: string | null, now: number): PersistedHeroEnvelope | null => {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<PersistedHeroEnvelope>;
    if (
      parsed.v !== HERO_CACHE_VERSION ||
      typeof parsed.url !== 'string' ||
      !isLandscapeCandidateUrl(parsed.url) ||
      !isValidHeroCachedAt(parsed.cachedAt, now)
    ) {
      return null;
    }
    return { v: HERO_CACHE_VERSION, url: parsed.url, cachedAt: parsed.cachedAt };
  } catch {
    return null;
  }
};

const sweepStaleHeroes = (now = Date.now(), force = false) => {
  if (!force && haveSweptHeroes) return;
  haveSweptHeroes = true;
  try {
    const toRemove: string[] = [];
    const kept: { key: string; cachedAt: number }[] = [];
    for (let i = 0; i < localStorage.length; i += 1) {
      const key = localStorage.key(i);
      if (!key || !key.startsWith(HERO_CACHE_PREFIX)) continue;
      const env = parseHeroEnvelope(localStorage.getItem(key), now);
      if (!env) {
        toRemove.push(key);
        continue;
      }
      kept.push({ key, cachedAt: env.cachedAt });
    }
    for (const key of toRemove) {
      try {
        localStorage.removeItem(key);
      } catch {
        /* ignore */
      }
    }
    if (kept.length > MAX_PERSISTED_HEROES) {
      kept.sort((a, b) => a.cachedAt - b.cachedAt);
      for (const { key } of kept.slice(0, kept.length - MAX_PERSISTED_HEROES)) {
        try {
          localStorage.removeItem(key);
        } catch {
          /* ignore */
        }
      }
    }
  } catch {
    /* localStorage unavailable */
  }
};

const getCachedHero = (appId: string) => {
  const now = Date.now();
  sweepStaleHeroes(now);
  try {
    const key = `${HERO_CACHE_PREFIX}${appId}`;
    const raw = localStorage.getItem(key);
    if (!raw) return null;
    const env = parseHeroEnvelope(raw, now);
    if (!env) {
      localStorage.removeItem(key);
      return null;
    }
    return env.url;
  } catch {
    return null;
  }
};

const saveCachedHero = (appId: string, url: string) => {
  try {
    const now = Date.now();
    const env: PersistedHeroEnvelope = { v: HERO_CACHE_VERSION, url, cachedAt: now };
    localStorage.setItem(`${HERO_CACHE_PREFIX}${appId}`, JSON.stringify(env));
    sweepStaleHeroes(now, true);
  } catch {
    /* quota or privacy mode: the hero cache is only an optimization */
  }
};

/** Drops every persisted hero URL so the next modal re-probes the CDN. */
export const clearCachedHeroes = () => {
  haveSweptHeroes = false;
  try {
    for (const key of Object.keys(localStorage)) {
      if (key.startsWith(HERO_CACHE_PREFIX)) {
        localStorage.removeItem(key);
      }
    }
  } catch {
    /* localStorage unavailable: nothing to clear */
  }
};

// Whether a URL is plausibly a landscape hero asset for the hero slot. Must
// cover the asset names the backend resolves (store_items `library_hero`/
// `hero_capsule`, appdetails `header_image`/`background`/`background_raw`),
// not just the predictable CDN templates below.
const isLandscapeCandidateUrl = (url?: string | null) => {
  if (!url) return false;
  const lower = url.toLowerCase();
  return (
    lower.includes('library_hero') ||
    lower.includes('hero_capsule') ||
    lower.includes('library_header') ||
    lower.includes('/header.jpg') ||
    lower.includes('/header.png') ||
    lower.includes('background_raw') ||
    lower.includes('/background') ||
    lower.includes('capsule_616x353')
  );
};

export const buildHeroUrls = (appId: string, canonicalUrl?: string) => {
  const seen = new Set<string>();
  const urls: string[] = [];
  const push = (url?: string | null) => {
    const normalized = url?.trim().split('?')[0];
    if (!normalized || seen.has(normalized)) return;
    seen.add(normalized);
    urls.push(normalized);
  };

  const cached = getCachedHero(appId);
  if (isLandscapeCandidateUrl(cached)) push(cached);
  if (isLandscapeCandidateUrl(canonicalUrl)) push(canonicalUrl);
  HERO_TEMPLATES.forEach((template) => push(template.replace('{id}', appId)));
  return urls;
};

const preloadHeroChain = (urls: string[], onResolved: (url: string | null) => void) => {
  let cancelled = false;
  let index = 0;

  const tryNext = () => {
    if (cancelled) return;
    const url = urls[index];
    if (!url) {
      onResolved(null);
      return;
    }

    const image = new Image();
    image.decoding = 'async';
    image.onload = () => {
      if (cancelled) return;
      const ratio = image.naturalWidth / Math.max(1, image.naturalHeight);
      if (image.naturalWidth < MIN_HERO_WIDTH || image.naturalHeight < MIN_HERO_HEIGHT || ratio < MIN_LANDSCAPE_RATIO) {
        index += 1;
        tryNext();
        return;
      }
      onResolved(url);
    };
    image.onerror = () => {
      index += 1;
      tryNext();
    };
    image.src = url;
  };

  tryNext();
  return () => {
    cancelled = true;
  };
};

export const GameHeroImage = ({ appId, name, canonicalUrl }: GameHeroImageProps) => {
  const appIdString = String(appId);
  const urls = useMemo(() => buildHeroUrls(appIdString, canonicalUrl), [appIdString, canonicalUrl]);
  const [resolvedUrl, setResolvedUrl] = useState<string | null>(null);

  useEffect(() => {
    setResolvedUrl(null);
    return preloadHeroChain(urls, (url) => {
      setResolvedUrl(url);
      if (url) saveCachedHero(appIdString, url);
    });
  }, [appIdString, urls]);

  return (
    <div className="game-action-hero">
      {resolvedUrl ? (
        <img src={resolvedUrl} alt={name} className="game-action-hero-image" />
      ) : (
        <div className="game-action-hero-fallback">Æ</div>
      )}
      <div className="game-action-hero-overlay">
        <span>{name}</span>
      </div>
    </div>
  );
};
