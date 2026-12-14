/**
 * Bounded browser cache for OMPage v1 pages (docs/design/pages.md §8).
 *
 * The durable page store is the bridge's; this is only the browser-side copy of pages
 * the user explicitly opened. It uses the app's existing persistence (localStorage) so
 * there is no new dependency and no IndexedDB migration. Semantics:
 *
 * - public, hash/signature-verified pages MAY be persisted and read offline;
 * - private sites/pages are kept in memory for this session only and never written;
 * - the cache is bounded by site count, per-site bytes and total bytes, with LRU
 *   eviction, and exposes a manual clear (per the no-silent-cache privacy rule);
 * - corrupt or private entries found in storage are dropped on load.
 */

import type {
  PageDocument,
  PageSiteDetail,
  PageSiteSummary,
  PageSourcePage,
  PageSummary,
  PagesCacheReport,
} from '../../types/pages';
import { isValidPagePath, isValidSiteKey } from './address';

export interface PageCacheStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export const PAGES_CACHE_STORAGE_KEY = 'openmesh.pages.cache.v1';
export const PAGES_CACHE_MAX_SITES = 32;
export const PAGES_CACHE_MAX_SITE_BYTES = 128 * 1024;
export const PAGES_CACHE_MAX_TOTAL_BYTES = 512 * 1024;

export interface CachedSiteEntry {
  site: string;
  title: string;
  version: number;
  updatedMs: number | null;
  index: string;
  pages: PageSummary[];
  verified: boolean;
  private: boolean;
  demo?: boolean;
  cachedAtMs: number;
  lastUsedMs: number;
}

export interface CachedPageEntry {
  site: string;
  path: string;
  title: string;
  version: number;
  updatedMs: number | null;
  index: string;
  mime: string;
  document: PageDocument;
  verified: boolean;
  private: boolean;
  demo?: boolean;
  block?: string | null;
  sizeBytes?: number | null;
  blockHashChecked?: boolean;
  cachedAtMs: number;
  lastUsedMs: number;
}

export interface PagesCacheOptions {
  storage?: PageCacheStorage | null;
  now?: () => number;
  namespace?: string;
  maxSites?: number;
  maxSiteBytes?: number;
  maxTotalBytes?: number;
}

export interface PagesCacheClearResult {
  entries: number;
  sites: number;
  bytes: number;
}

