import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { CatalogDiscovery, type CatalogDiscoveryProps } from '../CatalogDiscovery';
import type { PageCatalogHint, PageSiteSummary } from '../../../types/pages';

const SITE = 'a'.repeat(64);
const OTHER = 'b'.repeat(64);
const NOW = 1_767_500_000_000;

function hint(overrides: Partial<PageCatalogHint> = {}): PageCatalogHint {
  return {
    site: SITE,
    version: 7,
    title: 'Trail notes hint',
    pages: 5,
    bytes: 1_794,
    updatedMs: NOW - 2 * 3_600_000,
    expiresMs: NOW + 86_400_000,
    channel: 'a16d63142854cef4',
    description: 'A public trail notice board.',
    source: 'announce',
    firstSeenMs: NOW - 3_600_000,
    lastSeenMs: NOW - 3_600_000,
    fresh: true,
    ...overrides,
  };
}

function siteSummary(overrides: Partial<PageSiteSummary> = {}): PageSiteSummary {
  return {
    site: SITE,
    title: 'Trail notes',
    version: 8,
    updatedMs: NOW - 60_000,
    index: 'index',
    pageCount: 6,
    bytes: 2_048,
    verified: true,
    private: false,
    cachedAtMs: NOW - 30_000,
    ...overrides,
  };
}

function props(overrides: Partial<CatalogDiscoveryProps> = {}): CatalogDiscoveryProps {
  return {
    mode: 'live',
    bridgeConnected: true,
    hints: [hint()],
    loading: false,
    clearing: false,
    failure: null,
    updatedMs: NOW - 60_000,
    hidden: [],
    blocked: [],
    verifiedSites: null,
    advanced: false,
    nowMs: NOW,
    onOpen: vi.fn(),
    onHide: vi.fn(),
    onBlock: vi.fn(),
    onUnhideAll: vi.fn(),
    onUnblock: vi.fn(),
    onRefresh: vi.fn(),
    onClearBridge: vi.fn(),
    onOpenSettings: vi.fn(),
    onFocusAddress: vi.fn(),
    ...overrides,
  };
}

function html(overrides: Partial<CatalogDiscoveryProps> = {}): string {
  return renderToStaticMarkup(<CatalogDiscovery {...props(overrides)} />);
}

