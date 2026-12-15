/**
 * OpenWeb pages (OMPage v1) client types.
 *
 * Normative source: `docs/design/pages.md` (schema §4, addressing §7, cache §8,
 * bridge API §9) and `docs/adr/0013-openweb-pages.md`. Field names on the wire are
 * owned by the bridge; these are the client-side domain types after normalisation.
 *
 * Page content is data, never markup: every text field here is rendered as a React
 * text node, and link targets are classified before they can trigger navigation.
 */

/** One of the ten OMPage v1 block types, or a forward-compatible placeholder. */
export type PageBlock =
  | { type: 'heading'; level: 1 | 2 | 3 | 4; text: string }
  | { type: 'paragraph'; text: string }
  | { type: 'list'; variant: 'bullet' | 'number'; items: string[] }
  | { type: 'quote'; text: string; attribution?: string }
  | { type: 'code'; text: string; lang?: string }
  | { type: 'table'; columns: string[]; rows: string[][] }
  | { type: 'image'; block: string; alt: string; caption?: string }
  | { type: 'link'; text: string; target: PageLinkTarget }
  | { type: 'divider' }
  | { type: 'callout'; variant: 'info' | 'tip' | 'warning'; title?: string; text: string }
  | { type: 'unknown'; index: number }
  | { type: 'invalid'; index: number };

/** Where a `link` block points, after validation per pages.md §4.6. */
export type PageLinkTarget =
  | { kind: 'same-site'; path: string }
  | { kind: 'mesh'; site: string; path: string | null; address: string }
  | { kind: 'blocked'; reason: 'external' | 'scheme' | 'invalid'; raw: string };

export interface PageDocument {
  v: 1;
  blocks: PageBlock[];
  /** Unknown block types skipped but counted (pages.md §4.5). */
  unknownBlocks: number;
  /** Known-type blocks with invalid fields; rendered as a placeholder. */
  invalidBlocks: number;
  /** Text fields shortened to the v1 limits (a hostile page must not blow up the UI). */
  truncatedFields: number;
  /** Text fields from which control or bidi-spoofing characters were removed (pages.md §4.3). */
  sanitizedFields: number;
}

export interface PageSummary {
  path: string;
  title: string;
  /** SHA-256 of the transported page bytes (lowercase hex), when the bridge knows it. */
  block?: string | null;
  size?: number | null;
  /** True when the bridge still has the block cached (`PageSummary.available`). */
  available?: boolean;
}

export interface PageAssetSummary {
  block: string;
  mime: string;
  size: number;
}

export interface PageSiteSummary {
  /** Full 64-hex Ed25519 site key from the address. */
  site: string;
  title: string;
  version: number;
  /** Author-claimed manifest timestamp; display only (pages.md §5.4). */
  updatedMs: number | null;
  index: string;
  pageCount: number;
  bytes: number | null;
  /** True only when the bridge says the manifest signature and block hashes verified. */
  verified: boolean;
  /** Private sites are session-only in the web cache (pages.md §8.1). */
  private: boolean;
  cachedAtMs: number | null;
  /** Seeded from the checked-in golden fixture (demo mode only). */
  demo?: boolean;
}

/** Exact bytes of one manifest-referenced block returned by the bridge block route. */
export interface PageBlockBytes {
  site: string;
  block: string;
  mime: string;
  bytes: Uint8Array;
}

/** One image block after the client display guard (size + hash) and device cache. */
export interface PageLoadedImage {
  site: string;
  block: string;
  mime: string;
  size: number;
  /** Local `data:` URL built from the verified bytes; never a remote URL. */
  dataUrl: string;
  fromCache: boolean;
  /** True when this client re-hashed the bytes; the bridge remains the verifier. */
  hashChecked: boolean;
}

/**
 * Signed mirror provenance for one page (`pages-mirroring.md` §5.1).
 *
 * The bridge exposes the verified manifest's `mirror` map; this client never invents a
 * source. The source URL is public attribution and is rendered as text/copy only, never
 * as a clickable external link (`pages-mirroring.md` §9.2).
 */
export interface PageMirrorPage {
  path: string;
  /** Canonical `https://…` source URL from the signed mirror map. */
  sourceUrl: string;
  /** Host part of `sourceUrl`, for the provenance bar; never used as a link. */
  sourceHost: string | null;
}

/** Optional bridge-local mirror state attached to a verified mirror site detail. */
export interface PageMirrorState {
  lastCheckedMs?: number | null;
  lastSuccessMs?: number | null;
  nextCheckMs?: number | null;
  lastError?: string | null;
  consecutiveFailures?: number | null;
  stale?: boolean;
  sourceGone?: boolean;
  publishedVersion?: number | null;
  sourceSha256?: string | null;
  bytes?: number | null;
}

