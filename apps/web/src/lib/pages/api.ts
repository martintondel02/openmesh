/**
 * REST client for the bridge pages API (docs/design/pages.md §9, §10.1).
 *
 * Routes (bridge slice lands in parallel; the client is tolerant of optional fields):
 *   GET /api/pages/sites
 *   GET /api/pages/sites/:key
 *   GET /api/pages/sites/:key/page?path=<page-path>
 *   GET /api/pages/sites/:key?fetch=1&peer=<16hex>       (explicit flow-C pull)
 *   GET /api/pages/sites/:key/page?path=<p>&fetch=1&peer=<16hex>
 *   GET /api/pages/cache
 *
 * Auth follows the existing web clients: `Authorization: Bearer <token>` and the
 * `X-OpenMesh-Client: web` attribution header. No route is invented; the bridge
 * owner documents the response fields in `docs/api/openapi.json`.
 */

import type {
  BridgePagesCacheReport,
  PageBlockBytes,
  PageCatalogEvent,
  PageCatalogHint,
  PageCatalogSnapshot,
  PageFetchEvent,
  PageFetchStart,
  PageMirrorPage,
  PageMirrorProvenance,
  PageMirrorState,
  PageSiteDetail,
  PageSiteSummary,
  PageSourcePage,
  PageSummary,
  PagesSource,
  PageAssetSummary,
} from '../../types/pages';
import { isValidPagePath, isValidSiteKey, shortSiteKey } from './address';
import { parsePageDocumentCbor, parsePageDocumentCborBase64, parsePageDocumentJson, sanitizePageText } from './om-page';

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

  const detail: PageSiteDetail = {
    ...summary,
    pageCount: pages.length || summary.pageCount,
    pages,
    assets,
    manifestSha256,
    bodyHash,
    fromCache: bool(candidate, 'cached') || num(candidate, 'cached_at_ms') !== null,
  };
  const mirrorRaw = candidate.mirror ?? candidate.mirror_provenance ?? raw.mirror ?? raw.mirror_provenance;
  const mirrorState = normalizePageMirrorState(candidate.mirror_state ?? candidate.mirrorState ?? raw.mirror_state);
  const mirror = mirrorForDetail(mirrorRaw, detail, pages.map((page) => page.path));
  if (mirror.mirror && Object.keys(mirrorState).length > 0) {
    // Bridge metadata refines the signed map (checked time, failures, stale flags); it
    // never adds or replaces the signed operator/source entries.
    detail.mirror = { ...mirror.mirror, ...mirrorState };
    detail.mirrorUnverified = false;
  } else {
    detail.mirror = mirror.mirror;
    detail.mirrorUnverified = mirror.mirrorUnverified;
  }
  return detail;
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
  const mirrorRaw = candidate.mirror ?? candidate.mirror_provenance;
  const parsedMirror = parsePageMirror(
    mirrorRaw,
    pages.length > 0 ? pages.map((page) => page.path) : undefined,
  );
  const mirrorState = normalizePageMirrorState(candidate.mirror_state ?? candidate.mirrorState);
  const verified = candidate.verified !== false && candidate.signature_verified !== false;
  const demo = bool(candidate, 'demo');
  const privatePage = bool(candidate, 'private', 'is_private') || str(candidate, 'visibility') === 'private';
  const mirror = parsedMirror.present && parsedMirror.valid && parsedMirror.mirror && verified && !demo && !privatePage
    ? { ...parsedMirror.mirror, ...mirrorState }
    : null;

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
    verified,
    private: privatePage,
    demo,
    block: block && /^[0-9a-f]{64}$/.test(block) ? block : null,
    sizeBytes: num(candidate, 'size', 'bytes'),
    cachedAtMs: num(candidate, 'cached_at_ms', 'cachedAtMs'),
    mirror,
    mirrorUnverified: parsedMirror.present && mirror === null,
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

/* ------------------------------------------------------------------ */
/* OpenWeb mirroring: signed provenance + bridge-local state          */
/* ------------------------------------------------------------------ */

export const MIRROR_MAX_OPERATOR_CHARS = 64;
export const MIRROR_MAX_SANITIZER_CHARS = 32;
export const MIRROR_MAX_SOURCE_URL_BYTES = 256;
export const MIRROR_MAX_ERROR_CHARS = 120;

/**
 * Parse the signed `mirror` map from a verified site detail (`pages-mirroring.md` §5.1).
 *
 * A malformed map is never repaired or guessed at: `present` lets the caller show
 * "Provenance could not be verified" instead of claiming a source. Source URLs are
 * validated against the documented fetch policy (HTTPS, port 443, no userinfo/query/
 * fragment, ≤ 256 bytes) so a hostile manifest cannot smuggle a link into the UI.
 */
