/**
 * REST client for the bridge pages API (docs/design/pages.md §9, §10.1).
 *
 * Routes (bridge slice lands in parallel; the client is tolerant of optional fields):
 *   GET /api/pages/sites
 *   GET /api/pages/sites/:key
 *   GET /api/pages/sites/:key/page?path=<page-path>
 *   GET /api/pages/cache
 *
 * Auth follows the existing web clients: `Authorization: Bearer <token>` and the
 * `X-OpenMesh-Client: web` attribution header. No route is invented; the bridge
 * owner documents the response fields in `docs/api/openapi.json`.
 */

import type {
  BridgePagesCacheReport,
  PageBlockBytes,
  PageSiteDetail,
  PageSiteSummary,
  PageSourcePage,
  PageSummary,
  PagesSource,
  PageAssetSummary,
} from '../../types/pages';
import { isValidPagePath, isValidSiteKey, shortSiteKey } from './address';
import { parsePageDocumentCbor, parsePageDocumentCborBase64, parsePageDocumentJson } from './om-page';

export class PagesApiError extends Error {
  readonly status: number;
  readonly code: string | null;
  readonly offeredVersion: number | null;
  readonly cachedVersion: number | null;
  readonly parseReason: 'not-object' | 'unsupported-version' | 'malformed' | 'too-large' | null;

  constructor(
    message: string,
    status = 0,
    code: string | null = null,
    extra: {
      offeredVersion?: number | null;
      cachedVersion?: number | null;
      parseReason?: 'not-object' | 'unsupported-version' | 'malformed' | 'too-large' | null;
    } = {},
  ) {
    super(message);
    this.name = 'PagesApiError';
    this.status = status;
    this.code = code;
    this.offeredVersion = extra.offeredVersion ?? null;
    this.cachedVersion = extra.cachedVersion ?? null;
    this.parseReason = extra.parseReason ?? null;
  }
}

export interface PagesClientOptions {
  baseUrl: string;
  token?: string | null;
  fetchImpl?: typeof fetch;
  timeoutMs?: number;
}

function joinUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, '')}/${path.replace(/^\//, '')}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function str(record: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === 'string' && value.length > 0) return value;
  }
  return null;
}

function num(record: Record<string, unknown>, ...keys: string[]): number | null {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === 'number' && Number.isFinite(value)) return value;
  }
  return null;
}

function bool(record: Record<string, unknown>, ...keys: string[]): boolean {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === 'boolean') return value;
  }
  return false;
}

function hashHex(record: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === 'string' && /^[0-9a-f]{64}$/.test(value)) return value;
  }
  return null;
}

function normalizeAsset(raw: unknown): PageAssetSummary | null {
  if (!isRecord(raw)) return null;
  const block = str(raw, 'block', 'sha256', 'block_id');
  if (!block || !/^[0-9a-f]{64}$/.test(block)) return null;
  return {
    block,
    mime: str(raw, 'mime', 'media_type') ?? 'application/octet-stream',
    size: Math.max(0, num(raw, 'size', 'bytes') ?? 0),
  };
}

function normalizePageSummary(raw: unknown): PageSummary | null {
  if (!isRecord(raw)) return null;
  const path = str(raw, 'path', 'page');
  if (!path || !isValidPagePath(path)) return null;
  const block = str(raw, 'block', 'sha256', 'block_id');
  return {
    path,
    title: str(raw, 'title', 'name') ?? path,
    block: block && /^[0-9a-f]{64}$/.test(block) ? block : null,
    size: num(raw, 'size', 'bytes'),
    ...(typeof raw.available === 'boolean' ? { available: raw.available } : {}),
  };
}

