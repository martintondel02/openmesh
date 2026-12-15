/**
 * OpenWeb mirror config/state client (`docs/design/pages-mirroring.md` §2.1, §6.1, §7.5).
 *
 * Bridge routes (contract):
 *   GET    /api/pages/mirror
 *   GET    /api/pages/mirror/state
 *   POST   /api/pages/mirror/refresh   {confirm:true[,entry]}
 *
 * This module is deliberately tolerant of optional/aliased fields: the bridge owner
 * defines the exact JSON in `docs/api/openapi.json` and the routes land in parallel.
 * It never invents provenance, never treats a config/state string as HTML and never
 * exposes a source URL as a clickable link.
 */

import type { PageFailure, PageMirrorProvenance } from '../../types/pages';
import type {
  MirrorEntryConfig,
  MirrorEntryState,
  MirrorEntryStatus,
  MirrorLimits,
  MirrorStatus,
} from '../../types/mirror';

export const MIRROR_OFF_EXPLANATION =
  'Mirroring is off. This bridge fetches nothing from the web and rehosts no pages; the default stays off until an operator explicitly configures allowlisted sources.';
export const MIRROR_EMPTY_EXPLANATION =
  'Mirroring is on, but no source is configured yet. An operator adds explicit allowlisted URLs with `openmesh-cli pages mirror add`; nothing is discovered or crawled.';
export const MIRROR_NOT_AUTHORED = 'Mirrored, not authored';
export const MIRROR_MAX_ERROR_CHARS = 160;

const HEX64 = /^[0-9a-f]{64}$/;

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

/** `0` is the bridge's "no value" sentinel for timestamps. */
function timestamp(record: Record<string, unknown>, ...keys: string[]): number | null {
  const value = num(record, ...keys);
  return value !== null && value > 0 ? Math.floor(value) : null;
}

function integer(record: Record<string, unknown>, ...keys: string[]): number | null {
  const value = num(record, ...keys);
  return value !== null && value >= 0 ? Math.floor(value) : null;
}

function cleanError(record: Record<string, unknown>): string | null {
  const value = str(record, 'last_error', 'lastError', 'error');
  return value ? value.replace(/[\u0000-\u001f\u007f]/g, ' ').slice(0, MIRROR_MAX_ERROR_CHARS) : null;
}

/** Host part of a configured/source URL, for display only. Never returns a link. */
export function mirrorSourceHost(url: string | null | undefined): string | null {
  if (!url) return null;
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== 'https:') return null;
    const host = parsed.hostname.toLowerCase();
    return host.length > 0 ? host : null;
  } catch {
    return null;
  }
}

function normalizeLimits(raw: unknown): MirrorLimits | null {
  if (!isRecord(raw)) return null;
  return {
    maxPages: integer(raw, 'max_pages', 'maxPages'),
    maxOutputBytes: integer(raw, 'max_output_bytes', 'maxOutputBytes'),
    defaultRefreshS: integer(raw, 'default_refresh_s', 'defaultRefreshS'),
    maxVersions: integer(raw, 'max_versions', 'maxVersions'),
  };
}

function normalizeEntryConfig(raw: unknown): MirrorEntryConfig | null {
  if (!isRecord(raw)) return null;
  const id = str(raw, 'id', 'entry_id', 'entryId');
  const path = str(raw, 'path', 'page_path', 'pagePath');
  const sourceUrl = str(raw, 'source_url', 'sourceUrl', 'url');
  if (!id || !path || !/^[a-z0-9][a-z0-9_-]{0,39}$/.test(id) || !sourceUrl) return null;
  return {
    id,
    path,
    sourceUrl,
    sourceHost: mirrorSourceHost(sourceUrl),
    enabled: raw.enabled === undefined ? true : bool(raw, 'enabled'),
    refreshS: integer(raw, 'refresh_s', 'refreshS') ?? 0,
  };
}

/**
 * The bridge serialises per-entry state as a map keyed by entry id
 * (`state_object`/`MirrorState.entries`); older drafts used an array. Accept both.
 */
function stateEntryValues(raw: unknown): unknown[] {
  if (Array.isArray(raw)) return raw;
  if (!isRecord(raw)) return [];
  return Object.entries(raw).map(([id, value]) =>
    isRecord(value) ? { id, ...value } : value,
  );
}

