import { describe, expect, it } from 'vitest';
import {
  MirrorApiError,
  MirrorRestClient,
  failureFromMirrorError,
  joinMirrorEntries,
  mirrorEntryHealth,
  mirrorEntryHealthLabel,
  mirrorProvenanceFromStatus,
  mirrorRefreshConfirmation,
  mirrorSourceHost,
  reconcileMirrorProvenance,
  parseMirrorStatus,
} from '../mirror';

const BASE = 'http://127.0.0.1:8787';
const TOKEN = 'test-token-not-a-secret';
const SITE = '9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220';

function fakeFetch(handler: (url: string, init?: RequestInit) => Response | Promise<Response>) {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const impl = (async (input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(input), init });
    return handler(String(input), init);
  }) as typeof fetch;
  return { calls, impl };
}

function json(payload: unknown, status = 200): Response {
  return new Response(JSON.stringify(payload), { status, headers: { 'Content-Type': 'application/json' } });
}

const CONFIG = {
  enabled: true,
  operator: 'oslo-backbone',
  contact: '',
  allow_hosts: ['example.org'],
  entries: [
    {
      id: 'trail-notes',
      path: 'index',
      source_url: 'https://example.org/trails/notes',
      enabled: true,
      refresh_s: 86_400,
    },
  ],
  limits: { max_pages: 4, max_output_bytes: 4_096, default_refresh_s: 86_400, max_versions: 2 },
};

const STATE = {
  mirror_site_key: SITE,
  version_counter: 3,
  entries: [
    {
      id: 'trail-notes',
      path: 'index',
      last_checked_ms: 1_767_225_900_000,
      last_success_ms: 1_767_225_800_000,
      next_check_ms: 1_767_312_300_000,
      last_error: null,
      consecutive_failures: 0,
      source_gone: false,
      stale: false,
      published_version: 3,
      bytes: 2_140,
    },
  ],
};

