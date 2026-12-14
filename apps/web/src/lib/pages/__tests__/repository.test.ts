import { describe, expect, it } from 'vitest';
import { PagesRepository } from '../repository';
import { MemoryPageCacheStorage, PagesCache } from '../cache';
import { PagesApiError } from '../api';
import type {
  BridgePagesCacheReport,
  PageDocument,
  PageSiteDetail,
  PageSiteSummary,
  PageSourcePage,
  PagesSource,
} from '../../../types/pages';

const SITE = 'a'.repeat(64);
const OTHER_SITE = 'b'.repeat(64);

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

function siteDetail(overrides: Partial<PageSiteDetail> = {}): PageSiteDetail {
  return {
    site: SITE,
    title: 'Trail notes',
    version: 7,
    updatedMs: 1_767_225_600_000,
    index: 'index',
    pageCount: 2,
    bytes: 700,
    verified: true,
    private: false,
    cachedAtMs: null,
    pages: [
      { path: 'index', title: 'Trail notes', block: 'c'.repeat(64), size: 314 },
      { path: 'about', title: 'About', block: 'd'.repeat(64), size: 387 },
    ],
    assets: [],
    ...overrides,
  };
}

function sourcePage(path = 'index', overrides: Partial<PageSourcePage> = {}): PageSourcePage {
  return {
    site: SITE,
    path,
    title: path === 'index' ? 'Trail notes' : 'About',
    version: 7,
    updatedMs: 1_767_225_600_000,
    index: 'index',
    mime: 'application/openmesh-page+cbor',
    document: documentFor(`${path} text`),
    verified: true,
    private: false,
    block: 'c'.repeat(64),
    sizeBytes: 314,
    blockHashChecked: true,
    cachedAtMs: null,
    ...overrides,
  };
}

class FakeSource implements PagesSource {
  listCalls = 0;
  siteCalls = 0;
  pageCalls = 0;
  listResult: PageSiteSummary[] = [];
  siteResult: PageSiteDetail = siteDetail();
  pageResult: PageSourcePage = sourcePage();
  siteError: unknown = null;
  pageError: unknown = null;
  listError: unknown = null;

  async listSites(): Promise<PageSiteSummary[]> {
    this.listCalls += 1;
    if (this.listError) throw this.listError;
    return this.listResult;
  }

  async getSite(): Promise<PageSiteDetail> {
    this.siteCalls += 1;
    if (this.siteError) throw this.siteError;
    return this.siteResult;
  }

  async getPage(): Promise<PageSourcePage> {
    this.pageCalls += 1;
    if (this.pageError) throw this.pageError;
    return this.pageResult;
  }
}

