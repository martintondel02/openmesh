/**
 * Demo pages source built from the checked-in OMPage golden fixtures.
 *
 * The bytes come from `content/pages/fixtures/text-site/blocks/*.cbor` (embedded as a
 * verbatim base64 copy, guarded by a byte-parity test) and the metadata comes from the
 * fixture's generated `site.json`/`expected.json`. That makes the demo exercise the real
 * CBOR reader and the real page list, rather than a made-up example.
 *
 * The browser does not re-check the Ed25519 manifest signature (the bridge owns that),
 * so the demo is labelled as an example site, never as "Checked".
 */

import expectedFixture from '../../../../../content/pages/fixtures/text-site/expected.json';
import siteFixture from '../../../../../content/pages/fixtures/text-site/site.json';
import type { PageSiteDetail, PageSiteSummary, PageSourcePage, PageSummary, PagesSource } from '../../types/pages';
import { PagesApiError } from './api';
import { base64ToBytes } from './cbor';
import { FIXTURE_PAGE_BLOCKS } from './fixture-blocks';
import { parsePageDocumentCbor } from './om-page';

export const DEMO_SITE_KEY = expectedFixture.site;
export const DEMO_SITE_VERSION = expectedFixture.version;
export const DEMO_SITE_UPDATED_MS = expectedFixture.updated_ms;
export const DEMO_SITE_INDEX = expectedFixture.index;

export const DEMO_FIXTURE_PAGES: PageSummary[] = expectedFixture.pages.map((page) => ({
  path: page.path,
  title: page.title,
  block: page.block,
  size: page.size,
}));

export function demoFixtureTitle(): string {
  return DEMO_FIXTURE_PAGES.find((page) => page.path === DEMO_SITE_INDEX)?.title ?? 'Trail notes';
}

/** Site metadata for the demo example (also asserted against expected.json in tests). */
export function demoFixtureSiteDetail(): PageSiteDetail {
  return {
    site: DEMO_SITE_KEY,
    title: demoFixtureTitle(),
    version: DEMO_SITE_VERSION,
    updatedMs: DEMO_SITE_UPDATED_MS,
    index: DEMO_SITE_INDEX,
    pageCount: DEMO_FIXTURE_PAGES.length,
    bytes: expectedFixture.pages.reduce((total, page) => total + page.size, 0),
    verified: false,
    private: false,
    cachedAtMs: null,
    demo: true,
    pages: DEMO_FIXTURE_PAGES.map((page) => ({ ...page })),
    assets: [],
    manifestSha256: expectedFixture.manifest_envelope_sha256,
    bodyHash: expectedFixture.manifest_body_sha256,
  };
}

export function demoFixtureSiteSummary(): PageSiteSummary {
  const detail = demoFixtureSiteDetail();
  const { pages: _pages, assets: _assets, manifestSha256: _manifest, ...summary } = detail;
  return summary;
}

async function sha256Hex(bytes: Uint8Array): Promise<string | null> {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) return null;
  try {
    const digest = await subtle.digest('SHA-256', bytes as unknown as BufferSource);
    return [...new Uint8Array(digest)].map((byte) => byte.toString(16).padStart(2, '0')).join('');
  } catch {
    return null;
  }
}

/**
 * Demo pages source. It never touches the network: the bytes are bundled with the app.
 * A block that does not hash to the fixture manifest is refused as a tamper case.
 */
export class DemoPagesSource implements PagesSource {
  async listSites(): Promise<PageSiteSummary[]> {
    return [demoFixtureSiteSummary()];
  }

  async getSite(siteKey: string): Promise<PageSiteDetail> {
    if (siteKey.toLowerCase() !== DEMO_SITE_KEY) {
      throw new PagesApiError('The demo has one example site; that address is not it.', 404, 'site_not_found');
    }
    return demoFixtureSiteDetail();
  }

  async getPage(siteKey: string, path: string): Promise<PageSourcePage> {
    if (siteKey.toLowerCase() !== DEMO_SITE_KEY) {
      throw new PagesApiError('The demo has one example site; that address is not it.', 404, 'site_not_found');
    }
    const fixturePage = DEMO_FIXTURE_PAGES.find((page) => page.path === path);
    const encoded = FIXTURE_PAGE_BLOCKS[path];
    if (!fixturePage || !encoded) {
      throw new PagesApiError('That page is not part of the demo site.', 404, 'page_not_found');
    }

    let bytes: Uint8Array;
    try {
      bytes = base64ToBytes(encoded);
    } catch {
      throw new PagesApiError('The demo fixture block could not be decoded.', 502, 'invalid_page');
    }

    const actualHash = await sha256Hex(bytes);
    if (fixturePage.block && actualHash && actualHash !== fixturePage.block) {
      throw new PagesApiError('The demo fixture block did not match its manifest hash.', 409, 'hash_mismatch');
    }
    const blockHashChecked = Boolean(fixturePage.block && actualHash && actualHash === fixturePage.block);

    const parsed = parsePageDocumentCbor(bytes);
    if (!parsed.ok) {
      throw new PagesApiError(parsed.detail, 502, parsed.reason === 'unsupported-version' ? 'unsupported_version' : 'invalid_page', {
        parseReason: parsed.reason,
      });
    }

    const detail = demoFixtureSiteDetail();
    return {
      site: DEMO_SITE_KEY,
      path,
      title: fixturePage.title,
      version: detail.version,
      updatedMs: detail.updatedMs,
      index: detail.index,
      pages: detail.pages,
      mime: 'application/openmesh-page+cbor',
      document: parsed.document,
      verified: false,
      private: false,
      demo: true,
      block: fixturePage.block,
      sizeBytes: fixturePage.size,
      cachedAtMs: null,
      blockHashChecked,
    };
  }
}

/** Metadata kept next to the fixture so the site-info sheet can be explicit about demo data. */
export const DEMO_FIXTURE_TEST_KEY_NOTE = siteFixture.test_key.warning;
