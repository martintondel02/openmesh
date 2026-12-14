/**
 * OMPage v1 document normalisation (docs/design/pages.md §4).
 *
 * Both the canonical CBOR block and the authoring JSON form are normalised into the
 * same typed, size-bounded `PageDocument`. Rules enforced here:
 *
 * - an unknown format *version* is refused (the screen shows "update the app");
 * - unknown block types are skipped, counted and rendered as a "newer block"
 *   placeholder (never a crash);
 * - known blocks with invalid fields become an inline "could not show" placeholder;
 * - text is capped to the v1 limits and stripped of control/bidi-spoofing characters;
 * - link targets are validated before they can ever become navigation.
 *
 * No page text is interpreted as markup or passed to an HTML sink.
 */

import type { PageBlock, PageDocument, PageLinkTarget, PageSummary } from '../../types/pages';
import { decodeCbor, CborError, base64ToBytes, MAX_PAGE_BLOCK_BYTES } from './cbor';
import { parsePageLinkTarget } from './address';

export const PAGE_FORMAT_VERSION = 1;
export const MAX_BLOCKS = 64;
export const MAX_HEADING_CHARS = 120;
export const MAX_PARAGRAPH_CHARS = 1000;
export const MAX_LIST_ITEMS = 20;
export const MAX_LIST_ITEM_CHARS = 200;
export const MAX_QUOTE_CHARS = 1000;
export const MAX_ATTRIBUTION_CHARS = 80;
export const MAX_CODE_CHARS = 2000;
export const MAX_CODE_LANG_CHARS = 16;
export const MAX_TABLE_COLUMNS = 4;
export const MIN_TABLE_COLUMNS = 2;
export const MAX_TABLE_ROWS = 16;
export const MAX_TABLE_CELL_CHARS = 120;
export const MAX_IMAGE_ALT_CHARS = 160;
export const MAX_IMAGE_CAPTION_CHARS = 400;
export const MAX_LINK_TEXT_CHARS = 80;
export const MAX_CALLOUT_TITLE_CHARS = 80;
export const MAX_CALLOUT_TEXT_CHARS = 500;

export type PageParseFailureReason = 'not-object' | 'unsupported-version' | 'malformed' | 'too-large';

export type PageParseResult =
  | { ok: true; document: PageDocument }
  | { ok: false; reason: PageParseFailureReason; detail: string; version?: number };

interface ParseContext {
  truncatedFields: number;
  sanitizedFields: number;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value) && !(value instanceof Uint8Array);
}

/**
 * Strip characters the contract forbids: NUL, C0 controls (except LF/TAB), C1
 * controls, bidi overrides/isolates and zero-width direction marks, plus lone
 * surrogates. Content is displayed as text after this pass, never as markup.
 */
export function sanitizePageText(value: string): string {
  let output = '';
  for (const char of value) {
    const code = char.codePointAt(0)!;
    if (code === 0) continue;
    if (code < 0x20 && code !== 0x0a && code !== 0x09) continue;
    if (code >= 0x7f && code <= 0x9f) continue;
    if (code >= 0xd800 && code <= 0xdfff) continue;
    if (code >= 0x202a && code <= 0x202e) continue;
    if (code >= 0x2066 && code <= 0x2069) continue;
    if (code === 0x200e || code === 0x200f) continue;
    output += char;
  }
  return output;
}

function clampText(raw: string, limit: number, context: ParseContext): string {
  const clean = sanitizePageText(raw);
  if (clean !== raw) context.sanitizedFields += 1;
  const chars = Array.from(clean);
  if (chars.length <= limit) return clean;
  context.truncatedFields += 1;
  return chars.slice(0, limit).join('');
}

function requiredText(value: unknown, limit: number, context: ParseContext): string | null {
  if (typeof value !== 'string') return null;
  return clampText(value, limit, context);
}

function optionalText(value: unknown, limit: number, context: ParseContext): string | undefined {
  if (typeof value !== 'string') return undefined;
  return clampText(value, limit, context);
}

