/**
 * Client-side helpers for the v0.9 unsigned Public Mesh site catalog.
 *
 * Normative sources: `docs/design/pages-catalog.md` §7 (trust model: hints only) and
 * §10.3 (web catalog UI: list hints, explicit open, local hide/block, clear catalog).
 *
 * This module never verifies a hint and never fetches a site. It only filters/merges
 * the bridge's hint list for display, persists the user's local hidden/blocked keys and
 * lets verified manifest metadata supersede a hint once the existing reader has opened it.
 */

import type { PageCatalogHint, PageSiteSummary, PageSummary } from '../../types/pages';
import { isValidSiteKey, shortSiteKey } from './address';
import type { PageCacheStorage } from './cache';
import { formatRelativeTime } from '../utils';

export const CATALOG_HIDDEN_STORAGE_KEY = 'openmesh.pages.catalog.hidden.v1';
export const CATALOG_BLOCKED_STORAGE_KEY = 'openmesh.pages.catalog.blocked.v1';
/** Local abuse bound; the bridge tracks at most 256 announce sites (pages-catalog.md §5.1). */
export const MAX_CATALOG_LOCAL_SITES = 256;

export interface CatalogLocalLists {
  hidden: string[];
  blocked: string[];
}

export type CatalogHiddenState = 'visible' | 'hidden' | 'blocked';

