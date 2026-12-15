import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { PageProvenanceBar } from '../PageProvenance';
import type { PageProvenance } from '../../../types/pages';

const SITE = '9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220';

const MIRROR = {
  operator: 'oslo-backbone',
  sanitizer: 'omp-mirror-html/1',
  pages: [
    { path: 'about', sourceUrl: 'https://example.org/about', sourceHost: 'example.org' },
    { path: 'index', sourceUrl: 'https://example.org/trails/notes', sourceHost: 'example.org' },
  ],
  lastCheckedMs: 1_767_225_900_000,
  lastSuccessMs: 1_767_225_800_000,
  publishedVersion: 3,
  stale: false,
  sourceGone: false,
  lastError: null,
  consecutiveFailures: 0,
};

function provenance(overrides: Partial<PageProvenance> = {}): PageProvenance {
  return {
    site: SITE,
    shortSite: SITE.slice(0, 12),
    path: 'index',
    version: 3,
    updatedMs: 1_767_225_600_000,
    verified: true,
    demo: false,
    fromCache: true,
    cachedAtMs: 1_767_225_800_000,
    source: 'device',
    blockHashChecked: false,
    storage: 'device',
    stale: false,
    availableVersion: null,
    mirror: MIRROR,
    mirrorUnverified: false,
    ...overrides,
  };
}

function render(overrides: Partial<PageProvenance> = {}) {
  return renderToStaticMarkup(
    <PageProvenanceBar
      provenance={provenance(overrides)}
      advanced={false}
      onOpenSiteInfo={() => undefined}
      onCheckForNewer={() => undefined}
      onUpdate={() => undefined}
    />,
  );
}

describe('mirrored page provenance bar', () => {
  it('shows the mandatory mirrored label, operator, source host, version and fetch hint', () => {
    const html = render();
    expect(html).toContain('Mirrored copy');
    expect(html).toContain('oslo-backbone');
    expect(html).toContain('example.org');
    expect(html).toContain('Mirrored, not authored');
    expect(html).toContain('Mirror site');
    expect(html).toContain('v3');
    expect(html).toContain('Fetched');
    expect(html).toContain('may be out of date');
  });

  it('renders the source as inert text, never an external link', () => {
    const html = render();
    expect(html).not.toContain('<a ');
    expect(html).not.toContain('href="https://example.org');
    expect(html).not.toContain('target="_blank"');
    expect(html).toContain('https://example.org/trails/notes');
  });

  it('labels a stale or gone source without hiding the saved copy', () => {
    expect(render({ mirror: { ...MIRROR, stale: true } })).toContain('Source unavailable — showing saved copy');
    expect(render({ mirror: { ...MIRROR, sourceGone: true } })).toContain('Source gone — showing saved copy');
  });


  it('joins bridge-local state for fetched time and stale/source-gone labels', () => {
    const html = renderToStaticMarkup(
      <PageProvenanceBar
        provenance={provenance({ mirror: { ...MIRROR, lastSuccessMs: null, lastCheckedMs: null, stale: false } })}
        advanced={false}
        mirrorState={{
          lastCheckedMs: 1_767_225_900_000,
          lastSuccessMs: 1_767_225_800_000,
          stale: true,
          sourceGone: false,
          lastError: 'timeout',
          consecutiveFailures: 3,
        }}
        onOpenSiteInfo={() => undefined}
        onCheckForNewer={() => undefined}
        onUpdate={() => undefined}
      />,
    );
    expect(html).toContain('Fetched');
    expect(html).toContain('Source unavailable — showing saved copy');
    expect(html).toContain('oslo-backbone');
    expect(html).toContain('example.org');
    expect(html).not.toContain('href="https://example.org');
  });

  it('says provenance could not be verified and does not claim an operator or source', () => {
    const html = render({ mirror: null, mirrorUnverified: true });
    expect(html).toContain('Provenance could not be verified');
    expect(html).not.toContain('oslo-backbone');
    expect(html).not.toContain('example.org');
    expect(html).not.toContain('Mirrored copy');
  });

  it('keeps the Example label for demo content even if mirror metadata is present', () => {
    const html = render({ demo: true, mirror: null, mirrorUnverified: true });
    expect(html).toContain('Example site');
    expect(html).not.toContain('Mirrored copy');
  });

  it('keeps the authored/checked label when no mirror map is present', () => {
    const html = render({ mirror: null, mirrorUnverified: false });
    expect(html).toContain('Checked');
    expect(html).toContain('From site');
    expect(html).not.toContain('Mirrored copy');
  });
});
