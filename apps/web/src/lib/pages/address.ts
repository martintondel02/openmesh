/**
 * `om://` addressing for OpenWeb pages (pages.md §5.1, §7.1).
 *
 * Browsers cannot navigate `om://`, so this parser is the only entry point for a
 * mesh address. It is deliberately strict: the full 64-hex Ed25519 site key is
 * required, paths use the normative grammar, and any other URL scheme is refused
 * with plain-language copy (no dead end — callers show a help link).
 */

import type { PageLinkTarget } from '../../types/pages';

/** Canonical page path: 1–64 bytes, lowercase segments of 1–32 chars. */
const PAGE_PATH_RE = /^[a-z0-9_-][a-z0-9._-]{0,31}(?:\/[a-z0-9_-][a-z0-9._-]{0,31})*$/;
const SITE_KEY_RE = /^[0-9a-f]{64}$/;
const MAX_ADDRESS_LENGTH = 135;

export const OM_SCHEME = 'om://';
export const DEFAULT_INDEX_PATH = 'index';
export const ADDRESS_HELP_TOPIC = 'faq';

export interface OmAddress {
  /** Normalised address, e.g. `om://<64 hex>/about`. */
  raw: string;
  /** Full lowercase site key. */
  site: string;
  /** Validated page path, or null when the address names the site index. */
  path: string | null;
}

export type AddressParseFailureReason = 'empty' | 'http' | 'scheme' | 'site-key' | 'path' | 'too-long';

export type AddressParseResult =
  | { ok: true; address: OmAddress }
  | { ok: false; reason: AddressParseFailureReason; message: string; helpTopic: string };

export function isValidSiteKey(value: string): boolean {
  return SITE_KEY_RE.test(value);
}

/** Lowercase and trim a site key; returns null when it is not 64 hex characters. */
export function normalizeSiteKey(value: string): string | null {
  const normalized = value.trim().toLowerCase();
  return isValidSiteKey(normalized) ? normalized : null;
}

export function isValidPagePath(value: string): boolean {
  if (typeof value !== 'string' || value.length === 0 || value.length > 64) return false;
  if (!PAGE_PATH_RE.test(value)) return false;
  // The regex already excludes empty segments and leading dots; be explicit about `..`.
  if (value.split('/').some((segment) => segment === '..' || segment === '.')) return false;
  return true;
}

/** Display-only short form; never accepted as an address input (pages.md §5.1). */
export function shortSiteKey(site: string): string {
  return site.length > 8 ? `${site.slice(0, 8)}…` : site;
}

export function formatOmAddress(site: string, path?: string | null): string {
  return path ? `om://${site}/${path}` : `om://${site}`;
}

export function parseOmAddress(input: string): AddressParseResult {
  const value = (input ?? '').trim();
  if (!value) {
    return {
      ok: false,
      reason: 'empty',
      message: 'Enter a mesh site address, like om://<site-key>/about.',
      helpTopic: ADDRESS_HELP_TOPIC,
    };
  }
  if (/^https?:\/\//i.test(value)) {
    return {
      ok: false,
      reason: 'http',
      message: 'This is a mesh address bar; open web links in your browser.',
      helpTopic: ADDRESS_HELP_TOPIC,
    };
  }
  if (!/^om:\/\//i.test(value)) {
    const looksLikeScheme = /^[a-z][a-z0-9+.-]*:/i.test(value);
    return {
      ok: false,
      reason: looksLikeScheme ? 'scheme' : 'site-key',
      message: looksLikeScheme
        ? 'Only om:// mesh addresses work here. Open other links in a browser.'
        : 'A mesh site address starts with om:// and then the full 64-character site key.',
      helpTopic: ADDRESS_HELP_TOPIC,
    };
  }
  if (value.length > MAX_ADDRESS_LENGTH) {
    return {
      ok: false,
      reason: 'too-long',
      message: 'That address is too long. A mesh site address is at most 135 characters.',
      helpTopic: ADDRESS_HELP_TOPIC,
    };
  }
  if (/[?#]/.test(value)) {
    return {
      ok: false,
      reason: 'path',
      message: 'Mesh addresses do not use ? or #. Use a page path such as /about.',
      helpTopic: ADDRESS_HELP_TOPIC,
    };
  }

  const rest = value.slice(OM_SCHEME.length);
  const slash = rest.indexOf('/');
  const sitePart = slash === -1 ? rest : rest.slice(0, slash);
  const pathPart = slash === -1 ? '' : rest.slice(slash + 1);

  const site = normalizeSiteKey(sitePart);
  if (!site) {
    return {
      ok: false,
      reason: 'site-key',
      message:
        'The site key must be the full 64 hexadecimal characters. Copy it from the site owner; a short key is display-only.',
      helpTopic: ADDRESS_HELP_TOPIC,
    };
  }

  if (pathPart === '') {
    return { ok: true, address: { raw: formatOmAddress(site), site, path: null } };
  }
  if (!isValidPagePath(pathPart)) {
    return {
      ok: false,
      reason: 'path',
      message:
        'That page path is not valid. Use lowercase letters, digits, dots, underscores or hyphens, separated by single slashes.',
      helpTopic: ADDRESS_HELP_TOPIC,
    };
  }
  return { ok: true, address: { raw: formatOmAddress(site, pathPart), site, path: pathPart } };
}

/**
 * Classify a `link.to` value (pages.md §4.6). Only same-site paths and `om://`
 * addresses may ever be navigated; everything else becomes inert text.
 */
export function parsePageLinkTarget(raw: string): PageLinkTarget {
  if (typeof raw !== 'string' || raw.length === 0 || raw.length > 135) {
    return { kind: 'blocked', reason: 'invalid', raw: typeof raw === 'string' ? raw.slice(0, 135) : '' };
  }
  if (/^om:\/\//i.test(raw)) {
    const parsed = parseOmAddress(raw);
    if (parsed.ok) {
      return {
        kind: 'mesh',
        site: parsed.address.site,
        path: parsed.address.path,
        address: parsed.address.raw,
      };
    }
    return { kind: 'blocked', reason: 'scheme', raw };
  }
  if (isValidPagePath(raw)) return { kind: 'same-site', path: raw };
  if (/^https?:\/\//i.test(raw)) return { kind: 'blocked', reason: 'external', raw };
  if (/^[a-z][a-z0-9+.-]*:/i.test(raw)) return { kind: 'blocked', reason: 'scheme', raw };
  return { kind: 'blocked', reason: 'invalid', raw };
}

/** Plain-language reason shown next to a blocked link. */
export function blockedLinkReason(reason: 'external' | 'scheme' | 'invalid'): string {
  if (reason === 'external') return 'External web link blocked — mesh pages cannot open websites.';
  if (reason === 'scheme') return 'This link uses an address type OpenMesh does not open.';
  return 'This link target is not valid, so it was not made clickable.';
}

/** Turn an accepted `om://` link target into a canonical address. */
export function addressForLink(target: Extract<PageLinkTarget, { kind: 'mesh' }>): string {
  return formatOmAddress(target.site, target.path);
}