export interface PageMirrorProvenance extends PageMirrorState {
  /** Mirror operator label from the signed `mirror` map. */
  operator: string;
  /** Sanitizer profile from the signed `mirror` map (`omp-mirror-html/1`). */
  sanitizer: string;
  /** One signed source entry per manifest page, sorted by path. */
  pages: PageMirrorPage[];
}

export interface PageSiteDetail extends PageSiteSummary {
  pages: PageSummary[];
  assets: PageAssetSummary[];
  /** Envelope id (`SHA-256` of the signed manifest envelope), when the bridge exposes it. */
  manifestSha256?: string | null;
  /**
   * `SHA-256` of the canonical manifest body. `page_site` events expose `body_hash`;
   * `GET /api/pages/sites/:key` does not (yet) — see the v0.9 bridge gap in the report.
   */
  bodyHash?: string | null;
  /** True when the site metadata itself came from this device's cache. */
  fromCache?: boolean;
  /** Verified signed mirror provenance; absent means the site is authored. */
  mirror?: PageMirrorProvenance | null;
  /**
   * True when the bridge exposed a `mirror` map that could not be read safely. The UI
   * then says provenance could not be verified and never claims a source.
   */
  mirrorUnverified?: boolean;
}

/** Result of comparing a saved manifest snapshot with the one the bridge offers. */
export type SiteVersionRelation = 'first-contact' | 'newer' | 'same' | 'rollback' | 'equivocation';

/** Page-level classification of a newer manifest against the saved copy. */
export interface PageVersionDiff {
  /** Paths whose manifest block id (and size, when known) matches the saved copy. */
  unchanged: string[];
  /** Paths present in both manifests but with a different block id/size. */
  changed: string[];
  /** Paths only in the newer manifest. */
  added: string[];
  /** Paths only in the older saved manifest. */
  removed: string[];
}

/**
 * User-visible version state for one site.
 *
 * `update-available` means the bridge exposed a verified newer manifest and at least one
 * saved page body still belongs to the old version. The old body stays readable offline
 * with an explicit update affordance; it is never presented as the current version.
 */
export type PageUpdateStatus =
  | 'current'
  | 'update-available'
  | 'rollback'
  | 'equivocation'
  | 'tamper'
  | 'offline'
  | 'not-cached'
  | 'unknown';

export interface PageSiteUpdate {
  site: string;
  status: PageUpdateStatus;
  /** Version of the saved copy that was compared (null when nothing is saved). */
  cachedVersion: number | null;
  /** Version the bridge currently offers. */
  availableVersion: number | null;
  /** True only for a verified newer manifest whose changed saved pages can be applied. */
  canUpdate: boolean;
  changedPaths: string[];
  addedPaths: string[];
  removedPaths: string[];
  unchangedPaths: string[];
  /** Changed saved pages successfully replaced by a verified body in this action. */
  updatedPaths?: string[];
  failure?: PageFailure | null;
  checkedAtMs?: number;
}

/** One page document as returned by a pages source (`bridge` or demo fixture). */
export interface PageSourcePage {
  site: string;
  path: string;
  title: string;
  version: number;
  updatedMs: number | null;
  index: string;
  pages?: PageSummary[];
  mime: string;
  document: PageDocument;
  verified: boolean;
  private: boolean;
  demo?: boolean;
  block?: string | null;
  sizeBytes?: number | null;
  cachedAtMs?: number | null;
  /** The source itself re-hashed the block (demo fixture path). */
  blockHashChecked?: boolean;
  /** Verified signed mirror provenance, when this response carried it. */
  mirror?: PageMirrorProvenance | null;
  /** A mirror map was present but could not be read safely. */
  mirrorUnverified?: boolean;
}

