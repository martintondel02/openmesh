import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { PageRenderer } from '../PageRenderer';
import type { PageDocument } from '../../../types/pages';
import { parsePageDocumentCbor } from '../../../lib/pages/om-page';

function fixtureDocument(): PageDocument {
  return {
    v: 1,
    blocks: [
      { type: 'heading', level: 1, text: 'Trail notes' },
      { type: 'paragraph', text: 'Line one\nLine two — <script>alert("x")</script>' },
      { type: 'list', variant: 'number', items: ['hut', 'spring'] },
      { type: 'quote', text: 'Only data crosses the air.', attribution: 'Design notes' },
      { type: 'code', text: 'om://<site-key>/notes\n<img src=x onerror=alert(1)>', lang: 'text' },
      {
        type: 'table',
        columns: ['Place', 'Water'],
        rows: [
          ['Hut', 'Yes'],
          ['Ridge', 'No'],
        ],
      },
      { type: 'image', block: 'a'.repeat(64), alt: 'A map of the ridge', caption: 'Ridge map' },
      { type: 'link', text: 'About this site', target: { kind: 'same-site', path: 'about' } },
      {
        type: 'link',
        text: 'Another mesh site',
        target: { kind: 'mesh', site: 'b'.repeat(64), path: null, address: `om://${'b'.repeat(64)}` },
      },
      { type: 'link', text: 'External link', target: { kind: 'blocked', reason: 'external', raw: 'https://example.com' } },
      { type: 'divider' },
      { type: 'callout', variant: 'warning', title: 'Before you go', text: 'Carry water.' },
      { type: 'unknown', index: 12 },
      { type: 'invalid', index: 13 },
    ],
    unknownBlocks: 1,
    invalidBlocks: 1,
    truncatedFields: 0,
    sanitizedFields: 0,
  };
}

describe('OMPage native renderer', () => {
  const html = renderToStaticMarkup(<PageRenderer document={fixtureDocument()} advanced={false} />);

  it('renders all ten v1 block types natively', () => {
    expect(html).toContain('Trail notes');
    expect(html).toContain('Line one');
    expect(html).toContain('<ol');
    expect(html).toContain('<blockquote');
    expect(html).toContain('Only data crosses the air.');
    expect(html).toContain('Design notes');
    expect(html).toContain('<pre');
    expect(html).toContain('<table');
    expect(html).toContain('<figure');
    expect(html).toContain('<hr');
    expect(html).toContain('Carry water.');
    expect(html).toContain('Before you go');
  });

  it('renders page text as text, never as HTML', () => {
    expect(html).toContain('&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;');
    expect(html).not.toContain('<script');
    expect(html).not.toContain('<img src=x');
    expect(html).toContain('&lt;img src=x onerror=alert(1)&gt;');
    expect(html).not.toContain('<iframe');
  });

  it('shows an unlisted image as an inert placeholder and never fetches it', () => {
    expect(html).toContain('A map of the ridge');
    expect(html).toContain('Ridge map');
    expect(html).toContain('signed asset list');
    expect(html).not.toContain('<img');
    expect(html).not.toContain('Load image');
  });

  it('offers an explicit load-image action with size and airtime for a listed asset', () => {
    const block = 'a'.repeat(64);
    const listed = renderToStaticMarkup(
      <PageRenderer
        document={fixtureDocument()}
        imageAssets={[{ block, mime: 'image/png', size: 5_000 }]}
        profileId="MEDIUM_FAST"
        onLoadImage={async () => ({
          site: 'a'.repeat(64),
          block,
          mime: 'image/png',
          size: 5_000,
          dataUrl: 'data:image/png;base64,AA==',
          fromCache: false,
          hashChecked: true,
        })}
      />,
    );
    expect(listed).toContain('Load image');
    expect(listed).toContain('4.9 KiB');
    expect(listed).toContain('radio time');
    expect(listed).toContain('Nothing is downloaded until you ask.');
    expect(listed).not.toContain('<img');
    expect(listed).not.toMatch(/<img[^>]+src="https?:/);
  });

  it('explains the no-loader case without a dead end', () => {
    const block = 'a'.repeat(64);
    const listed = renderToStaticMarkup(
      <PageRenderer document={fixtureDocument()} imageAssets={[{ block, mime: 'image/png', size: 100 }]} />,
    );
    expect(listed).toContain('Open this page through a bridge to load its images.');
    expect(listed).not.toContain('Load image');
    expect(listed).not.toContain('<img');
  });

  it('renders blocked links as text with an explanation and no anchor', () => {
    expect(html).toContain('External link');
    expect(html).toContain('External web link blocked');
    expect(html).not.toContain('<a ');
    expect(html).not.toContain('href="https://example.com"');
  });

  it('renders a readable placeholders for newer and unreadable blocks with the count', () => {
    expect(html).toContain('Newer block 1 of 1');
    expect(html).toContain('needs a newer version of OpenMesh');
    expect(html).toContain('This block could not be shown');
    expect(html).toContain('The rest is shown normally');
  });

  it('exposes the same-site and mesh links as explicit buttons', () => {
    expect(html).toContain('About this site');
    expect(html).toContain('Another mesh site');
    expect(html).toContain('another mesh site');
    expect((html.match(/<button/g) ?? []).length).toBeGreaterThanOrEqual(2);
  });

  it('shows diagnostics only in advanced mode', () => {
    const basic = renderToStaticMarkup(<PageRenderer document={fixtureDocument()} />);
    const advanced = renderToStaticMarkup(<PageRenderer document={fixtureDocument()} advanced />);
    expect(basic).not.toContain('unreadable block');
    expect(advanced).toContain('1 unreadable block');
    expect(advanced).toContain(`block ${'a'.repeat(64)}`);
    expect(advanced).toContain('target: https://example.com');
  });
});


describe('golden fixture page rendering', () => {
  const fixtureRoot = resolve(process.cwd(), '../../content/pages/fixtures/text-site');

  it('renders the checked-in index CBOR block through the native renderer', () => {
    const bytes = new Uint8Array(readFileSync(resolve(fixtureRoot, 'blocks/index.cbor')));
    const parsed = parsePageDocumentCbor(bytes);
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    const html = renderToStaticMarkup(<PageRenderer document={parsed.document} />);
    expect(html).toContain('Trail notes');
    expect(html).toContain('Water is available at the hut until 20:00.');
    expect(html).toContain('<li');
    expect(html).toContain('About this site');
    expect(html).toContain('<hr');
    expect(html).not.toContain('Newer block');
  });

  it('renders the checked-in visit table through the native renderer', () => {
    const bytes = new Uint8Array(readFileSync(resolve(fixtureRoot, 'blocks/visit.cbor')));
    const parsed = parsePageDocumentCbor(bytes);
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    const html = renderToStaticMarkup(<PageRenderer document={parsed.document} />);
    expect(html).toContain('<table');
    expect(html).toContain('Trailhead');
    expect(html).toContain('Emergency only');
    expect(html).toContain('Before you go');
  });
});