function normalizeEntryState(raw: unknown): MirrorEntryState | null {
  if (!isRecord(raw)) return null;
  const id = str(raw, 'id', 'entry_id', 'entryId');
  const path = str(raw, 'path', 'page_path', 'pagePath');
  if (!id && !path) return null;
  return {
    id,
    path,
    lastCheckedMs: timestamp(raw, 'last_checked_ms', 'lastCheckedMs'),
    lastSuccessMs: timestamp(raw, 'last_success_ms', 'lastSuccessMs', 'fetched_at_ms', 'fetchedAtMs'),
    nextCheckMs: timestamp(raw, 'next_check_ms', 'nextCheckMs'),
    lastError: cleanError(raw),
    consecutiveFailures: integer(raw, 'consecutive_failures', 'consecutiveFailures', 'failures') ?? 0,
    sourceGone: bool(raw, 'source_gone', 'sourceGone'),
    stale: bool(raw, 'stale'),
    publishedVersion: integer(raw, 'published_version', 'publishedVersion', 'version'),
    sourceSha256: (() => {
      const value = str(raw, 'source_sha256', 'sourceSha256');
      return value && HEX64.test(value) ? value : null;
    })(),
    bytes: integer(raw, 'output_bytes', 'published_bytes', 'bytes', 'size'),
  };
}

function configRoot(raw: Record<string, unknown>): Record<string, unknown> {
  if (isRecord(raw.config)) return raw.config;
  if (isRecord(raw.mirror_config)) return raw.mirror_config;
  return raw;
}

function stateRoot(raw: Record<string, unknown>): Record<string, unknown> {
  if (isRecord(raw.state)) return raw.state;
  return raw;
}

function siteKeyFrom(...records: Record<string, unknown>[]): string | null {
  for (const record of records) {
    const value = str(record, 'mirror_site_key', 'mirrorSiteKey', 'site_key', 'siteKey');
    if (value && HEX64.test(value.toLowerCase())) return value.toLowerCase();
  }
  return null;
}

function mirrorIssue(raw: unknown): { code: string | null; message: string | null } | null {
  if (!isRecord(raw)) return null;
  const code = str(raw, 'code');
  const message = str(raw, 'message');
  if (!code && !message) return null;
  return {
    code,
    message: message ? message.replace(/[\u0000-\u001f\u007f]/g, ' ').slice(0, MIRROR_MAX_ERROR_CHARS) : null,
  };
}

/** Read one config entry list without treating unknown entries as valid config. */
export function normalizeMirrorEntries(raw: unknown): MirrorEntryConfig[] {
  if (!Array.isArray(raw)) return [];
  const entries: MirrorEntryConfig[] = [];
  const seen = new Set<string>();
  for (const value of raw) {
    const entry = normalizeEntryConfig(value);
    if (!entry || seen.has(entry.id)) continue;
    seen.add(entry.id);
    entries.push(entry);
  }
  return entries;
}

const EMPTY_STATE: MirrorEntryState = {
  id: null,
  path: null,
  lastCheckedMs: null,
  lastSuccessMs: null,
  nextCheckMs: null,
  lastError: null,
  consecutiveFailures: 0,
  sourceGone: false,
  stale: false,
  publishedVersion: null,
  sourceSha256: null,
  bytes: null,
};

/**
 * Join config entries with per-entry state. State matches by id first, then path; a
 * state row for an entry the config no longer lists is ignored rather than invented
 * as a configured mirror.
 */
export function joinMirrorEntries(
  configEntries: MirrorEntryConfig[],
  stateEntries: MirrorEntryState[],
): MirrorEntryStatus[] {
  const byId = new Map<string, MirrorEntryState>();
  const byPath = new Map<string, MirrorEntryState>();
  for (const entry of stateEntries) {
    if (entry.id) byId.set(entry.id, entry);
    if (entry.path) byPath.set(entry.path, entry);
  }
  return configEntries.map((entry) => {
    const state = byId.get(entry.id) ?? byPath.get(entry.path);
    return {
      ...entry,
      ...(state ?? EMPTY_STATE),
      id: entry.id,
      path: entry.path,
      sourceUrl: entry.sourceUrl,
      sourceHost: entry.sourceHost,
      enabled: entry.enabled,
      refreshS: entry.refreshS,
      hasState: Boolean(state),
    };
  });
}

/**
 * Parse `GET /api/pages/mirror` (and optionally `GET /api/pages/mirror/state`).
 *
 * A config response with no readable object is a hard error (`null`); optional state
 * failures are reported on the result instead of hiding an otherwise usable config.
 */
