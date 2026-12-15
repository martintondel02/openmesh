/**
 * OpenWeb mirror configuration/state client types (`docs/design/pages-mirroring.md`
 * §2.1, §6.1, §7.5).
 *
 * These are bridge-local metadata types, not signed page content. A mirrored page's
 * signed provenance lives in `types/pages.ts` (`PageMirrorProvenance`). Nothing here is
 * ever rendered as a clickable external link.
 */

/** One configured mirror entry (operator policy; not signed). */
export interface MirrorEntryConfig {
  id: string;
  path: string;
  sourceUrl: string;
  sourceHost: string | null;
  enabled: boolean;
  refreshS: number;
}

/** One entry's bridge-local refresh state (metadata only; never page text). */
export interface MirrorEntryState {
  id: string | null;
  path: string | null;
  lastCheckedMs: number | null;
  lastSuccessMs: number | null;
  nextCheckMs: number | null;
  lastError: string | null;
  consecutiveFailures: number;
  sourceGone: boolean;
  stale: boolean;
  publishedVersion: number | null;
  sourceSha256: string | null;
  bytes: number | null;
}

/** Config + state joined by entry id (falling back to path) for the status card. */
export interface MirrorEntryStatus extends Omit<MirrorEntryState, 'id' | 'path'>, MirrorEntryConfig {
  /** True when the state endpoint reported this entry. */
  hasState: boolean;
}

/** Bridge mirror limits worth showing in the card (config values, not measurements). */
export interface MirrorLimits {
  maxPages: number | null;
  maxOutputBytes: number | null;
  defaultRefreshS: number | null;
  maxVersions: number | null;
}

/** A bridge-local mirror load/key error (stable code + token-free message, never page text). */
export interface MirrorIssue {
  code: string | null;
  message: string | null;
}

/** `GET /api/pages/mirror` (+ optional `GET /api/pages/mirror/state`) after normalisation. */
export interface MirrorStatus {
  /** Effective state: config enabled and the mirror key loaded without errors. */
  enabled: boolean;
  /** Operator intent from `config.enabled` (may be true while `enabled` is false). */
  configuredEnabled: boolean;
  operator: string;
  contact: string | null;
  allowHosts: string[];
  /** Public 64-hex mirror key; null until the bridge has generated one. */
  siteKey: string | null;
  /** `om://<site-key>` when the bridge reports the mirror address. */
  address: string | null;
  /** Sanitizer profile reported by the bridge (`omp-mirror-html/1`). */
  sanitizer: string | null;
  /** Why the bridge cannot start/load the mirror key, when it reports one. */
  keyError: MirrorIssue | null;
  loadError: MirrorIssue | null;
  versionCounter: number | null;
  entries: MirrorEntryStatus[];
  limits: MirrorLimits | null;
  /** State summary if the bridge reports one at the top level. */
  lastCheckedMs: number | null;
  lastSuccessMs: number | null;
  lastError: string | null;
  /** False when the state endpoint failed but the config was readable. */
  stateAvailable: boolean;
  /** Plain-language state error (token-free) when only the config loaded. */
  stateError: string | null;
}
