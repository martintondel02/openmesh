import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useAppStore } from '../app';
import { DEMO_SITE_INDEX, DEMO_SITE_KEY, demoCatalogHints, demoFixtureSiteDetail } from '../../lib/pages/demo';
import { catalogHintView, visibleCatalogHints } from '../../lib/pages/catalog';

function resetPagesState(): void {
  useAppStore.setState({
    mode: 'demo',
    connection: 'demo',
    screen: 'pages',
    pagesSites: null,
    pagesSitesLoading: false,
    pagesSitesFailure: null,
    pagesSitesCacheOnly: false,
    pagesActiveSite: null,
    pagesActivePage: null,
    pagesActiveDocument: null,
    pagesActiveProvenance: null,
    pagesActiveAddress: null,
    pagesPageLoading: false,
    pagesPageFailure: null,
    pagesFetch: null,
    pagesFetchTarget: null,
    pagesConfirmAddress: null,
    pagesUpdates: {},
    pagesBridgeCache: null,
    pagesBridgeCacheFailure: null,
    pagesFocusAddress: false,
    pagesCatalog: null,
    pagesCatalogUpdatedMs: null,
    pagesCatalogLoading: false,
    pagesCatalogFailure: null,
    pagesCatalogClearing: false,
    pagesCatalogHidden: [],
    pagesCatalogBlocked: [],
    toasts: [],
  });
  useAppStore.getState().clearPagesCache();
}

function liveFetch(handler?: (url: string, init?: RequestInit) => Response | Promise<Response>) {
  const calls: string[] = [];
  const impl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push(url);
    if (handler) return handler(url, init);
    return new Response(JSON.stringify({ updated_ms: 1_767_500_000_000, entries: [] }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  });
  vi.stubGlobal('fetch', impl);
  return { calls, impl };
}

describe('demo-mode pages flow through the store', () => {
  beforeEach(() => {
    resetPagesState();
  });

  it('opens the bundled golden-fixture example and shows honest provenance', async () => {
    await useAppStore.getState().openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX);
    const state = useAppStore.getState();
    expect(state.screen).toBe('pages');
    expect(state.pagesPageLoading).toBe(false);
    expect(state.pagesPageFailure).toBeNull();
    expect(state.pagesActiveAddress).toBe(`om://${DEMO_SITE_KEY}/${DEMO_SITE_INDEX}`);
    expect(state.pagesActiveDocument?.blocks[0]).toMatchObject({ type: 'heading', text: 'Trail notes' });
    expect(state.pagesActiveProvenance).toMatchObject({
      site: DEMO_SITE_KEY,
      demo: true,
      verified: false,
      source: 'demo',
      blockHashChecked: true,
    });
    expect(state.pagesActiveSite?.pages).toHaveLength(5);
    expect(state.pagesCache.entries).toBe(1);
  });

  it('lists the demo site in the catalog and keeps it after a cached reopen', async () => {
    await useAppStore.getState().loadPagesSites();
    let state = useAppStore.getState();
    expect(state.pagesSites).toHaveLength(1);
    expect(state.pagesSites?.[0]).toMatchObject({ site: DEMO_SITE_KEY, demo: true, pageCount: 5 });
    expect(state.pagesSitesFailure).toBeNull();

    await useAppStore.getState().openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX);
    await useAppStore.getState().openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX);
    state = useAppStore.getState();
    expect(state.pagesActiveProvenance?.fromCache).toBe(true);
  });

  it('shows an address error for a web URL and keeps the page area usable', async () => {
    await useAppStore.getState().openPageAddress('https://example.com/about');
    const state = useAppStore.getState();
    expect(state.pagesPageLoading).toBe(false);
    expect(state.pagesPageFailure?.kind).toBe('invalid-address');
    expect(state.pagesPageFailure?.title).toContain('mesh address bar');
    expect(state.pagesActiveDocument).toBeNull();
    expect(state.pagesActiveAddress).toBe('https://example.com/about');
  });

  it('clears the local cache and the open page from the manual clear action', async () => {
    await useAppStore.getState().openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX);
    expect(useAppStore.getState().pagesCache.entries).toBe(1);
    useAppStore.getState().clearPagesCache();
    const state = useAppStore.getState();
    expect(state.pagesCache.entries).toBe(0);
    expect(state.pagesActiveDocument).toBeNull();
    expect(state.pagesActiveAddress).toBeNull();
    expect(state.toasts.some((toast) => toast.title === 'Saved pages cleared')).toBe(true);
  });

  it('marks saved pages stale from a page_site event without replacing the open document', async () => {
    await useAppStore.getState().loadPagesSites();
    await useAppStore.getState().openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX);
    const detail = demoFixtureSiteDetail();
    const changedBlock = 'f'.repeat(64);
    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_site',
      data: {
        site: DEMO_SITE_KEY,
        version: 8,
        index: detail.index,
        updated_ms: detail.updatedMs,
        body_hash: 'e'.repeat(64),
        pages: detail.pages.map((page) =>
          page.path === DEMO_SITE_INDEX ? { ...page, block: changedBlock, size: 291 } : page,
        ),
        assets: [],
        private: false,
        demo: true,
      },
    });
    const state = useAppStore.getState();
    expect(state.pagesUpdates[DEMO_SITE_KEY]).toMatchObject({
      status: 'update-available',
      cachedVersion: 7,
      availableVersion: 8,
      changedPaths: [DEMO_SITE_INDEX],
    });
    expect(state.pagesActiveDocument?.blocks[0]).toMatchObject({ type: 'heading', text: 'Trail notes' });
    expect(state.pagesActiveProvenance).toMatchObject({
      version: 7,
      stale: true,
      availableVersion: 8,
    });
    expect(state.pagesSites?.[0]?.version).toBe(8);
    expect(state.pagesCache.siteVersions[0]).toMatchObject({
      site: DEMO_SITE_KEY,
      version: 8,
      stalePages: 1,
      updateAvailable: true,
    });
  });

  it('updates bridge cache stats from a page_cache event', () => {
    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_cache',
      data: {
        bytes: 1_794,
        manifest_bytes: 567,
        sites: 1,
        blocks: 5,
        max_bytes: 67_108_864,
        cache_private: false,
        evictions: 2,
        session_private: { sites: 1, blocks: 2, bytes: 700 },
      },
    });
    expect(useAppStore.getState().pagesBridgeCache).toMatchObject({
      bytes: 1_794,
      sites: 1,
      blocks: 5,
      quotaBytes: 67_108_864,
      evictions: 2,
      privatePages: 2,
    });
  });
});

