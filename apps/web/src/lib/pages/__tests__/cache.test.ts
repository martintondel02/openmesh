import { describe, expect, it } from 'vitest';
import {
  MemoryPageCacheStorage,
  PAGES_CACHE_STORAGE_KEY,
  PagesCache,
  cachedSiteSummaries,
} from '../cache';
import type { PageDocument, PageSiteDetail, PageSourcePage } from '../../../types/pages';

const SITE_A = 'a'.repeat(64);
const SITE_B = 'b'.repeat(64);
const SITE_C = 'c'.repeat(64);

function documentFor(text: string): PageDocument {
  return {
    v: 1,
    blocks: [{ type: 'paragraph', text }],
    unknownBlocks: 0,
    invalidBlocks: 0,
    truncatedFields: 0,
    sanitizedFields: 0,
  };
}

function siteDetail(site: string, overrides: Partial<PageSiteDetail> = {}): PageSiteDetail {
  return {
    site,
    title: `Site ${site.slice(0, 4)}`,
    version: 7,
    updatedMs: 1_767_225_600_000,
    index: 'index',
    pageCount: 1,
    bytes: 314,
    verified: true,
    private: false,
    cachedAtMs: null,
    pages: [{ path: 'index', title: 'Home', block: 'd'.repeat(64), size: 314 }],
    assets: [],
    ...overrides,
  };
}

function sourcePage(site: string, overrides: Partial<PageSourcePage> = {}): PageSourcePage {
  return {
    site,
    path: 'index',
    title: 'Home',
    version: 7,
    updatedMs: 1_767_225_600_000,
    index: 'index',
    mime: 'application/openmesh-page+cbor',
    document: documentFor('Saved text'),
    verified: true,
    private: false,
    block: 'd'.repeat(64),
    sizeBytes: 314,
    blockHashChecked: true,
    cachedAtMs: null,
    ...overrides,
  };
}