describe('mirror config/state parsing', () => {
  it('joins config and per-entry state without inventing a source', () => {
    const status = parseMirrorStatus({ config: CONFIG }, STATE);
    expect(status).not.toBeNull();
    expect(status).toMatchObject({
      enabled: true,
      operator: 'oslo-backbone',
      siteKey: SITE,
      versionCounter: 3,
      stateAvailable: true,
      stateError: null,
    });
    expect(status!.entries).toHaveLength(1);
    expect(status!.entries[0]).toMatchObject({
      id: 'trail-notes',
      path: 'index',
      sourceUrl: 'https://example.org/trails/notes',
      sourceHost: 'example.org',
      enabled: true,
      refreshS: 86_400,
      hasState: true,
      lastSuccessMs: 1_767_225_800_000,
      publishedVersion: 3,
      bytes: 2_140,
    });
    expect(status!.allowHosts).toEqual(['example.org']);
  });


  it('reads the bridge state_object shape: config top level + nested state with an id map', () => {
    const status = parseMirrorStatus({
      ...CONFIG,
      state: {
        state_version: 1,
        mirror_site_key: SITE,
        version_counter: 3,
        entries: {
          'trail-notes': {
            id: 'trail-notes',
            path: 'index',
            source_url: 'https://example.org/trails/notes',
            last_checked_ms: 1_767_225_900_000,
            last_success_ms: 1_767_225_800_000,
            consecutive_failures: 0,
            source_gone: false,
            stale: false,
            published_version: 3,
            output_bytes: 2_140,
          },
        },
      },
    });
    expect(status).toMatchObject({ enabled: true, siteKey: SITE, versionCounter: 3, stateAvailable: true });
    expect(status!.entries[0]).toMatchObject({
      id: 'trail-notes',
      hasState: true,
      publishedVersion: 3,
      bytes: 2_140,
      lastSuccessMs: 1_767_225_800_000,
    });
  });


  it('reads the bridge config_payload shape: config wrapper, effective alias and key errors', () => {
    const status = parseMirrorStatus(
      {
        enabled: false,
        mirror_site_key: null,
        version_counter: 0,
        operator: 'bridge',
        config: { ...CONFIG, enabled: true, operator: 'bridge' },
        mirror: {
          site_key: null,
          address: null,
          key_error: { code: 'operator_key_required', message: 'configure an operator key file first' },
          load_error: null,
        },
        summary: { entries: 1, enabled_entries: 1, stale_entries: 0 },
      },
      STATE,
    );
    expect(status).toMatchObject({
      enabled: false,
      configuredEnabled: true,
      operator: 'bridge',
      siteKey: SITE,
      address: `om://${SITE}`,
      keyError: { code: 'operator_key_required', message: 'configure an operator key file first' },
      loadError: null,
      versionCounter: 3,
    });
    expect(status!.entries[0]).toMatchObject({ hasState: true, sourceHost: 'example.org' });
  });

  it('keeps a usable config when the state endpoint fails', () => {
    const status = parseMirrorStatus(CONFIG, null, 'state unavailable');
    expect(status).toMatchObject({ enabled: true, stateAvailable: false, stateError: 'state unavailable' });
    expect(status!.entries[0]).toMatchObject({ hasState: false, sourceHost: 'example.org' });
  });

  it('shows the off-by-default config with no entries and no state', () => {
    const status = parseMirrorStatus({
      version: 1,
      enabled: false,
      operator: 'bridge',
      contact: '',
      allow_hosts: [],
      entries: [],
    });
    expect(status).toMatchObject({ enabled: false, entries: [], siteKey: null, stateAvailable: false });
  });

  it('drops state rows the config does not list and malformed config entries', () => {
    const status = parseMirrorStatus(
      {
        ...CONFIG,
        entries: [
          { id: 'bad id', path: 'index', source_url: 'https://example.org', enabled: true },
          CONFIG.entries[0],
        ],
      },
      {
        entries: [
          STATE.entries[0],
          { id: 'removed', path: 'gone', last_success_ms: 1_767_000_000_000 },
        ],
      },
    );
    expect(status!.entries.map((entry) => entry.id)).toEqual(['trail-notes']);
  });


  it('builds a registry fallback only for the matching mirror site and page', () => {
    const status = parseMirrorStatus({ config: CONFIG }, STATE)!;
    const registry = mirrorProvenanceFromStatus(status, SITE, 'index');
    expect(registry).toMatchObject({
      operator: 'oslo-backbone',
      sanitizer: 'omp-mirror-html/1',
      pages: [{ path: 'index', sourceHost: 'example.org', sourceUrl: 'https://example.org/trails/notes' }],
    });
    expect(mirrorProvenanceFromStatus(status, SITE, 'about')).toBeNull();
    expect(mirrorProvenanceFromStatus(status, 'f'.repeat(64), 'index')).toBeNull();
  });

  it('claims neither source when the signed map and local registry disagree', () => {
    const signed = {
      operator: 'oslo-backbone',
      sanitizer: 'omp-mirror-html/1',
      pages: [{ path: 'index', sourceUrl: 'https://example.org/old', sourceHost: 'example.org' }],
    };
    const registry = {
      operator: 'oslo-backbone',
      sanitizer: 'omp-mirror-html/1',
      pages: [{ path: 'index', sourceUrl: 'https://example.org/new', sourceHost: 'example.org' }],
    };
    expect(reconcileMirrorProvenance(signed, registry)).toEqual({ mirror: null, mismatch: true });
    expect(reconcileMirrorProvenance(signed, signed)).toEqual({ mirror: signed, mismatch: false });
    expect(reconcileMirrorProvenance(null, registry)).toEqual({ mirror: registry, mismatch: false });
    expect(reconcileMirrorProvenance(signed, null)).toEqual({ mirror: signed, mismatch: false });
  });

  it('labels every entry health state explicitly', () => {
    const status = parseMirrorStatus(CONFIG, STATE)!;
    const entry = status.entries[0]!;
    expect(mirrorEntryHealth(entry)).toBe('ok');
    expect(mirrorEntryHealthLabel(entry)).toBe('checked');
    expect(mirrorEntryHealth({ ...entry, enabled: false })).toBe('disabled');
    expect(mirrorEntryHealth({ ...entry, hasState: false })).toBe('state-unavailable');
    expect(mirrorEntryHealth({ ...entry, sourceGone: true })).toBe('source-gone');
    expect(mirrorEntryHealth({ ...entry, stale: true })).toBe('stale');
    expect(mirrorEntryHealth({ ...entry, lastError: 'timeout', lastSuccessMs: null })).toBe('error');
    expect(mirrorEntryHealth({ ...entry, hasState: true, lastSuccessMs: null, lastCheckedMs: null })).toBe('never-checked');
  });

  it('derives a display host and rejects non-HTTPS sources', () => {
    expect(mirrorSourceHost('https://example.org/path')).toBe('example.org');
    expect(mirrorSourceHost('http://example.org/path')).toBeNull();
    expect(mirrorSourceHost('not a url')).toBeNull();
    expect(mirrorSourceHost(null)).toBeNull();
  });

  it('returns null for an unreadable config response', () => {
    expect(parseMirrorStatus(null)).toBeNull();
    expect(parseMirrorStatus('nope')).toBeNull();
  });

  it('joins by id first and path second', () => {
    const entries = joinMirrorEntries(
      [{ id: 'a', path: 'index', sourceUrl: 'https://example.org', sourceHost: 'example.org', enabled: true, refreshS: 86_400 }],
      [
        {
          id: 'a',
          path: 'other',
          lastCheckedMs: 1,
          lastSuccessMs: null,
          nextCheckMs: null,
          lastError: null,
          consecutiveFailures: 0,
          sourceGone: false,
          stale: false,
          publishedVersion: null,
          sourceSha256: null,
          bytes: null,
        },
      ],
    );
    expect(entries[0]).toMatchObject({ id: 'a', path: 'index', hasState: true, lastCheckedMs: 1 });
  });
});

