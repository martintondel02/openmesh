import { beforeEach, describe, expect, it } from 'vitest';
import { useAppStore } from '../app';
import { DEMO_SITE_INDEX, DEMO_SITE_KEY } from '../../lib/pages/demo';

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
});