function blockIdFrom(value: unknown): string | null {
  if (typeof value === 'string') {
    const hex = value.trim().toLowerCase();
    return /^[0-9a-f]{64}$/.test(hex) ? hex : null;
  }
  // Canonical CBOR carries a SHA-256 block id as a 32-byte string (pages.md §4.4).
  if (value instanceof Uint8Array && value.length === 32) {
    return [...value].map((byte) => byte.toString(16).padStart(2, '0')).join('');
  }
  return null;
}

function clampInteger(value: unknown, min: number, max: number): number | null {
  if (typeof value !== 'number' || !Number.isInteger(value)) return null;
  return Math.min(max, Math.max(min, value));
}

function normalizeBlock(raw: unknown, index: number, context: ParseContext): PageBlock {
  if (!isRecord(raw) || typeof raw.type !== 'string') {
    return { type: 'invalid', index };
  }
  switch (raw.type) {
    case 'heading': {
      const level = clampInteger(raw.level, 1, 4);
      const text = requiredText(raw.text, MAX_HEADING_CHARS, context);
      if (!level || text === null) return { type: 'invalid', index };
      return { type: 'heading', level: level as 1 | 2 | 3 | 4, text };
    }
    case 'paragraph': {
      const text = requiredText(raw.text, MAX_PARAGRAPH_CHARS, context);
      return text === null ? { type: 'invalid', index } : { type: 'paragraph', text };
    }
    case 'list': {
      if (raw.variant !== 'bullet' && raw.variant !== 'number') return { type: 'invalid', index };
      if (!Array.isArray(raw.items) || raw.items.length === 0) return { type: 'invalid', index };
      const items: string[] = [];
      for (const item of raw.items.slice(0, MAX_LIST_ITEMS)) {
        if (typeof item !== 'string') return { type: 'invalid', index };
        items.push(clampText(item, MAX_LIST_ITEM_CHARS, context));
      }
      if (raw.items.length > MAX_LIST_ITEMS) context.truncatedFields += 1;
      return { type: 'list', variant: raw.variant, items };
    }
    case 'quote': {
      const text = requiredText(raw.text, MAX_QUOTE_CHARS, context);
      if (text === null) return { type: 'invalid', index };
      const attribution = optionalText(raw.attribution, MAX_ATTRIBUTION_CHARS, context);
      return attribution ? { type: 'quote', text, attribution } : { type: 'quote', text };
    }
    case 'code': {
      const text = requiredText(raw.text, MAX_CODE_CHARS, context);
      if (text === null) return { type: 'invalid', index };
      const lang = optionalText(raw.lang, MAX_CODE_LANG_CHARS, context);
      return lang ? { type: 'code', text, lang } : { type: 'code', text };
    }
    case 'table': {
      if (!Array.isArray(raw.columns) || !Array.isArray(raw.rows)) return { type: 'invalid', index };
      if (raw.columns.length < MIN_TABLE_COLUMNS || raw.columns.length > MAX_TABLE_COLUMNS) {
        return { type: 'invalid', index };
      }
      const columns: string[] = [];
      for (const column of raw.columns) {
        if (typeof column !== 'string') return { type: 'invalid', index };
        columns.push(clampText(column, MAX_TABLE_CELL_CHARS, context));
      }
      const rows: string[][] = [];
      for (const row of raw.rows.slice(0, MAX_TABLE_ROWS)) {
        if (!Array.isArray(row)) return { type: 'invalid', index };
        const cells: string[] = [];
        for (let cell = 0; cell < columns.length; cell += 1) {
          const value = row[cell];
          if (typeof value !== 'string') return { type: 'invalid', index };
          cells.push(clampText(value, MAX_TABLE_CELL_CHARS, context));
        }
        if (row.length !== columns.length) context.truncatedFields += 1;
        rows.push(cells);
      }
      if (raw.rows.length > MAX_TABLE_ROWS) context.truncatedFields += 1;
      if (rows.length === 0) return { type: 'invalid', index };
      return { type: 'table', columns, rows };
    }
    case 'image': {
      const block = blockIdFrom(raw.block);
      const alt = requiredText(raw.alt, MAX_IMAGE_ALT_CHARS, context);
      if (!block || alt === null) return { type: 'invalid', index };
      const caption = optionalText(raw.caption, MAX_IMAGE_CAPTION_CHARS, context);
      return caption ? { type: 'image', block, alt, caption } : { type: 'image', block, alt };
    }
    case 'link': {
      const text = requiredText(raw.text, MAX_LINK_TEXT_CHARS, context);
      if (text === null || typeof raw.to !== 'string') return { type: 'invalid', index };
      const target: PageLinkTarget = parsePageLinkTarget(raw.to);
      return { type: 'link', text, target };
    }
    case 'divider':
      return { type: 'divider' };
    case 'callout': {
      if (raw.variant !== 'info' && raw.variant !== 'tip' && raw.variant !== 'warning') {
        return { type: 'invalid', index };
      }
      const text = requiredText(raw.text, MAX_CALLOUT_TEXT_CHARS, context);
      if (text === null) return { type: 'invalid', index };
      const title = optionalText(raw.title, MAX_CALLOUT_TITLE_CHARS, context);
      return title
        ? { type: 'callout', variant: raw.variant, title, text }
        : { type: 'callout', variant: raw.variant, text };
    }
    default:
      return { type: 'unknown', index };
  }
}