function defaultCatalogStorage(): PageCacheStorage | null {
  try {
    if (typeof window === 'undefined' || !window.localStorage) return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

function uniqueCatalogSites(values: unknown): string[] {
  if (!Array.isArray(values)) return [];
  const seen = new Set<string>();
  const sites: string[] = [];
  for (const value of values) {
    if (typeof value !== 'string') continue;
    const site = value.trim().toLowerCase();
    if (!isValidSiteKey(site) || seen.has(site)) continue;
    seen.add(site);
    sites.push(site);
    if (sites.length >= MAX_CATALOG_LOCAL_SITES) break;
  }
  return sites;
}

/** Read one persisted site-key list. Corrupt/foreign values are dropped, never repaired. */
export function loadCatalogSiteList(
  storage: PageCacheStorage | null | undefined = defaultCatalogStorage(),
  key: string,
): string[] {
  if (!storage) return [];
  try {
    const raw = storage.getItem(key);
    if (!raw) return [];
    return uniqueCatalogSites(JSON.parse(raw) as unknown);
  } catch {
    return [];
  }
}

/** Persist one site-key list; storage failures keep the in-memory list usable for this session. */
export function saveCatalogSiteList(
  storage: PageCacheStorage | null | undefined,
  key: string,
  sites: string[],
): void {
  if (!storage) return;
  try {
    storage.setItem(key, JSON.stringify(uniqueCatalogSites(sites)));
  } catch {
    // Quota/private mode: the current session still filters in memory.
  }
}

export function loadCatalogLists(
  storage: PageCacheStorage | null = defaultCatalogStorage(),
): CatalogLocalLists {
  return {
    hidden: loadCatalogSiteList(storage, CATALOG_HIDDEN_STORAGE_KEY),
    blocked: loadCatalogSiteList(storage, CATALOG_BLOCKED_STORAGE_KEY),
  };
}

export function saveCatalogLists(
  storage: PageCacheStorage | null,
  lists: CatalogLocalLists,
): void {
  saveCatalogSiteList(storage, CATALOG_HIDDEN_STORAGE_KEY, lists.hidden);
  saveCatalogSiteList(storage, CATALOG_BLOCKED_STORAGE_KEY, lists.blocked);
}

/** Hide and block are both local-only filters; blocked keys also survive a catalog refresh. */
export function catalogHintVisibility(
  site: string,
  lists: Pick<CatalogLocalLists, 'hidden' | 'blocked'>,
): CatalogHiddenState {
  if (lists.blocked.includes(site)) return 'blocked';
  if (lists.hidden.includes(site)) return 'hidden';
  return 'visible';
}

export function visibleCatalogHints(
  hints: PageCatalogHint[],
  lists: Pick<CatalogLocalLists, 'hidden' | 'blocked'>,
): PageCatalogHint[] {
  return hints.filter((hint) => catalogHintVisibility(hint.site, lists) === 'visible');
}

/** Add a key to a local list without duplicates. */
export function withCatalogSite(sites: string[], site: string): string[] {
  const normalized = site.trim().toLowerCase();
  if (!isValidSiteKey(normalized) || sites.includes(normalized)) return uniqueCatalogSites(sites);
  return uniqueCatalogSites([...sites, normalized]);
}

export function withoutCatalogSite(sites: string[], site: string): string[] {
  return sites.filter((entry) => entry !== site);
}

/**
 * Merge a `page_catalog` event into the hint list.
 *
 * The bridge already applied the catalog merge rules; this client-side merge is a
 * defensive copy so a replayed/out-of-order event cannot downgrade a tracked hint.
 * A strictly greater version replaces the row; an equal version keeps the tracked
 * metadata (first-seen wins); a lower version is ignored.
 */
export function mergeCatalogHints(
  current: PageCatalogHint[],
  incoming: PageCatalogHint[],
): PageCatalogHint[] {
  const bySite = new Map(current.map((hint) => [hint.site, hint]));
  for (const hint of incoming) {
    const existing = bySite.get(hint.site);
    if (!existing || hint.version > existing.version) {
      bySite.set(hint.site, hint);
      continue;
    }
    if (hint.version === existing.version) {
      // Same version keeps the tracked metadata (first-seen wins), but the bridge's
      // seen/freshness bookkeeping is newer: apply it without touching the hint text.
      bySite.set(hint.site, {
        ...existing,
        firstSeenMs: existing.firstSeenMs ?? hint.firstSeenMs,
        lastSeenMs: hint.lastSeenMs ?? existing.lastSeenMs,
        fresh: hint.fresh ?? existing.fresh,
      });
    }
  }
  return sortCatalogHints([...bySite.values()]);
}

/**
 * Newest-seen hint first (matching the bridge's list order), then author update time;
 * title/site key breaks ties deterministically. `last_seen_ms` is the bridge's
 * bookkeeping, `updated_ms` the publisher's claim, so both are display-only.
 */
export function sortCatalogHints(hints: PageCatalogHint[]): PageCatalogHint[] {
  return [...hints].sort((left, right) => {
    const seen =
      (right.lastSeenMs ?? right.updatedMs ?? 0) - (left.lastSeenMs ?? left.updatedMs ?? 0);
    if (seen !== 0) return seen;
    const updated = (right.updatedMs ?? 0) - (left.updatedMs ?? 0);
    if (updated !== 0) return updated;
    const title = left.title.localeCompare(right.title);
    if (title !== 0) return title;
    return left.site < right.site ? -1 : left.site > right.site ? 1 : 0;
  });
}

/** A site row that may also carry its verified manifest page list (catalog entries do). */
export type CatalogSiteRecord = PageSiteSummary & { pages?: PageSummary[] };

export interface CatalogHintView {
  hint: PageCatalogHint;
  /** Display values: verified manifest values replace the hint once known. */
  title: string;
  version: number;
  pages: number;
  bytes: number;
  updatedMs: number | null;
  /** True only for a bridge-verified manifest; demo data is labelled separately. */
  verified: boolean;
  demo: boolean;
  /** True when a verified/example site record replaced the hint values. */
  superseded: boolean;
  /** Hint version higher than the verified version, shown as a claim only. */
  claimedVersion: number | null;
  /** The hint's own expiry has passed (never invalidates the signed site). */
  expired: boolean;
  /** Plain-language freshness line, including "unknown" when the bridge omitted it. */
  freshness: string;
  sourceLabel: string;
}

function catalogSourceLabel(hint: PageCatalogHint): string {
  if (hint.demo || hint.source === 'example') return 'Bundled example';
  if (hint.source === 'manual') return 'Manual list';
  if (hint.source === 'announce') return 'Public Mesh catalog';
  return 'Catalog hint';
}

function freshnessFor(hint: PageCatalogHint, nowMs: number): { expired: boolean; freshness: string } {
  if (hint.expiresMs !== null && hint.expiresMs <= nowMs) {
    return { expired: true, freshness: 'Expired hint' };
  }
  if (hint.updatedMs !== null) {
    const updated = formatRelativeTime(hint.updatedMs, nowMs);
    if (hint.fresh === false) return { expired: false, freshness: `Stale · updated ${updated}` };
    if (hint.fresh === null) return { expired: false, freshness: `Updated ${updated} · freshness unknown` };
    return { expired: false, freshness: `Fresh · updated ${updated}` };
  }
  if (hint.fresh === false) return { expired: false, freshness: 'Stale hint' };
  if (hint.fresh === null) return { expired: false, freshness: 'Freshness unknown' };
  return { expired: false, freshness: 'Fresh hint' };
}

/**
 * Build the row the Discover panel renders. A verified manifest (or the bundled demo
 * site record) always wins over hint metadata; a higher hint version is shown only as
 * an announced claim and never as the current page count/bytes.
 */
export function catalogHintView(
  hint: PageCatalogHint,
  sites: CatalogSiteRecord[] | null | undefined,
  nowMs: number,
): CatalogHintView {
  const site = sites?.find(
    (candidate) => candidate.site === hint.site && (candidate.verified || candidate.demo === true),
  );
  const superseded = Boolean(site);
  const verified = site?.verified === true;
  const demo = site?.demo === true;
  const title = site?.title && !site.title.startsWith('Mesh site ') ? site.title : hint.title;
  const version = site ? site.version : hint.version;
  const pages = site?.pages?.length || site?.pageCount || hint.pages;
  // `PageSiteSummary.bytes` on a cached row counts saved bodies; prefer the verified
  // manifest page sizes (when the row carries them) so the hint's total is not replaced
  // by a partial "bytes on this device" number.
  const manifestBytes = site?.pages?.reduce((total, page) => total + (page.size ?? 0), 0) ?? 0;
  const bytes = manifestBytes > 0 ? manifestBytes : (site?.bytes ?? hint.bytes);
  const updatedMs = site?.updatedMs ?? hint.updatedMs;
  const claimedVersion = site && hint.version > site.version ? hint.version : null;
  const { expired, freshness } = freshnessFor(hint, nowMs);

  return {
    hint,
    title,
    version,
    pages,
    bytes,
    updatedMs,
    verified,
    demo,
    superseded,
    claimedVersion,
    expired,
    freshness,
    sourceLabel: catalogSourceLabel(hint),
  };
}

/** Display-only short key; the full key is required for an address. */
export function catalogHintKey(hint: PageCatalogHint): string {
  return shortSiteKey(hint.site);
}