describe('mirror REST client', () => {
  it('GETs the config and state with the bearer token and web attribution header', async () => {
    const { calls, impl } = fakeFetch((url) =>
      url.endsWith('/state') ? json(STATE) : json(CONFIG),
    );
    const status = await new MirrorRestClient({ baseUrl: BASE, token: TOKEN, fetchImpl: impl }).getStatus();
    expect(status.entries[0]).toMatchObject({ id: 'trail-notes', hasState: true });
    expect(calls.map((call) => call.url)).toEqual([
      `${BASE}/api/pages/mirror`,
      `${BASE}/api/pages/mirror/state`,
    ]);
    const headers = calls[0]!.init?.headers as Record<string, string>;
    expect(headers.Authorization).toBe(`Bearer ${TOKEN}`);
    expect(headers['X-OpenMesh-Client']).toBe('web');
  });

  it('keeps the config when the state route fails', async () => {
    const { impl } = fakeFetch((url) =>
      url.endsWith('/state') ? json({ code: 'unavailable', message: 'engine not running' }, 503) : json(CONFIG),
    );
    const status = await new MirrorRestClient({ baseUrl: BASE, fetchImpl: impl }).getStatus();
    expect(status.enabled).toBe(true);
    expect(status.stateAvailable).toBe(false);
    expect(status.stateError).toContain('mirror worker');
  });

  it('sends a confirmed refresh for one entry, or all entries', async () => {
    const { calls, impl } = fakeFetch(() => json({ ok: true, queued: true }));
    const client = new MirrorRestClient({ baseUrl: BASE, fetchImpl: impl });
    await client.refresh('trail-notes');
    await client.refresh();
    expect(calls.map((call) => call.url)).toEqual([
      `${BASE}/api/pages/mirror/refresh`,
      `${BASE}/api/pages/mirror/refresh`,
    ]);
    expect(JSON.parse(String(calls[0]!.init?.body))).toEqual({ confirm: true, entry: 'trail-notes' });
    expect(JSON.parse(String(calls[1]!.init?.body))).toEqual({ confirm: true });
  });

  it('maps 429 with the bridge retry hint and keeps tokens out of errors', async () => {
    const { impl } = fakeFetch(() =>
      json({ code: 'rate_limited', message: 'too many refreshes', retry_after_ms: 12_000 }, 429),
    );
    const error = await new MirrorRestClient({ baseUrl: BASE, token: TOKEN, fetchImpl: impl })
      .refresh('trail-notes')
      .catch((cause: unknown) => cause);
    expect(error).toBeInstanceOf(MirrorApiError);
    const failure = failureFromMirrorError(error, 'refresh');
    expect(failure.message).toContain('12 s');
    expect(failure.message).not.toContain(TOKEN);
  });

  it('maps stable HTTP and network failures to actionable copy', () => {
    for (const [status, needle] of [
      [401, 'token'],
      [400, 'refused'],
      [409, 'Reload'],
      [413, 'mirror limit'],
      [503, 'worker'],
      [0, 'Saved pages still open'],
    ] as const) {
      const failure = failureFromMirrorError(new MirrorApiError('bridge said no', status), 'load');
      expect(failure.title.length).toBeGreaterThan(5);
      expect(failure.message).toContain(needle);
      expect(failure.helpTopic.length).toBeGreaterThan(2);
    }
    const unsupported = failureFromMirrorError(new MirrorApiError('missing', 404), 'load');
    expect(unsupported.kind).toBe('unsupported');
    expect(unsupported.retryable).toBe(false);
  });

  it('writes refresh confirmation copy that names the source host and the network effect', () => {
    const entry = parseMirrorStatus(CONFIG, STATE)!.entries[0]!;
    const one = mirrorRefreshConfirmation(entry, false);
    expect(one.description).toContain('example.org');
    expect(one.body).toContain('bridge’s IP');
    expect(one.confirmLabel).toBe('Refresh copy');
    const all = mirrorRefreshConfirmation(null, true);
    expect(all.confirmLabel).toBe('Refresh due entries');
    expect(all.body).toContain('Rate limits');
  });
});