function pageKey(site: string, path: string): string {
  return `${site}/${path}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function byteLength(value: unknown): number {
  try {
    return new TextEncoder().encode(JSON.stringify(value)).length;
  } catch {
    return 0;
  }
}

function isDocumentShape(value: unknown): value is PageDocument {
  if (!isRecord(value)) return false;
  if (value.v !== 1 || !Array.isArray(value.blocks)) return false;
  return value.blocks.every((block) => isRecord(block) && typeof block.type === 'string');
}

function sanitizeSummary(raw: unknown): PageSummary | null {
  if (!isRecord(raw) || typeof raw.path !== 'string' || !isValidPagePath(raw.path)) return null;
  const title = typeof raw.title === 'string' ? raw.title.slice(0, 200) : raw.path;
  const block = typeof raw.block === 'string' && /^[0-9a-f]{64}$/.test(raw.block) ? raw.block : null;
  const size = typeof raw.size === 'number' && Number.isFinite(raw.size) && raw.size >= 0 ? raw.size : null;
  return { path: raw.path, title, block, size };
}

function sanitizeSite(raw: unknown): CachedSiteEntry | null {
  if (!isRecord(raw)) return null;
  const site = typeof raw.site === 'string' ? raw.site : '';
  if (!isValidSiteKey(site)) return null;
  if (raw.private === true) return null; // private entries must never be persisted
  const index = typeof raw.index === 'string' && isValidPagePath(raw.index) ? raw.index : 'index';
  const pages = Array.isArray(raw.pages)
    ? raw.pages.map(sanitizeSummary).filter((page): page is PageSummary => page !== null)
    : [];
  return {
    site,
    title: typeof raw.title === 'string' ? raw.title.slice(0, 200) : 'Mesh site',
    version: typeof raw.version === 'number' && Number.isFinite(raw.version) ? raw.version : 0,
    updatedMs: typeof raw.updatedMs === 'number' && Number.isFinite(raw.updatedMs) ? raw.updatedMs : null,
    index,
    pages,
    verified: raw.verified === true,
    private: false,
    demo: raw.demo === true,
    cachedAtMs: typeof raw.cachedAtMs === 'number' && Number.isFinite(raw.cachedAtMs) ? raw.cachedAtMs : 0,
    lastUsedMs: typeof raw.lastUsedMs === 'number' && Number.isFinite(raw.lastUsedMs) ? raw.lastUsedMs : 0,
  };
}

function sanitizePage(raw: unknown): CachedPageEntry | null {
  if (!isRecord(raw)) return null;
  const site = typeof raw.site === 'string' ? raw.site : '';
  const path = typeof raw.path === 'string' ? raw.path : '';
  if (!isValidSiteKey(site) || !isValidPagePath(path)) return null;
  if (raw.private === true) return null;
  if (!isDocumentShape(raw.document)) return null;
  return {
    site,
    path,
    title: typeof raw.title === 'string' ? raw.title.slice(0, 200) : path,
    version: typeof raw.version === 'number' && Number.isFinite(raw.version) ? raw.version : 0,
    updatedMs: typeof raw.updatedMs === 'number' && Number.isFinite(raw.updatedMs) ? raw.updatedMs : null,
    index: typeof raw.index === 'string' && isValidPagePath(raw.index) ? raw.index : 'index',
    mime: typeof raw.mime === 'string' ? raw.mime : 'application/openmesh-page+cbor',
    document: raw.document,
    verified: raw.verified === true,
    private: false,
    demo: raw.demo === true,
    block: typeof raw.block === 'string' && /^[0-9a-f]{64}$/.test(raw.block) ? raw.block : null,
    sizeBytes:
      typeof raw.sizeBytes === 'number' && Number.isFinite(raw.sizeBytes) && raw.sizeBytes >= 0
        ? raw.sizeBytes
        : null,
    blockHashChecked: raw.blockHashChecked === true,
    cachedAtMs: typeof raw.cachedAtMs === 'number' && Number.isFinite(raw.cachedAtMs) ? raw.cachedAtMs : 0,
    lastUsedMs: typeof raw.lastUsedMs === 'number' && Number.isFinite(raw.lastUsedMs) ? raw.lastUsedMs : 0,
  };
}

/**
 * Bounded page cache with an in-memory private session area.
 *
 * `putPage` returns `'saved'` when the page was persisted, `'session-only'` when it
 * was kept in memory (private page, or browser storage unavailable) and `'quota'`
 * when even one page exceeds the per-site budget so it was not kept at all.
 */
export class PagesCache {
  private readonly storage: PageCacheStorage | null;
  private readonly now: () => number;
  private readonly namespace: string;
  private readonly maxSites: number;
  private readonly maxSiteBytes: number;
  private readonly maxTotalBytes: number;

  private sites = new Map<string, CachedSiteEntry>();
  private pages = new Map<string, CachedPageEntry>();
  private privateSites = new Map<string, CachedSiteEntry>();
  private privatePages = new Map<string, CachedPageEntry>();

  constructor(options: PagesCacheOptions = {}) {
    this.storage = options.storage !== undefined ? options.storage : defaultStorage();
    this.now = options.now ?? (() => Date.now());
    this.namespace = options.namespace ?? PAGES_CACHE_STORAGE_KEY;
    this.maxSites = options.maxSites ?? PAGES_CACHE_MAX_SITES;
    this.maxSiteBytes = options.maxSiteBytes ?? PAGES_CACHE_MAX_SITE_BYTES;
    this.maxTotalBytes = options.maxTotalBytes ?? PAGES_CACHE_MAX_TOTAL_BYTES;
    this.load();
  }

  get isPersistent(): boolean {
    return this.storage !== null;
  }

  /* ---------------- persistence ---------------- */

  private load(): void {
    if (!this.storage) return;
    let parsed: unknown;
    try {
      const raw = this.storage.getItem(this.namespace);
      if (!raw) return;
      parsed = JSON.parse(raw) as unknown;
    } catch {
      return;
    }
    if (!isRecord(parsed) || parsed.v !== 1) return;
    if (isRecord(parsed.sites)) {
      for (const value of Object.values(parsed.sites)) {
        const site = sanitizeSite(value);
        if (site) this.sites.set(site.site, site);
      }
    }
    if (isRecord(parsed.pages)) {
      for (const value of Object.values(parsed.pages)) {
        const page = sanitizePage(value);
        if (!page) continue;
        if (!this.sites.has(page.site)) {
          this.putSiteFromPage(page, false);
        }
        this.pages.set(pageKey(page.site, page.path), page);
      }
    }
    // Never persist a private entry, even if an older build wrote one.
    this.evict();
    this.flush();
  }

  private flush(): void {
    if (!this.storage) return;
    const sites: Record<string, CachedSiteEntry> = {};
    for (const [key, site] of this.sites) sites[key] = site;
    const pages: Record<string, CachedPageEntry> = {};
    for (const [key, page] of this.pages) pages[key] = page;
    try {
      this.storage.setItem(this.namespace, JSON.stringify({ v: 1, sites, pages }));
    } catch {
      // Quota exhausted (larger pages elsewhere in the origin): drop the oldest half and retry once.
      const ordered = [...this.partsByAge()];
      for (const entry of ordered.slice(0, Math.ceil(ordered.length / 2))) {
        if (entry.kind === 'page') this.pages.delete(entry.key);
        else {
          this.sites.delete(entry.key);
          for (const key of this.pages.keys()) if (key.startsWith(`${entry.key}/`)) this.pages.delete(key);
        }
      }
      try {
        const retrySites: Record<string, CachedSiteEntry> = {};
        for (const [key, site] of this.sites) retrySites[key] = site;
        const retryPages: Record<string, CachedPageEntry> = {};
        for (const [key, page] of this.pages) retryPages[key] = page;
        this.storage.setItem(this.namespace, JSON.stringify({ v: 1, sites: retrySites, pages: retryPages }));
      } catch {
        // Storage is full or blocked; keep the in-memory copy for this session.
      }
    }
  }

  /* ---------------- reads ---------------- */

  getPage(site: string, path: string): CachedPageEntry | null {
    const key = pageKey(site, path);
    const page = this.privatePages.get(key) ?? this.pages.get(key) ?? null;
    if (!page) return null;
    page.lastUsedMs = this.now();
    page.cachedAtMs = page.cachedAtMs || page.lastUsedMs;
    const siteEntry = this.privateSites.get(page.site) ?? this.sites.get(page.site);
    if (siteEntry) siteEntry.lastUsedMs = page.lastUsedMs;
    if (!page.private) this.flush();
    return page;
  }

  getSite(site: string): CachedSiteEntry | null {
    return this.privateSites.get(site) ?? this.sites.get(site) ?? null;
  }

  listSites(): CachedSiteEntry[] {
    return [...this.sites.values(), ...this.privateSites.values()].sort((left, right) => right.lastUsedMs - left.lastUsedMs);
  }

  siteDetail(site: string): PageSiteDetail | null {
    const entry = this.getSite(site);
    if (!entry) return null;
    return {
      site: entry.site,
      title: entry.title,
      version: entry.version,
      updatedMs: entry.updatedMs,
      index: entry.index,
      pageCount: entry.pages.length,
      bytes: this.siteBytes(entry.site),
      verified: entry.verified,
      private: entry.private,
      cachedAtMs: entry.cachedAtMs,
      demo: entry.demo,
      pages: entry.pages.map((page) => ({ ...page })),
      assets: [],
      fromCache: true,
    };
  }

  /** Cached pages for a site, oldest-used first (for LRU diagnostics and tests). */
  sitePages(site: string): CachedPageEntry[] {
    return [...this.pages.values(), ...this.privatePages.values()]
      .filter((page) => page.site === site)
      .sort((left, right) => left.lastUsedMs - right.lastUsedMs);
  }

  report(): PagesCacheReport {
    const allPages = [...this.pages.values(), ...this.privatePages.values()];
    const allSites = [...this.sites.values(), ...this.privateSites.values()];
    const bytes =
      allPages.reduce((total, page) => total + byteLength(page), 0) +
      allSites.reduce((total, site) => total + byteLength(site), 0);
    return {
      entries: allPages.length,
      sites: new Set(allSites.map((site) => site.site)).size,
      bytes,
      privateEntries: this.privatePages.size,
      quotaBytes: this.maxTotalBytes,
      maxSites: this.maxSites,
      persistent: this.isPersistent,
    };
  }

  /* ---------------- writes ---------------- */

  putSite(detail: PageSiteDetail, persist = true): void {
    const now = this.now();
    const entry: CachedSiteEntry = {
      site: detail.site,
      title: detail.title,
      version: detail.version,
      updatedMs: detail.updatedMs,
      index: detail.index,
      pages: detail.pages.map((page) => ({ ...page })),
      verified: detail.verified,
      private: detail.private,
      demo: detail.demo,
      cachedAtMs: detail.cachedAtMs ?? now,
      lastUsedMs: now,
    };
    if (detail.private) {
      this.privateSites.set(entry.site, entry);
      // A site may change privacy classification; never leave a public copy behind.
      this.sites.delete(entry.site);
      let removedPersisted = false;
      for (const key of [...this.pages.keys()]) {
        if (key.startsWith(`${entry.site}/`)) {
          this.pages.delete(key);
          removedPersisted = true;
        }
      }
      this.evict();
      if (removedPersisted) this.flush();
      return;
    }
    this.sites.set(entry.site, entry);
    this.privateSites.delete(entry.site);
    this.evict();
    if (persist) this.flush();
  }

  /** Store one opened page. Private pages are kept in memory only. */
  putPage(page: PageSourcePage): 'saved' | 'session-only' | 'quota' {
    const now = this.now();
    const entry: CachedPageEntry = {
      site: page.site,
      path: page.path,
      title: page.title,
      version: page.version,
      updatedMs: page.updatedMs,
      index: page.index,
      mime: page.mime,
      document: page.document,
      verified: page.verified,
      private: page.private,
      demo: page.demo,
      block: page.block ?? null,
      sizeBytes: page.sizeBytes ?? null,
      blockHashChecked: page.blockHashChecked === true,
      cachedAtMs: page.cachedAtMs ?? now,
      lastUsedMs: now,
    };
    if (entry.private) {
      this.privatePages.set(pageKey(entry.site, entry.path), entry);
      const publicCopyRemoved = this.pages.delete(pageKey(entry.site, entry.path));
      if (!this.privateSites.has(entry.site)) this.putSiteFromPage(entry, true);
      this.evict();
      if (publicCopyRemoved) this.flush();
      return 'session-only';
    }
    const singleBytes = byteLength(entry);
    if (singleBytes > this.maxSiteBytes) return 'quota';
    this.pages.set(pageKey(entry.site, entry.path), entry);
    if (!this.sites.has(entry.site)) this.putSiteFromPage(entry, true);
    this.evict();
    this.flush();
    return this.isPersistent ? 'saved' : 'session-only';
  }

  private putSiteFromPage(page: CachedPageEntry, persist: boolean): void {
    const now = this.now();
    const entry: CachedSiteEntry = {
      site: page.site,
      title: page.title,
      version: page.version,
      updatedMs: page.updatedMs,
      index: page.index,
      pages: [{ path: page.path, title: page.title, block: page.block ?? null, size: page.sizeBytes ?? null }],
      verified: page.verified,
      private: page.private,
      demo: page.demo,
      cachedAtMs: page.cachedAtMs,
      lastUsedMs: now,
    };
    if (page.private) this.privateSites.set(entry.site, entry);
    else {
      this.sites.set(entry.site, entry);
      if (persist) this.flush();
    }
  }

  clear(): PagesCacheClearResult {
    const before = this.report();
    this.sites.clear();
    this.pages.clear();
    this.privateSites.clear();
    this.privatePages.clear();
    try {
      this.storage?.removeItem(this.namespace);
    } catch {
      // Ignore a blocked storage backend; the in-memory copies are gone either way.
    }
    return { entries: before.entries, sites: before.sites, bytes: before.bytes };
  }

  clearSite(site: string): void {
    this.sites.delete(site);
    this.privateSites.delete(site);
    for (const key of [...this.pages.keys()]) if (key.startsWith(`${site}/`)) this.pages.delete(key);
    for (const key of [...this.privatePages.keys()]) if (key.startsWith(`${site}/`)) this.privatePages.delete(key);
    this.flush();
  }

  /* ---------------- bounds ---------------- */

  siteBytes(site: string): number {
    return [...this.pages.values(), ...this.privatePages.values()]
      .filter((page) => page.site === site)
      .reduce((total, page) => total + byteLength(page), 0);
  }

  private partsByAge(): Array<{ kind: 'site' | 'page'; key: string; lastUsedMs: number }> {
    const parts: Array<{ kind: 'site' | 'page'; key: string; lastUsedMs: number }> = [];
    for (const [key, site] of this.sites) parts.push({ kind: 'site', key, lastUsedMs: site.lastUsedMs });
    for (const [key, page] of this.pages) parts.push({ kind: 'page', key, lastUsedMs: page.lastUsedMs });
    return parts.sort((left, right) => left.lastUsedMs - right.lastUsedMs);
  }

  private evict(): void {
    // Per-site byte budget: drop the oldest pages of that site first.
    const bySite = new Map<string, CachedPageEntry[]>();
    for (const page of [...this.pages.values(), ...this.privatePages.values()]) {
      const list = bySite.get(page.site) ?? [];
      list.push(page);
      bySite.set(page.site, list);
    }
    for (const [site, pages] of bySite) {
      pages.sort((left, right) => left.lastUsedMs - right.lastUsedMs);
      let total = pages.reduce((sum, page) => sum + byteLength(page), 0);
      while (total > this.maxSiteBytes && pages.length > 1) {
        const victim = pages.shift();
        if (!victim) break;
        total -= byteLength(victim);
        if (victim.private) this.privatePages.delete(pageKey(victim.site, victim.path));
        else this.pages.delete(pageKey(victim.site, victim.path));
      }
      // One oversized page (already refused by putPage) is left alone rather than
      // deleting a record mid-read; it still counts toward the total budget below.
      void site;
    }

    // Site count budget across both areas.
    const sitesByAge = [...this.sites.values(), ...this.privateSites.values()].sort(
      (left, right) => left.lastUsedMs - right.lastUsedMs,
    );
    while (sitesByAge.length > this.maxSites) {
      const victim = sitesByAge.shift();
      if (!victim) break;
      this.removeSiteEverywhere(victim.site);
    }

    // Total byte budget: oldest page first, then oldest site metadata.
    const totalBytes = (): number =>
      [...this.pages.values(), ...this.privatePages.values(), ...this.sites.values(), ...this.privateSites.values()].reduce(
        (total, entry) => total + byteLength(entry),
        0,
      );
    while (totalBytes() > this.maxTotalBytes) {
      const oldestPage = [...this.pages.values(), ...this.privatePages.values()].sort(
        (left, right) => left.lastUsedMs - right.lastUsedMs,
      )[0];
      if (oldestPage) {
        if (oldestPage.private) this.privatePages.delete(pageKey(oldestPage.site, oldestPage.path));
        else this.pages.delete(pageKey(oldestPage.site, oldestPage.path));
        continue;
      }
      const oldestSite = [...this.sites.values(), ...this.privateSites.values()].sort(
        (left, right) => left.lastUsedMs - right.lastUsedMs,
      )[0];
      if (!oldestSite) break;
      this.removeSiteEverywhere(oldestSite.site);
    }
  }

  private removeSiteEverywhere(site: string): void {
    this.sites.delete(site);
    this.privateSites.delete(site);
    for (const key of [...this.pages.keys()]) if (key.startsWith(`${site}/`)) this.pages.delete(key);
    for (const key of [...this.privatePages.keys()]) if (key.startsWith(`${site}/`)) this.privatePages.delete(key);
  }
}

function defaultStorage(): PageCacheStorage | null {
  try {
    if (typeof window === 'undefined' || !window.localStorage) return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

/** In-memory storage for tests (and browsers where localStorage is blocked). */
export class MemoryPageCacheStorage implements PageCacheStorage {
  private readonly values = new Map<string, string>();

  getItem(key: string): string | null {
    return this.values.get(key) ?? null;
  }

  setItem(key: string, value: string): void {
    this.values.set(key, value);
  }

  removeItem(key: string): void {
    this.values.delete(key);
  }
}

/**
 * Summary helper for the catalog screen: a site with at least one cached page that
 * belongs to this device. Kept here so the cache owns cache-shaped questions.
 */
export function cachedSiteSummaries(cache: PagesCache): PageSiteSummary[] {
  return cache.listSites().map((site) => ({
    site: site.site,
    title: site.title,
    version: site.version,
    updatedMs: site.updatedMs,
    index: site.index,
    pageCount: site.pages.length,
    bytes: cache.siteBytes(site.site),
    verified: site.verified,
    private: site.private,
    cachedAtMs: site.cachedAtMs,
    demo: site.demo,
  }));
}
