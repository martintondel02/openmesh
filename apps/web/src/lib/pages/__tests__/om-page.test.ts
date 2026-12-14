import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  MAX_BLOCKS,
  MAX_HEADING_CHARS,
  normalizePageDocument,
  parsePageDocumentCbor,
  parsePageDocumentCborBase64,
  parsePageDocumentJson,
  sanitizePageText,
} from '../om-page';
import { decodeCbor } from '../cbor';
import { FIXTURE_PAGE_BLOCKS } from '../fixture-blocks';

const FIXTURE_ROOT = resolve(process.cwd(), '../../content/pages/fixtures/text-site');
const PAGES = ['index', 'about', 'notes', 'visit', 'contact'] as const;

function fixtureBytes(name: string): Uint8Array {
  return new Uint8Array(readFileSync(resolve(FIXTURE_ROOT, 'blocks', `${name}.cbor`)));
}

function fixtureJson(name: string): unknown {
  return JSON.parse(readFileSync(resolve(FIXTURE_ROOT, 'pages', `${name}.json`), 'utf8')) as unknown;
}

function bytes(values: number[]): Uint8Array {
  return Uint8Array.from(values);
}

describe('OMPage v1 golden fixture rendering', () => {
  const expected = JSON.parse(readFileSync(resolve(FIXTURE_ROOT, 'expected.json'), 'utf8')) as {
    pages: { path: string; block: string; size: number; title: string }[];
  };

  it('parses every canonical CBOR fixture page and matches its manifest hash and size', () => {
    expect(expected.pages).toHaveLength(PAGES.length);
    for (const name of PAGES) {
      const block = fixtureBytes(name);
      const entry = expected.pages.find((page) => page.path === name);
      expect(entry, `manifest entry for ${name}`).toBeTruthy();
      expect(block.length).toBe(entry!.size);
      expect(createHash('sha256').update(block).digest('hex')).toBe(entry!.block);

      const parsed = parsePageDocumentCbor(block);
      expect(parsed.ok, `${name}: ${parsed.ok ? '' : parsed.detail}`).toBe(true);
      if (!parsed.ok) continue;
      expect(parsed.document.v).toBe(1);
      expect(parsed.document.unknownBlocks).toBe(0);
      expect(parsed.document.invalidBlocks).toBe(0);
      expect(parsed.document.blocks.length).toBeGreaterThan(0);
    }
  });

  it('normalises CBOR and authoring JSON to the same semantic block tree', () => {
    for (const name of PAGES) {
      const fromCbor = parsePageDocumentCbor(fixtureBytes(name));
      const fromJson = parsePageDocumentJson(fixtureJson(name));
      expect(fromCbor.ok).toBe(true);
      expect(fromJson.ok).toBe(true);
      if (fromCbor.ok && fromJson.ok) {
        expect(fromJson.document, name).toEqual(fromCbor.document);
      }
    }
  });

  it('renders the index fixture with the expected block types', () => {
    const parsed = parsePageDocumentCbor(fixtureBytes('index'));
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.document.blocks.map((block) => block.type)).toEqual([
      'heading',
      'paragraph',
      'list',
      'link',
      'divider',
    ]);
    const link = parsed.document.blocks.find((block) => block.type === 'link');
    expect(link).toMatchObject({ type: 'link', text: 'About this site', target: { kind: 'same-site', path: 'about' } });
  });

  it('renders the visit fixture table and the contact fixture warning callout', () => {
    const visit = parsePageDocumentCbor(fixtureBytes('visit'));
    expect(visit.ok).toBe(true);
    if (visit.ok) {
      const table = visit.document.blocks.find((block) => block.type === 'table');
      expect(table).toMatchObject({
        type: 'table',
        columns: ['Place', 'Water', 'Shelter'],
        rows: [
          ['Trailhead', 'Yes', 'No'],
          ['Hut', 'Yes', 'Yes'],
          ['Ridge', 'No', 'Emergency only'],
        ],
      });
      expect(visit.document.blocks.find((block) => block.type === 'callout')).toMatchObject({
        variant: 'tip',
        title: 'Before you go',
      });
    }
    const contact = parsePageDocumentCbor(fixtureBytes('contact'));
    expect(contact.ok).toBe(true);
    if (contact.ok) {
      expect(contact.document.blocks.find((block) => block.type === 'callout')).toMatchObject({ variant: 'warning' });
    }
  });
});

