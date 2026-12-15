import { describe, expect, it } from 'vitest';
import { FETCH_PEER_WINDOW_MS, fetchPeerCandidates, fetchStageLabel } from '../fetch';
import { fetchFailureFromApiError, fetchFailureFromEventCode } from '../failures';
import type { NodeData } from '../../../types/api';

const NOW = 1_767_500_000_000;

function node(overrides: Partial<NodeData> = {}): NodeData {
  return {
    node_id: 'a'.repeat(16),
    name: 'Peer A',
    class: 'client',
    caps: [],
    hops: 1,
    last_seen_ms: NOW - 1_000,
    rssi: null,
    snr: null,
    position: null,
    battery_pct: null,
    is_contact: true,
    public_key: null,
    ...overrides,
  };
}

describe('flow-C peer candidates', () => {
  it('offers only recently heard known nodes, excluding self and malformed ids', () => {
    const nodes = {
      ['a'.repeat(16)]: node({ node_id: 'a'.repeat(16), name: 'Direct' }),
      ['b'.repeat(16)]: node({ node_id: 'b'.repeat(16), name: 'Two hops', hops: 3 }),
      ['c'.repeat(16)]: node({ node_id: 'c'.repeat(16), name: 'Old', last_seen_ms: NOW - FETCH_PEER_WINDOW_MS - 1 }),
      ['d'.repeat(16)]: node({ node_id: 'd'.repeat(16), name: 'Self' }),
      ['e'.repeat(16)]: node({ node_id: 'not-hex', name: 'Bad id' }),
      ['f'.repeat(16)]: node({ node_id: 'f'.repeat(16), name: 'Newer two hops', hops: 2, last_seen_ms: NOW - 500 }),
    };
    const peers = fetchPeerCandidates(nodes, 'd'.repeat(16), NOW);
    expect(peers.map((peer) => peer.nodeId)).toEqual(['a'.repeat(16), 'f'.repeat(16), 'b'.repeat(16)]);
    expect(peers[0]).toMatchObject({ name: 'Direct', hops: 1 });
    expect(peers.some((peer) => peer.nodeId === 'd'.repeat(16))).toBe(false);
    expect(peers.some((peer) => peer.nodeId === 'e'.repeat(16))).toBe(false);
  });

  it('uses the first 8 hex characters as the name fallback and keeps a sorted, stable order', () => {
    const nodes = {
      ['b'.repeat(16)]: node({ node_id: 'b'.repeat(16), name: '  ', hops: 1, last_seen_ms: NOW - 1_000 }),
      ['a'.repeat(16)]: node({ node_id: 'a'.repeat(16), name: 'Same hop', hops: 1, last_seen_ms: NOW - 1_000 }),
    };
    expect(fetchPeerCandidates(nodes, null, NOW).map((peer) => peer.nodeId)).toEqual([
      'a'.repeat(16),
      'b'.repeat(16),
    ]);
    expect(fetchPeerCandidates(nodes, null, NOW)[1]?.name).toBe('bbbbbbbb');
  });
});

describe('flow-C labels and failures', () => {
  it('renders plain-language progress labels with no dead ends', () => {
    expect(fetchStageLabel('requesting')).toContain('Requesting');
    expect(fetchStageLabel('fetching')).toContain('Fetching');
    expect(fetchStageLabel('verified')).toContain('verified');
    expect(fetchStageLabel('failed')).toContain('did not complete');
  });

  it('maps event error codes to actionable failures that keep saved pages intact', () => {
    expect(fetchFailureFromEventCode('no_answer')).toMatchObject({ kind: 'not-cached', retryable: true });
    expect(fetchFailureFromEventCode('timeout')).toMatchObject({ kind: 'not-cached', retryable: true });
    expect(fetchFailureFromEventCode('not_found')).toMatchObject({ kind: 'not-cached', retryable: false });
    expect(fetchFailureFromEventCode('too_large').message).toContain('saved copy is unchanged');
    expect(fetchFailureFromEventCode('bad_request').message).toContain('saved copy');
    expect(fetchFailureFromEventCode('anything-else').title).toContain('failed');
  });

  it('maps HTTP fetch errors without pretending they are tamper or offline', () => {
    expect(fetchFailureFromApiError({ status: 409, code: 'fetch_in_progress' })).toMatchObject({
      kind: 'unknown',
      helpTopic: 'pages',
      retryable: true,
    });
    expect(fetchFailureFromApiError({ status: 409, code: 'radio_busy' })).toMatchObject({
      helpTopic: 'radio-and-region',
      retryable: true,
    });
    expect(fetchFailureFromApiError({ status: 429, code: 'too_many_requests' }).title).toContain('Too many');
    expect(fetchFailureFromApiError({ status: 404, code: 'unknown_peer' }).title).toContain('peer');
    expect(fetchFailureFromApiError({ status: 404, code: 'not_found' })).toMatchObject({ kind: 'not-cached' });
    expect(fetchFailureFromApiError({ status: 503, code: 'unavailable' }).message).toContain('bridge engine');
    expect(fetchFailureFromApiError({ status: 0, code: 'network' })).toMatchObject({ kind: 'offline' });
    expect(fetchFailureFromApiError({ status: 401, code: 'unauthorized' })).toMatchObject({
      kind: 'unauthorized',
      helpTopic: 'security',
    });
    expect(fetchFailureFromApiError({ status: 501, code: 'unsupported' })).toMatchObject({ kind: 'unsupported' });
  });
});