describe('pages repository', () => {
  it('opens a cached page instantly without touching the bridge', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 5_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage());
    const source = new FakeSource();
    const repository = new PagesRepository({ source, cache, now: () => 5_000 });

    const result = await repository.openPageAddress(`om://${SITE}/index`);
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.fromCache).toBe(true);
    expect(result.cacheStatus).toBe('saved');
    expect(result.provenance).toMatchObject({ fromCache: true, source: 'device', verified: true, version: 7 });
    expect(source.siteCalls).toBe(0);
    expect(source.pageCalls).toBe(0);
  });

  it('fetches a cache miss, saves it, and then serves it offline on the next open', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 6_000 });
    const source = new FakeSource();
    source.listResult = [siteDetail()];
    const repository = new PagesRepository({ source, cache, now: () => 6_000 });

    const first = await repository.openPageAddress(`om://${SITE}/index`);
    expect(first.ok).toBe(true);
    if (!first.ok) return;
    expect(first.fromCache).toBe(false);
    expect(first.cacheStatus).toBe('saved');
    expect(first.provenance).toMatchObject({ source: 'bridge', verified: true, demo: false });
    expect(source.siteCalls).toBe(1);
    expect(source.pageCalls).toBe(1);

    const secondSource = new FakeSource();
    secondSource.siteError = new Error('bridge offline');
    const offlineRepository = new PagesRepository({
      source: secondSource,
      cache: new PagesCache({ storage, now: () => 7_000 }),
      now: () => 7_000,
    });
    const second = await offlineRepository.openPageAt(SITE, 'index');
    expect(second.ok).toBe(true);
    if (second.ok) {
      expect(second.fromCache).toBe(true);
      expect(second.document.blocks).toEqual([{ type: 'paragraph', text: 'index text' }]);
    }
    expect(secondSource.siteCalls).toBe(0);
  });

  it('resolves om://<key> to the manifest index page', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 8_000 });
    const source = new FakeSource();
    source.siteResult = siteDetail({ index: 'index' });
    source.pageResult = sourcePage('index');
    const repository = new PagesRepository({ source, cache, now: () => 8_000 });

    const result = await repository.openPageAddress(`om://${SITE}`);
    expect(result.ok).toBe(true);
    if (result.ok) {
      expect(result.page.path).toBe('index');
      expect(result.provenance.version).toBe(7);
    }
    expect(source.siteCalls).toBe(1);
  });

  it('falls back to the local catalog when the bridge is offline', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 9_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage());
    const source = new FakeSource();
    source.listError = new PagesApiError('no answer', 0, 'network');
    const repository = new PagesRepository({ source, cache });

    const catalog = await repository.catalog();
    expect(catalog.cacheOnly).toBe(true);
    expect(catalog.failure?.kind).toBe('offline');
    expect(catalog.entries).toHaveLength(1);
    expect(catalog.entries[0]).toMatchObject({ site: SITE, cached: true, pages: expect.any(Array) });
  });

  it('does not wait for the bridge when the catalog is requested offline', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage());
    const source = new FakeSource();
    const repository = new PagesRepository({ source, cache });
    const catalog = await repository.catalog({ offline: true });
    expect(catalog.cacheOnly).toBe(true);
    expect(catalog.failure?.kind).toBe('offline');
    expect(catalog.entries).toHaveLength(1);
    expect(source.listCalls).toBe(0);
  });

  it('keeps the saved copy when a refresh fails the security check', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 10_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage());
    const source = new FakeSource();
    source.siteError = new PagesApiError('signature failed', 409, 'wrong_site');
    const repository = new PagesRepository({ source, cache, now: () => 10_000 });

    const result = await repository.openPageAt(SITE, 'index', { refresh: true });
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.failure.kind).toBe('tamper');
    expect(result.failure.helpTopic).toBe('security');
    expect(result.cached?.document.blocks).toEqual([{ type: 'paragraph', text: 'index text' }]);
    expect(result.cached?.provenance.fromCache).toBe(true);
  });

  it('maps a rollback with the cached and offered versions', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 11_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage());
    const source = new FakeSource();
    source.siteError = new PagesApiError('older', 409, 'rollback', { offeredVersion: 6, cachedVersion: 7 });
    const repository = new PagesRepository({ source, cache, now: () => 11_000 });

    const result = await repository.openPageAt(SITE, 'index', { refresh: true });
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.failure.kind).toBe('rollback');
    expect(result.failure.cachedVersion).toBe(7);
    expect(result.failure.offeredVersion).toBe(6);
    expect(result.cached).toBeTruthy();
  });

  it('shows the update-the-app state for an unsupported page format version', async () => {
    const storage = new MemoryPageCacheStorage();
    const source = new FakeSource();
    source.pageError = new PagesApiError('This page uses format version 2', 502, 'unsupported_version', {
      parseReason: 'unsupported-version',
    });
    const repository = new PagesRepository({ source, cache: new PagesCache({ storage }) });
    const result = await repository.openPageAt(SITE, 'index');
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.failure.kind).toBe('unsupported-version');
    expect(result.failure.title).toContain('newer version of OpenMesh');
    expect(result.cached).toBeUndefined();
  });

  it('shows a not-cached state when neither the device nor the bridge has the page', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage });
    const source = new FakeSource();
    source.pageError = new PagesApiError('not cached', 404, 'page_not_cached');
    const repository = new PagesRepository({ source, cache });

    const result = await repository.openPageAt(SITE, 'index');
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.failure.kind).toBe('not-cached');
    expect(result.failure.retryable).toBe(true);
    expect(result.cached).toBeUndefined();
  });

  it('rejects an invalid address before any network call', async () => {
    const source = new FakeSource();
    const repository = new PagesRepository({ source, cache: new PagesCache({ storage: new MemoryPageCacheStorage() }) });
    const result = await repository.openPageAddress('https://example.com');
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.failure.kind).toBe('invalid-address');
    expect(result.failure.title).toBe('This is a mesh address bar');
    expect(source.listCalls + source.siteCalls + source.pageCalls).toBe(0);
  });

  it('keeps private pages session-only even after a successful open', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 12_000 });
    const source = new FakeSource();
    source.siteResult = siteDetail({ private: true });
    source.pageResult = sourcePage('index', { private: true });
    const repository = new PagesRepository({ source, cache, now: () => 12_000 });

    const result = await repository.openPageAt(SITE, 'index');
    expect(result.ok).toBe(true);
    if (result.ok) expect(result.cacheStatus).toBe('session-only');
    expect(cache.report().privateEntries).toBe(1);
    expect(new PagesCache({ storage }).getPage(SITE, 'index')).toBeNull();
    expect(storage.getItem('openmesh.pages.cache.v1')).toBeNull();
  });

  it('does not save an unchecked page and says so through cacheStatus', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage });
    const source = new FakeSource();
    source.siteResult = siteDetail({ verified: false });
    source.pageResult = sourcePage('index', { verified: false });
    const repository = new PagesRepository({ source, cache });

    const result = await repository.openPageAt(SITE, 'index');
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.cacheStatus).toBe('not-saved');
    expect(result.provenance.storage).toBe('none');
    expect(cache.report().entries).toBe(0);
  });

  it('reports the local cache and optional bridge diagnostics', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 13_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage());
    const bridge: BridgePagesCacheReport = {
      bytes: 2_048,
      sites: 1,
      blocks: 3,
      quotaBytes: 67_108_864,
      evictions: 0,
      privateBytes: 0,
      privatePages: 0,
    };
    const repository = new PagesRepository({
      source: new FakeSource(),
      cache,
      getBridgeCache: async () => bridge,
    });
    const report = await repository.cacheReport();
    expect(report.local.entries).toBe(1);
    expect(report.bridge).toEqual(bridge);
    expect(report.bridgeFailure).toBeNull();
  });

  it('accepts a known site key and rejects a malformed one', async () => {
    const source = new FakeSource();
    source.listResult = [];
    const repository = new PagesRepository({ source, cache: new PagesCache({ storage: new MemoryPageCacheStorage() }) });
    const invalid = await repository.openPageAt('not-a-key', 'index');
    expect(invalid.ok).toBe(false);
    if (!invalid.ok) expect(invalid.failure.kind).toBe('invalid-address');
    source.siteError = new PagesApiError('missing', 404, 'site_not_found');
    const other = await repository.openPageAt(OTHER_SITE, 'index');
    expect(other.ok).toBe(false);
    if (!other.ok) expect(other.failure.kind).toBe('site-not-found');
  });

  it('detects a newer verified version from site detail and marks only changed saved pages stale', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 20_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    cache.putPage(sourcePage('about', { block: 'd'.repeat(64), sizeBytes: 387, title: 'About' }));
    const source = new FakeSource();
    source.siteResult = newerDetail();
    const repository = new PagesRepository({ source, cache, now: () => 20_000 });

    const update = await repository.checkForUpdates(SITE);
    expect(update).toMatchObject({
      status: 'update-available',
      cachedVersion: 7,
      availableVersion: 8,
      changedPaths: ['index'],
      unchangedPaths: ['about'],
      canUpdate: true,
    });
    // Checking a version never fetches page bodies.
    expect(source.pageCalls).toBe(0);
    // Unchanged page is retagged as the v8 body; changed page keeps v7 bytes, marked stale.
    expect(cache.getPage(SITE, 'about')).toMatchObject({ version: 8, stale: false });
    expect(cache.getPage(SITE, 'index')).toMatchObject({ version: 7, stale: true });
    expect(cache.updateInfo(SITE)?.status).toBe('update-available');
  });

  it('reuses an unchanged saved page without refetching when the manifest is newer', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 21_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    cache.putPage(sourcePage('about', { block: 'd'.repeat(64), sizeBytes: 387, title: 'About' }));
    const source = new FakeSource();
    source.siteResult = newerDetail({
      pages: [
        { path: 'index', title: 'Trail notes', block: 'c'.repeat(64), size: 314 },
        { path: 'about', title: 'About', block: 'd'.repeat(64), size: 387 },
      ],
    });
    const repository = new PagesRepository({ source, cache, now: () => 21_000 });

    const result = await repository.openPageAt(SITE, 'index', { refresh: true });
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.fromCache).toBe(true);
    expect(result.provenance.version).toBe(8);
    expect(result.page.block).toBe('c'.repeat(64));
    expect(source.pageCalls).toBe(0);
    expect(cache.getPage(SITE, 'index')).toMatchObject({ version: 8, stale: false });
  });

  it('refetches only a changed saved page and replaces it after the block matches the manifest', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 22_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    cache.putPage(sourcePage('about', { block: 'd'.repeat(64), sizeBytes: 387, title: 'About' }));
    const source = new FakeSource();
    source.siteResult = newerDetail();
    source.pageResult = sourcePage('index', {
      version: 8,
      block: 'e'.repeat(64),
      sizeBytes: 291,
      document: documentFor('new index text'),
    });
    const repository = new PagesRepository({ source, cache, now: () => 22_000 });

    const result = await repository.openPageAt(SITE, 'index', { refresh: true });
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.fromCache).toBe(false);
    expect(result.document.blocks).toEqual([{ type: 'paragraph', text: 'new index text' }]);
    expect(source.pageCalls).toBe(1);
    expect(cache.getPage(SITE, 'index')).toMatchObject({ version: 8, stale: false, block: 'e'.repeat(64) });
    expect(cache.getPage(SITE, 'about')).toMatchObject({ version: 8, stale: false });
  });

  it('updates only changed saved pages through the explicit update action', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 23_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    cache.putPage(sourcePage('about', { block: 'd'.repeat(64), sizeBytes: 387, title: 'About' }));
    const source = new FakeSource();
    source.siteResult = newerDetail();
    source.pageResult = sourcePage('index', {
      version: 8,
      block: 'e'.repeat(64),
      sizeBytes: 291,
      document: documentFor('new index text'),
    });
    const repository = new PagesRepository({ source, cache, now: () => 23_000 });

    // First mark the update (the user pressed "Check for newer"), then apply it.
    const checked = await repository.checkForUpdates(SITE);
    expect(checked.status).toBe('update-available');
    const updated = await repository.updateSite(SITE);
    expect(updated.status).toBe('current');
    expect(updated.updatedPaths).toEqual(['index']);
    expect(source.pageCalls).toBe(1);
    expect(cache.getPage(SITE, 'index')).toMatchObject({ version: 8, stale: false });
    expect(cache.getPage(SITE, 'about')).toMatchObject({ version: 8, stale: false });
  });

  it('drops pages removed by the new manifest and never reopens the removed saved body', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 24_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    cache.putPage(sourcePage('about', { block: 'd'.repeat(64), sizeBytes: 387, title: 'About' }));
    const source = new FakeSource();
    source.siteResult = newerDetail({
      pages: [{ path: 'index', title: 'Trail notes', block: 'c'.repeat(64), size: 314 }],
    });
    const repository = new PagesRepository({ source, cache, now: () => 24_000 });

    const update = await repository.checkForUpdates(SITE);
    expect(update.removedPaths).toEqual(['about']);
    expect(cache.getPage(SITE, 'about')).toBeNull();
    expect(cache.getPage(SITE, 'index')).toMatchObject({ version: 8, stale: false });

    const reopened = await repository.openPageAt(SITE, 'about');
    expect(reopened.ok).toBe(false);
    if (!reopened.ok) expect(reopened.failure.kind).toBe('not-cached');
    expect(source.pageCalls).toBe(0);
  });

  it('rejects rollback and same-version equivocation without touching the saved copy', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 25_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    const source = new FakeSource();
    const repository = new PagesRepository({ source, cache, now: () => 25_000 });

    source.siteResult = siteDetail({ version: 6 });
    const rollback = await repository.checkForUpdates(SITE);
    expect(rollback.status).toBe('rollback');
    expect(rollback.failure?.kind).toBe('rollback');
    expect(rollback.failure?.cachedVersion).toBe(7);
    expect(cache.getSite(SITE)?.version).toBe(7);

    source.siteResult = siteDetail({
      version: 7,
      bodyHash: 'f'.repeat(64),
      pages: [{ path: 'index', title: 'Trail notes', block: 'e'.repeat(64), size: 314 }],
    });
    const equivocation = await repository.checkForUpdates(SITE);
    expect(equivocation.status).toBe('equivocation');
    expect(equivocation.failure?.kind).toBe('equivocation');
    expect(cache.getSite(SITE)?.version).toBe(7);
    expect(cache.getPage(SITE, 'index')?.document.blocks).toEqual([{ type: 'paragraph', text: 'index text' }]);
  });

  it('reports a tamper/unverified newer version instead of accepting it', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 26_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    const source = new FakeSource();
    source.siteResult = newerDetail({ verified: false });
    const repository = new PagesRepository({ source, cache, now: () => 26_000 });

    const update = await repository.checkForUpdates(SITE);
    expect(update.status).toBe('tamper');
    expect(update.failure?.kind).toBe('tamper');
    expect(update.canUpdate).toBe(false);
    expect(cache.getSite(SITE)?.version).toBe(7);
    expect(cache.getPage(SITE, 'index')?.stale).not.toBe(true);
  });

  it('keeps a stale page readable offline with an explicit v7→v8 update affordance', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 27_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    const source = new FakeSource();
    source.siteResult = newerDetail();
    const repository = new PagesRepository({ source, cache, now: () => 27_000 });
    await repository.checkForUpdates(SITE);

    source.siteError = new Error('bridge offline');
    const offline = await repository.openPageAt(SITE, 'index');
    expect(offline.ok).toBe(true);
    if (!offline.ok) return;
    expect(offline.fromCache).toBe(true);
    expect(offline.provenance).toMatchObject({
      fromCache: true,
      stale: true,
      version: 7,
      availableVersion: 8,
    });
    expect(offline.document.blocks).toEqual([{ type: 'paragraph', text: 'index text' }]);
    expect(offline.update).toMatchObject({ status: 'update-available', cachedVersion: 7, availableVersion: 8 });
    expect(source.pageCalls).toBe(0);
  });

  it('applies a page_site event to the cache without fetching page bodies', async () => {
    const storage = new MemoryPageCacheStorage();
    const cache = new PagesCache({ storage, now: () => 28_000 });
    cache.putSite(siteDetail());
    cache.putPage(sourcePage('index'));
    const source = new FakeSource();
    const repository = new PagesRepository({ source, cache, now: () => 28_000 });

    const { update } = repository.applySiteEvent(newerDetail());
    expect(update.status).toBe('update-available');
    expect(update.changedPaths).toEqual(['index']);
    expect(cache.getPage(SITE, 'index')).toMatchObject({ version: 7, stale: true });
    expect(source.pageCalls).toBe(0);
  });
});

function newerDetail(overrides: Partial<PageSiteDetail> = {}): PageSiteDetail {
  return siteDetail({
    version: 8,
    bodyHash: 'e'.repeat(64),
    pages: [
      { path: 'index', title: 'Trail notes', block: 'e'.repeat(64), size: 291 },
      { path: 'about', title: 'About', block: 'd'.repeat(64), size: 387 },
    ],
    ...overrides,
  });
}
