import { describe, expect, it } from 'vitest';
import {
  compareSiteVersions,
  diffSitePages,
  siteUpdateState,
  versionRelationFailure,
} from '../versions';
import type { PageSummary } from '../../../types/pages';

const BODY_7 = 'a'.repeat(64);
const BODY_8 = 'b'.repeat(64);

function page(path: string, block: string, size = 300): PageSummary {
  return { path, title: path, block, size };
}

describe('page version/delta comparison', () => {
  it('classifies newer, same, rollback and equivocation without doing any crypto', () => {
    const cached = {
      version: 7,
      bodyHash: BODY_7,
      pages: [page('index', '1'.repeat(64)), page('about', '2'.repeat(64))],
      manifestComplete: true,
    };
    expect(compareSiteVersions(null, cached)).toBe('first-contact');
    expect(
      compareSiteVersions(cached, {
        version: 8,
        bodyHash: BODY_8,
        pages: [page('index', '3'.repeat(64)), page('about', '2'.repeat(64))],
        manifestComplete: true,
      }),
    ).toBe('newer');
    expect(compareSiteVersions(cached, { ...cached })).toBe('same');
    expect(compareSiteVersions(cached, { ...cached, version: 6 })).toBe('rollback');
    expect(compareSiteVersions(cached, { ...cached, bodyHash: BODY_8 })).toBe('equivocation');
    // Same version + different signed page list is equivocation even without a body hash.
    expect(
      compareSiteVersions(
        { version: 7, pages: [page('index', '1'.repeat(64))], manifestComplete: true },
        { version: 7, pages: [page('index', '9'.repeat(64))], manifestComplete: true },
      ),
    ).toBe('equivocation');
  });

  it('does not call a partial single-page metadata record a different manifest', () => {
    const partial = {
      version: 7,
      pages: [page('index', '1'.repeat(64))],
      manifestComplete: false,
    };
    const full = {
      version: 7,
      pages: [page('index', '1'.repeat(64)), page('about', '2'.repeat(64))],
      manifestComplete: true,
    };
    expect(compareSiteVersions(partial, full)).toBe('same');
  });

  it('diffs unchanged, changed, added and removed page paths by manifest block id', () => {
    const diff = diffSitePages(
      [page('index', '1'.repeat(64)), page('about', '2'.repeat(64)), page('notes', '3'.repeat(64))],
      [
        page('index', '9'.repeat(64)),
        page('about', '2'.repeat(64)),
        page('contact', '4'.repeat(64)),
      ],
    );
    expect(diff).toEqual({
      changed: ['index'],
      unchanged: ['about'],
      added: ['contact'],
      removed: ['notes'],
    });
    // A missing saved block id is never assumed unchanged: refetching is the safe path.
    expect(diffSitePages([page('index', '')], [page('index', '9'.repeat(64))]).changed).toEqual(['index']);
  });

  it('maps relations to update state and user-facing failures', () => {
    const diff = { changed: ['index'], unchanged: ['about'], added: [], removed: [] };
    const available = siteUpdateState('site', 'newer', {
      cachedVersion: 7,
      availableVersion: 8,
      diff,
    });
    expect(available).toMatchObject({
      status: 'update-available',
      canUpdate: true,
      cachedVersion: 7,
      availableVersion: 8,
    });
    expect(siteUpdateState('site', 'current', { cachedVersion: 8, availableVersion: 8 }).status).toBe('current');
    expect(versionRelationFailure('rollback', 7, 6)?.kind).toBe('rollback');
    expect(versionRelationFailure('equivocation', 7, 7)?.kind).toBe('equivocation');
    expect(versionRelationFailure('tamper', 7, 8)?.kind).toBe('tamper');
    expect(versionRelationFailure('newer', 7, 8)).toBeNull();
  });
});
