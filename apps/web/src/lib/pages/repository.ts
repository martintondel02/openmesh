/**
 * Pages repository: address resolution + cache-first navigation + failure mapping.
 *
 * Cache-first is the product promise (pages.md §6.5/§7.5): a page already on this
 * device opens with zero network/airtime, including when the bridge is offline. Only an
 * explicit open of a page that is not cached talks to the bridge.
 */

import type {
  BridgePagesCacheReport,
  PageCachedCopy,
  PageFailure,
  PageOpenResult,
  PageProvenance,
  PageSiteDetail,
  PageSourcePage,
  PageSummary,
  PagesCacheReport,
  PagesCatalogEntry,
  PagesCatalogResult,
  PagesSource,
} from '../../types/pages';
import { formatOmAddress, isValidPagePath, isValidSiteKey, parseOmAddress, shortSiteKey } from './address';
import { PagesCache, cachedSiteSummaries } from './cache';
import type { PagesCacheClearResult } from './cache';
import { PagesApiError } from './api';
import {
  failureFromAddressParse,
  failureFromApiError,
  invalidPageFailure,
  offlineFailure,
  unsupportedVersionFailure,
} from './failures';

export interface PagesRepositoryOptions {
  source: PagesSource;
  cache: PagesCache;
  now?: () => number;
  /** Optional bridge cache diagnostics (`GET /api/pages/cache`). */
  getBridgeCache?: () => Promise<BridgePagesCacheReport>;
}

export interface OpenPageOptions {
  /** Explicit user action: ignore the cache and ask the bridge again. */
  refresh?: boolean;
  preloadedSite?: PageSiteDetail;
  siteTitleHint?: string | null;
}

export class PagesRepository {
  private readonly source: PagesSource;
  private readonly cache: PagesCache;
  private readonly now: () => number;
  private readonly getBridgeCache?: () => Promise<BridgePagesCacheReport>;

  constructor(options: PagesRepositoryOptions) {
    this.source = options.source;
    this.cache = options.cache;
    this.now = options.now ?? (() => Date.now());
    this.getBridgeCache = options.getBridgeCache;
  }

  /** Merge bridge-known sites with the local catalog; fall back to cache when offline. */
  async catalog(options: { offline?: boolean } = {}): Promise<PagesCatalogResult> {
    const cached = cachedSiteSummaries(this.cache);
    const entries = new Map<string, PagesCatalogEntry>();

    for (const summary of cached) {
      const detail = this.cache.siteDetail(summary.site);
      entries.set(summary.site, {
        ...summary,
        pages: detail?.pages ?? [],
        cached: true,
      });
    }

    if (options.offline) {
      return {
        entries: sortCatalog(entries),
        cacheOnly: true,
        failure: offlineFailure('The bridge is offline; showing saved sites only.'),
      };
    }

    try {
      const listed = await this.source.listSites();
      for (const summary of listed) {
        const existing = entries.get(summary.site);
        entries.set(summary.site, {
          ...summary,
          title: existing?.title || summary.title || 'Mesh site',
          pages: existing?.pages ?? [],
          cached: Boolean(existing),
        });
      }
      return {
        entries: sortCatalog(entries),
        cacheOnly: false,
        failure: null,
      };
    } catch (error) {
      return {
        entries: sortCatalog(entries),
        cacheOnly: true,
        failure: this.classify(error, { endpoint: 'catalog' }),
      };
    }
  }

  async openPageAddress(input: string): Promise<PageOpenResult> {
    const parsed = parseOmAddress(input);
    if (!parsed.ok) return { ok: false, failure: failureFromAddressParse(parsed) };
    const { site, path } = parsed.address;
    if (path) return this.openPageAt(site, path);

    const cachedSite = this.cache.getSite(site);
    const index = cachedSite?.index ?? 'index';
    if (this.cache.getPage(site, index)) return this.openPageAt(site, index);

    let detail: PageSiteDetail;
    try {
      detail = await this.source.getSite(site);
    } catch (error) {
      return this.failureResult(error, {
        site,
        path: index,
        endpoint: 'site',
        siteTitle: cachedSite?.title ?? null,
      });
    }
    return this.openPageAt(site, detail.index, { preloadedSite: detail });
  }