export function parsePageMirror(
  raw: unknown,
  expectedPaths?: string[],
): { present: boolean; mirror: PageMirrorProvenance | null; valid: boolean } {
  if (raw === undefined || raw === null) return { present: false, mirror: null, valid: true };
  if (!isRecord(raw)) return { present: true, mirror: null, valid: false };

  const operator = str(raw, 'operator') ? sanitizePageText(str(raw, 'operator')!).trim() : '';
  const sanitizer = str(raw, 'sanitizer') ? sanitizePageText(str(raw, 'sanitizer')!).trim() : '';
  if (
    !operator ||
    !sanitizer ||
    /[\n\r\t]/.test(operator) ||
    /[\n\r\t]/.test(sanitizer) ||
    Array.from(operator).length > MIRROR_MAX_OPERATOR_CHARS ||
    Array.from(sanitizer).length > MIRROR_MAX_SANITIZER_CHARS
  ) {
    return { present: true, mirror: null, valid: false };
  }

  if (!Array.isArray(raw.pages)) return { present: true, mirror: null, valid: false };
  const pages: PageMirrorPage[] = [];
  const seen = new Set<string>();
  for (const entry of raw.pages) {
    if (!isRecord(entry)) return { present: true, mirror: null, valid: false };
    const path = str(entry, 'path');
    const sourceUrl = str(entry, 'source_url', 'sourceUrl', 'url');
    if (!path || !isValidPagePath(path) || !sourceUrl || seen.has(path)) {
      return { present: true, mirror: null, valid: false };
    }
    if (new TextEncoder().encode(sourceUrl).length > MIRROR_MAX_SOURCE_URL_BYTES) {
      return { present: true, mirror: null, valid: false };
    }
    let parsed: URL;
    try {
      parsed = new URL(sourceUrl);
    } catch {
      return { present: true, mirror: null, valid: false };
    }
    const host = parsed.hostname.toLowerCase();
    if (
      parsed.protocol !== 'https:' ||
      (parsed.port !== '' && parsed.port !== '443') ||
      parsed.username !== '' ||
      parsed.password !== '' ||
      sourceUrl.includes('?') ||
      sourceUrl.includes('#') ||
      !host ||
      host.endsWith('.')
    ) {
      return { present: true, mirror: null, valid: false };
    }
    seen.add(path);
    pages.push({ path, sourceUrl, sourceHost: host });
  }

  if (expectedPaths && expectedPaths.length > 0) {
    if (pages.length !== expectedPaths.length) return { present: true, mirror: null, valid: false };
    const expected = new Set(expectedPaths);
    if (pages.some((page) => !expected.has(page.path))) return { present: true, mirror: null, valid: false };
  }

  pages.sort((left, right) => (left.path < right.path ? -1 : left.path > right.path ? 1 : 0));
  const state = normalizePageMirrorState(raw);
  return {
    present: true,
    mirror: { operator, sanitizer, pages, ...state },
    valid: true,
  };
}

/** Parse the optional bridge-local mirror state block (metadata, never signed). */
export function normalizePageMirrorState(raw: unknown): PageMirrorState {
  if (!isRecord(raw)) return {};
  const state = isRecord(raw.state) ? { ...raw, ...raw.state } : raw;
  const mirror = isRecord(raw.mirror) ? raw.mirror : null;
  const source = mirror ? { ...state, ...mirror } : state;
  const timestamp = (record: Record<string, unknown>, ...keys: string[]): number | null => {
    const value = num(record, ...keys);
    return value !== null && value > 0 ? value : null;
  };
  const result: PageMirrorState = {};
  const lastChecked = timestamp(source, 'last_checked_ms', 'lastCheckedMs', 'last_check_ms');
  const lastSuccess = timestamp(source, 'last_success_ms', 'lastSuccessMs', 'fetched_at_ms', 'fetchedAtMs');
  const nextCheck = timestamp(source, 'next_check_ms', 'nextCheckMs');
  const publishedVersion = num(source, 'published_version', 'publishedVersion', 'version');
  const failures = num(source, 'consecutive_failures', 'consecutiveFailures', 'failures');
  const bytes = num(source, 'bytes', 'published_bytes', 'size');
  const error = str(source, 'last_error', 'lastError', 'error');
  if (lastChecked !== null) result.lastCheckedMs = lastChecked;
  if (lastSuccess !== null) result.lastSuccessMs = lastSuccess;
  if (nextCheck !== null) result.nextCheckMs = nextCheck;
  if (publishedVersion !== null) result.publishedVersion = Math.max(0, Math.floor(publishedVersion));
  if (failures !== null) result.consecutiveFailures = Math.max(0, Math.floor(failures));
  if (bytes !== null) result.bytes = Math.max(0, Math.floor(bytes));
  if (error) result.lastError = sanitizePageText(error).slice(0, MIRROR_MAX_ERROR_CHARS);
  if (source.stale === true) result.stale = true;
  if (source.source_gone === true || source.sourceGone === true) result.sourceGone = true;
  const hash = str(source, 'source_sha256', 'sourceSha256');
  if (hash && /^[0-9a-f]{64}$/.test(hash)) result.sourceSha256 = hash;
  return result;
}

