import { describe, expect, it } from 'vitest';
import { PagesRestClient, parsePageMirror } from '../api';

const BASE = 'http://127.0.0.1:8787';
const SITE = '9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220';

function json(payload: unknown, status = 200): Response {
  return new Response(JSON.stringify(payload), { status, headers: { 'Content-Type': 'application/json' } });
}

function client(payload: unknown): PagesRestClient {
  return new PagesRestClient({
    baseUrl: BASE,
    fetchImpl: (async () => json(payload)) as typeof fetch,
  });
}

const MIRROR = {
  operator: 'oslo-backbone',
  sanitizer: 'omp-mirror-html/1',
  pages: [
    { path: 'index', source_url: 'https://example.org/trails/notes' },
    { path: 'about', source_url: 'https://example.org/about' },
  ],
};

const DETAIL = {
  site: SITE,
  title: 'Trail notes',
  version: 3,
  updated_ms: 1_767_225_600_000,
  index: 'index',
  pages: [
    { path: 'index', title: 'Trail notes', block: 'a'.repeat(64), size: 314 },
    { path: 'about', title: 'About', block: 'c'.repeat(64), size: 387 },
  ],
  assets: [],
  verified: true,
  private: false,
  mirror: MIRROR,
};

describe('signed mirror provenance parsing', () => {
  it('reads the signed operator, sanitizer and one source per page', () => {
    const parsed = parsePageMirror(MIRROR, ['index', 'about']);
    expect(parsed.present).toBe(true);
    expect(parsed.valid).toBe(true);
    expect(parsed.mirror).toMatchObject({ operator: 'oslo-backbone', sanitizer: 'omp-mirror-html/1' });
    expect(parsed.mirror!.pages).toEqual([
      { path: 'about', sourceUrl: 'https://example.org/about', sourceHost: 'example.org' },
      { path: 'index', sourceUrl: 'https://example.org/trails/notes', sourceHost: 'example.org' },
    ]);
  });

  it('rejects source URLs the fetch policy forbids', () => {
    const bad = [
      'http://example.org/page',
      'https://example.org:8443/page',
      'https://user:pass@example.org/page',
      'https://example.org/page?token=x',
      'https://example.org/page#part',
      `https://example.org/${'a'.repeat(240)}`,
    ];
    for (const sourceUrl of bad) {
      const parsed = parsePageMirror(
        { ...MIRROR, pages: [{ path: 'index', source_url: sourceUrl }] },
        ['index'],
      );
      expect(parsed.valid, sourceUrl).toBe(false);
      expect(parsed.mirror).toBeNull();
    }
  });

  it('rejects duplicate/missing/extra page mappings instead of guessing', () => {
    expect(parsePageMirror(MIRROR, ['index']).valid).toBe(false);
    expect(parsePageMirror({ ...MIRROR, pages: [MIRROR.pages[0], MIRROR.pages[0]] }, ['index']).valid).toBe(false);
    expect(
      parsePageMirror(
        { ...MIRROR, pages: [{ path: 'other', source_url: 'https://example.org/other' }] },
        ['index'],
      ).valid,
    ).toBe(false);
    expect(parsePageMirror({ ...MIRROR, operator: '' }, ['index', 'about']).valid).toBe(false);
  });

  it('GETs a mirrored site and joins bridge state without replacing signed provenance', async () => {
    const detail = await client({
      site: {
        ...DETAIL,
        mirror_state: {
          last_checked_ms: 1_767_225_900_000,
          last_success_ms: 1_767_225_800_000,
          last_error: 'timeout',
          consecutive_failures: 2,
          stale: true,
          source_sha256: 'd'.repeat(64),
          published_version: 3,
        },
      },
    }).getSite(SITE);
    expect(detail.mirror).toMatchObject({
      operator: 'oslo-backbone',
      lastCheckedMs: 1_767_225_900_000,
      lastSuccessMs: 1_767_225_800_000,
      lastError: 'timeout',
      consecutiveFailures: 2,
      stale: true,
      publishedVersion: 3,
      sourceSha256: 'd'.repeat(64),
    });
    expect(detail.mirror!.pages[0]).toMatchObject({ sourceHost: 'example.org' });
    expect(detail.mirrorUnverified).toBe(false);
  });

  it('marks a malformed or unverified mirror map as unverified and claims no source', async () => {
    for (const payload of [
      { ...DETAIL, mirror: { ...MIRROR, pages: [{ path: 'index', source_url: 'http://example.org' }] } },
      { ...DETAIL, mirror: { ...MIRROR, pages: [MIRROR.pages[0]] } },
      { ...DETAIL, verified: false },
      { ...DETAIL, mirror: 'not an object' },
    ]) {
      const detail = await client({ site: payload }).getSite(SITE);
      expect(detail.mirror).toBeNull();
      expect(detail.mirrorUnverified).toBe(true);
    }
  });

  it('does not claim mirror provenance for an authored site', async () => {
    const detail = await client({ site: { ...DETAIL, mirror: undefined } }).getSite(SITE);
    expect(detail.mirror).toBeNull();
    expect(detail.mirrorUnverified).toBe(false);
  });
});
