import { describe, expect, it } from 'vitest';
import {
  CATALOG_BLOCKED_STORAGE_KEY,
  CATALOG_HIDDEN_STORAGE_KEY,
  catalogHintView,
  catalogHintVisibility,
  loadCatalogSiteList,
  mergeCatalogHints,
  saveCatalogSiteList,
  visibleCatalogHints,
  withCatalogSite,
  withoutCatalogSite,
} from '../catalog';
import { MemoryPageCacheStorage } from '../cache';
import type { PageCatalogHint, PageSiteSummary } from '../../../types/pages';

const SITE = 'a'.repeat(64);
const OTHER = 'b'.repeat(64);
const THIRD = 'c'.repeat(64);
const NOW = 1_767_500_000_000;

function hint(overrides: Partial<PageCatalogHint> = {}): PageCatalogHint {
  return {
    site: SITE,
    version: 7,
    title: 'Trail notes hint',
    pages: 5,
    bytes: 1_794,
    updatedMs: NOW - 2 * 3_600_000,
    expiresMs: NOW + 86_400_000,
    channel: null,
    description: 'A public trail notice board.',
    source: 'announce',
    firstSeenMs: NOW - 3_600_000,
    lastSeenMs: NOW - 3_600_000,
    fresh: true,
    ...overrides,
  };
}

function siteSummary(overrides: Partial<PageSiteSummary> = {}): PageSiteSummary {
  return {
    site: SITE,
    title: 'Trail notes',
    version: 7,
    updatedMs: NOW - 3_600_000,
    index: 'index',
    pageCount: 5,
    bytes: 1_794,
    verified: true,
    private: false,
    cachedAtMs: NOW - 60_000,
    ...overrides,
  };
}

describe('catalog local state + merging', () => {
  it('persists and reloads hidden/blocked site keys, dropping corrupt or duplicate values', () => {
    const storage = new MemoryPageCacheStorage();
    saveCatalogSiteList(storage, CATALOG_HIDDEN_STORAGE_KEY, [SITE, SITE, 'not-a-key']);
    saveCatalogSiteList(storage, CATALOG_BLOCKED_STORAGE_KEY, [OTHER]);

    expect(loadCatalogSiteList(storage, CATALOG_HIDDEN_STORAGE_KEY)).toEqual([SITE]);
    expect(loadCatalogSiteList(storage, CATALOG_BLOCKED_STORAGE_KEY)).toEqual([OTHER]);

    storage.setItem(CATALOG_HIDDEN_STORAGE_KEY, '{not json');
    expect(loadCatalogSiteList(storage, CATALOG_HIDDEN_STORAGE_KEY)).toEqual([]);
    storage.setItem(CATALOG_HIDDEN_STORAGE_KEY, JSON.stringify({ hidden: [SITE] }));
    expect(loadCatalogSiteList(storage, CATALOG_HIDDEN_STORAGE_KEY)).toEqual([]);
  });

  it('filters hidden and blocked keys and keeps both lists local-only', () => {
    const hints = [hint(), hint({ site: OTHER, title: 'Other' })];
    expect(catalogHintVisibility(SITE, { hidden: [SITE], blocked: [] })).toBe('hidden');
    expect(catalogHintVisibility(SITE, { hidden: [], blocked: [SITE] })).toBe('blocked');
    expect(visibleCatalogHints(hints, { hidden: [SITE], blocked: [OTHER] })).toEqual([]);
    expect(visibleCatalogHints(hints, { hidden: [], blocked: [] })).toHaveLength(2);
  });

  it('adds/removes keys without duplicates and preserves list order', () => {
    expect(withCatalogSite([SITE], OTHER)).toEqual([SITE, OTHER]);
    expect(withCatalogSite([SITE], SITE)).toEqual([SITE]);
    expect(withCatalogSite([], 'nope')).toEqual([]);
    expect(withoutCatalogSite([SITE, OTHER], SITE)).toEqual([OTHER]);
  });

  it('merges live events without downgrading a tracked hint', () => {
    const current = [hint(), hint({ site: OTHER, version: 3, title: 'Other' })];
    const merged = mergeCatalogHints(current, [
      hint({ version: 6, title: 'Older replay' }),
      hint({ site: OTHER, version: 4, title: 'Newer' }),
      hint({ site: THIRD, version: 1, title: 'New' }),
    ]);
    expect(merged).toHaveLength(3);
    expect(merged.find((entry) => entry.site === SITE)?.version).toBe(7);
    expect(merged.find((entry) => entry.site === SITE)?.title).toBe('Trail notes hint');
    expect(merged.find((entry) => entry.site === OTHER)?.version).toBe(4);
    expect(merged.find((entry) => entry.site === THIRD)?.title).toBe('New');
  });

  it('keeps equal-version tracked metadata (first seen wins) but refreshes seen/freshness', () => {
    const merged = mergeCatalogHints(
      [hint({ fresh: false, lastSeenMs: NOW - 86_400_000 })],
      [hint({ title: 'Same version, different text', fresh: true, lastSeenMs: NOW - 60_000 })],
    );
    expect(merged[0]?.title).toBe('Trail notes hint');
    expect(merged[0]?.fresh).toBe(true);
    expect(merged[0]?.lastSeenMs).toBe(NOW - 60_000);
  });
});

