import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import {
  DEMO_FIXTURE_PAGES,
  DEMO_FIXTURE_TEST_KEY_NOTE,
  DEMO_SITE_INDEX,
  DEMO_SITE_KEY,
  DemoPagesSource,
  demoFixtureSiteDetail,
} from '../demo';
import { PagesRepository } from '../repository';
import { MemoryPageCacheStorage, PagesCache } from '../cache';

const FIXTURE_ROOT = resolve(process.cwd(), '../../content/pages/fixtures/text-site');
const EXPECTED = JSON.parse(readFileSync(resolve(FIXTURE_ROOT, 'expected.json'), 'utf8')) as {
  site: string;
  version: number;
  updated_ms: number;
  index: string;
  pages: { path: string; title: string; block: string; size: number }[];
};

describe('demo pages from the golden fixture', () => {
  it('uses the fixture site key, version and page list (no invented metadata)', () => {
    const detail = demoFixtureSiteDetail();
    expect(DEMO_SITE_KEY).toBe(EXPECTED.site);
    expect(detail.site).toBe(EXPECTED.site);
    expect(detail.version).toBe(EXPECTED.version);
    expect(detail.updatedMs).toBe(EXPECTED.updated_ms);
    expect(detail.index).toBe(EXPECTED.index);
    expect(detail.demo).toBe(true);
    expect(detail.verified).toBe(false);
    expect(DEMO_FIXTURE_PAGES).toEqual(
      EXPECTED.pages.map((page) => ({ path: page.path, title: page.title, block: page.block, size: page.size })),
    );
    expect(DEMO_FIXTURE_TEST_KEY_NOTE).toMatch(/TEST ONLY/i);
  });

  it('lists and reads every fixture page through the CBOR renderer', async () => {
    const source = new DemoPagesSource();
    const sites = await source.listSites();
    expect(sites).toHaveLength(1);
    expect(sites[0]).toMatchObject({ site: DEMO_SITE_KEY, demo: true, verified: false, pageCount: 5 });

    const detail = await source.getSite(DEMO_SITE_KEY);
    expect(detail.pages.map((page) => page.path)).toEqual(EXPECTED.pages.map((page) => page.path));

    for (const expected of EXPECTED.pages) {
      const page = await source.getPage(DEMO_SITE_KEY, expected.path);
      expect(page.path).toBe(expected.path);
      expect(page.title).toBe(expected.title);
      expect(page.sizeBytes).toBe(expected.size);
      expect(page.mime).toBe('application/openmesh-page+cbor');
      expect(page.demo).toBe(true);
      expect(page.verified).toBe(false);
      expect(page.blockHashChecked).toBe(true);
      expect(page.document.v).toBe(1);
      expect(page.document.blocks.length).toBeGreaterThan(0);
      expect(page.document.unknownBlocks).toBe(0);
    }
  });

  it('opens the example through the repository and caches it for offline reading', async () => {
    const storage = new MemoryPageCacheStorage();
    let now = 1_000;
    const cache = new PagesCache({ storage, now: () => now });
    const source = new DemoPagesSource();
    const repository = new PagesRepository({ source, cache, now: () => now });

    const opened = await repository.openPageAddress(`om://${DEMO_SITE_KEY}/${DEMO_SITE_INDEX}`);
    expect(opened.ok).toBe(true);
    if (!opened.ok) return;
    expect(opened.provenance).toMatchObject({
      site: DEMO_SITE_KEY,
      demo: true,
      verified: false,
      fromCache: false,
      source: 'demo',
      storage: 'device',
      blockHashChecked: true,
    });
    expect(opened.document.blocks[0]).toMatchObject({ type: 'heading', text: 'Trail notes' });
    expect(opened.cacheStatus).toBe('saved');
    expect(cache.report().entries).toBe(1);

    now += 5_000;
    const offline = new PagesRepository({
      source: new DemoPagesSource(),
      cache: new PagesCache({ storage, now: () => now }),
      now: () => now,
    });
    const cached = await offline.openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX);
    expect(cached.ok).toBe(true);
    if (cached.ok) {
      expect(cached.fromCache).toBe(true);
      expect(cached.provenance.source).toBe('device');
      expect(cached.provenance.demo).toBe(true);
      expect(cached.provenance.cachedAtMs).toBe(1_000);
    }
  });

  it('lists catalog hints without opening a site, fetching a page or loading an image', async () => {
    const source = new DemoPagesSource();
    const siteSpy = vi.spyOn(source, 'getSite');
    const pageSpy = vi.spyOn(source, 'getPage');
    const repository = new PagesRepository({
      source,
      cache: new PagesCache({ storage: new MemoryPageCacheStorage() }),
    });

    const result = await repository.catalogHints();
    expect(result.failure).toBeNull();
    expect(result.available).toBe(true);
    expect(result.entries).toHaveLength(3);
    expect(result.entries[0]).toMatchObject({
      site: DEMO_SITE_KEY,
      title: 'Trail notes',
      pages: 5,
      bytes: 1_794,
      demo: true,
      exampleOnly: false,
    });
    expect(result.entries.slice(1).every((hint) => hint.exampleOnly === true)).toBe(true);
    expect(siteSpy).not.toHaveBeenCalled();
    expect(pageSpy).not.toHaveBeenCalled();
  });

  it('lists the example in the demo catalog', async () => {
    const repository = new PagesRepository({
      source: new DemoPagesSource(),
      cache: new PagesCache({ storage: new MemoryPageCacheStorage() }),
    });
    const catalog = await repository.catalog();
    expect(catalog.failure).toBeNull();
    expect(catalog.entries).toHaveLength(1);
    expect(catalog.entries[0]).toMatchObject({
      site: DEMO_SITE_KEY,
      demo: true,
      title: 'Trail notes',
      pageCount: 5,
    });
  });

  it('rejects another site key and an unknown page with clear states', async () => {
    const source = new DemoPagesSource();
    const other = await source.getSite('f'.repeat(64)).catch((cause: unknown) => cause);
    expect(other).toMatchObject({ status: 404, code: 'site_not_found' });

    const repository = new PagesRepository({
      source,
      cache: new PagesCache({ storage: new MemoryPageCacheStorage() }),
    });
    const missing = await repository.openPageAt(DEMO_SITE_KEY, 'nope');
    expect(missing.ok).toBe(false);
    if (!missing.ok) expect(missing.failure.kind).toBe('not-cached');
  });
});
