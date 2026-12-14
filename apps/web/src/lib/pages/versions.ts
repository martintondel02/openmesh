/**
 * Version and delta-refresh comparisons for the browser page cache.
 *
 * Normative sources:
 *  - docs/design/pages.md §5.4 (version, rollback and equivocation rules) and §7.5
 *    (cached/offline/update-available states);
 *  - [docs/design/pages-deltas.md](../../../../docs/design/pages-deltas.md) §6–§8
 *    (block-level deltas, version manifests and the client integration obligation in §8.4).
 *
 * The **bridge is the verifier**. It applies `PageDelta::apply` in Rust, verifies the
 * embedded Ed25519 manifest signature and every block hash, and only then exposes the
 * new version through `GET /api/pages/sites/:key` and the `page_site` event
 * ([pages-deltas.md §8.4](../../../../docs/design/pages-deltas.md#84-integration-obligations)). This module deliberately does **not**:
 *   - verify Ed25519 signatures,
 *   - decode or apply the canonical CBOR delta envelope, or
 *   - reimplement any part of the page-manifest crypto.
 * It only compares the already-verified manifest metadata (version, body hash, page
 * paths/block ids/sizes) so the cache can reuse unchanged page bodies and mark the
 * changed ones stale. That is the only client work the delta contract assigns to JS.
 */

import type {
  PageFailure,
  PageSiteUpdate,
  PageSummary,
  PageVersionDiff,
  SiteVersionRelation,
} from '../../types/pages';
import { equivocationFailure, rollbackFailure, tamperFailure } from './failures';

/** The manifest facts needed to compare a saved copy with an offered version. */
export interface SiteVersionSnapshot {
  version: number;
  bodyHash?: string | null;
  pages?: PageSummary[];
  /**
   * True when `pages` is the complete signed page list. A site record created from a
   * single opened page is partial and must not be treated as a different manifest.
   */
  manifestComplete?: boolean;
}

function hasBlock(page: PageSummary): page is PageSummary & { block: string } {
  return typeof page.block === 'string' && page.block.length > 0;
}

function samePageEntry(left: PageSummary, right: PageSummary): boolean {
  // Without both block ids we cannot prove the bodies are identical; refetching is the
  // safe fallback (never reuse bytes we cannot tie to the new manifest).
  if (!hasBlock(left) || !hasBlock(right)) return false;
  if (left.block !== right.block) return false;
  if (left.size !== null && left.size !== undefined && right.size !== null && right.size !== undefined) {
    return left.size === right.size;
  }
  return true;
}

/**
 * Classify the offered manifest against the saved snapshot.
 *
 * Rollback and equivocation are rejected without touching the cache (pages.md §5.4).
 * A version bump is `newer`; the page list itself is classified by `diffSitePages`.
 */
export function compareSiteVersions(
  cached: SiteVersionSnapshot | null | undefined,
  offered: SiteVersionSnapshot,
): SiteVersionRelation {
  if (!cached) return 'first-contact';
  if (offered.version > cached.version) return 'newer';
  if (offered.version < cached.version) return 'rollback';

  if (cached.bodyHash && offered.bodyHash && cached.bodyHash !== offered.bodyHash) return 'equivocation';

  const cachedPages = cached.pages ?? [];
  const offeredPages = offered.pages ?? [];
  const offeredByPath = new Map(offeredPages.map((page) => [page.path, page]));

  // Same version must mean the same signed body: any differing page mapping (or a
  // changed page list when both sides are complete manifests) is equivocation.
  for (const page of cachedPages) {
    const other = offeredByPath.get(page.path);
    if (!other) {
      if (cached.manifestComplete && offered.manifestComplete) return 'equivocation';
      continue;
    }
    if (hasBlock(page) && hasBlock(other) && (page.block !== other.block || page.size !== other.size)) {
      return 'equivocation';
    }
    // The signed body also binds titles; a title-only change is still a different body
    // when the bridge does not expose body_hash (site detail currently does not).
    if (
      cached.manifestComplete &&
      offered.manifestComplete &&
      page.title.length > 0 &&
      other.title.length > 0 &&
      page.title !== other.title
    ) {
      return 'equivocation';
    }
  }
  if (cached.manifestComplete && offered.manifestComplete) {
    if (cachedPages.length !== offeredPages.length) return 'equivocation';
  }
  return 'same';
}

/** Page-level diff of a newer manifest against the saved page list. */
export function diffSitePages(cached: PageSummary[], offered: PageSummary[]): PageVersionDiff {
  const cachedByPath = new Map(cached.map((page) => [page.path, page]));
  const offeredByPath = new Map(offered.map((page) => [page.path, page]));
  const diff: PageVersionDiff = { unchanged: [], changed: [], added: [], removed: [] };

  for (const page of offered) {
    const previous = cachedByPath.get(page.path);
    if (!previous) {
      diff.added.push(page.path);
    } else if (samePageEntry(previous, page)) {
      diff.unchanged.push(page.path);
    } else {
      diff.changed.push(page.path);
    }
  }
  for (const page of cached) {
    if (!offeredByPath.has(page.path)) diff.removed.push(page.path);
  }
  return diff;
}

/** Build the UI/store state for a manifest comparison. */
export function siteUpdateState(
  site: string,
  relation: SiteVersionRelation | 'current' | 'not-cached' | 'offline' | 'tamper' | 'unknown',
  input: {
    cachedVersion: number | null;
    availableVersion: number | null;
    diff?: PageVersionDiff | null;
    updatedPaths?: string[];
    failure?: PageFailure | null;
    checkedAtMs?: number;
  },
): PageSiteUpdate {
  const diff = input.diff ?? { unchanged: [], changed: [], added: [], removed: [] };
  const status: PageSiteUpdate['status'] =
    relation === 'first-contact' || relation === 'same' || relation === 'newer' || relation === 'current'
      ? diff.changed.length > 0
        ? 'update-available'
        : 'current'
      : relation;
  return {
    site,
    status,
    cachedVersion: input.cachedVersion,
    availableVersion: input.availableVersion,
    canUpdate: status === 'update-available',
    changedPaths: diff.changed,
    addedPaths: diff.added,
    removedPaths: diff.removed,
    unchangedPaths: diff.unchanged,
    ...(input.updatedPaths ? { updatedPaths: input.updatedPaths } : {}),
    ...(input.failure ? { failure: input.failure } : {}),
    checkedAtMs: input.checkedAtMs,
  };
}

/** The cached version of a site, as the repository/cache sees it. */
export function cachedSnapshot(
  site: { version: number; bodyHash?: string | null; pages: PageSummary[] } | null,
): SiteVersionSnapshot | null {
  if (!site) return null;
  return {
    version: site.version,
    bodyHash: site.bodyHash ?? null,
    pages: site.pages,
    manifestComplete: true,
  };
}

/**
 * Map a rejected relation to the user-facing failure copy (pages.md §5.4,
 * pages-deltas.md §6.3/§7). A tamper response has no version relation; the caller
 * passes `tamper` directly.
 */
export function versionRelationFailure(
  relation: SiteVersionRelation | 'tamper',
  cachedVersion: number | null,
  offeredVersion: number | null,
  detail?: string,
): PageFailure | null {
  if (relation === 'rollback') return rollbackFailure(offeredVersion, cachedVersion, detail);
  if (relation === 'equivocation') return equivocationFailure(detail);
  if (relation === 'tamper') return tamperFailure(detail);
  return null;
}