function normalizeSiteSummary(raw: unknown): PageSiteSummary | null {
  if (!isRecord(raw)) return null;
  const site = str(raw, 'site', 'site_key', 'key', 'address')?.trim().toLowerCase();
  if (!site || !isValidSiteKey(site)) return null;

  const pagesRaw = raw.pages;
  const pages = Array.isArray(pagesRaw)
    ? pagesRaw.map(normalizePageSummary).filter((page): page is PageSummary => page !== null)
    : [];
  const pageCount = Array.isArray(pagesRaw)
    ? pages.length
    : Math.max(0, Math.floor(num(raw, 'page_count', 'pages') ?? pages.length));
  const indexRaw = str(raw, 'index', 'index_path');
  const index = indexRaw && isValidPagePath(indexRaw) ? indexRaw : 'index';

  return {
    site,
    title: str(raw, 'title', 'name') ?? pages.find((page) => page.path === index)?.title ?? `Mesh site ${shortSiteKey(site)}`,
    version: Math.max(0, Math.floor(num(raw, 'version', 'manifest_version') ?? 0)),
    updatedMs: num(raw, 'updated_ms', 'updatedMs'),
    index,
    pageCount,
    bytes: num(raw, 'bytes', 'size'),
    // The bridge only stores manifests after verifying their signature and hashes
    // (pages.md §5.4/§8), so an absent flag on a bridge response means verified.
    verified: raw.verified !== false && raw.signature_verified !== false,
    private: bool(raw, 'private', 'is_private') || str(raw, 'visibility') === 'private',
    cachedAtMs: num(raw, 'cached_at_ms', 'cachedAtMs', 'last_used_ms'),
    demo: bool(raw, 'demo'),
  };
}

function normalizeSiteDetail(raw: unknown, requestedSite: string): PageSiteDetail {
  if (!isRecord(raw)) throw new PagesApiError('The bridge returned an unreadable site.', 502, 'invalid_response');
  const candidate = isRecord(raw.site) ? raw.site : raw;
  const siteKey = str(candidate, 'site', 'site_key', 'key')?.trim().toLowerCase() ?? requestedSite;
  if (!isValidSiteKey(siteKey)) throw new PagesApiError('The bridge returned an invalid site key.', 502, 'invalid_response');
  if (siteKey !== requestedSite) {
    throw new PagesApiError('The site key in the answer did not match the address.', 409, 'wrong_site');
  }
  const summary = normalizeSiteSummary({ ...candidate, site: siteKey });
  if (!summary) throw new PagesApiError('The bridge returned an unreadable site.', 502, 'invalid_response');

  const pagesRaw = Array.isArray(candidate.pages)
    ? candidate.pages
    : Array.isArray(raw.pages)
      ? raw.pages
      : [];
  const pages = pagesRaw.map(normalizePageSummary).filter((page): page is PageSummary => page !== null);
  const assetsRaw = Array.isArray(candidate.assets) ? candidate.assets : [];
  const assets = assetsRaw.map(normalizeAsset).filter((asset): asset is PageAssetSummary => asset !== null);
  const manifestSha256 = hashHex(candidate, 'manifest_sha256', 'manifest_hash');
  const bodyHash = hashHex(candidate, 'body_hash', 'bodyHash', 'manifest_body_sha256', 'manifestBodySha256');

  return {
    ...summary,
    pageCount: pages.length || summary.pageCount,
    pages,
    assets,
    manifestSha256,
    bodyHash,
    fromCache: bool(candidate, 'cached') || num(candidate, 'cached_at_ms') !== null,
  };
}

function decodeJsonValue(value: unknown): unknown {
  if (typeof value !== 'string') return value;
  try {
    return JSON.parse(value) as unknown;
  } catch {
    throw new PagesApiError('The page body is not valid JSON.', 502, 'invalid_page', { parseReason: 'malformed' });
  }
}