function mirrorForDetail(
  raw: unknown,
  detail: PageSiteDetail,
  pagePaths: string[],
): { mirror: PageMirrorProvenance | null; mirrorUnverified: boolean } {
  const parsed = parsePageMirror(raw, pagePaths);
  if (!parsed.present) return { mirror: null, mirrorUnverified: false };
  if (!parsed.valid || !parsed.mirror || !detail.verified || detail.demo === true || detail.private) {
    return { mirror: null, mirrorUnverified: true };
  }
  return { mirror: parsed.mirror, mirrorUnverified: false };
}

/* ------------------------------------------------------------------ */
/* v0.9 Public Mesh site catalog (unsigned hints)                     */
/* ------------------------------------------------------------------ */

/** The client never asks for more hints than the bridge contract's documented default. */
export const CATALOG_LIMIT_DEFAULT = 50;
export const CATALOG_LIMIT_MAX = 50;
/** One catalog document holds at most eight entries (pages-catalog.md §5.1). */
export const CATALOG_EVENT_MAX_ENTRIES = 8;
export const CATALOG_MAX_TITLE_CHARS = 64;
export const CATALOG_MAX_DESCRIPTION_CHARS = 160;
export const CATALOG_MAX_ENTRY_PAGES = 8;
export const CATALOG_MAX_ENTRY_BYTES = 65_536;
const CATALOG_CHANNEL_RE = /^[0-9a-f]{16}$/;

function catalogText(record: Record<string, unknown>, ...keys: string[]): string | null {
  const value = str(record, ...keys);
  if (!value) return null;
  const clean = sanitizePageText(value).trim();
  return clean.length > 0 ? clean : null;
}

function catalogClampedText(
  record: Record<string, unknown>,
  limit: number,
  ...keys: string[]
): string | null {
  const value = catalogText(record, ...keys);
  return value ? Array.from(value).slice(0, limit).join('') : null;
}

function catalogInt(
  record: Record<string, unknown>,
  min: number,
  max: number,
  ...keys: string[]
): number | null {
  const value = num(record, ...keys);
  if (value === null) return null;
  return Math.min(max, Math.max(min, Math.floor(value)));
}

/**
 * Timestamps use 0 as the bridge's "no value" sentinel (for example `updated_ms: 0`
 * for an empty catalog), so never render it as 1 January 1970.
 */
function catalogTimestamp(record: Record<string, unknown>, ...keys: string[]): number | null {
  const value = catalogInt(record, 0, Number.MAX_SAFE_INTEGER, ...keys);
  return value !== null && value > 0 ? value : null;
}

/**
 * The JSON encoding of the optional 8-byte `channel` hint is not pinned by the
 * contract yet. The UI accepts the same lowercase-hex form used by the checked-in
 * fixture/public-channel id and drops anything else instead of guessing.
 */
function catalogChannel(record: Record<string, unknown>): string | null {
  const value = str(record, 'channel', 'channel_id');
  if (!value) return null;
  const normalized = value.trim().toLowerCase();
  return CATALOG_CHANNEL_RE.test(normalized) ? normalized : null;
}

/**
 * Normalise one catalog entry from either `GET /api/pages/catalog` or a
 * `page_catalog` event. Unknown fields are ignored, required identity is validated
 * and every display bound is clamped. A hint never becomes verified here.
 */
