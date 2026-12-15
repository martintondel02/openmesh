import { describe, expect, it } from 'vitest';
import {
  PagesApiError,
  PagesRestClient,
  normalizePageSiteEvent,
  parsePageCacheEvent,
} from '../api';
import { failureFromApiError, unsupportedVersionFailure } from '../failures';
import { FIXTURE_PAGE_BLOCKS } from '../fixture-blocks';

const BASE = 'http://127.0.0.1:8787';
const TOKEN = 'test-token-not-a-secret';
const SITE = '9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220';

function fakeFetch(handler: (url: string, init?: RequestInit) => Response | Promise<Response>) {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const impl = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push({ url, init });
    return handler(url, init);
  }) as typeof fetch;
  return { calls, impl };
}

function json(payload: unknown, status = 200): Response {
  return new Response(JSON.stringify(payload), { status, headers: { 'Content-Type': 'application/json' } });
}

const SITE_SUMMARY = {
  site: SITE,
  title: 'Trail notes',
  version: 7,
  updated_ms: 1_767_225_600_000,
  index: 'index',
  pages: [{ path: 'index', title: 'Trail notes', block: 'a'.repeat(64), size: 314 }],
  verified: true,
  private: false,
  cached_at_ms: 1_767_225_900_000,
};

describe('pages REST client', () => {
  it('GETs /api/pages/sites with the bearer token and web attribution header', async () => {
    const { calls, impl } = fakeFetch(() => json({ sites: [SITE_SUMMARY] }));
    const sites = await new PagesRestClient({ baseUrl: BASE, token: TOKEN, fetchImpl: impl }).listSites();
    expect(sites).toHaveLength(1);
    expect(sites[0]).toMatchObject({
      site: SITE,
      title: 'Trail notes',
      version: 7,
      pageCount: 1,
      verified: true,
      private: false,
      cachedAtMs: 1_767_225_900_000,
    });
    expect(calls[0]!.url).toBe(`${BASE}/api/pages/sites`);
    const headers = calls[0]!.init?.headers as Record<string, string>;
    expect(headers.Authorization).toBe(`Bearer ${TOKEN}`);
    expect(headers['X-OpenMesh-Client']).toBe('web');
  });

  it('accepts a bare array and an empty sites list', async () => {
    const arrayImpl = fakeFetch(() => json([SITE_SUMMARY])).impl;
    expect(await new PagesRestClient({ baseUrl: BASE, fetchImpl: arrayImpl }).listSites()).toHaveLength(1);
    const emptyImpl = fakeFetch(() => json({ sites: [] })).impl;
    expect(await new PagesRestClient({ baseUrl: BASE, fetchImpl: emptyImpl }).listSites()).toEqual([]);
  });

  it('GETs one site, normalises pages/assets and keeps the full key from the address', async () => {
    const { calls, impl } = fakeFetch(() =>
      json({
        site: {
          ...SITE_SUMMARY,
          manifest_sha256: 'b'.repeat(64),
          pages: [
            { path: 'index', title: 'Trail notes', block: 'a'.repeat(64), size: 314 },
            { path: 'about', title: 'About', block: 'c'.repeat(64), size: 387 },
          ],
          assets: [{ block: 'e'.repeat(64), mime: 'image/webp', size: 4_096 }],
        },
      }),
    );
    const site = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getSite(SITE);
    expect(calls[0]!.url).toBe(`${BASE}/api/pages/sites/${SITE}`);
    expect(site.site).toBe(SITE);
    expect(site.pages.map((page) => page.path)).toEqual(['index', 'about']);
    expect(site.assets[0]).toMatchObject({ mime: 'image/webp', size: 4_096 });
    expect(site.manifestSha256).toBe('b'.repeat(64));
    expect(site.verified).toBe(true);
  });

  it('reads one verified image block and checks the site/block/size headers', async () => {
    const block = 'e'.repeat(64);
    const bytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
    const { calls, impl } = fakeFetch(
      () =>
        new Response(bytes, {
          status: 200,
          headers: {
            'Content-Type': 'image/png',
            'X-OpenMesh-Site': SITE,
            'X-OpenMesh-Block': block,
            'X-OpenMesh-Size': String(bytes.length),
          },
        }),
    );
    const image = await new PagesRestClient({ baseUrl: BASE, token: TOKEN, fetchImpl: impl }).getBlock(SITE, block);
    expect(image).toMatchObject({ site: SITE, block, mime: 'image/png' });
    expect([...image.bytes]).toEqual([...bytes]);
    expect(calls[0]!.url).toBe(`${BASE}/api/pages/sites/${SITE}/block/${block}`);
    const headers = calls[0]!.init?.headers as Record<string, string>;
    expect(headers.Accept).toContain('image/png');
    expect(headers.Authorization).toBe(`Bearer ${TOKEN}`);
  });

  it('refuses an image block whose response headers belong to another site/block', async () => {
    const block = 'e'.repeat(64);
    const { impl } = fakeFetch(
      () =>
        new Response(new Uint8Array([1]), {
          status: 200,
          headers: {
            'Content-Type': 'image/png',
            'X-OpenMesh-Site': 'f'.repeat(64),
            'X-OpenMesh-Block': block,
          },
        }),
    );
    await expect(
      new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getBlock(SITE, block),
    ).rejects.toMatchObject({ status: 409, code: 'wrong_site' });
  });

  it('rejects a site response whose key does not match the address', async () => {
    const { impl } = fakeFetch(() => json({ site: { ...SITE_SUMMARY, site: 'f'.repeat(64) } }));
    const error = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getSite(SITE).catch((cause: unknown) => cause);
    expect(error).toBeInstanceOf(PagesApiError);
    expect((error as PagesApiError).status).toBe(409);
    expect((error as PagesApiError).code).toBe('wrong_site');
    expect(failureFromApiError(error as PagesApiError).kind).toBe('tamper');
  });

  it('reads body_hash and per-page availability from site detail when the bridge exposes them', async () => {
    const { impl } = fakeFetch(() =>
      json({
        site: {
          ...SITE_SUMMARY,
          body_hash: 'd'.repeat(64),
          manifest_sha256: 'b'.repeat(64),
          pages: [
            { path: 'index', title: 'Trail notes', block: 'a'.repeat(64), size: 314, available: true },
            { path: 'about', title: 'About', block: 'c'.repeat(64), size: 387, available: false },
          ],
        },
      }),
    );
    const site = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getSite(SITE);
    expect(site.bodyHash).toBe('d'.repeat(64));
    expect(site.manifestSha256).toBe('b'.repeat(64));
    expect(site.pages[0]?.available).toBe(true);
    expect(site.pages[1]?.available).toBe(false);
  });

  it('normalises a page_site event, including body_hash and manifest page blocks', () => {
    const detail = normalizePageSiteEvent({
      site: SITE,
      version: 8,
      index: 'index',
      updated_ms: 1_767_225_900_000,
      body_hash: 'd'.repeat(64),
      pages: [
        { path: 'index', title: 'Trail notes', block: 'a'.repeat(64), size: 314, available: true },
        { path: 'about', title: 'About', block: 'c'.repeat(64), size: 387, available: true },
      ],
      assets: [],
      private: false,
      last_used_ms: 1_767_225_900_000,
    });
    expect(detail).toMatchObject({
      site: SITE,
      title: 'Trail notes',
      version: 8,
      index: 'index',
      bodyHash: 'd'.repeat(64),
      private: false,
      verified: true,
    });
    expect(detail?.pages.map((page) => page.block)).toEqual(['a'.repeat(64), 'c'.repeat(64)]);
    expect(normalizePageSiteEvent({ site: 'not-a-key', version: 1 })).toBeNull();
    expect(normalizePageSiteEvent('nope')).toBeNull();
  });

  it('normalises a page_cache event with the same shape as GET /api/pages/cache', () => {
    const report = parsePageCacheEvent({
      bytes: 1_794,
      manifest_bytes: 567,
      sites: 1,
      blocks: 5,
      max_bytes: 67_108_864,
      cache_private: false,
      evictions: 0,
      session_private: { sites: 0, blocks: 0, bytes: 0 },
    });
    expect(report).toMatchObject({ bytes: 1_794, sites: 1, blocks: 5, quotaBytes: 67_108_864, evictions: 0 });
    expect(parsePageCacheEvent(null)).toBeNull();
  });

  it('GETs a page by path and decodes an inline JSON document', async () => {
    const { calls, impl } = fakeFetch(() =>
      json({
        site: SITE,
        path: 'notes/2026',
        title: 'Notes',
        version: 7,
        updated_ms: 1_767_225_600_000,
        index: 'index',
        mime: 'application/openmesh-page+json',
        document: {
          v: 1,
          blocks: [
            { type: 'heading', level: 2, text: 'Notes' },
            { type: 'link', text: 'Home', to: 'index' },
          ],
        },
        verified: true,
        private: false,
        block: 'a'.repeat(64),
        size: 210,
      }),
    );
    const page = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getPage(SITE, 'notes/2026');
    expect(calls[0]!.url).toBe(`${BASE}/api/pages/sites/${SITE}/page?path=notes%2F2026`);
    expect(page.path).toBe('notes/2026');
    expect(page.document.blocks).toHaveLength(2);
    expect(page.document.blocks[1]).toMatchObject({ type: 'link', target: { kind: 'same-site', path: 'index' } });
    expect(page.verified).toBe(true);
  });

  it('reads the bridge page stream: exact CBOR bytes plus X-OpenMesh metadata headers', async () => {
    const bytes = Uint8Array.from(Buffer.from(FIXTURE_PAGE_BLOCKS.index!, 'base64'));
    const { calls, impl } = fakeFetch(
      () =>
        new Response(bytes as unknown as BodyInit, {
          status: 200,
          headers: {
            'Content-Type': 'application/openmesh-page+cbor',
            'X-OpenMesh-Site': SITE,
            'X-OpenMesh-Page': 'index',
            'X-OpenMesh-Block': 'a'.repeat(64),
            'X-OpenMesh-Version': '7',
          },
        }),
    );
    const page = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getPage(SITE, 'index');
    expect(calls[0]!.url).toBe(`${BASE}/api/pages/sites/${SITE}/page?path=index`);
    expect(page.document.blocks.map((block) => block.type)).toEqual(['heading', 'paragraph', 'list', 'link', 'divider']);
    expect(page.version).toBe(7);
    expect(page.block).toBe('a'.repeat(64));
    expect(page.mime).toBe('application/openmesh-page+cbor');
    expect(page.verified).toBe(true);
    expect(page.sizeBytes).toBe(bytes.length);
  });

  it('reads a raw application/openmesh-page+json page body', async () => {
    const body = JSON.stringify({
      v: 1,
      blocks: [
        { type: 'heading', level: 1, text: 'JSON page' },
        { type: 'paragraph', text: 'Plain structured text.' },
      ],
    });
    const { impl } = fakeFetch(
      () =>
        new Response(body, {
          status: 200,
          headers: {
            'Content-Type': 'application/openmesh-page+json',
            'X-OpenMesh-Site': SITE,
            'X-OpenMesh-Page': 'index',
          },
        }),
    );
    const page = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getPage(SITE, 'index');
    expect(page.mime).toBe('application/openmesh-page+json');
    expect(page.document.blocks).toEqual([
      { type: 'heading', level: 1, text: 'JSON page' },
      { type: 'paragraph', text: 'Plain structured text.' },
    ]);
  });

  it('maps the bridge 404 block_missing answer to the not-cached state', async () => {
    const impl = fakeFetch(() => json({ error: 'not_found', code: 'block_missing', message: 'not cached' }, 404)).impl;
    const error = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl })
      .getPage(SITE, 'index')
      .catch((cause: unknown) => cause);
    expect(failureFromApiError(error as PagesApiError, { endpoint: 'page' }).kind).toBe('not-cached');
  });

  it('maps the bridge conflict messages to rollback and equivocation states', () => {
    const rollback = failureFromApiError(
      new PagesApiError('manifest version is older than the cached copy (rollback rejected)', 409, 'conflict'),
      { cachedVersion: 7 },
    );
    expect(rollback.kind).toBe('rollback');
    expect(rollback.cachedVersion).toBe(7);

    const equivocation = failureFromApiError(
      new PagesApiError(
        'site published two different versions with the same number (equivocation rejected; cached copy kept)',
        409,
        'conflict',
      ),
    );
    expect(equivocation.kind).toBe('equivocation');

    const tamper = failureFromApiError(
      new PagesApiError('manifest verification failed: bad signature', 400, 'bad_request'),
    );
    expect(tamper.kind).toBe('tamper');
  });

  it('reads the real bridge cache report shape including session_private', async () => {
    const { impl } = fakeFetch(() =>
      json({
        bytes: 12_345,
        manifest_bytes: 567,
        sites: 2,
        blocks: 9,
        max_bytes: 67_108_864,
        per_site_bytes: 1_048_576,
        max_sites: 1_024,
        cache_private: false,
        evictions: 1,
        evicted_bytes: 2_048,
        recent_evictions: [],
        session_private: { sites: 1, blocks: 2, bytes: 700 },
      }),
    );
    const report = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getCache();
    expect(report).toMatchObject({
      bytes: 12_345,
      sites: 2,
      blocks: 9,
      quotaBytes: 67_108_864,
      evictions: 1,
      privateBytes: 700,
      privatePages: 2,
    });
  });

  it('decodes a canonical CBOR page body from the golden fixture', async () => {
    const { impl } = fakeFetch(() =>
      json({
        site: SITE,
        path: 'index',
        title: 'Trail notes',
        version: 7,
        index: 'index',
        mime: 'application/openmesh-page+cbor',
        body: FIXTURE_PAGE_BLOCKS.index,
        verified: true,
        block: 'a'.repeat(64),
        size: 314,
      }),
    );
    const page = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getPage(SITE, 'index');
    expect(page.document.blocks.map((block) => block.type)).toEqual(['heading', 'paragraph', 'list', 'link', 'divider']);
    expect(page.document.unknownBlocks).toBe(0);
  });

  it('rejects a page whose site or path does not match the address', async () => {
    const wrongPath = fakeFetch(() => json({ site: SITE, path: 'about', document: { v: 1, blocks: [] } })).impl;
    const error = await new PagesRestClient({ baseUrl: BASE, fetchImpl: wrongPath })
      .getPage(SITE, 'index')
      .catch((cause: unknown) => cause);
    expect(error).toBeInstanceOf(PagesApiError);
    expect((error as PagesApiError).code).toBe('wrong_path');
    expect(failureFromApiError(error as PagesApiError).kind).toBe('tamper');
  });

  it('surfaces an unsupported page format version as the update-the-app state', async () => {
    const { impl } = fakeFetch(() => json({ site: SITE, path: 'index', document: { v: 2, blocks: [] } }));
    const error = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl })
      .getPage(SITE, 'index')
      .catch((cause: unknown) => cause);
    expect(error).toBeInstanceOf(PagesApiError);
    expect((error as PagesApiError).parseReason).toBe('unsupported-version');
    expect(unsupportedVersionFailure().kind).toBe('unsupported-version');
  });

  it('GETs cache diagnostics', async () => {
    const { calls, impl } = fakeFetch(() =>
      json({
        bytes: 12_345,
        sites: 2,
        blocks: 9,
        quota_bytes: 67_108_864,
        evictions: 1,
        private_bytes: 0,
        private_pages: 0,
      }),
    );
    const report = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl }).getCache();
    expect(calls[0]!.url).toBe(`${BASE}/api/pages/cache`);
    expect(report).toEqual({
      bytes: 12_345,
      sites: 2,
      blocks: 9,
      quotaBytes: 67_108_864,
      evictions: 1,
      privateBytes: 0,
      privatePages: 0,
    });
  });

  it('maps 404, 409 rollback/equivocation/tamper and 401 to user-facing failures', async () => {
    const notCachedImpl = fakeFetch(() => json({ error: 'not_cached', message: 'not here' }, 404)).impl;
    const notCached = await new PagesRestClient({ baseUrl: BASE, fetchImpl: notCachedImpl })
      .getPage(SITE, 'index')
      .catch((cause: unknown) => cause);
    expect(failureFromApiError(notCached as PagesApiError, { endpoint: 'page' }).kind).toBe('not-cached');

    const catalog404 = await new PagesRestClient({
      baseUrl: BASE,
      fetchImpl: fakeFetch(() => json({ error: 'not_found' }, 404)).impl,
    })
      .listSites()
      .catch((cause: unknown) => cause);
    expect(failureFromApiError(catalog404 as PagesApiError, { endpoint: 'catalog' }).kind).toBe('unsupported');

    const rollbackImpl = fakeFetch(() =>
      json({ error: 'rollback', message: 'older', offered_version: 6, cached_version: 7 }, 409),
    ).impl;
    const rollback = await new PagesRestClient({ baseUrl: BASE, fetchImpl: rollbackImpl })
      .getSite(SITE)
      .catch((cause: unknown) => cause);
    const rollbackFailure = failureFromApiError(rollback as PagesApiError, { cachedVersion: 7 });
    expect(rollbackFailure.kind).toBe('rollback');
    expect(rollbackFailure.offeredVersion).toBe(6);
    expect(rollbackFailure.cachedVersion).toBe(7);
    expect(rollbackFailure.message).toContain('version 7');

    const equivocation = failureFromApiError(
      new PagesApiError('two versions', 409, 'equivocation'),
    );
    expect(equivocation.kind).toBe('equivocation');

    const tamper = failureFromApiError(new PagesApiError('hash mismatch', 422, 'hash_mismatch'));
    expect(tamper.kind).toBe('tamper');
    expect(tamper.title).toContain('security check');

    const unauthorized = failureFromApiError(new PagesApiError('token', 401, 'unauthorized'));
    expect(unauthorized.kind).toBe('unauthorized');
    expect(unauthorized.helpTopic).toBe('security');

    const offline = failureFromApiError(new PagesApiError('no answer', 0, 'timeout'));
    expect(offline.kind).toBe('offline');
    expect(offline.retryable).toBe(true);
  });

  it('maps a timeout to a friendly offline error', async () => {
    const impl = (async () => {
      throw Object.assign(new Error('aborted'), { name: 'AbortError' });
    }) as typeof fetch;
    const error = await new PagesRestClient({ baseUrl: BASE, fetchImpl: impl, timeoutMs: 10 })
      .listSites()
      .catch((cause: unknown) => cause);
    expect(error).toBeInstanceOf(PagesApiError);
    expect((error as PagesApiError).code).toBe('timeout');
  });
});