function normalizePagePayload(raw: unknown, requestedSite: string, requestedPath: string): PageSourcePage {
  if (!isRecord(raw)) throw new PagesApiError('The bridge returned an unreadable page.', 502, 'invalid_page');
  const candidate = isRecord(raw.page) ? raw.page : raw;

  const siteKey = str(candidate, 'site', 'site_key', 'key')?.trim().toLowerCase() ?? requestedSite;
  if (!isValidSiteKey(siteKey) || siteKey !== requestedSite) {
    throw new PagesApiError('The page did not match the site in the address.', 409, 'wrong_site');
  }
  const path = str(candidate, 'path', 'page_path', 'page') ?? requestedPath;
  if (!isValidPagePath(path)) {
    throw new PagesApiError('The bridge returned an invalid page path.', 502, 'invalid_response');
  }
  if (path !== requestedPath) {
    throw new PagesApiError('The page did not match the path in the address.', 409, 'wrong_path');
  }

  const mime = str(candidate, 'mime', 'media_type') ?? 'application/openmesh-page+cbor';
  const encoding = (str(candidate, 'encoding', 'format') ?? '').toLowerCase();
  const bodyValue = candidate.document ?? candidate.body ?? candidate.data ?? candidate.content;
  const bodyText = typeof bodyValue === 'string' ? bodyValue : null;

  const jsonLike = mime.endsWith('+json') || encoding === 'json' || Boolean(bodyText && bodyText.trimStart().startsWith('{'));
  const base64Body =
    typeof candidate.body_base64 === 'string'
      ? candidate.body_base64
      : typeof candidate.body === 'string' && !jsonLike
        ? candidate.body
        : null;

  let parsed: ReturnType<typeof parsePageDocumentJson> | null = null;
  if (isRecord(bodyValue) && Array.isArray(bodyValue.blocks)) {
    parsed = parsePageDocumentJson(bodyValue);
  } else if (Array.isArray(candidate.blocks)) {
    parsed = parsePageDocumentJson({ v: candidate.v ?? 1, blocks: candidate.blocks });
  } else if (bodyText && jsonLike) {
    parsed = parsePageDocumentJson(decodeJsonValue(bodyText));
  } else if (bodyText || base64Body) {
    parsed = parsePageDocumentCborBase64(bodyText ?? base64Body ?? '');
  }

  if (!parsed) {
    throw new PagesApiError('The bridge returned a page without a readable body.', 502, 'invalid_page');
  }

  if (!parsed.ok) {
    throw new PagesApiError(parsed.detail, 502, parsed.reason === 'unsupported-version' ? 'unsupported_version' : 'invalid_page', {
      parseReason: parsed.reason,
    });
  }

  const pagesRaw = Array.isArray(candidate.pages) ? candidate.pages : [];
  const pages = pagesRaw.map(normalizePageSummary).filter((page): page is PageSummary => page !== null);
  const summary = normalizeSiteSummary({ ...candidate, site: siteKey });
  const indexRaw = str(candidate, 'index', 'index_path');
  const block = str(candidate, 'block', 'sha256', 'block_id');

  return {
    site: siteKey,
    path,
    title: str(candidate, 'title', 'name') ?? pages.find((page) => page.path === path)?.title ?? path,
    version: Math.max(0, Math.floor(num(candidate, 'version', 'manifest_version') ?? summary?.version ?? 0)),
    updatedMs: num(candidate, 'updated_ms', 'updatedMs') ?? summary?.updatedMs ?? null,
    index: indexRaw && isValidPagePath(indexRaw) ? indexRaw : summary?.index ?? 'index',
    pages,
    mime,
    document: parsed.document,
    verified: candidate.verified !== false && candidate.signature_verified !== false,
    private: bool(candidate, 'private', 'is_private') || str(candidate, 'visibility') === 'private',
    demo: bool(candidate, 'demo'),
    block: block && /^[0-9a-f]{64}$/.test(block) ? block : null,
    sizeBytes: num(candidate, 'size', 'bytes'),
    cachedAtMs: num(candidate, 'cached_at_ms', 'cachedAtMs'),
  };
}