describe('forward compatibility and limits', () => {
  it('skips and counts unknown block types without failing the page', () => {
    const parsed = normalizePageDocument({
      v: 1,
      blocks: [
        { type: 'paragraph', text: 'before' },
        { type: 'holo', payload: { nested: true } },
        { type: 'paragraph', text: 'after' },
        { type: 'chart', data: [1, 2, 3] },
      ],
    });
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.document.unknownBlocks).toBe(2);
    expect(parsed.document.blocks.map((block) => block.type)).toEqual([
      'paragraph',
      'unknown',
      'paragraph',
      'unknown',
    ]);
  });

  it('ignores unknown keys inside a known version (JSON and CBOR)', () => {
    const parsed = normalizePageDocument({
      v: 1,
      future: 'ignored',
      blocks: [{ type: 'paragraph', text: 'hello', future: true }],
    });
    expect(parsed.ok).toBe(true);
    if (parsed.ok) expect(parsed.document.blocks).toEqual([{ type: 'paragraph', text: 'hello' }]);

    // { v: 1, blocks: [], future: true } in canonical CBOR.
    const cbor = new Uint8Array(20);
    cbor.set(Uint8Array.from([0xa3, 0x61, 0x76, 0x01, 0x66, 0x62, 0x6c, 0x6f, 0x63, 0x6b, 0x73, 0x80]), 0);
    cbor.set(Uint8Array.from([0x66, 0x66, 0x75, 0x74, 0x75, 0x72, 0x65, 0xf5]), 12);
    const fromCbor = parsePageDocumentCbor(cbor);
    expect(fromCbor.ok).toBe(true);
    if (fromCbor.ok) expect(fromCbor.document.blocks).toEqual([]);
  });

  it('refuses an unknown format version instead of rendering part of it', () => {
    for (const version of [2, 0, 99]) {
      const parsed = normalizePageDocument({ v: version, blocks: [{ type: 'paragraph', text: 'x' }] });
      expect(parsed.ok).toBe(false);
      if (!parsed.ok) {
        expect(parsed.reason).toBe('unsupported-version');
        expect(parsed.version).toBe(version);
      }
    }
  });

  it('rejects malformed roots and unknown CBOR shapes', () => {
    for (const value of [null, [], 'text', 42, {}]) {
      const parsed = normalizePageDocument(value);
      expect(parsed.ok).toBe(false);
    }
    expect(() => decodeCbor(bytes([0xbf, 0xff]))).toThrow(/indefinite/i);
    expect(() => decodeCbor(bytes([0xc1, 0x01]))).toThrow(/tags/i);
    expect(() => decodeCbor(bytes([0xa1, 0x61, 0x76, 0xfb, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0]))).toThrow(/floating/i);
    expect(() => decodeCbor(bytes([0xa2, 0x61, 0x76, 0x01, 0x61, 0x76, 0x01]))).toThrow(/duplicate/i);
    expect(() => decodeCbor(Uint8Array.from([...fixtureBytes('index'), 0x00]))).toThrow(/trailing/i);
    expect(() => decodeCbor(bytes([0xa1, 0x61, 0x61, 0x61, 0xff]))).toThrow(/UTF-8/i);
    expect(parsePageDocumentCbor(Uint8Array.from([0x01])).ok).toBe(false);
  });

  it('caps oversized fields and strips control/bidi characters', () => {
    const dirty = `safe\u202Eevil\u0000\u0007\\n${'a'.repeat(MAX_HEADING_CHARS + 20)}`;
    const parsed = normalizePageDocument({ v: 1, blocks: [{ type: 'heading', level: 1, text: dirty }] });
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    const heading = parsed.document.blocks[0];
    expect(heading?.type).toBe('heading');
    if (heading?.type === 'heading') {
      expect(heading.text).not.toContain('\u202E');
      expect(heading.text).not.toContain('\u0000');
      expect(Array.from(heading.text)).toHaveLength(MAX_HEADING_CHARS);
    }
    expect(parsed.document.truncatedFields).toBeGreaterThan(0);
    expect(parsed.document.sanitizedFields).toBeGreaterThan(0);
    expect(sanitizePageText('a\u202Bb\u2066c\u200Fd\te\nf')).toBe('abcd\te\nf');
  });

  it('caps the block list at the v1 limit', () => {
    const blocks = Array.from({ length: MAX_BLOCKS + 5 }, () => ({ type: 'paragraph', text: 'x' }));
    const parsed = normalizePageDocument({ v: 1, blocks });
    expect(parsed.ok).toBe(true);
    if (parsed.ok) {
      expect(parsed.document.blocks).toHaveLength(MAX_BLOCKS);
      expect(parsed.document.truncatedFields).toBeGreaterThan(0);
    }
  });

  it('marks blocks with invalid known fields as placeholders instead of throwing', () => {
    const parsed = normalizePageDocument({
      v: 1,
      blocks: [
        { type: 'heading', level: 9, text: 'clamped' },
        { type: 'table', columns: ['only one'], rows: [['x']] },
        { type: 'link', text: 'no target' },
        { type: 'image', block: 'nope', alt: 'x' },
      ],
    });
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.document.invalidBlocks).toBe(3);
    expect(parsed.document.blocks[0]).toMatchObject({ type: 'heading', level: 4 });
  });

  it('accepts a CBOR byte-string block id for an image reference', () => {
    const blockId = Uint8Array.from({ length: 32 }, (_, index) => index);
    const parsed = normalizePageDocument({
      v: 1,
      blocks: [{ type: 'image', block: blockId, alt: 'A ridge map' }],
    });
    expect(parsed.ok).toBe(true);
    if (parsed.ok) {
      expect(parsed.document.blocks[0]).toMatchObject({
        type: 'image',
        block: '000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f',
        alt: 'A ridge map',
      });
    }
  });

  it('keeps blocked link targets inert but readable', () => {
    const parsed = normalizePageDocument({
      v: 1,
      blocks: [
        { type: 'link', text: 'External', to: 'https://example.com' },
        { type: 'link', text: 'Script', to: 'javascript:alert(1)' },
        { type: 'link', text: 'Another site', to: `om://${'a'.repeat(64)}/about` },
      ],
    });
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.document.blocks[0]).toMatchObject({ type: 'link', target: { kind: 'blocked', reason: 'external' } });
    expect(parsed.document.blocks[1]).toMatchObject({ type: 'link', target: { kind: 'blocked', reason: 'scheme' } });
    expect(parsed.document.blocks[2]).toMatchObject({ type: 'link', target: { kind: 'mesh' } });
  });

  it('rejects oversized blocks and invalid base64 and reports the reason', () => {
    const huge = new Uint8Array(65 * 1024);
    const tooLarge = parsePageDocumentCbor(huge);
    expect(tooLarge.ok).toBe(false);
    if (!tooLarge.ok) expect(tooLarge.reason).toBe('too-large');
    const badBase64 = parsePageDocumentCborBase64('not base64 !!!');
    expect(badBase64.ok).toBe(false);
  });

  it('decodes the embedded demo fixture base64 to the checked-in CBOR bytes', () => {
    for (const name of PAGES) {
      const embedded = Uint8Array.from(Buffer.from(FIXTURE_PAGE_BLOCKS[name]!, 'base64'));
      expect(embedded).toEqual(fixtureBytes(name));
    }
  });
});