function malformed(detail: string): PageParseResult {
  return { ok: false, reason: 'malformed', detail };
}

/**
 * Normalise an already-decoded value (JSON object or CBOR map) to a page document.
 * Unknown keys inside the document and inside known blocks are ignored.
 */
export function normalizePageDocument(value: unknown): PageParseResult {
  if (!isRecord(value)) return { ok: false, reason: 'not-object', detail: 'The page is not a document object.' };
  const version = value.v;
  if (typeof version !== 'number' || !Number.isInteger(version)) {
    return malformed('The page has no format version.');
  }
  if (version !== PAGE_FORMAT_VERSION) {
    return {
      ok: false,
      reason: 'unsupported-version',
      detail: `This page uses format version ${version}; this app only reads version ${PAGE_FORMAT_VERSION}.`,
      version,
    };
  }
  if (!Array.isArray(value.blocks)) return malformed('The page has no block list.');

  const context: ParseContext = { truncatedFields: 0, sanitizedFields: 0 };
  const blocks: PageBlock[] = [];
  let unknownBlocks = 0;
  let invalidBlocks = 0;

  for (const raw of value.blocks.slice(0, MAX_BLOCKS)) {
    const block = normalizeBlock(raw, blocks.length, context);
    if (block.type === 'unknown') unknownBlocks += 1;
    if (block.type === 'invalid') invalidBlocks += 1;
    blocks.push(block);
  }
  if (value.blocks.length > MAX_BLOCKS) context.truncatedFields += 1;

  return {
    ok: true,
    document: {
      v: PAGE_FORMAT_VERSION,
      blocks,
      unknownBlocks,
      invalidBlocks,
      truncatedFields: context.truncatedFields,
      sanitizedFields: context.sanitizedFields,
    },
  };
}

/** Parse the authoring/interchange JSON form (`application/openmesh-page+json`). */
export function parsePageDocumentJson(value: unknown): PageParseResult {
  return normalizePageDocument(value);
}

/** Parse one canonical CBOR page block (`application/openmesh-page+cbor`). */
export function parsePageDocumentCbor(bytes: Uint8Array): PageParseResult {
  if (bytes.length > MAX_PAGE_BLOCK_BYTES) {
    return { ok: false, reason: 'too-large', detail: `This page block is ${bytes.length} bytes, above the 64 KiB decode limit.` };
  }
  let decoded: unknown;
  try {
    decoded = decodeCbor(bytes);
  } catch (error) {
    return malformed(error instanceof CborError ? error.message : 'This page block is not valid CBOR.');
  }
  return normalizePageDocument(decoded);
}

export function parsePageDocumentCborBase64(body: string): PageParseResult {
  try {
    return parsePageDocumentCbor(base64ToBytes(body));
  } catch (error) {
    return malformed(error instanceof CborError ? error.message : 'The page body is not valid base64.');
  }
}

/** Find one page entry in a manifest page list (path match is exact). */
export function findPageSummary(pages: PageSummary[], path: string): PageSummary | undefined {
  return pages.find((page) => page.path === path);
}
