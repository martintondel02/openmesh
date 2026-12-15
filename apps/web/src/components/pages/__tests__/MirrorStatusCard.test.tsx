import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { MirrorStatusCard } from '../MirrorStatusCard';
import { parseMirrorStatus } from '../../../lib/pages/mirror';
import type { PageFailure } from '../../../types/pages';
import type { MirrorStatus } from '../../../types/mirror';

const SITE = '9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220';

const CONFIG = {
  enabled: true,
  operator: 'oslo-backbone',
  contact: '',
  allow_hosts: ['example.org'],
  entries: [
    { id: 'trail-notes', path: 'index', source_url: 'https://example.org/trails/notes', enabled: true, refresh_s: 86_400 },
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
      consecutive_failures: 0,
      published_version: 3,
      bytes: 2_140,
    },
  ],
};

function status(overrides: Partial<MirrorStatus> = {}): MirrorStatus {
  return { ...parseMirrorStatus(CONFIG, STATE)!, ...overrides };
}

const failure: PageFailure = {
  kind: 'offline',
  title: 'The bridge is not reachable',
  message: 'The mirror status could not be read. Saved pages still open; reconnect the bridge, then retry.',
  helpTopic: 'troubleshooting',
  retryable: true,
};

function render(overrides: {
  status?: MirrorStatus | null;
  loading?: boolean;
  failure?: PageFailure | null;
  refreshing?: string | null;
  advanced?: boolean;
} = {}) {
  const rendered = renderToStaticMarkup(
    <MirrorStatusCard
      status={overrides.status === undefined ? status() : overrides.status}
      loading={overrides.loading ?? false}
      failure={overrides.failure ?? null}
      refreshing={overrides.refreshing ?? null}
      advanced={overrides.advanced ?? false}
      onRetry={() => undefined}
      onRefresh={() => undefined}
      onOpenHelp={() => undefined}
      onOpenSettings={() => undefined}
    />,
  );
  return rendered;
}

describe('mirror status card', () => {
  it('renders the enabled state with mirror site key, source host and entry health', () => {
    const html = render();
    expect(html).toContain('Mirror status');
    expect(html).toContain('>on<');
    expect(html).toContain(SITE.slice(0, 8));
    expect(html).toContain('example.org');
    expect(html).toContain('checked');
    expect(html).toContain('v3');
    expect(html).toContain('Refresh all due');
    expect(html).toContain('aria-label="Refresh mirror entry trail-notes"');
    expect(html).not.toContain('<a ');
    expect(html).not.toContain('href="https://example.org');
  });

  it('renders the off-by-default explanation with no refresh dead end', () => {
    const off = parseMirrorStatus({ version: 1, enabled: false, operator: 'bridge', allow_hosts: [], entries: [] })!;
    const html = render({ status: off });
    expect(html).toContain('Mirroring is off');
    expect(html).toContain('off');
    expect(html).toContain('no mirror key yet');
    expect(html).toContain('Setup guidance');
    expect(html).not.toContain('Refresh all due');
    expect(html).not.toContain('aria-label="Refresh mirror entry');
  });


  it('explains a configured-on mirror that cannot start because the key is unavailable', () => {
    const blocked = parseMirrorStatus(
      {
        enabled: false,
        mirror_site_key: null,
        version_counter: 0,
        operator: 'bridge',
        config: { ...CONFIG, enabled: true },
        mirror: {
          site_key: null,
          key_error: { code: 'operator_key_required', message: 'configure the operator key file first' },
          load_error: null,
        },
      },
      STATE,
    )!;
    const html = render({ status: blocked, advanced: true });
    expect(html).toContain('configured on, but this bridge is not fetching');
    expect(html).toContain('configure the operator key file first');
    expect(html).toContain('key error operator_key_required');
    expect(html).toContain('Setup guidance');
    expect(html).not.toContain('Mirroring is off. This bridge fetches nothing');
  });

  it('shows per-entry errors, stale state and rate/state warnings', () => {
    const errored = status({
      entries: [
        {
          ...status().entries[0]!,
          stale: true,
          lastError: 'timeout',
          consecutiveFailures: 3,
          publishedVersion: 2,
        },
      ],
      stateError: 'engine not running',
    });
    const html = render({ status: errored });
    expect(html).toContain('last refresh failed');
    expect(html).toContain('source unavailable');
    expect(html).toContain('Entry state could not be read');
    expect(html).toContain('3 failure(s)');
  });

  it('renders offline and unsupported failures with a next action', () => {
    const html = render({ status: null, failure });
    expect(html).toContain('The bridge is not reachable');
    expect(html).toContain('Retry');
    expect(html).toContain('Bridge settings');
    expect(html).toContain('Read help');

    const unsupported: PageFailure = {
      kind: 'unsupported',
      title: 'This bridge has no mirror state yet',
      message: 'Update the bridge; no mirror was enabled.',
      helpTopic: 'install',
      retryable: false,
    };
    const unsupportedHtml = render({ status: null, failure: unsupported });
    expect(unsupportedHtml).toContain('Bridge settings');
    expect(unsupportedHtml).not.toContain('>Retry<');
  });

  it('shows a loading state and a refreshing entry', () => {
    expect(render({ status: null, loading: true })).toContain('Reading mirror status');
    const html = render({ refreshing: 'trail-notes' });
    expect(html).toContain('refreshing…');
    expect(html).toContain('disabled');
  });

  it('keeps the compact card free of external links and source text bodies', () => {
    const html = render({ advanced: true });
    expect(html).not.toContain('<a ');
    expect(html).not.toContain('href="https://example.org');
    expect(html).not.toContain('<script');
    expect(html).not.toContain('<!doctype html');
    expect(html).toContain('allowlist example.org');
    expect(html).toContain('limits:');
  });
});