function normalizeBridgeCacheReport(raw: unknown): BridgePagesCacheReport {
  if (!isRecord(raw)) throw new PagesApiError('The bridge returned an unreadable cache report.', 502, 'invalid_response');
  const session = isRecord(raw.session_private) ? raw.session_private : {};
  return {
    bytes: Math.max(0, num(raw, 'bytes', 'used_bytes') ?? 0),
    sites: Math.max(0, num(raw, 'sites', 'site_count') ?? 0),
    blocks: Math.max(0, num(raw, 'blocks', 'block_count') ?? 0),
    quotaBytes: Math.max(0, num(raw, 'max_bytes', 'quota_bytes') ?? 0),
    evictions: Math.max(0, num(raw, 'evictions', 'evicted') ?? 0),
    privateBytes: Math.max(0, num(raw, 'private_bytes') ?? num(session, 'bytes') ?? 0),
    privatePages: Math.max(0, num(raw, 'private_pages', 'private_entries') ?? num(session, 'blocks') ?? 0),
  };
}

/**
 * Parse a `page_site` event (WEBSOCKET-API §3.15 / pages.md §10.1).
 *
 * The event carries manifest metadata only, never page text. The bridge emits it only
 * after it stored a *verified* manifest (or an already-cached site was touched), so an
 * absent `verified` flag means verified; an explicit `false` is still treated as
 * unverified by the repository. `body_hash` is present on this event even though
 * `GET /api/pages/sites/:key` does not expose it yet.
 */
export function normalizePageSiteEvent(raw: unknown): PageSiteDetail | null {
  if (!isRecord(raw)) return null;
  const site = str(raw, 'site', 'site_key', 'key')?.trim().toLowerCase() ?? '';
  if (!isValidSiteKey(site)) return null;
  try {
    return normalizeSiteDetail({ ...raw, verified: raw.verified !== false }, site);
  } catch {
    return null;
  }
}

/** Parse a `page_cache` event (WEBSOCKET-API §3.17); same shape as `GET /api/pages/cache`. */
export function parsePageCacheEvent(raw: unknown): BridgePagesCacheReport | null {
  try {
    return normalizeBridgeCacheReport(raw);
  } catch {
    return null;
  }
}

export class PagesRestClient implements PagesSource {
  private readonly baseUrl: string;
  private readonly token: string | null;
  private readonly fetchImpl: typeof fetch;
  private readonly timeoutMs: number;

  constructor(options: PagesClientOptions) {
    this.baseUrl = options.baseUrl;
    this.token = options.token ?? null;
    this.fetchImpl = options.fetchImpl ?? fetch;
    this.timeoutMs = options.timeoutMs ?? 8000;
  }