export function normalizeCatalogHint(raw: unknown): PageCatalogHint | null {
  if (!isRecord(raw)) return null;
  const site = str(raw, 'site_key', 'site', 'key', 'address')?.trim().toLowerCase();
  if (!site || !isValidSiteKey(site)) return null;

  const updatedMs = catalogTimestamp(raw, 'updated_ms', 'updatedMs');
  const expiresCandidate = catalogTimestamp(raw, 'expires_ms', 'expiresMs');
  const expiresMs =
    updatedMs !== null && expiresCandidate !== null && expiresCandidate > updatedMs ? expiresCandidate : null;

  return {
    site,
    version: catalogInt(raw, 0, Number.MAX_SAFE_INTEGER, 'version', 'manifest_version') ?? 0,
    title:
      catalogClampedText(raw, CATALOG_MAX_TITLE_CHARS, 'title', 'name') ?? `Mesh site ${shortSiteKey(site)}`,
    pages: catalogInt(raw, 0, CATALOG_MAX_ENTRY_PAGES, 'pages', 'page_count') ?? 0,
    bytes: catalogInt(raw, 0, CATALOG_MAX_ENTRY_BYTES, 'bytes', 'size') ?? 0,
    updatedMs,
    expiresMs,
    channel: catalogChannel(raw),
    description: catalogClampedText(raw, CATALOG_MAX_DESCRIPTION_CHARS, 'description', 'summary'),
    source: catalogClampedText(raw, 32, 'source') ?? 'unknown',
    firstSeenMs: catalogTimestamp(raw, 'first_seen_ms', 'firstSeenMs'),
    lastSeenMs: catalogTimestamp(raw, 'last_seen_ms', 'lastSeenMs'),
    fresh: typeof raw.fresh === 'boolean' ? raw.fresh : null,
  };
}

function catalogEntries(
  value: unknown,
  limit: number,
): PageCatalogHint[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  const entries: PageCatalogHint[] = [];
  for (const raw of value) {
    if (entries.length >= limit) break;
    const hint = normalizeCatalogHint(raw);
    if (!hint || seen.has(hint.site)) continue;
    seen.add(hint.site);
    entries.push(hint);
  }
  return entries;
}

/**
 * Parse `GET /api/pages/catalog` safely. The documented shape is
 * `{updated_ms, entries:[…]}`; a bare array is tolerated for older/newer bridges.
 * Unknown fields are ignored, invalid entries are dropped and the list is capped.
 */
export function parseCatalogResponse(raw: unknown): PageCatalogSnapshot {
  const record = isRecord(raw) ? raw : {};
  const list = Array.isArray(raw) ? raw : record.entries;
  return {
    updatedMs: isRecord(raw) ? catalogTimestamp(raw, 'updated_ms', 'updatedMs') : null,
    entries: catalogEntries(list, CATALOG_LIMIT_MAX),
  };
}

/**
 * Parse a `page_catalog` WS event (pages-catalog.md §10.1). The event reports one
 * validated hint document. It carries no page bytes and this parser never fetches
 * anything; an unknown/malformed event is dropped (`null`).
 */
