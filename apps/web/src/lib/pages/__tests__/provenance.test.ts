import { describe, expect, it } from 'vitest';
import {
  EXAMPLE_SITE_EXPLANATION,
  VERIFICATION_EXPLANATION,
  failureFromAddressParse,
  failureFromApiError,
  invalidPageFailure,
  notCachedFailure,
  offlineFailure,
  tamperFailure,
  unsupportedVersionFailure,
  verificationLabel,
} from '../failures';
import { parseOmAddress } from '../address';

describe('provenance and failure copy', () => {
  it('labels the three provenance states without overclaiming', () => {
    expect(verificationLabel(true, false)).toBe('Checked');
    expect(verificationLabel(false, true)).toBe('Example site');
    expect(verificationLabel(false, false)).toBe('Not checked');
    expect(VERIFICATION_EXPLANATION).toContain('signed by this site key');
    expect(VERIFICATION_EXPLANATION).toContain('does not mean');
    expect(EXAMPLE_SITE_EXPLANATION).toContain('golden fixture');
    expect(EXAMPLE_SITE_EXPLANATION).toContain('does not re-check');
  });

  it('gives every failure state a title, plain message and help topic', () => {
    const failures = [
      tamperFailure(),
      notCachedFailure(),
      offlineFailure(),
      unsupportedVersionFailure(2),
      unsupportedVersionFailure(),
      invalidPageFailure(),
      failureFromApiError({ status: 401 }),
      failureFromApiError({ status: 500 }),
    ];
    for (const failure of failures) {
      expect(failure.title.length).toBeGreaterThan(5);
      expect(failure.message.length).toBeGreaterThan(20);
      expect(failure.helpTopic.length).toBeGreaterThan(2);
    }
    expect(unsupportedVersionFailure(2).message).toContain('format version 2');
    expect(unsupportedVersionFailure(2).title).toContain('newer version');
  });

  it('maps a pasted http link to the mesh-address-bar explanation', () => {
    const parsed = parseOmAddress('https://example.com');
    expect(parsed.ok).toBe(false);
    if (parsed.ok) return;
    const failure = failureFromAddressParse(parsed);
    expect(failure.kind).toBe('invalid-address');
    expect(failure.title).toBe('This is a mesh address bar');
    expect(failure.message).toContain('open web links in your browser');
    expect(failure.helpTopic).toBe('faq');
  });
});