  async openPageAt(site: string, path: string, options: OpenPageOptions = {}): Promise<PageOpenResult> {
    if (!isValidSiteKey(site)) {
      return {
        ok: false,
        failure: {
          kind: 'invalid-address',
          title: 'That site key is not valid',
          message: 'A mesh site key is the full 64 hexadecimal characters. Copy it from the site owner and try again.',
          helpTopic: 'faq',
          retryable: false,
        },
      };
    }
    if (!isValidPagePath(path)) {
      return {
        ok: false,
        failure: {
          kind: 'invalid-path',
          title: 'That page path is not valid',
          message:
            'Use lowercase letters, digits, dots, underscores or hyphens, separated by single slashes (for example /about).',
          helpTopic: 'faq',
          retryable: false,
        },
      };
    }

    if (!options.refresh) {
      const cached = this.cache.getPage(site, path);
      if (cached) return this.cachedSuccess(cached, this.cache.siteDetail(site));
    }

    const cachedSite = this.cache.getSite(site);
    let detail: PageSiteDetail;
    if (options.preloadedSite) {
      detail = options.preloadedSite;
    } else {
      try {
        detail = await this.source.getSite(site);
      } catch (error) {
        return this.failureResult(error, {
          site,
          path,
          endpoint: 'site',
          siteTitle: cachedSite?.title ?? options.siteTitleHint ?? null,
        });
      }
    }

    if (detail.site !== site) {
      return this.failureResult(new PagesApiError('The site in the answer did not match the address.', 409, 'wrong_site'), {
        site,
        path,
        endpoint: 'site',
        siteTitle: options.siteTitleHint ?? null,
      });
    }
    if (detail.pages.length > 0 && !detail.pages.some((page) => page.path === path)) {
      return this.failureResult(
        new PagesApiError('This site has no page at that path.', 404, 'page_not_found'),
        { site, path, endpoint: 'page', siteTitle: detail.title },
      );
    }

    let page: PageSourcePage;
    try {
      page = await this.source.getPage(site, path);
    } catch (error) {
      return this.failureResult(error, { site, path, endpoint: 'page', siteTitle: detail.title });
    }

    if (page.site !== site) {
      return this.failureResult(new PagesApiError('The page did not match the site in the address.', 409, 'wrong_site'), {
        site,
        path,
        endpoint: 'page',
        siteTitle: detail.title,
      });
    }

    const effectiveVerified = detail.verified || page.verified;
    const effectivePrivate = detail.private || page.private;
    const cacheable = effectiveVerified || detail.demo === true;
    const pageSummary: PageSummary = {
      path,
      title: detail.pages.find((entry) => entry.path === path)?.title || page.title || path,
      block: page.block ?? detail.pages.find((entry) => entry.path === path)?.block ?? null,
      size: page.sizeBytes ?? detail.pages.find((entry) => entry.path === path)?.size ?? null,
    };
    const mergedDetail: PageSiteDetail = {
      ...detail,
      pageCount: detail.pages.length || 1,
      pages: detail.pages.length
        ? detail.pages.map((entry) => (entry.path === path ? { ...entry, ...pageSummary } : entry))
        : [pageSummary],
      verified: effectiveVerified,
      private: effectivePrivate,
    };

    let cacheStatus: 'saved' | 'session-only' | 'not-saved' = 'not-saved';
    if (cacheable) {
      this.cache.putSite(mergedDetail);
      const stored = this.cache.putPage({
        ...page,
        site,
        path,
        title: pageSummary.title,
        index: detail.index || page.index,
        verified: effectiveVerified,
        private: effectivePrivate,
        block: pageSummary.block,
        sizeBytes: pageSummary.size,
      });
      cacheStatus = stored === 'quota' ? 'not-saved' : stored;
    }

    const provenance: PageProvenance = {
      site,
      shortSite: shortSiteKey(site),
      version: page.version || detail.version,
      updatedMs: page.updatedMs ?? detail.updatedMs,
      verified: effectiveVerified,
      demo: detail.demo === true,
      fromCache: false,
      cachedAtMs: cacheStatus === 'saved' ? this.now() : null,
      source: detail.demo ? 'demo' : 'bridge',
      blockHashChecked: page.blockHashChecked === true,
      storage: cacheStatus === 'saved' ? 'device' : cacheStatus === 'session-only' ? 'session' : 'none',
    };

    return {
      ok: true,
      site: mergedDetail,
      page: pageSummary,
      document: page.document,
      provenance,
      fromCache: false,
      cacheStatus,
    };
  }

  async cacheReport(): Promise<{
    local: PagesCacheReport;
    bridge: BridgePagesCacheReport | null;
    bridgeFailure: PageFailure | null;
  }> {
    if (!this.getBridgeCache) return { local: this.cache.report(), bridge: null, bridgeFailure: null };
    try {
      return { local: this.cache.report(), bridge: await this.getBridgeCache(), bridgeFailure: null };
    } catch (error) {
      return {
        local: this.cache.report(),
        bridge: null,
        bridgeFailure: this.classify(error, { endpoint: 'catalog' }),
      };
    }
  }

