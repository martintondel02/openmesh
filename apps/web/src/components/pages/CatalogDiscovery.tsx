import { useState } from 'react';
import {
  AlertTriangle,
  ArrowRight,
  Ban,
  CheckCircle2,
  Compass,
  EyeOff,
  FlaskConical,
  Loader2,
  RefreshCw,
  Server,
  Settings,
  ShieldQuestion,
  Trash2,
} from 'lucide-react';
import type { PageCatalogHint, PageFailure } from '../../types/pages';
import {
  catalogHintKey,
  catalogHintView,
  visibleCatalogHints,
  type CatalogSiteRecord,
} from '../../lib/pages/catalog';
import { shortSiteKey } from '../../lib/pages/address';
import { cn, formatBytes, formatRelativeTime } from '../../lib/utils';
import { Badge, Button, EmptyState, IconButton } from '../ui/primitives';
import { ConfirmDialog, Modal } from '../ui/overlay';
import { HelpLink, HelpTip } from '../ui/help';

export interface CatalogDiscoveryProps {
  mode: 'live' | 'demo';
  /** True only when the live bridge link is `connected` (demo always counts as available). */
  bridgeConnected: boolean;
  hints: PageCatalogHint[] | null;
  loading: boolean;
  clearing?: boolean;
  failure: PageFailure | null;
  updatedMs: number | null;
  hidden: string[];
  blocked: string[];
  /** Known/cached site records; a verified or demo record supersedes its hint values. */
  verifiedSites: CatalogSiteRecord[] | null;
  advanced?: boolean;
  /** Injectable clock for deterministic tests; defaults to `Date.now()`. */
  nowMs?: number;
  onOpen: (site: string) => void;
  onHide: (site: string) => void;
  onBlock: (site: string) => void;
  onUnhideAll: () => void;
  onUnblock: (site: string) => void;
  onRefresh: () => void;
  onClearBridge: () => void;
  onOpenSettings: () => void;
  onFocusAddress: () => void;
}

/**
 * Discover panel for the v0.9 Public Mesh site catalog (pages-catalog.md §7, §10.3).
 *
 * Every row is an unsigned hint until the user opens it. This component is
 * presentational: it never fetches, never loads page bodies/images and has no effects,
 * so rendering the list can never contact the mesh. Opening invokes the caller's
 * existing `om://` flow, which fetches and verifies the signed manifest only on click.
 */
