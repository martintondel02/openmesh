/**
 * Pages repository: address resolution + cache-first navigation + failure mapping.
 *
 * Cache-first is the product promise (pages.md §6.5/§7.5): a page already on this
 * device opens with zero network/airtime, including when the bridge is offline. Only an
 * explicit open of a page that is not cached talks to the bridge.
 */

import type {
  BridgePagesCacheReport,
  PageAssetSummary,
  PageCachedCopy,
  PageFailure,
  PageLoadedImage,
  PageOpenResult,
  PageProvenance,
  PageSiteDetail,
  PageSiteUpdate,
  PageSourcePage,
  PageSummary,
  PagesCacheReport,
  PagesCatalogEntry,
  PageCatalogResult,
  PageFetchStartResult,
  PagesCatalogResult,
  PagesSource,
} from '../../types/pages';
import { formatOmAddress, isValidPagePath, isValidSiteKey, parseOmAddress, shortSiteKey } from './address';
import { PagesCache, cachedSiteSummaries } from './cache';
import { PagesImageCache, MAX_PAGE_IMAGE_BYTES, bytesToDataUrl, isPageImageMime, sha256Hex } from './images';
import type { PagesCacheClearResult } from './cache';
import { PagesApiError } from './api';
import {
  failureFromAddressParse,
  failureFromApiError,
  fetchFailureFromApiError,
  invalidPageFailure,
  offlineFailure,
  removedPageFailure,
  rollbackFailure,
  tamperFailure,
  unsupportedVersionFailure,
} from './failures';
import {
  cachedSnapshot,
  compareSiteVersions,
  siteUpdateState,
  versionRelationFailure,
} from './versions';

export interface PagesRepositoryOptions {
  source: PagesSource;
  cache: PagesCache;
  now?: () => number;
  /** Optional bridge cache diagnostics (`GET /api/pages/cache`). */
  getBridgeCache?: () => Promise<BridgePagesCacheReport>;
  /** Bounded image-byte cache. Defaults to a session-only cache (tests never touch storage). */
  images?: PagesImageCache;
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
  private readonly images: PagesImageCache;

