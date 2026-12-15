/**
 * Message text → explicit `om://` link segments.
 *
 * Chat messages are plain text from the mesh. A mesh address in a message is rendered
 * as a button the user must press; it never opens or fetches anything automatically.
 * Only a valid `om://<64-hex-site-key>[/<page-path>]` is turned into a link.
 */

import type { OmAddress } from './pages/address';
import { parseOmAddress } from './pages/address';

export type MessageTextSegment =
  | { type: 'text'; text: string }
  | { type: 'link'; text: string; address: OmAddress };

const PATH_CHARS_RE = /[A-Za-z0-9._/-]/;
const HEX_RE = /[0-9a-fA-F]/;
const URL_PREFIX_CHAR_RE = /[A-Za-z0-9+.-]/;
const TRAILING_PUNCTUATION_RE = /[.,;:!?)\]}]+$/;

/**
 * Split message text into plain-text and mesh-link segments. The scan is strict:
 * the 64-hex site key is required, a path may follow, and sentence punctuation after
 * an address is left in the surrounding text. Invalid `om://` text stays plain text.
 */
export function extractMessageLinks(text: string): MessageTextSegment[] {
  if (!text) return [{ type: 'text', text: '' }];
  const lower = text.toLowerCase();
  const segments: MessageTextSegment[] = [];
  let cursor = 0;
  let searchFrom = 0;

  while (searchFrom < text.length) {
    const start = lower.indexOf('om://', searchFrom);
    if (start === -1) break;

    // Do not match the tail of a longer URL scheme or word (`xom://`, `som://`).
    const previous = start > 0 ? text[start - 1]! : '';
    if (previous && URL_PREFIX_CHAR_RE.test(previous)) {
      searchFrom = start + 5;
      continue;
    }

    let pos = start + 5;
    let hexDigits = 0;
    while (pos < text.length && hexDigits < 64 && HEX_RE.test(text[pos]!)) {
      pos += 1;
      hexDigits += 1;
    }
    if (hexDigits !== 64) {
      searchFrom = start + 5;
      continue;
    }
    // More than 64 hex characters is not a site key; keep scanning after this run.
    if (pos < text.length && HEX_RE.test(text[pos]!)) {
      searchFrom = pos;
      continue;
    }

    if (text[pos] === '/') {
      pos += 1;
      while (pos < text.length && PATH_CHARS_RE.test(text[pos]!)) pos += 1;
    }

    let candidate = text.slice(start, pos);
    while (candidate.length > 0 && TRAILING_PUNCTUATION_RE.test(candidate)) {
      candidate = candidate.slice(0, -1);
    }
    const parsed = parseOmAddress(candidate);
    if (!parsed.ok) {
      searchFrom = start + 5;
      continue;
    }

    if (start > cursor) segments.push({ type: 'text', text: text.slice(cursor, start) });
    // Use the normalised address as both the link target and its visible label.
    segments.push({ type: 'link', text: parsed.address.raw, address: parsed.address });
    cursor = start + candidate.length;
    searchFrom = cursor;
  }

  if (cursor < text.length) segments.push({ type: 'text', text: text.slice(cursor) });
  return segments.length > 0 ? segments : [{ type: 'text', text }];
}

/** True when the text contains at least one valid mesh address. */
export function hasMessageLink(text: string): boolean {
  return extractMessageLinks(text).some((segment) => segment.type === 'link');
}