describe('v0.9 Public Mesh catalog through the store', () => {
  beforeEach(() => {
    resetPagesState();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('loads the deterministic demo catalog offline with one openable example and two EXAMPLE rows', async () => {
    await useAppStore.getState().loadPagesCatalog();
    const state = useAppStore.getState();
    expect(state.pagesCatalogFailure).toBeNull();
    expect(state.pagesCatalog).toHaveLength(3);
    expect(state.pagesCatalog?.[0]).toMatchObject({
      site: DEMO_SITE_KEY,
      title: 'Trail notes',
      version: 7,
      pages: 5,
      bytes: 1_794,
      demo: true,
      exampleOnly: false,
      source: 'example',
    });
    expect(state.pagesCatalog?.slice(1).every((hint) => hint.exampleOnly === true)).toBe(true);
    expect(state.pagesCatalog?.slice(1).every((hint) => hint.demo === false)).toBe(true);
    expect(state.pagesCatalog?.[0]?.description).toContain('Bundled example');
  });

  it('hides and blocks entries locally, filters them out, and can restore them', async () => {
    await useAppStore.getState().loadPagesCatalog();
    const state = useAppStore.getState();
    const other = state.pagesCatalog?.[1]?.site ?? '';
    expect(state.pagesCatalog).toHaveLength(3);

    useAppStore.getState().hideCatalogHint(DEMO_SITE_KEY);
    useAppStore.getState().blockCatalogHint(other);
    let after = useAppStore.getState();
    expect(after.pagesCatalogHidden).toEqual([DEMO_SITE_KEY]);
    expect(after.pagesCatalogBlocked).toEqual([other]);
    expect(visibleCatalogHints(after.pagesCatalog ?? [], { hidden: after.pagesCatalogHidden, blocked: after.pagesCatalogBlocked })).toHaveLength(1);

    useAppStore.getState().unhideAllCatalogHints();
    useAppStore.getState().unblockCatalogHint(other);
    after = useAppStore.getState();
    expect(after.pagesCatalogHidden).toEqual([]);
    expect(after.pagesCatalogBlocked).toEqual([]);
    expect(visibleCatalogHints(after.pagesCatalog ?? [], { hidden: [], blocked: [] })).toHaveLength(3);
  });

  it('applies page_catalog events defensively without downgrading a tracked hint', () => {
    const entry = {
      site_key: 'd'.repeat(64),
      version: 4,
      title: 'Harbour notices',
      pages: 2,
      bytes: 611,
      updated_ms: 1_767_500_000_000,
      source: 'announce',
      first_seen_ms: 1_767_500_000_000,
      last_seen_ms: 1_767_500_100_000,
      fresh: true,
    };
    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_catalog',
      data: { id: 'e'.repeat(64), received_ms: 1_767_500_200_000, entries: [entry] },
    });
    let state = useAppStore.getState();
    expect(state.pagesCatalog).toHaveLength(1);
    expect(state.pagesCatalog?.[0]).toMatchObject({ site: entry.site_key, version: 4, title: 'Harbour notices' });
    expect(state.pagesCatalogUpdatedMs).toBe(1_767_500_200_000);
    expect(state.pagesCatalogFailure).toBeNull();

    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_catalog',
      data: {
        id: 'f'.repeat(64),
        received_ms: 1_767_500_300_000,
        entries: [{ ...entry, version: 3, title: 'Older replay' }],
      },
    });
    state = useAppStore.getState();
    expect(state.pagesCatalog?.[0]?.version).toBe(4);
    expect(state.pagesCatalog?.[0]?.title).toBe('Harbour notices');

    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_catalog',
      data: {
        id: 'a'.repeat(64),
        received_ms: 1_767_500_400_000,
        entries: [{ ...entry, version: 5, title: 'Harbour notices v5' }],
      },
    });
    state = useAppStore.getState();
    expect(state.pagesCatalog?.[0]).toMatchObject({ version: 5, title: 'Harbour notices v5' });
    expect(state.pagesCatalogUpdatedMs).toBe(1_767_500_400_000);

    useAppStore.getState().handleEvent({ v: 1, type: 'page_catalog', data: { entries: 'nope' } });
    expect(useAppStore.getState().pagesCatalog?.[0]?.version).toBe(5);
  });

  it('lets verified/opened site values supersede the hint after an explicit open', async () => {
    await useAppStore.getState().loadPagesCatalog();
    const hint = useAppStore.getState().pagesCatalog?.find((entry) => entry.site === DEMO_SITE_KEY);
    expect(hint).toBeDefined();
    expect(catalogHintView(hint!, useAppStore.getState().pagesSites, Date.now()).superseded).toBe(false);

    await useAppStore.getState().openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX);
    const state = useAppStore.getState();
    const view = catalogHintView(hint!, state.pagesSites, Date.now());
    expect(view.superseded).toBe(true);
    expect(view.demo).toBe(true);
    expect(view.version).toBe(7);
    expect(view.pages).toBe(5);
    expect(view.bytes).toBe(1_794);
  });

  it('reports a no-bridge state without calling fetch', async () => {
    const { calls } = liveFetch();
    useAppStore.setState({
      mode: 'live',
      connection: 'offline',
      pagesCatalog: null,
      pagesCatalogFailure: null,
    });
    await useAppStore.getState().loadPagesCatalog();
    const state = useAppStore.getState();
    expect(calls).toEqual([]);
    expect(state.pagesCatalog).toBeNull();
    expect(state.pagesCatalogFailure?.kind).toBe('offline');
    expect(state.pagesCatalogFailure?.retryable).toBe(true);
  });

  it('refreshes the demo catalog with the fresh filter and keeps the state usable', async () => {
    await useAppStore.getState().loadPagesCatalog({ fresh: true });
    const state = useAppStore.getState();
    expect(state.pagesCatalogFailure).toBeNull();
    expect(state.pagesCatalog).toHaveLength(2);
    expect(state.pagesCatalog?.every((hint) => hint.fresh !== false)).toBe(true);
  });

  it('loads only the catalog route on refresh, never a site/page/block route', async () => {
    const { calls, impl } = liveFetch();
    useAppStore.setState({
      mode: 'live',
      connection: 'connected',
      settings: { bridgeUrl: 'http://127.0.0.1:8787', token: '', demoForced: false },
      pagesCatalog: null,
      pagesCatalogFailure: null,
    });
    await useAppStore.getState().loadPagesCatalog({ fresh: true });
    expect(impl).toHaveBeenCalledTimes(1);
    expect(calls).toEqual(['http://127.0.0.1:8787/api/pages/catalog?fresh=1&limit=50']);
    expect(calls.some((url) => url.includes('/api/pages/sites'))).toBe(false);
    expect(useAppStore.getState().pagesCatalog).toEqual([]);
  });

  it('clears the bridge catalog after confirmation and reports the count', async () => {
    const calls: Array<{ url: string; method: string }> = [];
    liveFetch((url, init) => {
      calls.push({ url, method: init?.method ?? 'GET' });
      if (init?.method === 'DELETE') {
        return new Response(JSON.stringify({ cleared: 2 }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ updated_ms: 1, entries: [] }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });
    useAppStore.setState({
      mode: 'live',
      connection: 'connected',
      settings: { bridgeUrl: 'http://127.0.0.1:8787', token: '', demoForced: false },
      pagesCatalog: demoCatalogHints(),
      pagesCatalogFailure: null,
      pagesCatalogClearing: false,
      pagesCatalogHidden: [DEMO_SITE_KEY],
      pagesCatalogBlocked: [],
      toasts: [],
    });

    await useAppStore.getState().clearBridgeCatalog();
    const state = useAppStore.getState();
    expect(calls).toEqual([{ url: 'http://127.0.0.1:8787/api/pages/catalog', method: 'DELETE' }]);
    expect(state.pagesCatalog).toEqual([]);
    expect(state.pagesCatalogUpdatedMs).toBeNull();
    expect(state.pagesCatalogClearing).toBe(false);
    expect(state.pagesCatalogHidden).toEqual([DEMO_SITE_KEY]);
    expect(state.toasts.some((toast) => toast.title === 'Catalog cleared')).toBe(true);
  });
});