export function parseMirrorStatus(
  configRaw: unknown,
  stateRaw: unknown = null,
  stateError: string | null = null,
): MirrorStatus | null {
  if (!isRecord(configRaw)) return null;
  const config = configRoot(configRaw);
  const rawState = isRecord(stateRaw) ? stateRoot(stateRaw) : null;
  const embeddedState = isRecord(configRaw.state) ? configRaw.state : null;

  const configEntries = normalizeMirrorEntries(
    Array.isArray(config.entries) ? config.entries : configRaw.entries,
  );
  const stateValues = rawState
    ? stateEntryValues(rawState.entries)
    : embeddedState
      ? stateEntryValues(embeddedState.entries)
      : [];
  const stateEntries = stateValues
    .map(normalizeEntryState)
    .filter((entry): entry is MirrorEntryState => entry !== null);

  const summary = rawState ?? embeddedState ?? configRaw;
  const mirrorInfo = isRecord(configRaw.mirror) ? configRaw.mirror : null;
  const siteKey = siteKeyFrom(config, configRaw, summary, mirrorInfo ?? {});
  const entries = joinMirrorEntries(configEntries, stateEntries);
  const limitSource = config.limits ?? configRaw.limits;
  const configuredEnabled = bool(config, 'enabled');
  const enabled =
    typeof configRaw.enabled === 'boolean' ? configRaw.enabled : configuredEnabled;
  const address =
    (mirrorInfo && str(mirrorInfo, 'address')) ?? (siteKey ? `om://${siteKey}` : null);

  return {
    enabled,
    configuredEnabled,
    operator: str(config, 'operator') ?? str(configRaw, 'operator') ?? 'this bridge',
    contact: str(config, 'contact'),
    allowHosts: Array.isArray(config.allow_hosts)
      ? config.allow_hosts.filter((host): host is string => typeof host === 'string')
      : [],
    siteKey,
    address,
    sanitizer: mirrorInfo ? str(mirrorInfo, 'sanitizer') : null,
    keyError: mirrorIssue(mirrorInfo?.key_error),
    loadError: mirrorIssue(mirrorInfo?.load_error),
    versionCounter: integer(summary, 'version_counter', 'versionCounter'),
    entries,
    limits: normalizeLimits(limitSource),
    lastCheckedMs: timestamp(summary, 'last_checked_ms', 'lastCheckedMs'),
    lastSuccessMs: timestamp(summary, 'last_success_ms', 'lastSuccessMs'),
    lastError: cleanError(summary),
    stateAvailable: Boolean(rawState) || Boolean(embeddedState),
    stateError,
  };
}

/* ------------------------------------------------------------------ */
/* Health labels (shared by the status card and its tests)            */
/* ------------------------------------------------------------------ */

export type MirrorEntryHealth =
  | 'disabled'
  | 'never-checked'
  | 'ok'
  | 'stale'
  | 'source-gone'
  | 'error'
  | 'state-unavailable';

export function mirrorEntryHealth(entry: MirrorEntryStatus): MirrorEntryHealth {
  if (!entry.enabled) return 'disabled';
  if (!entry.hasState) return 'state-unavailable';
  if (entry.sourceGone) return 'source-gone';
  if (entry.stale) return 'stale';
  if (entry.lastError) return 'error';
  if (entry.lastSuccessMs) return 'ok';
  return 'never-checked';
}

export function mirrorEntryHealthLabel(entry: MirrorEntryStatus): string {
  switch (mirrorEntryHealth(entry)) {
    case 'disabled':
      return 'disabled';
    case 'state-unavailable':
      return 'state unavailable';
    case 'source-gone':
      return 'source gone';
    case 'stale':
      return 'source unavailable';
    case 'error':
      return 'last refresh failed';
    case 'ok':
      return entry.lastSuccessMs ? 'checked' : 'ready';
    case 'never-checked':
      return 'not checked yet';
  }
}


/**
 * Build a page-mirror provenance view from the bridge's live mirror registry.
 *
 * This is a fallback only when the bridge build does not expose the signed `mirror` map on
 * site detail. It requires the live mirror site key to match the page's site key, so an
 * authored site at another key is never labelled mirrored.
 */
export function mirrorProvenanceFromStatus(
  status: MirrorStatus,
  siteKey: string,
  pagePath?: string | null,
): PageMirrorProvenance | null {
  if (!status.siteKey || status.siteKey !== siteKey) return null;
  if (status.entries.length === 0) return null;
  if (pagePath && !status.entries.some((entry) => entry.path === pagePath)) return null;
  return {
    operator: status.operator,
    sanitizer: status.sanitizer ?? 'omp-mirror-html/1',
    pages: status.entries.map((entry) => ({
      path: entry.path,
      sourceUrl: entry.sourceUrl,
      sourceHost: entry.sourceHost,
    })),
  };
}

