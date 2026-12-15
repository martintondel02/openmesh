/**
 * Plain-language states for the pages surface (docs/design/pages.md §7.4–§7.5,
 * docs/design/ux-help-system.md).
 *
 * Every failure has a next action (retry, open the saved copy, update the bridge/app,
 * or read a help topic), so a 404/409/rollback/tamper can never become a dead end.
 */

import type { AddressParseResult } from './address';
import type { PageFailure } from '../../types/pages';

export interface PagesErrorLike {
  status?: number;
  code?: string | null;
  message?: string | null;
  offeredVersion?: number | null;
  cachedVersion?: number | null;
}

export type PagesFailureContext = {
  /** Which endpoint failed; decides what a bare 404 means. */
  endpoint?: 'catalog' | 'site' | 'page';
  cachedVersion?: number | null;
  siteTitle?: string | null;
};

function codes(error: PagesErrorLike): string {
  return (error.code ?? '').toLowerCase();
}

function includesAny(value: string, needles: string[]): boolean {
  return needles.some((needle) => value.includes(needle));
}

export function failureFromApiError(error: PagesErrorLike, context: PagesFailureContext = {}): PageFailure {
  const status = error.status ?? 0;
  const code = codes(error);
  const detail = error.message ?? undefined;
  const message = (error.message ?? '').toLowerCase();

  if (
    status !== 0 &&
    includesAny(message, ['failed its hash check', 'manifest verification failed', 'bad signature', 'signature check'])
  ) {
    return tamperFailure(detail);
  }

  if (status === 401 || status === 403 || includesAny(code, ['unauthor', 'forbidden', 'token'])) {
    return {
      kind: 'unauthorized',
      title: 'The bridge wants its token',
      message: 'This bridge rejected the request. Add its API token in Settings, then try again.',
      helpTopic: 'security',
      detail,
      retryable: true,
    };
  }

  if (status === 501 || status === 405 || includesAny(code, ['unsupported', 'not_implemented', 'no_pages'])) {
    return {
      kind: 'unsupported',
      title: 'This bridge cannot serve mesh sites yet',
      message:
        'The bridge answered, but it has no pages support. Update the bridge to a version that includes OpenWeb pages, then retry.',
      helpTopic: 'install',
      detail,
      retryable: false,
    };
  }

  if (status === 409) {
    if (includesAny(code, ['rollback', 'downgrade', 'older_version']) || includesAny(message, ['rollback', 'older than the cached'])) {
      const cached = context.cachedVersion ?? error.cachedVersion ?? null;
      const offered = error.offeredVersion ?? null;
      return rollbackFailure(offered, cached, detail);
    }
    if (includesAny(code, ['equivocat', 'duplicate', 'same_version']) || includesAny(message, ['equivocation', 'same number'])) {
      return equivocationFailure(detail);
    }
    return tamperFailure(detail);
  }

  if (status === 422 || includesAny(code, ['tamper', 'signature', 'hash_mismatch', 'integrity', 'bad_signature', 'wrong_site'])) {
    return tamperFailure(detail);
  }

  if (status === 400) {
    if (includesAny(message, ['verification failed', 'signature', 'hash check', 'security check'])) {
      return tamperFailure(detail);
    }
    if (includesAny(code, ['path', 'page_path'])) {
      return {
        kind: 'invalid-path',
        title: 'That page path is not valid',
        message:
          'Use lowercase letters, digits, dots, underscores or hyphens, separated by single slashes (for example /about).',
        helpTopic: 'faq',
        detail,
        retryable: false,
      };
    }
    return {
      kind: 'invalid-address',
      title: 'That address could not be read',
      message: 'Check the om:// address and try again. The site key must be the full 64 hexadecimal characters.',
      helpTopic: 'faq',
      detail,
      retryable: false,
    };
  }

  if (status === 404) {
    if (includesAny(code, ['not_cached', 'not_saved', 'page_not_found', 'page_missing', 'block_missing'])) {
      return notCachedFailure(detail);
    }
    if (context.endpoint === 'catalog') {
      return {
        kind: 'unsupported',
        title: 'This bridge cannot serve mesh sites yet',
        message:
          'The pages list is not available on this bridge. Update the bridge, or open a site address directly if you already have it.',
        helpTopic: 'install',
        detail,
        retryable: false,
      };
    }
    if (context.endpoint === 'page') return notCachedFailure(detail);
    const name = context.siteTitle ? `“${context.siteTitle}”` : 'that site';
    return {
      kind: 'site-not-found',
      title: `This bridge has no saved copy of ${name}`,
      message:
        'The site may not have been published to this bridge yet. Ask the sender for the address again, or retry when the site is available.',
      helpTopic: 'faq',
      detail,
      retryable: true,
    };
  }

  if (status === 0 || includesAny(code, ['network', 'timeout', 'offline', 'fetch'])) {
    return offlineFailure(detail);
  }

  return {
    kind: 'unknown',
    title: 'The page could not be opened',
    message: 'The bridge returned an answer this app did not understand. Retry, or open it again later.',
    helpTopic: 'troubleshooting',
    detail,
    retryable: true,
  };
}