describe('web-initiated flow C and message link routing', () => {
  const SITE = '9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220';
  const PEER = 'a16d63142854cef4';

  function jsonResponse(payload: unknown, status = 200): Response {
    return new Response(JSON.stringify(payload), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }

  beforeEach(() => {
    resetPagesState();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('routes a message om:// address to Pages with confirmation and no automatic fetch', () => {
    const { impl } = liveFetch();
    useAppStore.setState({
      screen: 'chats',
      pagesConfirmAddress: null,
      pagesFetch: null,
    });

    useAppStore.getState().requestConfirmOpenPage(`  om://${SITE.toUpperCase()}/index  `);
    let state = useAppStore.getState();
    expect(state.screen).toBe('pages');
    expect(state.pagesConfirmAddress).toBe(`om://${SITE}/index`);
    expect(state.pagesPageLoading).toBe(false);
    expect(impl).not.toHaveBeenCalled();

    useAppStore.getState().clearConfirmOpenPage();
    state = useAppStore.getState();
    expect(state.pagesConfirmAddress).toBeNull();
  });

  it('starts a flow-C pull only on the explicit action and tracks requested/fetching/verified/failed', async () => {
    const { calls } = liveFetch((url) => {
      if (url.includes('fetch=1')) {
        return jsonResponse(
          {
            requested: true,
            cached: false,
            site: SITE,
            peer: PEER,
            kind: 'manifest',
            block: null,
            path: 'index',
          },
          202,
        );
      }
      return jsonResponse({ error: 'not_found', code: 'not_found', message: 'unknown site' }, 404);
    });
    useAppStore.setState({
      mode: 'live',
      connection: 'connected',
      screen: 'pages',
      settings: { bridgeUrl: 'http://127.0.0.1:8787', token: '', demoForced: false },
      pagesFetch: null,
      pagesFetchTarget: { site: SITE, path: 'index' },
      pagesPageLoading: false,
      pagesPageFailure: null,
      pagesActiveSite: null,
      pagesActivePage: null,
      pagesActiveDocument: null,
      pagesActiveProvenance: null,
    });
    // Nothing happens before the user action.
    expect(calls).toEqual([]);

    await useAppStore.getState().startPageFetch(SITE, 'index', PEER);
    expect(calls).toEqual([`http://127.0.0.1:8787/api/pages/sites/${SITE}/page?path=index&fetch=1&peer=${PEER}`]);
    expect(useAppStore.getState().pagesFetch).toMatchObject({
      site: SITE,
      path: 'index',
      peer: PEER,
      stage: 'fetching',
      failure: null,
    });

    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_fetch_progress',
      data: {
        site: SITE,
        peer: PEER,
        stage: 'requested',
        block: null,
        path: 'index',
        version: null,
        bytes: null,
        error: null,
      },
    });
    expect(useAppStore.getState().pagesFetch?.stage).toBe('fetching');

    // A manifest-only verified event is not the final page success.
    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_fetch_progress',
      data: {
        site: SITE,
        peer: PEER,
        stage: 'verified',
        block: null,
        path: null,
        version: 7,
        bytes: 567,
        error: null,
      },
    });
    expect(useAppStore.getState().pagesFetch?.stage).toBe('fetching');

    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_fetch_progress',
      data: {
        site: SITE,
        peer: PEER,
        stage: 'failed',
        block: null,
        path: 'index',
        version: null,
        bytes: null,
        error: 'no_answer',
      },
    });
    expect(useAppStore.getState().pagesFetch).toMatchObject({
      stage: 'failed',
      errorCode: 'no_answer',
      failure: { kind: 'not-cached', retryable: true },
    });
  });

  it('reloads the page after the final verified progress event', async () => {
    const { calls } = liveFetch((url) => {
      if (url.includes('fetch=1')) {
        return jsonResponse(
          {
            requested: true,
            cached: false,
            site: SITE,
            peer: PEER,
            kind: 'block',
            block: 'c'.repeat(64),
            path: 'index',
          },
          202,
        );
      }
      return jsonResponse({ error: 'not_found', code: 'not_found', message: 'unknown site' }, 404);
    });
    useAppStore.setState({
      mode: 'live',
      connection: 'connected',
      screen: 'pages',
      settings: { bridgeUrl: 'http://127.0.0.1:8787', token: '', demoForced: false },
      pagesFetch: null,
      pagesFetchTarget: { site: SITE, path: 'index' },
      pagesPageLoading: false,
      pagesPageFailure: null,
      pagesActiveSite: null,
      pagesActivePage: null,
      pagesActiveDocument: null,
      pagesActiveProvenance: null,
    });
    await useAppStore.getState().startPageFetch(SITE, 'index', PEER);
    useAppStore.getState().handleEvent({
      v: 1,
      type: 'page_fetch_progress',
      data: {
        site: SITE,
        peer: PEER,
        stage: 'verified',
        block: 'c'.repeat(64),
        path: 'index',
        version: 7,
        bytes: 314,
        error: null,
      },
    });
    expect(useAppStore.getState().pagesFetch?.stage).toBe('verified');
    expect(calls.some((url) => url.endsWith(`/api/pages/sites/${SITE}`))).toBe(true);
  });

  it('reports an API fetch failure with an actionable state instead of tamper or a dead end', async () => {
    liveFetch(() =>
      jsonResponse(
        { error: 'fetch_in_progress', code: 'fetch_in_progress', message: 'already outstanding' },
        409,
      ),
    );
    useAppStore.setState({
      mode: 'live',
      connection: 'connected',
      settings: { bridgeUrl: 'http://127.0.0.1:8787', token: '', demoForced: false },
      pagesFetch: null,
      pagesFetchTarget: { site: SITE, path: 'index' },
    });
    await useAppStore.getState().startPageFetch(SITE, 'index', PEER);
    expect(useAppStore.getState().pagesFetch).toMatchObject({
      stage: 'failed',
      failure: {
        kind: 'unknown',
        title: 'A fetch for this site is already in progress',
        retryable: true,
      },
    });
  });

  it('refuses to start flow C while the bridge is offline and explains why', async () => {
    const { calls } = liveFetch();
    useAppStore.setState({
      mode: 'live',
      connection: 'offline',
      settings: { bridgeUrl: 'http://127.0.0.1:8787', token: '', demoForced: false },
      pagesFetch: null,
    });
    await useAppStore.getState().startPageFetch(SITE, null, PEER);
    expect(calls).toEqual([]);
    expect(useAppStore.getState().pagesFetch).toMatchObject({
      stage: 'failed',
      failure: { kind: 'offline', retryable: true },
    });
  });
});