describe('Discover catalog UI', () => {
  it('renders a hint with title/short key/version/pages/bytes/freshness and an Unverified hint badge', () => {
    const markup = html();
    expect(markup).toContain('Trail notes hint');
    expect(markup).toContain('aaaaaaaa…');
    expect(markup).toContain('v7');
    expect(markup).toContain('5 pages');
    expect(markup).toContain('1.8 KiB');
    expect(markup).toContain('Fresh · updated 2h');
    expect(markup).toContain('Unverified hint');
    expect(markup).toContain('hints only');
    expect(markup).toContain('Public Mesh catalog');
    expect(markup).toContain('A hint, not a signed manifest');
    expect(markup).toContain('a saved page opens instantly');
  });

  it('renders no fetch/load side effects before an explicit click', () => {
    const onOpen = vi.fn();
    const onHide = vi.fn();
    const onBlock = vi.fn();
    const onRefresh = vi.fn();
    const markup = html({ onOpen, onHide, onBlock, onRefresh });
    expect(markup).toContain('>Open<');
    expect(markup).not.toContain('<img');
    expect(markup).not.toContain('Load image');
    expect(onOpen).not.toHaveBeenCalled();
    expect(onHide).not.toHaveBeenCalled();
    expect(onBlock).not.toHaveBeenCalled();
    expect(onRefresh).not.toHaveBeenCalled();
  });

  it('shows verified values once the site has been opened, with the hint visibly superseded', () => {
    const markup = html({ verifiedSites: [siteSummary()] });
    expect(markup).toContain('Checked');
    expect(markup).toContain('v8');
    expect(markup).toContain('6 pages');
    expect(markup).toContain('2 KiB');
    expect(markup).toContain('verified values replace the hint');
    expect(markup).not.toContain('>Unverified hint<');
  });

  it('shows a newer catalog claim without presenting its page count/bytes as verified', () => {
    const markup = html({
      hints: [hint({ version: 9, pages: 8, bytes: 4_096, title: 'Newer hint title' })],
      verifiedSites: [siteSummary()],
    });
    expect(markup).toContain('Newer version announced');
    expect(markup).toContain('The catalog claims v9; the checked version is v8.');
    expect(markup).toContain('6 pages');
    expect(markup).toContain('2 KiB');
    expect(markup).not.toContain('8 pages');
  });

  it('keeps demo EXAMPLE rows explicit and unopenable while the example site opens', () => {
    const markup = html({
      mode: 'demo',
      bridgeConnected: false,
      hints: [
        hint({ demo: true, source: 'example', title: 'Trail notes' }),
        hint({
          site: OTHER,
          title: 'Ridge weather — EXAMPLE',
          source: 'example',
          exampleOnly: true,
          demo: false,
        }),
      ],
    });
    expect(markup).toContain('Example catalog — bundled with the app');
    expect(markup).toContain('EXAMPLE');
    expect(markup).toContain('EXAMPLE row — there is no site behind this key');
    expect(markup).toContain('Example only');
    expect(markup).toContain('aria-label="Open Trail notes"');
    expect(markup).not.toContain('aria-label="Open Ridge weather — EXAMPLE"');
    expect(markup).not.toContain('Clear bridge catalog');
  });

  it('filters hidden/blocked hints and offers a way back instead of a dead end', () => {
    const markup = html({
      hints: [hint(), hint({ site: OTHER, title: 'Other hint' })],
      hidden: [SITE],
      blocked: [OTHER],
    });
    expect(markup).not.toContain('Trail notes hint');
    expect(markup).not.toContain('Other hint');
    expect(markup).toContain('All hints are hidden or blocked');
    expect(markup).toContain('Show 1 hidden');
    expect(markup).toContain('Manage 1 blocked');
    expect(markup).toContain('Enter an address');
  });

  it('shows progress before the first list arrives instead of an empty-state flash', () => {
    const markup = html({ hints: null, loading: false });
    expect(markup).toContain('Looking for public site hints');
    expect(markup).not.toContain('No public sites announced yet');
  });

  it('renders the empty state with refresh, address and help actions', () => {
    const markup = html({ hints: [], updatedMs: null });
    expect(markup).toContain('No public sites announced yet');
    expect(markup).toContain('Private sites never appear here');
    expect(markup).toContain('Refresh');
    expect(markup).toContain('Enter an address');
    expect(markup).toContain('How does this work?');
    expect(markup).toContain('Not loaded yet');
  });

  it('renders the no-bridge state with settings and address shortcuts', () => {
    const markup = html({ hints: [], bridgeConnected: false });
    expect(markup).toContain('Connect a bridge to discover sites');
    expect(markup).toContain('Bridge settings');
    expect(markup).toContain('Enter an address');
    expect(markup).not.toContain('Trail notes hint');
  });

  it('keeps loaded hints visible with an actionable error banner when the bridge fails', () => {
    const markup = html({
      failure: {
        kind: 'offline',
        title: 'The bridge is not reachable',
        message: 'Saved pages still open without a bridge.',
        helpTopic: 'troubleshooting',
        retryable: true,
      },
    });
    expect(markup).toContain('The bridge is not reachable');
    expect(markup).toContain('Saved pages still open without a bridge.');
    expect(markup).toContain('Retry');
    expect(markup).toContain('Trail notes hint');
  });

  it('offers Clear bridge catalog only when a live bridge is connected', () => {
    expect(html()).toContain('Clear bridge catalog');
    expect(html({ bridgeConnected: false })).not.toContain('Clear bridge catalog');
    expect(html({ mode: 'demo', bridgeConnected: false })).not.toContain('Clear bridge catalog');
  });

  it('shows the full key and channel hint only in advanced mode', () => {
    const basic = html();
    const advanced = html({ advanced: true });
    expect(basic).not.toContain(SITE);
    expect(advanced).toContain(SITE);
    expect(advanced).toContain('channel a16d63142854cef4');
  });

  it('shows stale and expired labels honestly', () => {
    expect(html({ hints: [hint({ fresh: false })] })).toContain('Stale · updated 2h');
    expect(html({ hints: [hint({ expiresMs: NOW - 1 })] })).toContain('Expired hint');
    expect(html({ hints: [hint({ fresh: null, updatedMs: null })] })).toContain('Freshness unknown');
  });
});
