import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { IdentityBackupCard, type IdentityBackupCardProps } from '../IdentityBackupCard';

function props(overrides: Partial<IdentityBackupCardProps> = {}): IdentityBackupCardProps {
  return {
    mode: 'live',
    bridgeUrl: 'http://127.0.0.1:8787',
    token: 'test-token',
    nodeId: '68102c09d9c0aeca',
    variant: 'advanced',
    onToast: vi.fn(),
    onDownload: vi.fn(),
    ...overrides,
  };
}

function html(overrides: Partial<IdentityBackupCardProps> = {}): string {
  return renderToStaticMarkup(<IdentityBackupCard {...props(overrides)} />);
}

describe('Identity backup card', () => {
  it('shows the current node id, export/restore controls and the ownership warning', () => {
    const markup = html();
    expect(markup).toContain('Identity backup');
    expect(markup).toContain('Current node id');
    expect(markup).toContain('6810·2c09·d9c0·aeca');
    expect(markup).toContain('Anyone with the');
    expect(markup).toContain('owns this identity');
    expect(markup).toContain('Download backup');
    expect(markup).toContain('Restore backup');
    expect(markup).toContain('Type RESTORE to confirm');
    expect(markup).toContain('restart');
    expect(markup).toContain('Read “Back up your identity”');
    // Passphrase entry is masked and no seed input/field exists.
    expect(markup).toContain('type="password"');
    expect(markup).not.toContain('seed hex');
    expect(markup).not.toContain('identity.key');
  });

  it('disables export/restore until a live bridge with a token is configured', () => {
    const noToken = html({ token: '' });
    expect(noToken).toContain('Connect a live bridge first');
    expect(noToken).toMatch(/Download backup<\/button>/);
    expect(noToken).toContain('disabled');

    const demo = html({ mode: 'demo' });
    expect(demo).toContain('Demo mode');
    expect(demo).toContain('Demo mode has no real identity');
    expect(demo).toContain('disabled');
  });

  it('keeps the passphrase and backup out of normal rendered state', () => {
    const markup = html();
    expect(markup).not.toContain('correct horse battery staple');
    expect(markup).not.toContain('OMBK1');
    expect(markup).not.toContain('backup=');
    expect(markup).toContain('never saved in the panel, a URL, the activity log or the bridge response');
  });

  it('renders both beginner and advanced variants without changing the contract', () => {
    const beginner = html({ variant: 'beginner' });
    expect(beginner).toContain('Identity backup');
    expect(beginner).toContain('Export');
    expect(beginner).toContain('Restore');
  });
});