  private async request(path: string, init: RequestInit = {}): Promise<unknown> {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);
    try {
      const response = await this.fetchImpl(joinUrl(this.baseUrl, path), {
        ...init,
        headers: {
          Accept: 'application/json',
          'X-OpenMesh-Client': 'web',
          ...(init.body ? { 'Content-Type': 'application/json' } : {}),
          ...(this.token ? { Authorization: `Bearer ${this.token}` } : {}),
        },
        signal: controller.signal,
      });
      const payload = (await response.json().catch(() => null)) as unknown;
      if (!response.ok) {
        const record = isRecord(payload) ? payload : {};
        const code = str(record, 'code', 'error');
        const message =
          str(record, 'message', 'detail') ?? `The bridge could not serve that page (${response.status}).`;
        throw new PagesApiError(message, response.status, code, {
          offeredVersion: num(record, 'offered_version', 'offeredVersion'),
          cachedVersion: num(record, 'cached_version', 'cachedVersion'),
        });
      }
      return payload;
    } catch (cause) {
      if (cause instanceof PagesApiError) throw cause;
      const name = (cause as { name?: string } | null)?.name;
      if (name === 'AbortError') {
        throw new PagesApiError(
          'The bridge did not answer in time. Check that it is running, then retry.',
          0,
          'timeout',
        );
      }
      throw new PagesApiError(cause instanceof Error ? cause.message : 'Could not reach the bridge.', 0, 'network');
    } finally {
      clearTimeout(timer);
    }
  }

  private async requestBytes(
    path: string,
    accept = 'application/openmesh-page+cbor, application/openmesh-page+json, application/json',
  ): Promise<{ bytes: Uint8Array; contentType: string; headers: Headers }> {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);
    try {
      const response = await this.fetchImpl(joinUrl(this.baseUrl, path), {
        headers: {
          Accept: accept,
          'X-OpenMesh-Client': 'web',
          ...(this.token ? { Authorization: `Bearer ${this.token}` } : {}),
        },
        signal: controller.signal,
      });
      const buffer = new Uint8Array(await response.arrayBuffer());
      const contentType = response.headers.get('content-type') ?? '';
      if (!response.ok) {
        let record: Record<string, unknown> = {};
        try {
          const parsed = JSON.parse(new TextDecoder().decode(buffer)) as unknown;
          if (isRecord(parsed)) record = parsed;
        } catch {
          // Non-JSON error body: fall back to the status.
        }
        const code = str(record, 'code', 'error');
        const message = str(record, 'message', 'detail') ?? `The bridge could not serve that page (${response.status}).`;
        throw new PagesApiError(message, response.status, code, {
          offeredVersion: num(record, 'offered_version', 'offeredVersion'),
          cachedVersion: num(record, 'cached_version', 'cachedVersion'),
        });
      }
      return { bytes: buffer, contentType, headers: response.headers };
    } catch (cause) {
      if (cause instanceof PagesApiError) throw cause;
      const name = (cause as { name?: string } | null)?.name;
      if (name === 'AbortError') {
        throw new PagesApiError('The bridge did not answer in time. Check that it is running, then retry.', 0, 'timeout');
      }
      throw new PagesApiError(cause instanceof Error ? cause.message : 'Could not reach the bridge.', 0, 'network');
    } finally {
      clearTimeout(timer);
    }
  }

  async listSites(): Promise<PageSiteSummary[]> {
    const payload = await this.request('/api/pages/sites');
    const list = Array.isArray(payload)
      ? payload
      : isRecord(payload) && Array.isArray(payload.sites)
        ? payload.sites
        : [];
    return list.map(normalizeSiteSummary).filter((site): site is PageSiteSummary => site !== null);
  }

  async getSite(siteKey: string): Promise<PageSiteDetail> {
    const payload = await this.request(`/api/pages/sites/${encodeURIComponent(siteKey)}`);
    return normalizeSiteDetail(payload, siteKey);
  }

  async getPage(siteKey: string, path: string): Promise<PageSourcePage> {
    const response = await this.requestBytes(
      `/api/pages/sites/${encodeURIComponent(siteKey)}/page?path=${encodeURIComponent(path)}`,
    );
    const mime = (response.contentType.split(';')[0] ?? '').trim().toLowerCase();

    // Some bridge builds wrap the page in JSON; the shipped bridge streams the exact
    // transported bytes with metadata in X-OpenMesh-* headers (pages.md §6.1/§9).
    if (mime === 'application/json' || mime.endsWith('+json')) {
      let payload: unknown;
      try {
        payload = JSON.parse(new TextDecoder().decode(response.bytes)) as unknown;
      } catch {
        throw new PagesApiError('The bridge returned a page that is not valid JSON.', 502, 'invalid_page', {
          parseReason: 'malformed',
        });
      }
      if (
        isRecord(payload) &&
        (isRecord(payload.document) || Array.isArray(payload.blocks) || isRecord(payload.page) || typeof payload.body === 'string')
      ) {
        return normalizePagePayload({ mime, site: siteKey, path, ...payload }, siteKey, path);
      }
      if (mime.endsWith('+json') && isRecord(payload) && Array.isArray(payload.blocks)) {
        return normalizePagePayload({ site: siteKey, path, document: payload }, siteKey, path);
      }
      throw new PagesApiError('The bridge returned an unreadable page.', 502, 'invalid_page', { parseReason: 'not-object' });
    }

    const headerSite = (response.headers.get('x-openmesh-site') ?? siteKey).trim().toLowerCase();
    if (headerSite !== siteKey) {
      throw new PagesApiError('The page did not match the site in the address.', 409, 'wrong_site');
    }
    const headerPath = (response.headers.get('x-openmesh-page') ?? path).trim();
    if (headerPath !== path) {
      throw new PagesApiError('The page did not match the path in the address.', 409, 'wrong_path');
    }
    const versionHeader = Number(response.headers.get('x-openmesh-version') ?? '');
    const block = response.headers.get('x-openmesh-block');
    const isJsonBody = mime.endsWith('+json') || mime === 'application/json';

    let parsed;
    if (isJsonBody) {
      let value: unknown;
      try {
        value = JSON.parse(new TextDecoder().decode(response.bytes)) as unknown;
      } catch {
        throw new PagesApiError('The bridge returned a page that is not valid JSON.', 502, 'invalid_page', {
          parseReason: 'malformed',
        });
      }
      parsed = parsePageDocumentJson(value);
    } else {
      parsed = parsePageDocumentCbor(response.bytes);
    }
    if (!parsed.ok) {
      throw new PagesApiError(parsed.detail, 502, parsed.reason === 'unsupported-version' ? 'unsupported_version' : 'invalid_page', {
        parseReason: parsed.reason,
      });
    }

    return {
      site: siteKey,
      path,
      title: path,
      version: Number.isFinite(versionHeader) && versionHeader > 0 ? versionHeader : 0,
      updatedMs: null,
      index: 'index',
      pages: [],
      mime: mime || 'application/openmesh-page+cbor',
      document: parsed.document,
      verified: true,
      private: false,
      block: block && /^[0-9a-f]{64}$/.test(block) ? block : null,
      sizeBytes: response.bytes.length,
      cachedAtMs: null,
      blockHashChecked: false,
    };
  }

  /**
   * Fetch one manifest-referenced block (`GET /api/pages/sites/:key/block/:id`).
   *
   * This is only called after an explicit "Load image" action. The bridge is the verifier; the
   * repository adds a client-side size/hash display guard on top. The response is raw bytes, never
   * a remote URL, and must not be a redirect to another origin (fetch follows same-origin only for
   * this API).
   */
  async getBlock(siteKey: string, block: string): Promise<PageBlockBytes> {
    if (!isValidSiteKey(siteKey) || !/^[0-9a-f]{64}$/.test(block)) {
      throw new PagesApiError('That image block id is not valid.', 400, 'bad_request');
    }
    const response = await this.requestBytes(
      `/api/pages/sites/${encodeURIComponent(siteKey)}/block/${block}`,
      'image/png, image/jpeg, image/webp, image/avif',
    );
    const mime = (response.contentType.split(';')[0] ?? '').trim().toLowerCase();
    if (!/^image\/(png|jpeg|webp|avif)$/.test(mime)) {
      throw new PagesApiError('The bridge returned an unsupported image type.', 502, 'invalid_page');
    }
    const headerSite = (response.headers.get('x-openmesh-site') ?? siteKey).trim().toLowerCase();
    if (headerSite !== siteKey) {
      throw new PagesApiError('The image did not match the site in the address.', 409, 'wrong_site');
    }
    const headerBlock = (response.headers.get('x-openmesh-block') ?? block).trim().toLowerCase();
    if (headerBlock !== block) {
      throw new PagesApiError('The image did not match the requested block.', 409, 'wrong_block');
    }
    const declaredSize = Number(response.headers.get('x-openmesh-size') ?? '');
    if (Number.isFinite(declaredSize) && declaredSize > 0 && declaredSize !== response.bytes.length) {
      throw new PagesApiError('The bridge returned an image of the wrong size.', 502, 'invalid_page');
    }
    return {
      site: siteKey,
      block,
      mime,
      bytes: response.bytes,
    };
  }

  async getCache(): Promise<BridgePagesCacheReport> {
    return normalizeBridgeCacheReport(await this.request('/api/pages/cache'));
  }
}
