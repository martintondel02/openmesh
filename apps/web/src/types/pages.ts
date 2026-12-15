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
}

/** Provenance shown above every rendered page (pages.md §7.3). */
export interface PageProvenance {
  site: string;
  shortSite: string;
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

export type PageOpenResult = PageOpenSuccess | { ok: false; failure: PageFailure; cached?: PageCachedCopy };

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
}