/**
 * Reconcile signed provenance with the live local registry. If both exist and disagree,
 * claim neither (`mirror: null`, `mismatch: true`) and let the UI say provenance could not
 * be verified (pages-mirroring.md §9.1).
 */
export function reconcileMirrorProvenance(
  signed: PageMirrorProvenance | null | undefined,
  registry: PageMirrorProvenance | null,
): { mirror: PageMirrorProvenance | null; mismatch: boolean } {
  if (!signed) return { mirror: registry, mismatch: false };
  if (!registry) return { mirror: signed, mismatch: false };
  const mismatch =
    signed.operator !== registry.operator ||
    signed.pages.length !== registry.pages.length ||
    signed.pages.some(
      (page) => registry.pages.find((entry) => entry.path === page.path)?.sourceUrl !== page.sourceUrl,
    );
  return mismatch ? { mirror: null, mismatch: true } : { mirror: signed, mismatch: false };
}

/* ------------------------------------------------------------------ */
/* REST client                                                        */
/* ------------------------------------------------------------------ */

export interface MirrorClientOptions {
  baseUrl: string;
  token?: string | null;
  fetchImpl?: typeof fetch;
  timeoutMs?: number;
}

export class MirrorApiError extends Error {
  readonly status: number;
  readonly code: string | null;
  readonly retryAfterMs: number | null;

  constructor(message: string, status = 0, code: string | null = null, retryAfterMs: number | null = null) {
    super(message);
    this.name = 'MirrorApiError';
    this.status = status;
    this.code = code;
    this.retryAfterMs = retryAfterMs;
  }
}

function joinUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, '')}/${path.replace(/^\//, '')}`;
}

function jsonRecord(value: unknown): Record<string, unknown> {
  return isRecord(value) ? value : {};
}

function errorFromResponse(status: number, payload: unknown): MirrorApiError {
  const record = jsonRecord(payload);
  const code = str(record, 'code', 'error');
  const message = str(record, 'message', 'detail') ?? `The bridge answered HTTP ${status}.`;
  const retryAfter = num(record, 'retry_after_ms', 'retryAfterMs');
  return new MirrorApiError(message, status, code, retryAfter);
}

export class MirrorRestClient {
  private readonly baseUrl: string;
  private readonly token: string | null;
  private readonly fetchImpl: typeof fetch;
  private readonly timeoutMs: number;

  constructor(options: MirrorClientOptions) {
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
      const text = await response.text();
      let payload: unknown = null;
      try {
        payload = text ? (JSON.parse(text) as unknown) : null;
      } catch {
        payload = null;
      }
      if (!response.ok) throw errorFromResponse(response.status, payload);
      return payload;
    } catch (cause) {
      if (cause instanceof MirrorApiError) throw cause;
      const name = (cause as { name?: string } | null)?.name;
      if (name === 'AbortError') {
        throw new MirrorApiError('The bridge did not answer in time. Check that it is running, then retry.', 0, 'timeout');
      }
      throw new MirrorApiError(cause instanceof Error ? cause.message : 'Could not reach the bridge.', 0, 'network');
    } finally {
      clearTimeout(timer);
    }
  }

  /**
   * Load config and state. The state endpoint is best-effort: when it fails the card
   * still shows the operator's config and an explicit "state unavailable" line.
   */
  async getStatus(): Promise<MirrorStatus> {
    const config = await this.request('/api/pages/mirror');
    let state: unknown = null;
    let stateError: string | null = null;
    try {
      state = await this.request('/api/pages/mirror/state');
    } catch (cause) {
      stateError = failureFromMirrorError(cause, 'state').message;
    }
    const status = parseMirrorStatus(config, state, stateError);
    if (!status) {
      throw new MirrorApiError('The bridge returned an unreadable mirror config.', 502, 'invalid_response');
    }
    return status;
  }

  /** Refresh one entry, or every due entry when `entry` is omitted. */
  async refresh(entry?: string): Promise<unknown> {
    return this.request('/api/pages/mirror/refresh', {
      method: 'POST',
      body: JSON.stringify(entry ? { confirm: true, entry } : { confirm: true }),
    });
  }
}

