/**
 * Helpers for explicit flow-C pulls (web-initiated page fetch over radio).
 *
 * A flow-C request is always a deliberate user action: the caller chooses a known,
 * recently heard peer. Nothing here starts a fetch or treats a hint as provenance.
 */

import type { FetchPeerCandidate } from '../../types/pages';
import type { NodeData } from '../../types/api';

/** A peer is offered only when heard within this window (matches the node lists). */
export const FETCH_PEER_WINDOW_MS = 10 * 60_000;

const NODE_ID_RE = /^[0-9a-f]{16}$/;

/**
 * Known nodes that can currently be asked over the radio, best first:
 * direct neighbours (fewest hops), then most recently heard, then node id.
 * The bridge only fetches from a peer whose identity it knows, so the list is
 * bounded to the same known-node state shown in Nodes.
 */
export function fetchPeerCandidates(
  nodes: Record<string, NodeData>,
  ownNodeId: string | null,
  nowMs: number,
): FetchPeerCandidate[] {
  return Object.values(nodes)
    .filter((node) => {
      if (!NODE_ID_RE.test(node.node_id)) return false;
      if (ownNodeId && node.node_id === ownNodeId) return false;
      if (!node.last_seen_ms || node.last_seen_ms <= 0) return false;
      return nowMs - node.last_seen_ms <= FETCH_PEER_WINDOW_MS;
    })
    .map((node) => ({
      nodeId: node.node_id,
      name: node.name?.trim() || node.node_id.slice(0, 8),
      hops: Math.max(1, Math.floor(node.hops || 1)),
      lastSeenMs: node.last_seen_ms,
    }))
    .sort(
      (left, right) =>
        left.hops - right.hops ||
        right.lastSeenMs - left.lastSeenMs ||
        left.nodeId.localeCompare(right.nodeId),
    );
}

/** Short, stable label for the progress line (plain language, no dead ends). */
export function fetchStageLabel(stage: 'requesting' | 'fetching' | 'verified' | 'failed'): string {
  switch (stage) {
    case 'requesting':
      return 'Requesting the site over radio…';
    case 'fetching':
      return 'Fetching from the peer over radio…';
    case 'verified':
      return 'Received and verified — opening the page…';
    case 'failed':
      return 'The radio fetch did not complete';
  }
}