export function CatalogDiscovery({
  mode,
  bridgeConnected,
  hints,
  loading,
  clearing = false,
  failure,
  updatedMs,
  hidden,
  blocked,
  verifiedSites,
  advanced = false,
  nowMs,
  onOpen,
  onHide,
  onBlock,
  onUnhideAll,
  onUnblock,
  onRefresh,
  onClearBridge,
  onOpenSettings,
  onFocusAddress,
}: CatalogDiscoveryProps) {
  const [clearOpen, setClearOpen] = useState(false);
  const [blockedOpen, setBlockedOpen] = useState(false);
  const now = nowMs ?? Date.now();
  const allHints = hints ?? [];
  const visible = visibleCatalogHints(allHints, { hidden, blocked });
  const views = visible.map((hint) => catalogHintView(hint, verifiedSites, now));
  const hiddenCount = hidden.filter((site) => allHints.some((hint) => hint.site === site)).length;
  const blockedCount = blocked.filter((site) => allHints.some((hint) => hint.site === site)).length;

  if (mode === 'live' && !bridgeConnected && allHints.length === 0) {
    return (
      <EmptyState
        icon={Server}
        title="Connect a bridge to discover sites"
        description="Public site hints are stored by your bridge. You can still open an om:// address you already have; saved pages work offline."
        helpTopic="install"
        className="py-8"
        action={
          <div className="flex flex-wrap items-center justify-center gap-2">
            <Button size="sm" variant="secondary" icon={Settings} onClick={onOpenSettings}>
              Bridge settings
            </Button>
            <Button size="sm" variant="ghost" icon={Compass} onClick={onFocusAddress}>
              Enter an address
            </Button>
          </div>
        }
      />
    );
  }

  const showFailure = Boolean(failure);
  // Before the first list arrives, show progress rather than a misleading empty state.
  const awaitingFirstLoad =
    hints === null && failure === null && (mode === 'demo' || bridgeConnected);
  const showLoading = loading || awaitingFirstLoad;
  const showEmpty = !showLoading && views.length === 0 && !showFailure;

  return (
    <div className="space-y-2">
      <div className="flex items-start gap-1.5 px-1 pt-1">
        <p className="text-3xs font-medium uppercase tracking-[0.12em] text-slate-500">
          Public site catalog
        </p>
        <HelpTip helpKey="pages.catalog" label="Public site catalog" />
        <span className="ml-auto text-3xs text-slate-600">hints only</span>
      </div>
      <p className="px-1 text-3xs leading-relaxed text-slate-500">
        Titles and numbers here are unsigned hints from the Public Mesh. Opening uses the existing site reader: a
        saved page opens instantly; otherwise your bridge fetches and verifies the signed page list. No page or image
        loads before you tap Open. Private sites never appear in a catalog.
      </p>

      {mode === 'demo' ? (
        <div className="rounded-lg border border-amber-400/20 bg-amber-400/[0.06] px-2.5 py-2 text-3xs leading-relaxed text-amber-100/80">
          <p className="flex items-center gap-1.5 font-medium text-amber-200/90">
            <FlaskConical className="h-3 w-3" aria-hidden="true" />
            Example catalog — bundled with the app
          </p>
          <p className="mt-0.5 text-amber-100/65">
            No bridge or radio is used. The two EXAMPLE-only rows show what a hint looks like; only the example site
            has pages to open.
          </p>
        </div>
      ) : !bridgeConnected ? (
        <div className="rounded-lg border border-sky-400/20 bg-sky-400/[0.06] px-2.5 py-2 text-3xs leading-relaxed text-sky-100/80">
          <p className="flex items-center gap-1.5 font-medium text-sky-200/90">
            <Server className="h-3 w-3" aria-hidden="true" />
            Bridge offline — showing hints from this session
          </p>
          <p className="mt-0.5 text-sky-100/65">
            Open still verifies a site when the bridge is back. Nothing new is fetched while it is offline.
          </p>
        </div>
      ) : null}

      {showLoading && allHints.length === 0 ? (
        <div className="flex items-center gap-2 px-2 py-6 text-2xs text-slate-500">
          <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
          Looking for public site hints…
        </div>
      ) : null}

      {showFailure && failure ? (
        <div role="alert" className="rounded-lg border border-amber-400/25 bg-amber-400/[0.06] px-2.5 py-2 text-3xs leading-relaxed text-amber-100/80">
          <p className="flex items-center gap-1.5 font-medium text-amber-200/90">
            <AlertTriangle className="h-3 w-3" aria-hidden="true" />
            {failure.title}
          </p>
          <p className="mt-0.5 text-amber-100/65">{failure.message}</p>
          <div className="mt-1 flex flex-wrap items-center gap-2">
            {failure.retryable !== false ? (
              <button
                type="button"
                onClick={onRefresh}
                className="focus-ring rounded text-3xs font-medium text-amber-200 hover:underline"
              >
                Retry
              </button>
            ) : null}
            <HelpLink topic={failure.helpTopic} className="text-3xs">
              Why?
            </HelpLink>
          </div>
        </div>
      ) : null}

      {views.length > 0 ? (
        <ul className="space-y-1.5">
          {views.map((view) => {
            const exampleOnly = view.hint.exampleOnly === true;
            return (
              <li
                key={view.hint.site}
                className="rounded-xl border border-white/[0.07] bg-white/[0.025] px-2.5 py-2.5"
              >
                <div className="flex items-start gap-2">
                  <span className="mt-0.5 grid h-7 w-7 shrink-0 place-items-center rounded-lg border border-amber-400/20 bg-amber-400/[0.08] text-amber-200">
                    {exampleOnly ? (
                      <FlaskConical className="h-3.5 w-3.5" aria-hidden="true" />
                    ) : (
                      <Compass className="h-3.5 w-3.5" aria-hidden="true" />
                    )}
                  </span>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-start gap-1.5">
                      <p className="min-w-0 flex-1 truncate text-xs font-medium text-slate-200">{view.title}</p>
                    </div>
                    <div className="mt-1 flex flex-wrap items-center gap-1">
                      {view.verified ? (
                        <Badge tone="accent" icon={CheckCircle2}>
                          Checked
                        </Badge>
                      ) : view.demo && view.superseded ? (
                        <Badge tone="amber" icon={FlaskConical}>
                          Example site
                        </Badge>
                      ) : (
                        <Badge tone="amber" icon={ShieldQuestion}>
                          Unverified hint
                        </Badge>
                      )}
                      {view.hint.exampleOnly || (view.hint.demo && !view.superseded) ? (
                        <Badge tone="amber" size="sm">
                          EXAMPLE
                        </Badge>
                      ) : null}
                      {view.claimedVersion !== null ? (
                        <Badge tone="sky" size="sm">
                          Newer version announced
                        </Badge>
                      ) : null}
                      {view.expired ? (
                        <Badge tone="rose" size="sm">
                          Expired
                        </Badge>
                      ) : null}
                    </div>
                    <p className="mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 font-mono text-3xs text-slate-500">
                      <span>{catalogHintKey(view.hint)}</span>
                      <span className="font-sans text-slate-600">v{view.version}</span>
                      <span>{view.pages > 0 ? `${view.pages} page${view.pages === 1 ? '' : 's'}` : 'pages unknown'}</span>
                      <span>{view.bytes > 0 ? formatBytes(view.bytes) : 'size unknown'}</span>
                      <span
                        className={cn(
                          'font-sans',
                          view.expired || view.hint.fresh === false ? 'text-amber-200/80' : 'text-slate-600',
                        )}
                      >
                        {view.freshness}
                      </span>
                    </p>
                    <p className="mt-1 text-3xs text-slate-600">
                      {view.sourceLabel}
                      {view.superseded ? (
                        <>
                          {' · '}
                          <span className="text-emerald-300/80">
                            {view.demo ? 'bundled example values replace the hint' : 'verified values replace the hint'}
                          </span>
                        </>
                      ) : null}
                    </p>
                    {view.hint.description ? (
                      <p className="mt-1 line-clamp-2 text-3xs leading-relaxed text-slate-500">
                        {view.hint.description}
                      </p>
                    ) : null}
                    {view.claimedVersion !== null ? (
                      <p className="mt-1 text-3xs leading-relaxed text-sky-200/80">
                        The catalog claims v{view.claimedVersion}; the checked version is v{view.version}. Open the site
                        to verify any newer copy.
                      </p>
                    ) : null}
                    {exampleOnly ? (
                      <p className="mt-1 text-3xs leading-relaxed text-amber-100/60">
                        EXAMPLE row — there is no site behind this key, so there is nothing to open. It is here to show
                        what a catalog hint looks like.
                      </p>
                    ) : !view.superseded ? (
                      <p className="mt-1 text-3xs leading-relaxed text-slate-500">
                        A hint, not a signed manifest. Open uses the existing reader to fetch and verify the site’s
                        signed page list through your bridge.
                      </p>
                    ) : null}
                  </div>
                </div>

                <div className="mt-2 flex flex-wrap items-center gap-1.5 border-t border-white/[0.05] pt-2">
                  {!exampleOnly ? (
                    <Button
                      size="sm"
                      variant="secondary"
                      icon={ArrowRight}
                      onClick={() => onOpen(view.hint.site)}
                      aria-label={`Open ${view.title}`}
                    >
                      Open
                    </Button>
                  ) : (
                    <span className="text-3xs text-slate-600">Example only</span>
                  )}
                  <span className="ml-auto flex items-center gap-1">
                    <IconButton
                      icon={EyeOff}
                      label={`Hide ${view.title} from Discover`}
                      size="sm"
                      onClick={() => onHide(view.hint.site)}
                    />
                    <IconButton
                      icon={Ban}
                      label={`Block ${view.title} on this device`}
                      size="sm"
                      onClick={() => onBlock(view.hint.site)}
                    />
                  </span>
                </div>

                {advanced ? (
                  <p className="mt-1.5 break-all border-t border-white/[0.05] pt-1.5 font-mono text-3xs text-slate-700">
                    site {view.hint.site}
                    {view.hint.channel ? ` · channel ${view.hint.channel}` : ''}
                    {view.hint.lastSeenMs !== null ? ` • last seen ${formatRelativeTime(view.hint.lastSeenMs, now)}` : ''}
                  </p>
                ) : null}
              </li>
            );
          })}
        </ul>
      ) : null}

      {showEmpty ? (
        <AllFilteredOrEmpty
          hasHints={allHints.length > 0}
          hiddenCount={hiddenCount}
          blockedCount={blockedCount}
          onUnhideAll={onUnhideAll}
          onOpenBlocked={() => setBlockedOpen(true)}
          onRefresh={onRefresh}
          onFocusAddress={onFocusAddress}
        />
      ) : null}

      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 border-t border-white/[0.06] px-1 pt-2">
        <p className="text-3xs text-slate-600">
          {updatedMs !== null ? `List updated ${formatRelativeTime(updatedMs, now)}` : 'Not loaded yet'}
        </p>
        <div className="ml-auto flex items-center gap-1">
          {hiddenCount > 0 ? (
            <button
              type="button"
              onClick={onUnhideAll}
              className="focus-ring rounded text-3xs text-slate-500 hover:text-slate-300"
            >
              Show {hiddenCount} hidden
            </button>
          ) : null}
          {blocked.length > 0 ? (
            <button
              type="button"
              onClick={() => setBlockedOpen(true)}
              className="focus-ring rounded text-3xs text-slate-500 hover:text-slate-300"
            >
              {blockedCount > 0 ? `${blockedCount} blocked` : `${blocked.length} blocked`}
            </button>
          ) : null}
          <Button size="sm" variant="ghost" icon={RefreshCw} loading={loading} onClick={onRefresh}>
            Refresh
          </Button>
        </div>
      </div>

      {mode === 'live' && bridgeConnected ? (
        <div className="flex items-center gap-2 px-1">
          <button
            type="button"
            onClick={() => setClearOpen(true)}
            className="focus-ring inline-flex items-center gap-1 rounded text-3xs font-medium text-slate-400 hover:text-rose-300"
          >
            <Trash2 className="h-3 w-3" aria-hidden="true" />
            Clear bridge catalog
          </button>
          <span className="text-3xs text-slate-700">Hints only — sites and saved pages stay.</span>
        </div>
      ) : null}

      <ConfirmDialog
        open={clearOpen}
        onClose={() => setClearOpen(false)}
        onConfirm={() => {
          setClearOpen(false);
          onClearBridge();
        }}
        busy={clearing}
        title="Clear the bridge catalog?"
        description="This removes the unsigned catalog hints stored by your bridge. It never removes sites, saved pages, cached copies or your local hidden and blocked lists."
        confirmLabel="Clear catalog"
        tone="danger"
        icon={Trash2}
      >
        <p className="text-2xs leading-relaxed text-slate-400">
          New hints can arrive again from the Public Mesh. Opening a site still fetches and verifies its signed
          manifest.
        </p>
      </ConfirmDialog>

      <Modal
        open={blockedOpen}
        onClose={() => setBlockedOpen(false)}
        title="Blocked catalog sites"
        description="These site keys are filtered from Discover on this device. A direct om:// address still works."
        icon={Ban}
        size="sm"
        footer={
          <Button variant="ghost" onClick={() => setBlockedOpen(false)}>
            Close
          </Button>
        }
      >
        {blocked.length === 0 ? (
          <p className="text-2xs text-slate-500">No site keys are blocked.</p>
        ) : (
          <ul className="space-y-1">
            {blocked.map((site) => (
              <li
                key={site}
                className="flex items-center justify-between gap-2 rounded-lg bg-white/[0.02] px-2.5 py-1.5"
              >
                <span className="min-w-0 truncate font-mono text-2xs text-slate-300" title={site}>
                  {shortSiteKey(site)}
                </span>
                <Button size="sm" variant="ghost" onClick={() => onUnblock(site)}>
                  Unblock
                </Button>
              </li>
            ))}
          </ul>
        )}
        <p className="mt-2 text-3xs leading-relaxed text-slate-500">
          Blocking is local and stored in this browser. It does not tell the mesh or the site owner.
        </p>
      </Modal>
    </div>
  );
}

