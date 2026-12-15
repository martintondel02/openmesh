import { AlertTriangle, CheckCircle2, Loader2, Radio, RefreshCw } from 'lucide-react';
import type { FetchPeerCandidate, PageFetchProgress, PageFetchTarget } from '../../types/pages';
import { fetchStageLabel } from '../../lib/pages/fetch';
import { Button } from '../ui/primitives';
import { HelpLink } from '../ui/help';
import { cn } from '../../lib/utils';

export interface FetchOverRadioProps {
  target: PageFetchTarget;
  progress: PageFetchProgress | null;
  /** Known nodes heard recently, best first (direct neighbours first). */
  peers: FetchPeerCandidate[];
  selectedPeer: string | null;
  bridgeConnected: boolean;
  onSelectPeer: (nodeId: string) => void;
  onFetch: () => void;
  className?: string;
}

/**
 * Explicit flow-C pull panel for a missing/not-cached site or page.
 *
 * It never starts a fetch by itself: the user picks a known peer and presses the
 * button. Progress comes from `page_fetch_progress` WS events; failures explain the
 * next action (choose another peer, wait, retry) and never replace saved pages.
 */
export function FetchOverRadio({
  target,
  progress,
  peers,
  selectedPeer,
  bridgeConnected,
  onSelectPeer,
  onFetch,
  className,
}: FetchOverRadioProps) {
  const matching = progress && progress.site === target.site ? progress : null;
  const busy = matching?.stage === 'requesting' || matching?.stage === 'fetching';
  const failed = matching?.stage === 'failed' ? matching.failure : null;
  const noun = target.path ? 'page' : 'site';

  return (
    <section
      aria-label={`Fetch ${noun} over radio`}
      className={cn(
        'mx-4 my-3 rounded-xl border border-sky-400/20 bg-sky-400/[0.05] px-3 py-2.5 text-xs sm:mx-6',
        className,
      )}
    >
      <div className="flex items-start gap-2">
        <span className="mt-0.5 grid h-7 w-7 shrink-0 place-items-center rounded-lg border border-sky-400/20 bg-sky-400/10 text-sky-200">
          <Radio className="h-3.5 w-3.5" aria-hidden="true" />
        </span>
        <div className="min-w-0 flex-1">
          <p className="font-medium text-sky-100">Fetch over radio</p>
          <p className="mt-0.5 text-2xs leading-relaxed text-sky-100/70">
            This {noun} is not saved on your bridge yet. Ask a known node that has it to send the signed copy over
            radio. This uses airtime and only starts when you press the button.
          </p>

          {!bridgeConnected ? (
            <p role="status" className="mt-1.5 text-2xs leading-relaxed text-amber-100/85">
              Connect the bridge to fetch over radio. Saved pages still open offline; reconnect and try again.
            </p>
          ) : peers.length === 0 ? (
            <p role="status" className="mt-1.5 text-2xs leading-relaxed text-amber-100/85">
              No known node is online right now. Wait for a node announce (nodes heard in the last 10 minutes are
              offered here), then try again. You can still read saved pages and open a saved copy.
            </p>
          ) : (
            <div className="mt-1.5 flex flex-wrap items-center gap-2">
              <label htmlFor="fetch-over-radio-peer" className="text-2xs text-slate-400">
                Ask peer
              </label>
              <select
                id="fetch-over-radio-peer"
                aria-label="Peer to ask over radio"
                value={selectedPeer ?? ''}
                onChange={(event) => onSelectPeer(event.target.value)}
                disabled={busy}
                className="focus-ring h-8 min-w-0 max-w-full rounded-lg border border-white/10 bg-ink-950/60 px-2 text-2xs text-slate-200 disabled:opacity-50"
              >
                {peers.map((peer) => (
                  <option key={peer.nodeId} value={peer.nodeId}>
                    {peer.name} · {peer.hops} {peer.hops === 1 ? 'hop' : 'hops'} · {peer.nodeId.slice(0, 8)}…
                  </option>
                ))}
              </select>
              <Button
                size="sm"
                variant="secondary"
                icon={busy ? Loader2 : RefreshCw}
                onClick={onFetch}
                disabled={busy || !selectedPeer}
              >
                {busy ? 'Fetching…' : 'Fetch over radio'}
              </Button>
            </div>
          )}

          {matching && matching.stage !== 'failed' ? (
            <div role="status" className="mt-1.5 flex items-start gap-1.5 text-2xs leading-relaxed text-sky-100/85">
              {matching.stage === 'verified' ? (
                <CheckCircle2 className="mt-0.5 h-3 w-3 shrink-0 text-emerald-300" aria-hidden="true" />
              ) : (
                <Loader2 className="mt-0.5 h-3 w-3 shrink-0 animate-spin" aria-hidden="true" />
              )}
              <span>
                {fetchStageLabel(matching.stage)}
                {matching.stage === 'requesting' || matching.stage === 'fetching' ? (
                  <span className="block text-sky-100/55">
                    The bridge waits up to 20 seconds for an answer. You can keep reading saved pages meanwhile.
                  </span>
                ) : null}
              </span>
            </div>
          ) : null}

          {failed ? (
            <div role="alert" className="mt-1.5 rounded-lg border border-amber-400/25 bg-amber-400/[0.06] px-2.5 py-2 text-2xs leading-relaxed text-amber-100/85">
              <p className="flex items-center gap-1.5 font-medium text-amber-200/90">
                <AlertTriangle className="h-3 w-3 shrink-0" aria-hidden="true" />
                {failed.title}
              </p>
              <p className="mt-0.5 text-amber-100/70">{failed.message}</p>
              {peers.length > 0 ? (
                <button
                  type="button"
                  onClick={onFetch}
                  disabled={!selectedPeer}
                  className="focus-ring mt-1 inline-flex items-center gap-1 rounded px-1 py-0.5 font-medium text-amber-200 hover:bg-amber-400/10"
                >
                  <RefreshCw className="h-2.5 w-2.5" aria-hidden="true" />
                  Try again
                </button>
              ) : null}
              <span className="block text-amber-100/50">
                Saved pages are unchanged. Nothing was fetched automatically.
              </span>
            </div>
          ) : null}

          <HelpLink topic="pages" className="mt-1 text-3xs">
            How fetching works
          </HelpLink>
        </div>
      </div>
    </section>
  );
}