/** Plain-language failure for a mirror request; every state offers a next action. */
export function failureFromMirrorError(error: unknown, action: 'load' | 'state' | 'refresh' = 'load'): PageFailure {
  const status = error instanceof MirrorApiError ? error.status : 0;
  const code = error instanceof MirrorApiError ? (error.code ?? '').toLowerCase() : '';
  const detail = error instanceof Error ? error.message : undefined;
  const retryAfterMs = error instanceof MirrorApiError ? error.retryAfterMs : null;

  if (status === 401 || status === 403 || code.includes('unauthor') || code.includes('forbidden')) {
    return {
      kind: 'unauthorized',
      title: 'The bridge wants its token',
      message: 'This bridge rejected the mirror request. Add its API token in Settings, then retry.',
      helpTopic: 'security',
      detail,
      retryable: true,
    };
  }
  if (status === 404 || status === 405 || code.includes('not_implemented') || code.includes('unsupported')) {
    return {
      kind: 'unsupported',
      title: 'This bridge has no mirror state yet',
      message:
        'The bridge answered, but it has no mirroring API. Update the bridge to a version with OpenWeb mirroring; no mirror was enabled or refreshed.',
      helpTopic: 'install',
      detail,
      retryable: false,
    };
  }
  if (status === 400 || status === 422) {
    return {
      kind: 'invalid-address',
      title: 'The mirror request was rejected',
      message:
        'The bridge refused this mirror configuration or refresh. Check the entry id, source URL and allowlist; nothing was changed.',
      helpTopic: 'pages',
      detail,
      retryable: false,
    };
  }
  if (status === 409) {
    return {
      kind: 'unknown',
      title: 'The mirror changed while you were looking',
      message:
        'Another action changed the mirror configuration or its state. Reload the card and retry; nothing was overwritten.',
      helpTopic: 'pages',
      detail,
      retryable: true,
    };
  }
  if (status === 413) {
    return {
      kind: 'unknown',
      title: 'This mirror is over its size limit',
      message:
        'The source or output is larger than the configured mirror limit, so the bridge kept the previous version. Reduce the page size or raise the configured limit.',
      helpTopic: 'pages',
      detail,
      retryable: false,
    };
  }
  if (status === 429) {
    const wait = retryAfterMs && retryAfterMs > 0 ? ` Try again in ${Math.ceil(retryAfterMs / 1000)} s.` : '';
    return {
      kind: 'offline',
      title: 'Too many manual refreshes',
      message: `The bridge limits manual refreshes to protect the source (one per entry per minute, ten per hour).${wait} Scheduled refreshes continue on their own.`,
      helpTopic: 'pages',
      detail,
      retryable: true,
    };
  }
  if (status === 503) {
    return {
      kind: 'offline',
      title: 'The bridge engine is not running',
      message:
        'The bridge API answered, but its mirror worker is unavailable. Start the full bridge (not API-only) and retry; nothing was fetched.',
      helpTopic: 'troubleshooting',
      detail,
      retryable: true,
    };
  }
  if (status === 0 || code.includes('network') || code.includes('timeout')) {
    return {
      kind: 'offline',
      title: 'The bridge is not reachable',
      message:
        'The mirror status could not be read. Saved pages still open; reconnect the bridge, then retry. No fetch is started by retrying.',
      helpTopic: 'troubleshooting',
      detail,
      retryable: true,
    };
  }
  return {
    kind: 'unknown',
    title: action === 'refresh' ? 'The mirror refresh did not finish' : 'The mirror status could not be read',
    message: 'The bridge returned an answer this app did not understand. Retry, or check the bridge log; no page text was logged.',
    helpTopic: 'troubleshooting',
    detail,
    retryable: true,
  };
}

/** Dialog copy for a manual refresh; exported so the confirmation wording is testable. */
export function mirrorRefreshConfirmation(entry: MirrorEntryStatus | null, all: boolean): {
  title: string;
  description: string;
  confirmLabel: string;
  body: string;
} {
  if (all) {
    return {
      title: 'Refresh every due mirror entry?',
      description: 'The bridge will fetch only entries whose schedule is due, one at a time.',
      confirmLabel: 'Refresh due entries',
      body: 'The bridge makes HTTPS requests to the configured sources. That reveals the bridge IP to those sources. Radio airtime is not used for the fetch itself; readers may later fetch changed pages. Rate limits still apply and nothing is fetched if the entry is disabled or not due.',
    };
  }
  const host = entry?.sourceHost ?? 'the configured source';
  return {
    title: 'Refresh this mirrored copy?',
    description: `The bridge will check ${host} once, within the source and rate limits.`,
    confirmLabel: 'Refresh copy',
    body: 'The source sees the bridge’s IP. If the page is unchanged the bridge keeps the current version; if it changed, it sanitizes and signs a new version. A saved page on this device stays readable either way.',
  };
}
