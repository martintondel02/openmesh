import { describe, expect, it } from 'vitest';
import {
  blockedLinkReason,
  formatOmAddress,
  isValidPagePath,
  normalizeSiteKey,
  parseOmAddress,
  parsePageLinkTarget,
  shortSiteKey,
} from '../address';

const SITE = '9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220';

describe('om:// address parsing', () => {
  it('parses the canonical address and lowercases the site key', () => {
    const parsed = parseOmAddress(`om://${SITE.toUpperCase()}/about`);
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.address.site).toBe(SITE);
    expect(parsed.address.path).toBe('about');
    expect(parsed.address.raw).toBe(`om://${SITE}/about`);
    expect(normalizeSiteKey(`  ${SITE.toUpperCase()} `)).toBe(SITE);
  });

  it('normalizes a bare site and a trailing slash to the index (no path)', () => {
    for (const input of [`om://${SITE}`, `om://${SITE}/`, `  om://${SITE}  `]) {
      const parsed = parseOmAddress(input);
      expect(parsed.ok).toBe(true);
      if (parsed.ok) {
        expect(parsed.address.site).toBe(SITE);
        expect(parsed.address.path).toBeNull();
        expect(parsed.address.raw).toBe(`om://${SITE}`);
      }
    }
    expect(formatOmAddress(SITE, 'notes/2026')).toBe(`om://${SITE}/notes/2026`);
  });

  it('accepts nested page paths and the full 64-hex key', () => {
    const parsed = parseOmAddress(`om://${SITE}/notes/2026`);
    expect(parsed.ok).toBe(true);
    if (parsed.ok) expect(parsed.address.path).toBe('notes/2026');
  });

  it('rejects http(s) with the mesh-address-bar explanation and a help topic', () => {
    const parsed = parseOmAddress('https://example.com/about');
    expect(parsed.ok).toBe(false);
    if (parsed.ok) return;
    expect(parsed.reason).toBe('http');
    expect(parsed.message).toContain('mesh address bar');
    expect(parsed.helpTopic).toBe('faq');
  });

  it('rejects other schemes, short keys and malformed paths with plain copy', () => {
    const cases = [
      ['javascript:alert(1)', 'scheme'],
      ['data:text/html,hi', 'scheme'],
      ['ftp://example.com', 'scheme'],
      [`om://${SITE.slice(0, 16)}/about`, 'site-key'],
      [`0x${SITE}/about`, 'site-key'],
      [`om://${SITE}/../secret`, 'path'],
      [`om://${SITE}/About`, 'path'],
      [`om://${SITE}/about/`, 'path'],
      [`om://${SITE}/a//b`, 'path'],
      [`om://${SITE}/about?x=1`, 'path'],
      [`om://${SITE}/about#top`, 'path'],
      ['om://', 'site-key'],
      ['', 'empty'],
    ] as const;
    for (const [input, reason] of cases) {
      const parsed = parseOmAddress(input);
      expect(parsed.ok, input).toBe(false);
      if (!parsed.ok) expect(parsed.reason).toBe(reason);
    }
  });

  it('validates the page path grammar independently', () => {
    expect(isValidPagePath('index')).toBe(true);
    expect(isValidPagePath('notes/2026-01')).toBe(true);
    expect(isValidPagePath('a'.repeat(32))).toBe(true);
    expect(isValidPagePath('a'.repeat(33))).toBe(false);
    expect(isValidPagePath('.hidden')).toBe(false);
    expect(isValidPagePath('has space')).toBe(false);
    expect(isValidPagePath('snowman-☃')).toBe(false);
    expect(isValidPagePath('')).toBe(false);
    expect(isValidPagePath('/index')).toBe(false);
  });

  it('shortens a key for display only', () => {
    expect(shortSiteKey(SITE)).toBe('9f49439e…');
    expect(shortSiteKey('abc')).toBe('abc');
  });
});

describe('page link targets', () => {
  it('accepts same-site paths and om:// addresses', () => {
    expect(parsePageLinkTarget('about')).toEqual({ kind: 'same-site', path: 'about' });
    expect(parsePageLinkTarget('notes/2026')).toEqual({ kind: 'same-site', path: 'notes/2026' });
    expect(parsePageLinkTarget(`om://${SITE}`)).toMatchObject({ kind: 'mesh', site: SITE, path: null });
    expect(parsePageLinkTarget(`om://${SITE}/about`)).toMatchObject({
      kind: 'mesh',
      site: SITE,
      path: 'about',
      address: `om://${SITE}/about`,
    });
  });

  it('blocks external and unsupported schemes instead of making them clickable', () => {
    expect(parsePageLinkTarget('https://example.com')).toMatchObject({ kind: 'blocked', reason: 'external' });
    expect(parsePageLinkTarget('http://example.com')).toMatchObject({ kind: 'blocked', reason: 'external' });
    expect(parsePageLinkTarget('javascript:alert(1)')).toMatchObject({ kind: 'blocked', reason: 'scheme' });
    expect(parsePageLinkTarget('data:text/html,hi')).toMatchObject({ kind: 'blocked', reason: 'scheme' });
    expect(parsePageLinkTarget('blob:https://x/y')).toMatchObject({ kind: 'blocked', reason: 'scheme' });
    expect(parsePageLinkTarget('not a path')).toMatchObject({ kind: 'blocked', reason: 'invalid' });
    expect(parsePageLinkTarget(`om://${SITE}/bad path`)).toMatchObject({ kind: 'blocked' });
    expect(blockedLinkReason('external')).toContain('External web link blocked');
    expect(blockedLinkReason('scheme')).toContain('does not open');
    expect(blockedLinkReason('invalid')).toContain('not valid');
  });
});