  constructor(options: PagesRepositoryOptions) {
    this.source = options.source;
    this.cache = options.cache;
    this.now = options.now ?? (() => Date.now());
    this.getBridgeCache = options.getBridgeCache;
    this.images = options.images ?? new PagesImageCache({ storage: null });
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

  /**
   * Load the unsigned Public Mesh catalog hints (`GET /api/pages/catalog`).
   *
   * This never calls `getSite`/`getPage`: a hint list is display data, and opening a
   * listed site stays an explicit user action through `openPageAddress`. A source
   * without catalog support gets the explicit "not available" state instead of an
   * invented list.
   */
  async catalogHints(options: { fresh?: boolean; limit?: number } = {}): Promise<PageCatalogResult> {
    if (!this.source.getCatalog) {
      return {
        entries: [],
        updatedMs: null,
        failure: failureFromApiError(
          new PagesApiError('This bridge does not expose public site catalog hints.', 404, 'unsupported'),
          { endpoint: 'catalog' },
        ),
        available: false,
      };
    }
    try {
      const snapshot = await this.source.getCatalog.call(this.source, options);
      return { entries: snapshot.entries, updatedMs: snapshot.updatedMs, failure: null, available: true };
    } catch (error) {
      return {
        entries: [],
        updatedMs: null,
        failure: this.classify(error, { endpoint: 'catalog' }),
        available: true,
      };
    }
  }

  /** Clear the bridge's hint table (`DELETE /api/pages/catalog`); null when unsupported. */
  async clearCatalogHints(): Promise<number | null> {
    if (!this.source.clearCatalog) return null;
    return this.source.clearCatalog.call(this.source);
  }

  /**
   * Start an explicit flow-C pull (`?fetch=1&peer=<16hex>`) for a missing site or page.
   *
   * This is only called after the user chooses a peer and presses "Fetch over radio".
   * The bridge queue answer is metadata; page bytes and `page_fetch_progress` events
   * arrive separately. A source without flow-C support gets an explicit unsupported
   * result instead of an invented success.
   */
  async fetchOverRadio(site: string, path: string | null, peer: string): Promise<PageFetchStartResult> {
    const normalizedSite = site.trim().toLowerCase();
    const normalizedPeer = peer.trim().toLowerCase();
    if (!isValidSiteKey(normalizedSite)) {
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
    if (path !== null && !isValidPagePath(path)) {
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
    if (!/^[0-9a-f]{16}$/.test(normalizedPeer)) {
      return {
        ok: false,
        failure: {
          kind: 'invalid-address',
          title: 'Choose a known peer',
          message:
            'A radio fetch needs a known node id (16 hex characters). Wait for a node announce, open Nodes to check who was heard recently, then try again.',
          helpTopic: 'pages',
          retryable: true,
        },
      };
    }
    if (!this.source.fetchOverRadio) {
      return {
        ok: false,
        failure: {
          kind: 'unsupported',
          title: 'This bridge cannot fetch over radio',
          message:
            'Update the bridge to a version that includes explicit OpenWeb page pulls, then retry. Saved pages still open offline.',
          helpTopic: 'install',
          retryable: false,
        },
      };
    }
    try {
      const request = await this.source.fetchOverRadio.call(this.source, normalizedSite, path, normalizedPeer);
      return { ok: true, request };
    } catch (error) {
      if (error instanceof PagesApiError) {
        return { ok: false, failure: fetchFailureFromApiError(error) };
      }
      if (error instanceof Error) return { ok: false, failure: offlineFailure(error.message) };
      return { ok: false, failure: offlineFailure() };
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
      const result = this.failureResult(error, {
        site,
        path: index,
        endpoint: 'site',
        siteTitle: cachedSite?.title ?? null,
      });
      return result.ok ? result : { ...result, fetchTarget: { site, path: null } };
    }
    return this.openPageAt(site, detail.index, { preloadedSite: detail });
  }

  async openPageAt(site: string, path: string, options: OpenPageOptions = {}): Promise<PageOpenResult> {
    const result = await this.openPageAtInner(site, path, options);
    if (result.ok) return result;
    return { ...result, fetchTarget: { site, path } };
  }

  private async openPageAtInner(site: string, path: string, options: OpenPageOptions = {}): Promise<PageOpenResult> {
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

    const cachedSite = this.cache.getSite(site);
    if (!options.refresh) {
      const cached = this.cache.getPage(site, path);
      if (cached) {
        return this.cachedSuccess(cached, this.cache.siteDetail(site), this.cache.updateInfo(site));
      }
    }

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

    const cachedPageBefore = this.cache.sitePages(site).find((entry) => entry.path === path) ?? null;
    const offeredPage = detail.pages.find((entry) => entry.path === path) ?? null;
    const relation = compareSiteVersions(cachedSnapshot(cachedSite), detail);
    const verifiedResponse = detail.verified || detail.demo === true;

    // A saved copy is only replaced from a response the bridge marks as verified. An
    // unverified mirror can still be rendered on first contact (existing behaviour),
    // but it must never overwrite a saved, verified entry.
    if (cachedSite && !verifiedResponse) {
      return this.failureFromFailure(
        tamperFailure('The bridge did not mark this site version as verified, so the saved copy was kept.'),
        { site, path, endpoint: 'site', siteTitle: detail.title },
      );
    }

    const relationFailure = versionRelationFailure(relation, cachedSite?.version ?? null, detail.version);
    if (relationFailure) {
      return this.failureFromFailure(relationFailure, {
        site,
        path,
        endpoint: 'site',
        siteTitle: detail.title,
      });
    }
    if (cachedSite && relation === 'newer' && detail.pages.length === 0) {
      return this.failureFromFailure(
        invalidPageFailure('The bridge did not include the signed page list, so the saved copy was kept.'),
        { site, path, endpoint: 'site', siteTitle: detail.title },
      );
    }

    if (detail.pages.length > 0 && !offeredPage) {
      // The verified newer manifest removed this page: drop its saved body, never replay it.
      if (relation === 'newer') this.cache.acceptSiteManifest(detail);
      return this.failureFromFailure(
        cachedPageBefore
          ? removedPageFailure()
          : failureFromApiError(new PagesApiError('This site has no page at that path.', 404, 'page_not_found'), {
              endpoint: 'page',
            }),
        { site, path, endpoint: 'page', siteTitle: detail.title },
      );
    }

    if (relation === 'newer' && detail.pages.length > 0) {
      // The bridge applied any delta and verified the target manifest. Reuse the saved
      // bodies whose manifest block ids did not change (no refetch); mark the rest stale.
      this.cache.acceptSiteManifest(detail);
      const cachedAfter = this.cache.getPage(site, path);
      if (cachedAfter && !cachedAfter.stale && offeredPage && pageMatchesManifest(cachedAfter, offeredPage)) {
        return this.cachedSuccess(
          cachedAfter,
          this.cache.siteDetail(site),
          this.cache.updateInfo(site),
        );
      }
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
    if (cachedPageBefore && !(page.verified || detail.demo === true)) {
      return this.failureFromFailure(
        tamperFailure('The bridge did not mark the page as verified, so the saved copy was kept.'),
        { site, path, endpoint: 'page', siteTitle: detail.title },
      );
    }
    if (offeredPage?.block && page.block && page.block !== offeredPage.block) {
      return this.failureFromFailure(tamperFailure('The page bytes did not match the block in the signed page list.'), {
        site,
        path,
        endpoint: 'page',
        siteTitle: detail.title,
      });
    }
    if (cachedPageBefore && offeredPage?.block && !page.block) {
      return this.failureFromFailure(
        tamperFailure('The bridge did not identify the page block, so the saved copy was kept.'),
        { site, path, endpoint: 'page', siteTitle: detail.title },
      );
    }
    if (page.version > 0 && detail.version > 0 && page.version < detail.version) {
      return this.failureFromFailure(rollbackFailure(page.version, detail.version), {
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
      block: page.block ?? offeredPage?.block ?? cachedPageBefore?.block ?? null,
      size: page.sizeBytes ?? offeredPage?.size ?? cachedPageBefore?.sizeBytes ?? null,
    };

    let cacheStatus: 'saved' | 'session-only' | 'not-saved' = 'not-saved';
    if (cacheable) {
      if (!cachedSite) {
        const mergedDetail: PageSiteDetail = {
          ...detail,
          pageCount: detail.pages.length || 1,
          pages: detail.pages.length
            ? detail.pages.map((entry) => (entry.path === path ? { ...entry, ...pageSummary } : entry))
            : [pageSummary],
          verified: effectiveVerified,
          private: effectivePrivate,
        };
        this.cache.putSite(mergedDetail);
      } else if (!cachedSite.pending && !cachedSite.manifestComplete && detail.pages.length > 0) {
        // The saved site record was inferred from a single page; the bridge detail is complete.
        this.cache.putSite(detail);
      }
      const stored = this.cache.putPage({
        ...page,
        site,
        path,
        title: pageSummary.title,
        version: detail.version || page.version,
        updatedMs: page.updatedMs ?? detail.updatedMs,
        index: detail.index || page.index,
        verified: effectiveVerified,
        private: effectivePrivate,
        block: pageSummary.block,
        sizeBytes: pageSummary.size,
      });
      cacheStatus = stored === 'quota' ? 'not-saved' : stored;
    }

    const siteAfter = this.cache.siteDetail(site);
    const siteResult: PageSiteDetail = siteAfter?.pages.length
      ? {
          ...siteAfter,
          pageCount: siteAfter.pages.length,
          verified: siteAfter.verified || effectiveVerified,
          private: siteAfter.private || effectivePrivate,
        }
      : {
          ...detail,
          pageCount: detail.pages.length || 1,
          pages: detail.pages.length
            ? detail.pages.map((entry) => (entry.path === path ? { ...entry, ...pageSummary } : entry))
            : [pageSummary],
          verified: effectiveVerified,
          private: effectivePrivate,
        };
    const update = this.cache.updateInfo(site);
    const version = detail.version || page.version;

    const provenance: PageProvenance = {
      site,
      shortSite: shortSiteKey(site),
      path: pageSummary.path,
      version,
      updatedMs: page.updatedMs ?? detail.updatedMs,
      verified: effectiveVerified,
      demo: detail.demo === true,
      fromCache: false,
      cachedAtMs: cacheStatus === 'saved' ? this.now() : null,
      source: detail.demo ? 'demo' : 'bridge',
      blockHashChecked: page.blockHashChecked === true,
      storage: cacheStatus === 'saved' ? 'device' : cacheStatus === 'session-only' ? 'session' : 'none',
      stale: false,
      availableVersion: update?.status === 'update-available' ? update.availableVersion : null,
      mirror: page.mirror ?? detail.mirror ?? null,
      mirrorUnverified: page.mirrorUnverified === true || detail.mirrorUnverified === true,
    };

    return {
      ok: true,
      site: siteResult,
      page: pageSummary,
      document: page.document,
      provenance,
      fromCache: false,
      cacheStatus,
      update,
    };
  }

  /**
   * Ask the bridge for the current site version and compare it with the saved copy.
   *
   * The bridge is the verifier (docs/design/pages-deltas.md §8.4): its answer is the
   * result of verifying/applying a signed manifest or delta. This method never fetches
   * page bodies and never applies a delta in JS. A verified newer manifest updates the
   * site record, reuses unchanged bodies, drops removed pages and marks changed saved
   * pages stale for an explicit update.
   */
  async checkForUpdates(site: string): Promise<PageSiteUpdate> {
    const cachedSite = this.cache.getSite(site);
    if (!cachedSite) {
      return siteUpdateState(site, 'not-cached', {
        cachedVersion: null,
        availableVersion: null,
        checkedAtMs: this.now(),
      });
    }
    let detail: PageSiteDetail;
    try {
      detail = await this.source.getSite(site);
    } catch (error) {
      const failure = this.classify(error, {
        endpoint: 'site',
        cachedVersion: cachedSite.version,
        siteTitle: cachedSite.title,
      });
      const status =
        failure.kind === 'offline'
          ? 'offline'
          : failure.kind === 'tamper'
            ? 'tamper'
            : failure.kind === 'rollback'
              ? 'rollback'
              : failure.kind === 'equivocation'
                ? 'equivocation'
                : 'unknown';
      return siteUpdateState(site, status, {
        cachedVersion: cachedSite.version,
        availableVersion: null,
        failure,
        checkedAtMs: this.now(),
      });
    }
    if (detail.site !== site) {
      const failure = tamperFailure('The site in the bridge answer did not match the address.');
      return siteUpdateState(site, 'tamper', {
        cachedVersion: cachedSite.version,
        availableVersion: detail.version,
        failure,
        checkedAtMs: this.now(),
      });
    }
    if (!(detail.verified || detail.demo === true)) {
      const failure = tamperFailure('The bridge did not mark this site version as verified.');
      return siteUpdateState(site, 'tamper', {
        cachedVersion: cachedSite.version,
        availableVersion: detail.version,
        failure,
        checkedAtMs: this.now(),
      });
    }

    const relation = compareSiteVersions(cachedSnapshot(cachedSite), detail);
    const relationFailure = versionRelationFailure(relation, cachedSite.version, detail.version);
    if (relationFailure) {
      // Rollback/equivocation: the cached copy is untouched (pages.md §5.4).
      return siteUpdateState(site, relation, {
        cachedVersion: cachedSite.version,
        availableVersion: detail.version,
        failure: relationFailure,
        checkedAtMs: this.now(),
      });
    }
    if (relation === 'newer' && detail.pages.length === 0) {
      return siteUpdateState(site, 'unknown', {
        cachedVersion: cachedSite.version,
        availableVersion: detail.version,
        failure: invalidPageFailure('The bridge did not include the signed page list.'),
        checkedAtMs: this.now(),
      });
    }
    if (relation === 'newer' && detail.pages.length > 0) {
      const accepted = this.cache.acceptSiteManifest(detail);
      const update = this.cache.updateInfo(site);
      return {
        ...(update ?? siteUpdateState(site, 'current', {
          cachedVersion: cachedSite.version,
          availableVersion: detail.version,
          checkedAtMs: this.now(),
        })),
        cachedVersion: cachedSite.version,
        availableVersion: detail.version,
        changedPaths: accepted.diff.changed,
        addedPaths: accepted.diff.added,
        removedPaths: accepted.diff.removed,
        unchangedPaths: accepted.diff.unchanged,
        canUpdate: accepted.diff.changed.length > 0 && Boolean(update?.canUpdate),
        status: update?.canUpdate ? 'update-available' : 'current',
        failure: null,
        checkedAtMs: this.now(),
      };
    }
    return (
      this.cache.updateInfo(site) ?? {
        site,
        status: 'current',
        cachedVersion: cachedSite.version,
        availableVersion: detail.version,
        canUpdate: false,
        changedPaths: [],
        addedPaths: [],
        removedPaths: [],
        unchangedPaths: detail.pages.map((page) => page.path),
        checkedAtMs: this.now(),
      }
    );
  }

  /**
   * Apply the explicit "Update" action: fetch only the saved page bodies the verified
   * newer manifest changed, verify the response's block id against that manifest, and
   * replace the cached entry only then. Removed pages were already dropped by
   * `checkForUpdates`/`acceptSiteManifest`; unchanged pages are not refetched.
   */
  async updateSite(site: string): Promise<PageSiteUpdate> {
    const check = await this.checkForUpdates(site);
    if (check.status !== 'update-available') return check;
    const detail = this.cache.siteDetail(site);
    const updatedPaths: string[] = [];
    let failure: PageFailure | null = null;

    for (const path of check.changedPaths) {
      const expected = detail?.pages.find((entry) => entry.path === path) ?? null;
      let page: PageSourcePage;
      try {
        page = await this.source.getPage(site, path);
      } catch (error) {
        failure = this.classify(error, {
          endpoint: 'page',
          cachedVersion: check.cachedVersion,
          siteTitle: detail?.title ?? null,
        });
        break;
      }
      if (page.site !== site || !(page.verified || detail?.demo === true)) {
        failure = tamperFailure(
          page.site !== site
            ? 'The updated page did not match the site in the address.'
            : 'The updated page was not marked as verified, so the saved copy was kept.',
        );
        break;
      }
      if (page.path !== path) {
        failure = tamperFailure('The updated page did not match the page path in the signed page list.');
        break;
      }
      if (page.version > 0 && detail?.version && page.version < detail.version) {
        failure = rollbackFailure(page.version, detail.version);
        break;
      }
      if (expected?.block && page.block !== expected.block) {
        failure = tamperFailure('The updated page bytes did not match the block in the signed page list.');
        break;
      }
      if (!expected?.block || !page.block) {
        failure = tamperFailure('The bridge did not identify the updated page block, so the saved copy was kept.');
        break;
      }
      const stored = this.cache.putPage({
        ...page,
        version: detail?.version ?? page.version,
        updatedMs: page.updatedMs ?? detail?.updatedMs ?? null,
        index: detail?.index ?? page.index,
        verified: true,
        private: detail?.private === true || page.private,
        block: page.block,
        sizeBytes: page.sizeBytes ?? expected.size ?? null,
      });
      if (stored === 'quota') {
        failure = {
          kind: 'invalid-page',
          title: 'The update is too large to save',
          message:
            'This updated page does not fit in the space saved pages may use. Clear some saved pages, then try again; the older saved copy is unchanged.',
          helpTopic: 'faq',
          retryable: true,
        };
        break;
      }
      updatedPaths.push(path);
    }

    const after = this.cache.updateInfo(site);
    return {
      ...(after ?? check),
      ...(failure ? { failure } : { failure: check.failure ?? null }),
      updatedPaths,
      checkedAtMs: this.now(),
    };
  }

  /**
   * Apply a `page_site` event (WEBSOCKET-API §3.15). The event is manifest metadata for
   * a version the bridge has already verified; this method compares it with the saved
   * copy and marks stale pages/removed pages. It never fetches page bodies: opening or
   * updating stays an explicit user action (pages.md §6.5 "no background fetching").
   */
  applySiteEvent(detail: PageSiteDetail): { update: PageSiteUpdate; detail: PageSiteDetail } {
    const cachedSite = this.cache.getSite(detail.site);
    if (!cachedSite) {
      return {
        update: siteUpdateState(detail.site, 'not-cached', {
          cachedVersion: null,
          availableVersion: detail.version,
          checkedAtMs: this.now(),
        }),
        detail,
      };
    }
    if (!(detail.verified || detail.demo === true)) {
      return {
        update: siteUpdateState(detail.site, 'tamper', {
          cachedVersion: cachedSite.version,
          availableVersion: detail.version,
          failure: tamperFailure('The bridge event was not marked as verified.'),
          checkedAtMs: this.now(),
        }),
        detail,
      };
    }
    const relation = compareSiteVersions(cachedSnapshot(cachedSite), detail);
    const relationFailure = versionRelationFailure(relation, cachedSite.version, detail.version);
    if (relationFailure) {
      return {
        update: siteUpdateState(detail.site, relation, {
          cachedVersion: cachedSite.version,
          availableVersion: detail.version,
          failure: relationFailure,
          checkedAtMs: this.now(),
        }),
        detail,
      };
    }
    let accepted: { changed: string[]; added: string[]; removed: string[]; unchanged: string[] } | null = null;
    if (relation === 'newer' && detail.pages.length === 0) {
      return {
        update: siteUpdateState(detail.site, 'unknown', {
          cachedVersion: cachedSite.version,
          availableVersion: detail.version,
          failure: invalidPageFailure('The bridge event did not include the signed page list.'),
          checkedAtMs: this.now(),
        }),
        detail,
      };
    }
    if (relation === 'newer' && detail.pages.length > 0) {
      const result = this.cache.acceptSiteManifest(detail);
      accepted = result.diff;
    }
    const update = this.cache.updateInfo(detail.site);
    return {
      update: update
        ? {
            ...update,
            ...(accepted
              ? {
                  changedPaths: accepted.changed,
                  addedPaths: accepted.added,
                  removedPaths: accepted.removed,
                  unchangedPaths: accepted.unchanged,
                }
              : {}),
            ...(accepted ? { cachedVersion: cachedSite.version, availableVersion: detail.version } : {}),
            canUpdate: Boolean(update.canUpdate),
            checkedAtMs: this.now(),
          }
        : siteUpdateState(detail.site, 'current', {
            cachedVersion: cachedSite.version,
            availableVersion: detail.version,
            checkedAtMs: this.now(),
          }),
      detail: this.cache.siteDetail(detail.site) ?? detail,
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

  /**
   * Load one image block after an explicit user action.
   *
   * Fetch path: the bridge's per-block route (`GET /api/pages/sites/:key/block/:id`). The bridge
   * verifies the signed manifest and block hashes; this method additionally checks the asset's
   * declared size/MIME and re-hashes the bytes with WebCrypto when available (a display guard, not
   * a second trust anchor). The result is a local `data:` URL, never a remote URL, and is kept in
   * the bounded LRU image cache (session-only for private sites).
   */
  async loadImage(
    site: string,
    block: string,
    options: { assets?: PageAssetSummary[]; private?: boolean } = {},
  ): Promise<PageLoadedImage> {
    if (!isValidSiteKey(site) || !/^[0-9a-f]{64}$/.test(block)) {
      throw new PagesApiError('That image block id is not valid.', 400, 'bad_request');
    }
    const cached = this.images.get(site, block);
    if (cached) return this.images.toLoadedImage(cached);

    const detail = this.cache.siteDetail(site);
    const asset = (options.assets ?? detail?.assets ?? []).find((entry) => entry.block === block);
    if (asset && !isPageImageMime(asset.mime)) {
      throw new PagesApiError('The signed page list marks this asset as a non-image type.', 502, 'invalid_page');
    }
    if (!this.source.getBlock) {
      throw new PagesApiError(
        'This page source has no image blocks. Open the site through a bridge to load images.',
        501,
        'unsupported',
      );
    }
    const raw = await this.source.getBlock.call(this.source, site, block);
    const mime = raw.mime.split(';')[0]!.trim().toLowerCase();
    if (!isPageImageMime(mime)) {
      throw new PagesApiError('The bridge returned an unsupported image type.', 502, 'invalid_page');
    }
    if (asset?.mime && asset.mime.toLowerCase() !== mime) {
      throw new PagesApiError('The image MIME did not match the signed page list.', 409, 'tamper');
    }
    if (asset?.size && raw.bytes.length !== asset.size) {
      throw new PagesApiError('The image size did not match the signed page list.', 409, 'tamper');
    }
    if (raw.bytes.length > MAX_PAGE_IMAGE_BYTES) {
      throw new PagesApiError('The image is too large to display safely.', 413, 'too_large');
    }
    const hash = await sha256Hex(raw.bytes);
    if (hash && hash !== block) {
      throw new PagesApiError('The image failed its hash check and was not displayed.', 409, 'hash_mismatch');
    }
    const dataUrl = bytesToDataUrl(mime, raw.bytes);
    const isPrivate = options.private ?? detail?.private ?? false;
    this.images.put(site, block, mime, raw.bytes.length, dataUrl, isPrivate);
    return {
      site,
      block,
      mime,
      size: raw.bytes.length,
      dataUrl,
      fromCache: false,
      hashChecked: hash === block,
    };
  }

  clearCache(): PagesCacheClearResult {
    const result = this.cache.clear();
    this.images.clear();
    return result;
  }

  /* ---------------- helpers ---------------- */

  private cachedSuccess(
    record: NonNullable<ReturnType<PagesCache['getPage']>>,
    detail: PageSiteDetail | null,
    update: PageSiteUpdate | null = null,
  ): PageOpenResult {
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
      path: record.path,
      version: record.version,
      updatedMs: record.updatedMs,
      verified: record.verified,
      demo: record.demo === true,
      fromCache: true,
      cachedAtMs: record.cachedAtMs,
      source: 'device',
      blockHashChecked: record.blockHashChecked === true,
      storage: record.private ? 'session' : 'device',
      stale: record.stale === true,
      availableVersion: update?.status === 'update-available' ? update.availableVersion : null,
      mirror: site.mirror ?? null,
      mirrorUnverified: site.mirrorUnverified === true,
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
      cacheStatus: record.private ? 'session-only' : 'saved',
      update,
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
    const update = this.cache.updateInfo(site);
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
        stale: record.stale === true,
        availableVersion: update?.status === 'update-available' ? update.availableVersion : null,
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
    return this.failureFromFailure(failure, context);
  }

  /** Attach the saved copy (if any) to a failure so the user is never left with a dead end. */
  private failureFromFailure(
    failure: PageFailure,
    context: { site: string; path: string; endpoint: 'catalog' | 'site' | 'page'; siteTitle?: string | null },
  ): PageOpenResult {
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

/** True when a saved body is exactly the block the newer verified manifest lists. */
function pageMatchesManifest(
  record: { block?: string | null; sizeBytes?: number | null },
  page: PageSummary,
): boolean {
  if (!record.block || !page.block) return false;
  if (record.block !== page.block) return false;
  if (record.sizeBytes !== null && record.sizeBytes !== undefined && page.size !== null && page.size !== undefined) {
    return record.sizeBytes === page.size;
  }
  return true;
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