export function tamperFailure(detail?: string): PageFailure {
  return {
    kind: 'tamper',
    title: "This site's content failed its security check",
    message:
      'The copy did not match the site key or its signed page list, so nothing from it was rendered. A saved copy from an earlier visit is still readable below.',
    helpTopic: 'security',
    detail,
    retryable: false,
  };
}

/** The bridge offered a manifest version older than the saved copy (pages.md §5.4). */
export function rollbackFailure(
  offeredVersion: number | null = null,
  cachedVersion: number | null = null,
  detail?: string,
): PageFailure {
  const versions =
    cachedVersion !== null && offeredVersion !== null
      ? ` Your saved copy is version ${cachedVersion}; this node offered version ${offeredVersion}.`
      : '';
  return {
    kind: 'rollback',
    title: 'The copy you have is newer',
    message: `The copy you have is newer than what this node is offering.${versions} The saved copy is shown below; nothing was replaced.`,
    helpTopic: 'security',
    detail,
    retryable: true,
    offeredVersion,
    cachedVersion,
  };
}

/** Same version number, different signed manifest body (pages.md §5.4 / pages-deltas.md §7). */
export function equivocationFailure(detail?: string): PageFailure {
  return {
    kind: 'equivocation',
    title: 'This site published two different versions with the same number',
    message:
      'Two versions claim the same version number, so this node refused both. Your saved copy is still readable below; ask the site owner to publish a higher version.',
    helpTopic: 'security',
    detail,
    retryable: true,
  };
}

/** A verified newer manifest no longer lists a page the user had saved. */
export function removedPageFailure(detail?: string): PageFailure {
  return {
    kind: 'page-not-found',
    title: 'This page is no longer part of the site',
    message:
      'The site’s newer version removed this page. Your saved copy was dropped so an old page is not shown as current; open the site’s start page for what the site offers now.',
    helpTopic: 'faq',
    detail,
    retryable: false,
  };
}

export function notCachedFailure(detail?: string): PageFailure {
  return {
    kind: 'not-cached',
    title: 'This page is not saved yet',
    message:
      'It has not been downloaded to this bridge or device. Open it again when your radio is connected and in range.',
    helpTopic: 'troubleshooting',
    detail,
    retryable: true,
  };
}

export function offlineFailure(detail?: string): PageFailure {
  return {
    kind: 'offline',
    title: 'The bridge is not reachable',
    message:
      'Saved pages still open without a bridge. Reconnect the radio or the bridge, then retry to load this page.',
    helpTopic: 'troubleshooting',
    detail,
    retryable: true,
  };
}

export function failureFromAddressParse(result: Extract<AddressParseResult, { ok: false }>): PageFailure {
  return {
    kind: result.reason === 'path' ? 'invalid-path' : 'invalid-address',
    title: result.reason === 'http' ? 'This is a mesh address bar' : 'That address could not be opened',
    message: result.message,
    helpTopic: result.helpTopic,
    retryable: false,
  };
}

export function unsupportedVersionFailure(version?: number): PageFailure {
  return {
    kind: 'unsupported-version',
    title: "This page needs a newer version of OpenMesh",
    message:
      version === undefined
        ? 'The page uses a format this app does not understand, so it was not shown in part. Update OpenMesh, then open the page again.'
        : `The page uses format version ${version}; this app reads version 1. Update OpenMesh, then open the page again.`,
    helpTopic: 'faq',
    retryable: false,
  };
}

export function invalidPageFailure(detail?: string): PageFailure {
  return {
    kind: 'invalid-page',
    title: 'This page could not be read',
    message: 'The page data did not match the page format, so it was not rendered. Retry, or ask the site owner to re-publish it.',
    helpTopic: 'faq',
    detail,
    retryable: true,
  };
}

/** Short label used by the provenance chip (pages.md §7.3). */
export function verificationLabel(verified: boolean, demo: boolean): string {
  // Example content is never presented as authored/checked, even though the bundled
  // golden fixture's signature is verified by the test suite (pages-mirroring.md §9.1).
  if (demo) return 'Example site';
  return verified ? 'Checked' : 'Not checked';
}

/** One sentence explaining what “Checked” means. Never says the content is safe. */
export const VERIFICATION_EXPLANATION =
  'Checked means the site’s page list was signed by this site key and every page matched its hash. It does not mean the content is true or safe.';

export const EXAMPLE_SITE_EXPLANATION =
  'This is the checked-in golden fixture for the page format. The test suite verifies its signature; this browser demo does not re-check it.';

export const MIRRORED_COPY_EXPLANATION =
  'This is a mirrored copy: a mesh operator saved and signed it. That signature does not prove the original page said this, that the copy is current, or that it is safe. It is mirrored, not authored — the source address is shown as text and never opened as a web page.';
