import { beforeEach, describe, expect, it } from 'vitest';
import { useAppStore } from '../app';
import { DEMO_SITE_INDEX, DEMO_SITE_KEY, demoFixtureSiteDetail } from '../../lib/pages/demo';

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
    pagesUpdates: {},
    pagesBridgeCache: null,
    pagesBridgeCacheFailure: null,
    pagesFocusAddress: false,
    toasts: [],
  });
  useAppStore.getState().clearPagesCache();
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
