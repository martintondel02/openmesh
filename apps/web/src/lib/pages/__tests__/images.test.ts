import { describe, expect, it } from 'vitest';
import { PagesImageCache, bytesToDataUrl, sha256Hex } from '../images';
import { MemoryPageCacheStorage } from '../cache';
import { PagesRepository } from '../repository';
import { PagesCache } from '../cache';
import type { PageBlockBytes, PageSiteDetail, PageSiteSummary, PageSourcePage, PagesSource } from '../../../types/pages';
import { PagesApiError } from '../api';

const SITE = 'a'.repeat(64);
const BLOCK = 'b'.repeat(64);

function siteDetail(): PageSiteDetail {
  return {
    site: SITE,
    title: 'Image site',
    version: 1,
    updatedMs: null,
    index: 'index',
    pageCount: 1,
    bytes: 0,
    verified: true,
    private: false,
    cachedAtMs: null,
    pages: [{ path: 'index', title: 'Image site', block: BLOCK, size: 10 }],
    assets: [],
  };
}

class FakeSource implements PagesSource {
  calls = 0;
  constructor(private readonly bytes: Uint8Array, private readonly mime = 'image/png') {}

  async listSites(): Promise<PageSiteSummary[]> {
    return [siteDetail()];
  }

  async getSite(): Promise<PageSiteDetail> {
    return siteDetail();
  }

  async getPage(): Promise<PageSourcePage> {
    throw new PagesApiError('not used', 404, 'page_not_found');
  }

  async getBlock(): Promise<PageBlockBytes> {
    this.calls += 1;
    return { site: SITE, block: BLOCK, mime: this.mime, bytes: this.bytes };
  }
}

describe('page image cache and loader', () => {
  it('builds a local data URL and hashes bytes', async () => {
    const bytes = new TextEncoder().encode('tiny image bytes');
    const dataUrl = bytesToDataUrl('image/png', bytes);
    expect(dataUrl).toMatch(/^data:image\/png;base64,/);
    expect(await sha256Hex(bytes)).toMatch(/^[0-9a-f]{64}$/);
  });

  it('fetches once, verifies size/hash and serves the second read from cache', async () => {
    const bytes = new TextEncoder().encode('tiny image bytes');
    const block = (await sha256Hex(bytes))!;
    const source = new FakeSource(bytes);
    const images = new PagesImageCache({ storage: new MemoryPageCacheStorage(), now: () => 1_000 });
    const repository = new PagesRepository({
      source,
      cache: new PagesCache({ storage: new MemoryPageCacheStorage() }),
      images,
      now: () => 1_000,
    });
    const assets = [{ block, mime: 'image/png', size: bytes.length }];

    const first = await repository.loadImage(SITE, block, { assets });
    expect(first.fromCache).toBe(false);
    expect(first.hashChecked).toBe(true);
    expect(first.dataUrl.startsWith('data:image/png;base64,')).toBe(true);
    expect(source.calls).toBe(1);
    expect(images.report()).toMatchObject({ entries: 1, persistent: true });

    const second = await repository.loadImage(SITE, block, { assets });
    expect(second.fromCache).toBe(true);
    expect(second.dataUrl).toBe(first.dataUrl);
    expect(source.calls).toBe(1);
  });

  it('rejects a tampered hash and a size that disagrees with the signed list', async () => {
    const bytes = new TextEncoder().encode('tampered bytes');
    const source = new FakeSource(bytes);
    const repository = new PagesRepository({
      source,
      cache: new PagesCache({ storage: new MemoryPageCacheStorage() }),
      images: new PagesImageCache({ storage: new MemoryPageCacheStorage() }),
    });
    await expect(
      repository.loadImage(SITE, BLOCK, { assets: [{ block: BLOCK, mime: 'image/png', size: bytes.length }] }),
    ).rejects.toMatchObject({ code: 'hash_mismatch' });

    await expect(
      repository.loadImage(SITE, BLOCK, { assets: [{ block: BLOCK, mime: 'image/png', size: 1 }] }),
    ).rejects.toMatchObject({ code: 'tamper' });
  });

  it('reports a source without a block route instead of inventing bytes', async () => {
    const source: PagesSource = {
      listSites: async () => [],
      getSite: async () => siteDetail(),
      getPage: async () => {
        throw new PagesApiError('not used', 404, 'page_not_found');
      },
    };
    const repository = new PagesRepository({
      source,
      cache: new PagesCache({ storage: new MemoryPageCacheStorage() }),
      images: new PagesImageCache({ storage: new MemoryPageCacheStorage() }),
    });
    await expect(
      repository.loadImage(SITE, BLOCK, { assets: [{ block: BLOCK, mime: 'image/png', size: 1 }] }),
    ).rejects.toMatchObject({ status: 501, code: 'unsupported' });
  });

  it('keeps private images in memory and evicts public images by LRU', () => {
    const storage = new MemoryPageCacheStorage();
    let now = 1_000;
    const cache = new PagesImageCache({ storage, now: () => now, maxBytes: 4_000, maxSiteBytes: 4_000 });
    const make = (index: number) =>
      bytesToDataUrl('image/png', new TextEncoder().encode(`image-${index}`));

    cache.put(SITE, '1'.repeat(64), 'image/png', 7, make(1), false);
    now += 10;
    cache.put(SITE, '2'.repeat(64), 'image/png', 7, make(2), false);
    now += 10;
    // A private image stays session-only and is never written to storage.
    expect(cache.put(SITE, '3'.repeat(64), 'image/png', 7, make(3), true)).toBe('session-only');
    expect(cache.get(SITE, '3'.repeat(64))?.mime).toBe('image/png');
    expect(new PagesImageCache({ storage, now: () => now }).get(SITE, '3'.repeat(64))).toBeNull();

    // Fill the budget; the oldest public image is evicted first.
    now += 10;
    cache.put(SITE, '4'.repeat(64), 'image/png', 7, make(4), false);
    now += 10;
    cache.put(SITE, '5'.repeat(64), 'image/png', 7, make(5), false);
    now += 10;
    cache.put(SITE, '6'.repeat(64), 'image/png', 7, make(6), false);
    const report = cache.report();
    expect(report.privateEntries).toBe(1);
    expect(report.bytes).toBeLessThanOrEqual(4_000);
    expect(cache.get(SITE, '3'.repeat(64))).not.toBeNull();
  });

  it('keeps signed asset metadata with the site so offline pages know image sizes/MIMEs', () => {
    const storage = new MemoryPageCacheStorage();
    const pages = new PagesCache({ storage, now: () => 1_000 });
    pages.putSite({
      ...siteDetail(),
      assets: [{ block: BLOCK, mime: 'image/png', size: 7 }],
    });
    expect(pages.siteDetail(SITE)?.assets).toEqual([{ block: BLOCK, mime: 'image/png', size: 7 }]);
    expect(new PagesCache({ storage, now: () => 2_000 }).siteDetail(SITE)?.assets).toEqual([
      { block: BLOCK, mime: 'image/png', size: 7 },
    ]);
  });

  it('clears image bytes with the page cache clear path', () => {
    const cache = new PagesImageCache({ storage: new MemoryPageCacheStorage() });
    cache.put(SITE, BLOCK, 'image/png', 7, bytesToDataUrl('image/png', new Uint8Array([1, 2, 3])), false);
    expect(cache.report().entries).toBe(1);
    cache.clear();
    expect(cache.report().entries).toBe(0);
  });
});
