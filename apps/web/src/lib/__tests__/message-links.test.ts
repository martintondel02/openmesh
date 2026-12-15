import { describe, expect, it } from 'vitest';
import { extractMessageLinks, hasMessageLink } from '../message-links';

const SITE = '9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220';

describe('message om:// extraction', () => {
  it('turns a valid address with a path into an explicit link and leaves the text intact', () => {
    const segments = extractMessageLinks(`Read om://${SITE}/trail-notes today`);
    expect(segments).toEqual([
      { type: 'text', text: 'Read ' },
      {
        type: 'link',
        text: `om://${SITE}/trail-notes`,
        address: { raw: `om://${SITE}/trail-notes`, site: SITE, path: 'trail-notes' },
      },
      { type: 'text', text: ' today' },
    ]);
  });

  it('normalises an uppercase site key and a bare site address', () => {
    const segments = extractMessageLinks(`om://${SITE.toUpperCase()}`);
    expect(segments).toHaveLength(1);
    expect(segments[0]).toMatchObject({
      type: 'link',
      text: `om://${SITE}`,
      address: { site: SITE, path: null, raw: `om://${SITE}` },
    });
  });

  it('leaves sentence punctuation outside the link and keeps bare site path forms normalised', () => {
    const segments = extractMessageLinks(`(see om://${SITE}/index.)`);
    expect(segments[0]).toEqual({ type: 'text', text: '(see ' });
    expect(segments[1]).toMatchObject({ type: 'link', text: `om://${SITE}/index` });
    expect(segments[2]).toEqual({ type: 'text', text: '.)' });

    const slash = extractMessageLinks(`om://${SITE}/`);
    expect(slash[0]).toMatchObject({ type: 'link', text: `om://${SITE}`, address: { path: null } });
  });

  it('finds multiple links across lines and does not link invalid addresses', () => {
    const text = `one om://${SITE}/index\ntwo om://${SITE}/about`;
    const links = extractMessageLinks(text).filter((segment) => segment.type === 'link');
    expect(links.map((segment) => (segment.type === 'link' ? segment.address.raw : ''))).toEqual([
      `om://${SITE}/index`,
      `om://${SITE}/about`,
    ]);

    for (const invalid of [
      `xom://${SITE}/index`,
      `om://${SITE.slice(1)}/index`,
      `om://${SITE}0/index`,
      `om://${SITE}/UPPER`,
      `om://${SITE}/../etc`,
    ]) {
      const segments = extractMessageLinks(invalid);
      expect(segments).toHaveLength(1);
      expect(segments[0]).toEqual({ type: 'text', text: invalid });
      expect(hasMessageLink(invalid)).toBe(false);
    }
    expect(hasMessageLink(`om://${SITE}/index`)).toBe(true);
    expect(extractMessageLinks('')).toEqual([{ type: 'text', text: '' }]);
  });
});