export function parsePageCatalogEvent(raw: unknown): PageCatalogEvent | null {
  if (!isRecord(raw) || !Array.isArray(raw.entries)) return null;
  return {
    id: hashHex(raw, 'id', 'catalog_id'),
    receivedMs: catalogTimestamp(raw, 'received_ms', 'receivedMs'),
    updatedMs: catalogTimestamp(raw, 'updated_ms', 'updatedMs'),
    entries: catalogEntries(raw.entries, CATALOG_EVENT_MAX_ENTRIES),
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

const PEER_HEX_RE = /^[0-9a-f]{16}$/;

/** A flow-C peer is a 16-hex node id (the same shape as `NodeId` on the wire). */
export function isValidPeerId(value: string): boolean {
  return PEER_HEX_RE.test(value);
}

/**
 * Parse a `page_fetch_progress` event (`WEBSOCKET-API.md` §3.16).
 *
 * Flow-C progress is metadata only: it never carries page text, and receiving it never
 * triggers a request. Events with an invalid site/peer id or an unknown stage are
 * dropped (`null`) rather than guessed at.
 */
export function parsePageFetchProgressEvent(raw: unknown): PageFetchEvent | null {
  if (!isRecord(raw)) return null;
  const site = str(raw, 'site', 'site_key')?.trim().toLowerCase() ?? '';
  if (!isValidSiteKey(site)) return null;
  const peer = str(raw, 'peer', 'node_id')?.trim().toLowerCase() ?? '';
  if (!isValidPeerId(peer)) return null;
  const stage = str(raw, 'stage');
  if (stage !== 'requested' && stage !== 'verified' && stage !== 'failed' && stage !== 'timeout') {
    return null;
  }
  const rawPath = str(raw, 'path');
  const path = rawPath && isValidPagePath(rawPath) ? rawPath : null;
  const block = hashHex(raw, 'block', 'block_id');
  const versionRaw = num(raw, 'version');
  const bytesRaw = num(raw, 'bytes');
  const errorRaw = str(raw, 'error');
  return {
    site,
    peer,
    stage,
    block,
    path,
    version: versionRaw !== null ? Math.max(0, Math.floor(versionRaw)) : null,
    bytes: bytesRaw !== null ? Math.max(0, Math.floor(bytesRaw)) : null,
    error: errorRaw ? sanitizePageText(errorRaw).slice(0, 64) : null,
  };
}

/** Normalise the bridge's 202 (or cached-shortcut) answer to a flow-C request. */
export function parsePageFetchStart(
  raw: unknown,
  requestedSite: string,
  requestedPath: string | null,
  requestedPeer: string,
): PageFetchStart | null {
  if (!isRecord(raw)) return null;
  const site = (str(raw, 'site', 'site_key') ?? requestedSite).trim().toLowerCase();
  if (!isValidSiteKey(site) || site !== requestedSite) return null;
  const peer = (str(raw, 'peer') ?? requestedPeer).trim().toLowerCase();
  if (!isValidPeerId(peer)) return null;
  const rawPath = str(raw, 'path');
  const path = rawPath && isValidPagePath(rawPath) ? rawPath : requestedPath;
  const kind = str(raw, 'kind');
  return {
    requested: bool(raw, 'requested'),
    cached: bool(raw, 'cached'),
    site,
    peer,
    kind: kind === 'manifest' || kind === 'block' ? kind : null,
    block: hashHex(raw, 'block', 'block_id'),
    path,
  };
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

  /**
   * Explicit flow-C pull (`GET /api/pages/sites/:key[/page]?fetch=1&peer=<16hex>`).
   *
   * Only called after the user selects a known peer and presses "Fetch over radio".
   * The bridge answers `202` with `{requested:true,cached:false,...}`; progress then
   * arrives on the `page_fetch_progress` WS event and the page is reloaded on success.
   * No page content is carried by this call.
   */
  async fetchOverRadio(siteKey: string, path: string | null, peer: string): Promise<PageFetchStart> {
    const site = siteKey.trim().toLowerCase();
    if (!isValidSiteKey(site)) {
      throw new PagesApiError('That site key is not valid.', 400, 'bad_request');
    }
    if (path !== null && !isValidPagePath(path)) {
      throw new PagesApiError('That page path is not valid.', 400, 'bad_request');
    }
    const normalizedPeer = peer.trim().toLowerCase();
    if (!isValidPeerId(normalizedPeer)) {
      throw new PagesApiError('Choose a known peer (16 hex characters) for the radio fetch.', 400, 'bad_request');
    }
    const params = new URLSearchParams();
    if (path !== null) params.set('path', path);
    params.set('fetch', '1');
    params.set('peer', normalizedPeer);
    const route =
      path === null
        ? `/api/pages/sites/${encodeURIComponent(site)}`
        : `/api/pages/sites/${encodeURIComponent(site)}/page`;
    const payload = await this.request(`${route}?${params.toString()}`);
    const start = parsePageFetchStart(payload, site, path, normalizedPeer);
    if (!start) {
      throw new PagesApiError('The bridge returned an unreadable fetch answer.', 502, 'invalid_response');
    }
    return start;
  }

  async getCache(): Promise<BridgePagesCacheReport> {
    return normalizeBridgeCacheReport(await this.request('/api/pages/cache'));
  }

  /**
   * List the bridge's local catalog hints (`GET /api/pages/catalog?fresh=1&limit=50`).
   *
   * `fresh: true` asks the bridge to filter stale/expired hints; omit it to include
   * them (the client marks stale/expired rows itself). This is a hint cache, not a
   * browsing history and not a site list; no site manifest or page body is fetched.
   */
  async getCatalog(options: { fresh?: boolean; limit?: number } = {}): Promise<PageCatalogSnapshot> {
    const params = new URLSearchParams();
    if (options.fresh === true) params.set('fresh', '1');
    const requested = Number.isFinite(options.limit) ? Math.floor(options.limit as number) : CATALOG_LIMIT_DEFAULT;
    const limit = Math.min(CATALOG_LIMIT_MAX, Math.max(1, requested));
    params.set('limit', String(limit));
    const payload = await this.request(`/api/pages/catalog?${params.toString()}`);
    return parseCatalogResponse(payload);
  }

  /**
   * Clear the bridge's local hint table (`DELETE /api/pages/catalog`). This never
   * touches sites, cached page bodies, saved copies or the local hidden/blocked lists.
   * The bridge may answer `{cleared:N}`; a missing count is reported as zero.
   */
  async clearCatalog(): Promise<number> {
    const payload = await this.request('/api/pages/catalog', { method: 'DELETE' });
    if (!isRecord(payload)) return 0;
    return catalogInt(payload, 0, Number.MAX_SAFE_INTEGER, 'cleared', 'deleted', 'count') ?? 0;
  }
}