/** Provenance shown above every rendered page (pages.md §7.3). */
export interface PageProvenance {
  site: string;
  shortSite: string;
  /** Page path this provenance belongs to (used to select its signed mirror source). */
  path?: string;
  version: number;
  updatedMs: number | null;
  verified: boolean;
  demo: boolean;
  fromCache: boolean;
  cachedAtMs: number | null;
  source: 'bridge' | 'device' | 'demo';
  /** The block hash was checked in this browser (demo fixture path only). */
  blockHashChecked: boolean;
  /** Where this copy lives: device storage, this session only, or not saved. */
  storage: 'device' | 'session' | 'none';
  /**
   * True when this saved body belongs to an older manifest version and a verified
   * newer manifest is available. The body is still readable offline, but the UI must
   * offer an explicit update and must not label it as the current version.
   */
  stale?: boolean;
  /** Newer manifest version the user can switch to, when `stale` is true. */
  availableVersion?: number | null;
  /**
   * Verified signed mirror provenance. When present the provenance bar must say
   * "Mirrored copy", name the operator/source host and never present it as authored.
   */
  mirror?: PageMirrorProvenance | null;
  /** A mirror map was present but could not be read safely; do not claim a source. */
  mirrorUnverified?: boolean;
}

export type PageFailureKind =
  | 'invalid-address'
  | 'invalid-path'
  | 'site-not-found'
  | 'page-not-found'
  | 'not-cached'
  | 'offline'
  | 'unauthorized'
  | 'unsupported'
  | 'unsupported-version'
  | 'rollback'
  | 'equivocation'
  | 'tamper'
  | 'invalid-page'
  | 'unknown';

/**
 * A user-facing failure. Copy is produced centrally in `lib/pages/failures.ts`
 * so screens never invent their own wording and tests can assert it.
 */
export interface PageFailure {
  kind: PageFailureKind;
  title: string;
  message: string;
  helpTopic: string;
  detail?: string;
  retryable?: boolean;
  offeredVersion?: number | null;
  cachedVersion?: number | null;
}

export interface PageCachedCopy {
  site: PageSiteDetail;
  page: PageSummary;
  document: PageDocument;
  provenance: PageProvenance;
}

export interface PageOpenSuccess {
  ok: true;
  site: PageSiteDetail;
  page: PageSummary;
  document: PageDocument;
  provenance: PageProvenance;
  fromCache: boolean;
  cacheStatus: 'saved' | 'session-only' | 'not-saved';
  /** Version/update state for this site, when a saved copy was compared. */
  update?: PageSiteUpdate | null;
}

export type PageOpenResult =
  | PageOpenSuccess
  | {
      ok: false;
      failure: PageFailure;
      cached?: PageCachedCopy;
      /** What an explicit flow-C "Fetch over radio" request would target. */
      fetchTarget?: PageFetchTarget;
    };

/** Site/page target for an explicit flow-C pull (`?fetch=1&peer=`). */
export interface PageFetchTarget {
  site: string;
  /** Page path, or `null` for the site manifest itself. */
  path: string | null;
}

/** Bridge answer to a flow-C fetch request (HTTP 202 / cached shortcut). */
export interface PageFetchStart {
  requested: boolean;
  cached: boolean;
  site: string;
  peer: string | null;
  kind: string | null;
  block: string | null;
  path: string | null;
}

/** One `page_fetch_progress` WS event (`WEBSOCKET-API.md` §3.16). */
export interface PageFetchEvent {
  site: string;
  peer: string;
  stage: 'requested' | 'verified' | 'failed' | 'timeout';
  block: string | null;
  path: string | null;
  version: number | null;
  bytes: number | null;
  error: string | null;
}

/** Repository result for an explicit flow-C pull request. */
export type PageFetchStartResult =
  | { ok: true; request: PageFetchStart }
  | { ok: false; failure: PageFailure };

/** Client-facing progress for an explicit flow-C pull (never auto-initiated). */
export interface PageFetchProgress {
  site: string;
  /** Target page path, or `null` when only the site manifest was requested. */
  path: string | null;
  peer: string;
  stage: 'requesting' | 'fetching' | 'verified' | 'failed';
  /** Stable bridge/event error code when `stage` is `failed`. */
  errorCode: string | null;
  /** Plain-language failure for the failed state (with a next action). */
  failure: PageFailure | null;
  updatedMs: number;
}

/** One known node offered as a flow-C peer; only recently heard nodes qualify. */
export interface FetchPeerCandidate {
  nodeId: string;
  name: string;
  hops: number;
  lastSeenMs: number;
}

export interface PagesCatalogEntry extends PageSiteSummary {
  pages: PageSummary[];
  /** True when at least this site's metadata/pages are on this device. */
  cached: boolean;
  demo?: boolean;
}

export interface PagesCatalogResult {
  entries: PagesCatalogEntry[];
  /** True when the list came from the local cache after the bridge call failed. */
  cacheOnly: boolean;
  failure: PageFailure | null;
}