  clearCache(): PagesCacheClearResult {
    return this.cache.clear();
  }

  /* ---------------- helpers ---------------- */

  private cachedSuccess(record: NonNullable<ReturnType<PagesCache['getPage']>>, detail: PageSiteDetail | null): PageOpenResult {
    const site = detail ?? this.siteFromCachedPage(record);
    const page: PageSummary = {
      path: record.path,
      title: record.title,
      block: record.block ?? null,
      size: record.sizeBytes ?? null,
    };
    const provenance: PageProvenance = {
      site: record.site,
      shortSite: shortSiteKey(record.site),
      version: record.version,
      updatedMs: record.updatedMs,
      verified: record.verified,
      demo: record.demo === true,
      fromCache: true,
      cachedAtMs: record.cachedAtMs,
      source: 'device',
      blockHashChecked: record.blockHashChecked === true,
      storage: record.private ? 'session' : 'device',
    };
    return {
      ok: true,
      site: {
        ...site,
        pages: site.pages.length ? site.pages : [page],
        verified: record.verified,
        private: record.private,
        fromCache: true,
      },
      page,
      document: record.document,
      provenance,
      fromCache: true,
      cacheStatus: 'saved',
    };
  }

  private siteFromCachedPage(record: NonNullable<ReturnType<PagesCache['getPage']>>): PageSiteDetail {
    return {
      site: record.site,
      title: record.title,
      version: record.version,
      updatedMs: record.updatedMs,
      index: record.index,
      pageCount: 1,
      bytes: record.sizeBytes ?? null,
      verified: record.verified,
      private: record.private,
      cachedAtMs: record.cachedAtMs,
      demo: record.demo,
      pages: [{ path: record.path, title: record.title, block: record.block ?? null, size: record.sizeBytes ?? null }],
      assets: [],
      fromCache: true,
    };
  }

  private cachedCopy(site: string, path: string): PageCachedCopy | undefined {
    const record = this.cache.getPage(site, path);
    if (!record) return undefined;
    const detail = this.cache.siteDetail(site) ?? this.siteFromCachedPage(record);
    return {
      site: detail,
      page: {
        path: record.path,
        title: record.title,
        block: record.block ?? null,
        size: record.sizeBytes ?? null,
      },
      document: record.document,
      provenance: {
        site: record.site,
        shortSite: shortSiteKey(record.site),
        version: record.version,
        updatedMs: record.updatedMs,
        verified: record.verified,
        demo: record.demo === true,
        fromCache: true,
        cachedAtMs: record.cachedAtMs,
        source: 'device',
        blockHashChecked: record.blockHashChecked === true,
        storage: record.private ? 'session' : 'device',
      },
    };
  }

  private failureResult(
    error: unknown,
    context: { site: string; path: string; endpoint: 'catalog' | 'site' | 'page'; siteTitle?: string | null },
  ): PageOpenResult {
    const cachedSite = this.cache.getSite(context.site);
    const failure = this.classify(error, {
      endpoint: context.endpoint,
      cachedVersion: cachedSite?.version ?? null,
      siteTitle: context.siteTitle ?? cachedSite?.title ?? null,
    });
    const cached = this.cachedCopy(context.site, context.path);
    return cached ? { ok: false, failure, cached } : { ok: false, failure };
  }

  private classify(
    error: unknown,
    context: { endpoint?: 'catalog' | 'site' | 'page'; cachedVersion?: number | null; siteTitle?: string | null } = {},
  ): PageFailure {
    if (error instanceof PagesApiError) {
      if (error.parseReason === 'unsupported-version') return unsupportedVersionFailure();
      if (error.parseReason && error.parseReason !== null) return invalidPageFailure(error.message);
      return failureFromApiError(error, context);
    }
    if (error instanceof Error) return offlineFailure(error.message);
    return offlineFailure();
  }
}

function sortCatalog(entries: Map<string, PagesCatalogEntry>): PagesCatalogEntry[] {
  return [...entries.values()].sort((left, right) => {
    if (left.demo && !right.demo) return -1;
    if (right.demo && !left.demo) return 1;
    return left.title < right.title ? -1 : left.title > right.title ? 1 : 0;
  });
}

/** Convenience for the screen: the canonical address of an open page. */
export function pageAddress(site: string, path: string): string {
  return formatOmAddress(site, path);
}