describe('bounded page cache', () => {
  it('saves and reads a public page across sessions, and reports its size', () => {
    const storage = new MemoryPageCacheStorage();
    let now = 1_000;
    const cache = new PagesCache({ storage, now: () => now });
    cache.putSite(siteDetail(SITE_A));
    now += 1;
    expect(cache.putPage(sourcePage(SITE_A))).toBe('saved');
    const report = cache.report();
    expect(report.entries).toBe(1);
    expect(report.sites).toBe(1);
    expect(report.bytes).toBeGreaterThan(0);
    expect(report.privateEntries).toBe(0);
    expect(report.persistent).toBe(true);

    const reopened = new PagesCache({ storage, now: () => now + 5 });
    const page = reopened.getPage(SITE_A, 'index');
    expect(page?.document.blocks).toEqual([{ type: 'paragraph', text: 'Saved text' }]);
    expect(page?.verified).toBe(true);
    expect(page?.blockHashChecked).toBe(true);
    expect(reopened.siteDetail(SITE_A)?.pages).toHaveLength(1);
    expect(cachedSiteSummaries(reopened)[0]).toMatchObject({ site: SITE_A, cachedAtMs: 1_000 });
  });

  it('keeps private pages in memory only and never writes their text to storage', () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 2_000 });
    cache.putSite(siteDetail(SITE_A, { private: true }));
    expect(cache.putPage(sourcePage(SITE_A, { private: true, title: 'Private secret' }))).toBe('session-only');
    expect(cache.getPage(SITE_A, 'index')?.title).toBe('Private secret');
    expect(cache.report().privateEntries).toBe(1);
    const raw = storage.getItem(PAGES_CACHE_STORAGE_KEY) ?? '';
    expect(raw).not.toContain('Private secret');
    expect(raw).not.toContain(SITE_A);

    const restarted = new PagesCache({ storage });
    expect(restarted.getPage(SITE_A, 'index')).toBeNull();
    expect(restarted.report().privateEntries).toBe(0);
  });

  it('drops private entries written by an older build on load', () => {
    const storage = new MemoryPageCacheStorage();
    storage.setItem(
      PAGES_CACHE_STORAGE_KEY,
      JSON.stringify({
        v: 1,
        sites: { [SITE_A]: { ...siteDetail(SITE_A), private: true } },
        pages: {
          [`${SITE_A}/index`]: {
            ...sourcePage(SITE_A),
            private: true,
            document: documentFor('leaked'),
          },
        },
      }),
    );
    const cache = new PagesCache({ storage });
    expect(cache.getPage(SITE_A, 'index')).toBeNull();
    expect(cache.report().entries).toBe(0);
    expect(storage.getItem(PAGES_CACHE_STORAGE_KEY)).not.toContain('leaked');
  });

  it('evicts the least recently used site when the site budget is exceeded', () => {
    const storage = new MemoryPageCacheStorage();
    let now = 1;
    const cache = new PagesCache({ storage, now: () => now, maxSites: 2, maxTotalBytes: 10_000_000 });
    for (const site of [SITE_A, SITE_B, SITE_C]) {
      now += 1;
      cache.putSite(siteDetail(site));
      now += 1;
      cache.putPage(sourcePage(site));
    }
    expect(cache.listSites().map((site) => site.site).sort()).toEqual([SITE_B, SITE_C].sort());
    expect(cache.getPage(SITE_A, 'index')).toBeNull();
    expect(cache.getPage(SITE_B, 'index')).not.toBeNull();
  });

  it('refuses a page larger than the per-site quota instead of breaking the cache', () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, maxSiteBytes: 40 });
    cache.putSite(siteDetail(SITE_A));
    expect(cache.putPage(sourcePage(SITE_A))).toBe('quota');
    expect(cache.report().entries).toBe(0);
  });

  it('purges a persisted copy when a site is later marked private', () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 2_500 });
    cache.putSite(siteDetail(SITE_A));
    cache.putPage(sourcePage(SITE_A));
    expect(storage.getItem(PAGES_CACHE_STORAGE_KEY)).toContain('Saved text');

    cache.putSite(siteDetail(SITE_A, { private: true }));
    cache.putPage(sourcePage(SITE_A, { private: true, document: documentFor('private now') }));
    expect(storage.getItem(PAGES_CACHE_STORAGE_KEY) ?? '').not.toContain('Saved text');
    expect(storage.getItem(PAGES_CACHE_STORAGE_KEY) ?? '').not.toContain('private now');
    expect(cache.getPage(SITE_A, 'index')?.document.blocks).toEqual([{ type: 'paragraph', text: 'private now' }]);
    expect(new PagesCache({ storage }).getPage(SITE_A, 'index')).toBeNull();
  });

  it('clears saved pages and storage with an explicit action', () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 3_000 });
    cache.putSite(siteDetail(SITE_A));
    cache.putPage(sourcePage(SITE_A));
    cache.putSite(siteDetail(SITE_B, { private: true }));
    cache.putPage(sourcePage(SITE_B, { private: true }));
    expect(cache.report().entries).toBe(2);

    const cleared = cache.clear();
    expect(cleared.entries).toBe(2);
    expect(cleared.sites).toBe(2);
    expect(cache.report()).toMatchObject({ entries: 0, sites: 0, bytes: 0, privateEntries: 0 });
    expect(storage.getItem(PAGES_CACHE_STORAGE_KEY)).toBeNull();
    expect(new PagesCache({ storage }).report().entries).toBe(0);
  });

  it('ignores corrupt storage and still works for the session', () => {
    const storage = new MemoryPageCacheStorage();
    storage.setItem(PAGES_CACHE_STORAGE_KEY, '{not json');
    const cache = new PagesCache({ storage });
    expect(cache.report().entries).toBe(0);
    cache.putSite(siteDetail(SITE_A));
    expect(cache.putPage(sourcePage(SITE_A))).toBe('saved');
    expect(cache.getPage(SITE_A, 'index')).not.toBeNull();
  });

  it('works in session-only mode when browser storage is unavailable', () => {
    const cache = new PagesCache({ storage: null, now: () => 4_000 });
    cache.putSite(siteDetail(SITE_A));
    expect(cache.putPage(sourcePage(SITE_A))).toBe('session-only');
    expect(cache.report().persistent).toBe(false);
    expect(cache.getPage(SITE_A, 'index')).not.toBeNull();
  });

  it('accepts a verified newer manifest: reuses unchanged bodies, marks changed stale, drops removed pages', () => {
    const storage = new MemoryPageCacheStorage();
    let now = 5_000;
    const cache = new PagesCache({ storage, now: () => now });
    const v7Pages = [
      { path: 'index', title: 'Home', block: '1'.repeat(64), size: 314 },
      { path: 'about', title: 'About', block: '2'.repeat(64), size: 387 },
      { path: 'notes', title: 'Notes', block: '3'.repeat(64), size: 400 },
    ];
    cache.putSite(siteDetail(SITE_A, { version: 7, pages: v7Pages }));
    for (const page of v7Pages) {
      now += 1;
      cache.putPage(
        sourcePage(SITE_A, {
          path: page.path,
          title: page.title,
          block: page.block,
          sizeBytes: page.size,
          version: 7,
        }),
      );
    }

    const offered = siteDetail(SITE_A, {
      version: 8,
      bodyHash: 'b'.repeat(64),
      pages: [
        { path: 'index', title: 'Home', block: '4'.repeat(64), size: 291 },
        { path: 'about', title: 'About', block: '2'.repeat(64), size: 387 },
        { path: 'contact', title: 'Contact', block: '5'.repeat(64), size: 345 },
      ],
    });
    const result = cache.acceptSiteManifest(offered);
    expect(result.diff).toEqual({
      changed: ['index'],
      unchanged: ['about'],
      added: ['contact'],
      removed: ['notes'],
    });

    // Unchanged body is the v8 body: retagged, not refetched, still readable offline.
    expect(cache.getPage(SITE_A, 'about')).toMatchObject({ version: 8, stale: false });
    // Changed body stays readable but is explicitly stale, not presented as v8.
    expect(cache.getPage(SITE_A, 'index')).toMatchObject({ version: 7, stale: true });
    expect(cache.getPage(SITE_A, 'notes')).toBeNull();
    expect(cache.getSite(SITE_A)).toMatchObject({ version: 8, bodyHash: 'b'.repeat(64) });
    expect(cache.updateInfo(SITE_A)).toMatchObject({
      status: 'update-available',
      cachedVersion: 7,
      availableVersion: 8,
      changedPaths: ['index'],
      removedPaths: ['notes'],
    });
    expect(cache.report().siteVersions[0]).toMatchObject({
      site: SITE_A,
      version: 8,
      stalePages: 1,
      updateAvailable: true,
    });

    // Replacing the changed body with the verified v8 block settles the update.
    now += 1;
    cache.putPage(
      sourcePage(SITE_A, {
        path: 'index',
        block: '4'.repeat(64),
        sizeBytes: 291,
        version: 8,
        document: documentFor('v8 home'),
      }),
    );
    expect(cache.getPage(SITE_A, 'index')).toMatchObject({ version: 8, stale: false });
    expect(cache.updateInfo(SITE_A)?.status).toBe('current');
    expect(cache.report().siteVersions[0]).toMatchObject({ stalePages: 0, updateAvailable: false });
  });

  it('persists pending update metadata and never downgrades an accepted version', () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 6_000 });
    const v7Pages = [{ path: 'index', title: 'Home', block: '1'.repeat(64), size: 314 }];
    cache.putSite(siteDetail(SITE_A, { version: 7, pages: v7Pages }));
    cache.putPage(sourcePage(SITE_A, { block: '1'.repeat(64) }));
    cache.acceptSiteManifest(
      siteDetail(SITE_A, {
        version: 8,
        bodyHash: 'b'.repeat(64),
        pages: [{ path: 'index', title: 'Home', block: '2'.repeat(64), size: 291 }],
      }),
    );

    const reopened = new PagesCache({ storage, now: () => 7_000 });
    expect(reopened.getSite(SITE_A)?.version).toBe(8);
    expect(reopened.getPage(SITE_A, 'index')?.stale).toBe(true);
    expect(reopened.updateInfo(SITE_A)).toMatchObject({
      status: 'update-available',
      cachedVersion: 7,
      availableVersion: 8,
    });

    // A late v7 response must not overwrite the accepted v8 record.
    reopened.putSite(siteDetail(SITE_A, { version: 7, pages: v7Pages }));
    expect(reopened.getSite(SITE_A)?.version).toBe(8);
  });
});