/**
 * One **hint** from the unsigned Public Mesh site catalog (pages-catalog.md §10.1/§10.3).
 *
 * Nothing here is provenance: `title`, `pages`, `bytes`, `updated_ms`, `expires_ms`,
 * `channel`, `description`, `fresh` and the seen times are publisher claims that the
 * bridge stores without a signature. Opening a site fetches its signed manifest through
 * the existing reader; verified manifest values then replace the hint in the UI.
 */
export interface PageCatalogHint {
  /** Full 64-hex Ed25519 site key from the hint. */
  site: string;
  version: number;
  title: string;
  pages: number;
  bytes: number;
  /** Author-asserted update time; display/sort only. */
  updatedMs: number | null;
  /** Optional claim; an expired hint is never evidence about the signed site. */
  expiresMs: number | null;
  /** Optional 8-byte public home-channel hint, as 16 lowercase hex characters. */
  channel: string | null;
  description: string | null;
  /** Bridge source tag (`announce` / `manual`); `unknown` when absent. */
  source: string;
  firstSeenMs: number | null;
  lastSeenMs: number | null;
  /**
   * The bridge's freshness decision, or `null` when it did not report one. The client
   * never invents freshness from a clock it does not own.
   */
  fresh: boolean | null;
  /** Client-only: bundled demo row for the checked-in example site. */
  demo?: boolean;
  /** Client-only: illustrative demo row with no site behind its key (never openable). */
  exampleOnly?: boolean;
}

/** `GET /api/pages/catalog` after normalisation. */
export interface PageCatalogSnapshot {
  updatedMs: number | null;
  entries: PageCatalogHint[];
}

/** A `page_catalog` WS event: one validated hint document, never a page fetch trigger. */
export interface PageCatalogEvent extends PageCatalogSnapshot {
  /** `SHA-256` of the canonical catalog bytes, when the bridge exposes it. */
  id: string | null;
  receivedMs: number | null;
}

/** Result of loading the bridge hint list for the Discover panel. */
export interface PageCatalogResult {
  entries: PageCatalogHint[];
  updatedMs: number | null;
  failure: PageFailure | null;
  /** False when the current source cannot list catalog hints (for example offline). */
  available: boolean;
}

/** One cached site's version line in the local cache report (pages.md §8.2). */
export interface PagesCacheSiteVersion {
  site: string;
  version: number;
  pages: number;
  private: boolean;
  /** Saved page bodies that still belong to an older accepted manifest version. */
  stalePages: number;
  /** True when a verified newer manifest is known but not every saved page was replaced. */
  updateAvailable: boolean;
}

/** Local (browser) cache report; mirrors the bridge report shape where it makes sense. */
export interface PagesCacheReport {
  entries: number;
  sites: number;
  bytes: number;
  privateEntries: number;
  quotaBytes: number;
  maxSites: number;
  /** False when browser storage is unavailable (pages then live for this session only). */
  persistent: boolean;
  /** Per-site version/staleness summary, newest used first. */
  siteVersions: PagesCacheSiteVersion[];
}

/** `GET /api/pages/cache` (advanced diagnostics; bridge-side numbers). */
export interface BridgePagesCacheReport {
  bytes: number;
  sites: number;
  blocks: number;
  quotaBytes: number;
  evictions: number;
  privateBytes: number;
  privatePages: number;
}

/** A pages source: the live bridge REST client or the seeded golden-fixture demo. */
export interface PagesSource {
  listSites(): Promise<PageSiteSummary[]>;
  getSite(siteKey: string): Promise<PageSiteDetail>;
  getPage(siteKey: string, path: string): Promise<PageSourcePage>;
  /**
   * Optional per-block read (`GET /api/pages/sites/:key/block/:id`). A source without it (for
   * example the bundled demo fixture, which has no images) renders an explicit unavailable state
   * instead of inventing bytes.
   */
  getBlock?(siteKey: string, block: string): Promise<PageBlockBytes>;
  /**
   * Optional unsigned catalog hint list (`GET /api/pages/catalog`). A source without it
   * (or without a bridge link) gets the explicit "no catalog" state, never an invented list.
   */
  getCatalog?(options?: { fresh?: boolean; limit?: number }): Promise<PageCatalogSnapshot>;
  /** Optional local hint clear (`DELETE /api/pages/catalog`). Returns the cleared count. */
  clearCatalog?(): Promise<number>;
  /**
   * Optional explicit flow-C pull (`GET /api/pages/sites/:key[/page]?fetch=1&peer=<id>`).
   * Only called after the user chooses a peer and presses "Fetch over radio".
   */
  fetchOverRadio?(siteKey: string, path: string | null, peer: string): Promise<PageFetchStart>;
}