function AllFilteredOrEmpty({
  hasHints,
  hiddenCount,
  blockedCount,
  onUnhideAll,
  onOpenBlocked,
  onRefresh,
  onFocusAddress,
}: {
  hasHints: boolean;
  hiddenCount: number;
  blockedCount: number;
  onUnhideAll: () => void;
  onOpenBlocked: () => void;
  onRefresh: () => void;
  onFocusAddress: () => void;
}) {
  if (hasHints && (hiddenCount > 0 || blockedCount > 0)) {
    return (
      <div className="rounded-xl border border-white/[0.06] bg-white/[0.02] px-2.5 py-3 text-center">
        <p className="text-xs font-medium text-slate-300">All hints are hidden or blocked</p>
        <p className="mt-1 text-3xs leading-relaxed text-slate-500">
          Hiding and blocking only affect Discover on this device. A direct om:// address still works.
        </p>
        <div className="mt-2 flex flex-wrap items-center justify-center gap-2">
          {hiddenCount > 0 ? (
            <Button size="sm" variant="secondary" onClick={onUnhideAll}>
              Show {hiddenCount} hidden
            </Button>
          ) : null}
          {blockedCount > 0 ? (
            <Button size="sm" variant="ghost" onClick={onOpenBlocked}>
              Manage {blockedCount} blocked
            </Button>
          ) : null}
          <Button size="sm" variant="ghost" icon={Compass} onClick={onFocusAddress}>
            Enter an address
          </Button>
        </div>
      </div>
    );
  }

  return (
    <EmptyState
      icon={Compass}
      title="No public sites announced yet"
      description="A catalog is a small list of public site hints heard on the Public Mesh. Private sites never appear here. You can still open an address above; saved pages work offline."
      helpTopic="pages"
      className="py-6"
      action={
        <div className="flex flex-wrap items-center justify-center gap-2">
          <Button size="sm" variant="secondary" icon={RefreshCw} onClick={onRefresh}>
            Refresh
          </Button>
          <Button size="sm" variant="ghost" icon={Compass} onClick={onFocusAddress}>
            Enter an address
          </Button>
        </div>
      }
    />
  );
}