describe('catalog hint views', () => {
  it('renders an unverified hint with its own freshness and source', () => {
    const view = catalogHintView(hint(), [], NOW);
    expect(view).toMatchObject({
      title: 'Trail notes hint',
      version: 7,
      pages: 5,
      bytes: 1_794,
      verified: false,
      superseded: false,
      claimedVersion: null,
      expired: false,
      sourceLabel: 'Public Mesh catalog',
    });
    expect(view.freshness).toContain('Fresh');
    expect(view.freshness).toContain('2h');
  });

  it('lets a verified manifest supersede the hint values', () => {
    const view = catalogHintView(hint(), [siteSummary({ version: 8, pageCount: 6, bytes: 2_048 })], NOW);
    expect(view).toMatchObject({
      title: 'Trail notes',
      version: 8,
      pages: 6,
      bytes: 2_048,
      verified: true,
      superseded: true,
      claimedVersion: null,
    });
  });

  it('shows a higher hint version only as an announced claim', () => {
    const view = catalogHintView(hint({ version: 9, pages: 8, bytes: 4_096 }), [siteSummary({ version: 7 })], NOW);
    expect(view.version).toBe(7);
    expect(view.pages).toBe(5);
    expect(view.claimedVersion).toBe(9);
    expect(view.verified).toBe(true);
  });

  it('does not supersede a hint from an unverified site record', () => {
    const view = catalogHintView(hint(), [siteSummary({ verified: false })], NOW);
    expect(view.superseded).toBe(false);
    expect(view.verified).toBe(false);
  });

  it('labels an expired hint and an unknown freshness honestly', () => {
    const expired = catalogHintView(hint({ expiresMs: NOW - 1 }), [], NOW);
    expect(expired.expired).toBe(true);
    expect(expired.freshness).toBe('Expired hint');

    const unknown = catalogHintView(hint({ fresh: null, updatedMs: null }), [], NOW);
    expect(unknown.freshness).toBe('Freshness unknown');

    const stale = catalogHintView(hint({ fresh: false }), [], NOW);
    expect(stale.freshness).toContain('Stale');
  });

  it('labels the bundled demo rows separately and marks a demo site as superseding', () => {
    const demoHint = hint({ site: SITE, demo: true, exampleOnly: false, source: 'example' });
    const unopened = catalogHintView(demoHint, [], NOW);
    expect(unopened.sourceLabel).toBe('Bundled example');
    expect(unopened.demo).toBe(false);

    const opened = catalogHintView(demoHint, [siteSummary({ site: SITE, demo: true, verified: false })], NOW);
    expect(opened.demo).toBe(true);
    expect(opened.verified).toBe(false);
    expect(opened.superseded).toBe(true);
  });
});
