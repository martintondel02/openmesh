import { AlertTriangle, CheckCircle2, Globe2, Loader2, RefreshCw, Server, ShieldQuestion } from 'lucide-react';
import { useState } from 'react';
import type { PageFailure } from '../../types/pages';
import type { MirrorStatus } from '../../types/mirror';
import { Badge, IconButton } from '../ui/primitives';
import { ConfirmDialog } from '../ui/overlay';
import { HelpLink, HelpTip } from '../ui/help';
import { CopyButton } from '../ui/signals';
import { shortSiteKey } from '../../lib/pages/address';
import {
  MIRROR_EMPTY_EXPLANATION,
  MIRROR_OFF_EXPLANATION,
  mirrorEntryHealth,
  mirrorEntryHealthLabel,
  mirrorRefreshConfirmation,
} from '../../lib/pages/mirror';
import { formatRelativeTime } from '../../lib/utils';

/**
 * Compact mirror status card for the Pages screen (`pages-mirroring.md` §7.5, §9).
 *
 * Only rendered while a live bridge is connected; demo mode shows no card. Every state
 * has a next action: retry, read help, open bridge settings, or (with a confirmation)
 * refresh one entry. Mirroring is off by default and the card never presents it as
 * automatic.
 */
export function MirrorStatusCard({
  status,
  loading,
  failure,
  refreshing,
  advanced,
  onRetry,
  onRefresh,
  onOpenHelp,
  onOpenSettings,
}: {
  status: MirrorStatus | null;
  loading: boolean;
  failure: PageFailure | null;
  /** Entry id being refreshed, `'all'`, or null. */
  refreshing: string | null;
  advanced: boolean;
  onRetry: () => void;
  onRefresh: (entryId?: string) => void;
  onOpenHelp: (topic?: string) => void;
  onOpenSettings: () => void;
}) {
  const [confirmTarget, setConfirmTarget] = useState<string | 'all' | null>(null);
  const refreshingEntry = (entryId?: string) => (refreshing === 'all' ? true : refreshing === entryId);
  const busy = refreshing !== null;
  const targetEntry =
    confirmTarget && confirmTarget !== 'all'
      ? status?.entries.find((entry) => entry.id === confirmTarget) ?? null
      : null;
  const confirmCopy = mirrorRefreshConfirmation(targetEntry, confirmTarget === 'all');

  const confirmRefresh = () => {
    if (confirmTarget === null) return;
    if (confirmTarget === 'all') onRefresh();
    else onRefresh(confirmTarget);
    setConfirmTarget(null);
  };

  return (
    <section
      aria-label="OpenWeb mirror status"
      className="mx-2 mb-2 rounded-xl border border-white/[0.07] bg-white/[0.02] px-2.5 py-2"
    >
      <div className="flex items-center gap-2">
        <Globe2 className="h-3.5 w-3.5 shrink-0 text-sky-300" aria-hidden="true" />
        <h3 className="min-w-0 flex-1 text-2xs font-semibold text-slate-200">
          Mirror status
          <HelpTip helpKey="pages.mirror" label="OpenWeb mirror status" />
        </h3>
        {status ? (
          <Badge tone={status.enabled ? 'sky' : 'slate'} size="sm">
            {status.enabled ? 'on' : 'off'}
          </Badge>
        ) : null}
        {status?.enabled && status.entries.some((entry) => entry.enabled) ? (
          <IconButton
            icon={RefreshCw}
            label="Refresh all mirror entries"
            size="sm"
            disabled={busy || loading}
            onClick={() => setConfirmTarget('all')}
          />
        ) : null}
      </div>

      {loading && !status ? (
        <p className="mt-1.5 flex items-center gap-1.5 text-3xs text-slate-500">
          <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />
          Reading mirror status…
        </p>
      ) : failure && !status ? (
        <div className="mt-1.5 text-3xs leading-relaxed text-amber-100/80">
          <p className="flex items-center gap-1.5 font-medium text-amber-200/90">
            <AlertTriangle className="h-3 w-3 shrink-0" aria-hidden="true" />
            {failure.title}
          </p>
          <p className="mt-0.5 text-slate-400">{failure.message}</p>
          <div className="mt-1 flex flex-wrap items-center gap-2">
            {failure.retryable ? (
              <button
                type="button"
                onClick={onRetry}
                className="focus-ring rounded text-3xs font-medium text-slate-200 hover:underline"
              >
                Retry
              </button>
            ) : null}
            {failure.kind === 'offline' || failure.kind === 'unauthorized' || failure.kind === 'unsupported' ? (
              <button
                type="button"
                onClick={onOpenSettings}
                className="focus-ring rounded text-3xs font-medium text-slate-300 hover:underline"
              >
                Bridge settings
              </button>
            ) : null}
            <button
              type="button"
              onClick={() => onOpenHelp(failure.helpTopic)}
              className="focus-ring rounded text-3xs font-medium text-slate-300 hover:underline"
            >
              Read help
            </button>
          </div>
        </div>
      ) : status ? (
        <>
          {failure ? (
            <p className="mt-1.5 rounded border border-amber-400/20 bg-amber-400/[0.05] px-2 py-1 text-3xs leading-relaxed text-amber-100/80">
              {failure.title} — {failure.message}
            </p>
          ) : null}
          {!status.enabled ? (
            status.configuredEnabled ? (
              <div className="mt-1.5 rounded border border-amber-400/20 bg-amber-400/[0.05] px-2 py-1 text-3xs leading-relaxed text-amber-100/80">
                <p className="font-medium text-amber-200/90">
                  Mirroring is configured on, but this bridge is not fetching.
                </p>
                {status.keyError ? (
                  <p className="mt-0.5">
                    Mirror key: {status.keyError.message ?? status.keyError.code ?? 'not available'} Nothing is fetched
                    until the operator key file is configured (ADR-0014) and the key can be created or opened.
                  </p>
                ) : status.loadError ? (
                  <p className="mt-0.5">
                    Config: {status.loadError.message ?? status.loadError.code ?? 'could not be loaded'} The previous
                    working policy stays in force; retry after fixing the bridge config.
                  </p>
                ) : (
                  <p className="mt-0.5">
                    No mirror key or load error was reported. Check the bridge mirror status and log; no source is fetched
                    while this state is off.
                  </p>
                )}
              </div>
            ) : (
              <p className="mt-1.5 text-3xs leading-relaxed text-slate-500">{MIRROR_OFF_EXPLANATION}</p>
            )
          ) : null}

          <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-3xs text-slate-500">
            <span className="inline-flex items-center gap-1 font-mono text-slate-400">
              <Server className="h-3 w-3" aria-hidden="true" />
              {status.siteKey ? shortSiteKey(status.siteKey) : 'no mirror key yet'}
            </span>
            {status.siteKey ? <CopyButton value={status.siteKey} label="Copy mirror site key" size="sm" variant="surface" /> : null}
            {status.versionCounter !== null && status.versionCounter > 0 ? (
              <span>published v{status.versionCounter}</span>
            ) : null}
            {advanced && status.operator ? <span>operator {status.operator}</span> : null}
            {advanced && status.keyError ? (
              <span className="text-amber-200/70">key error {status.keyError.code ?? 'unknown'}</span>
            ) : null}
            {advanced && status.loadError ? (
              <span className="text-amber-200/70">load error {status.loadError.code ?? 'unknown'}</span>
            ) : null}
            {advanced && status.allowHosts.length > 0 ? (
              <span className="break-all">allowlist {status.allowHosts.join(', ')}</span>
            ) : null}
          </div>

          {status.stateError ? (
            <p className="mt-1 text-3xs leading-relaxed text-amber-200/80">
              Entry state could not be read: {status.stateError}. The config above is still usable; refresh starts no
              fetch until the bridge accepts it.
            </p>
          ) : null}

          {status.entries.length === 0 ? (
            <p className="mt-1.5 text-3xs leading-relaxed text-slate-500">{MIRROR_EMPTY_EXPLANATION}</p>
          ) : (
            <ul className="mt-1.5 space-y-1">
              {status.entries.map((entry) => {
                const health = status.enabled ? mirrorEntryHealth(entry) : 'disabled';
                const tone: 'accent' | 'amber' | 'sky' | 'slate' =
                  health === 'ok'
                    ? 'accent'
                    : health === 'stale' || health === 'source-gone' || health === 'error'
                      ? 'amber'
                      : health === 'never-checked'
                        ? 'sky'
                        : 'slate';
                return (
                  <li key={entry.id} className="rounded-lg border border-white/[0.05] bg-white/[0.015] px-2 py-1.5">
                    <div className="flex items-center gap-1.5">
                      <span className="min-w-0 flex-1 truncate font-mono text-3xs text-slate-300" title={entry.sourceUrl}>
                        /{entry.path}
                      </span>
                      <Badge
                        tone={tone}
                        size="sm"
                        icon={health === 'ok' ? CheckCircle2 : health === 'state-unavailable' ? ShieldQuestion : undefined}
                      >
                        {mirrorEntryHealthLabel({ ...entry, enabled: status.enabled ? entry.enabled : false })}
                      </Badge>
                      <IconButton
                        icon={RefreshCw}
                        label={`Refresh mirror entry ${entry.id}`}
                        size="sm"
                        disabled={busy || !status.enabled || !entry.enabled}
                        onClick={() => setConfirmTarget(entry.id)}
                      />
                    </div>
                    <div className="mt-0.5 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-3xs text-slate-500">
                      <span className="truncate font-mono text-slate-400">{entry.sourceHost ?? 'source host unavailable'}</span>
                      {entry.hasState ? (
                        <>
                          <span>
                            {entry.lastSuccessMs
                              ? `checked ${formatRelativeTime(entry.lastSuccessMs)} ago`
                              : entry.lastCheckedMs
                                ? `last tried ${formatRelativeTime(entry.lastCheckedMs)} ago`
                                : 'not checked yet'}
                          </span>
                          {entry.publishedVersion !== null ? <span>v{entry.publishedVersion}</span> : null}
                          {entry.consecutiveFailures > 0 ? (
                            <span className="text-amber-200/75">{entry.consecutiveFailures} failure(s)</span>
                          ) : null}
                        </>
                      ) : (
                        <span>state unavailable</span>
                      )}
                      {advanced && entry.lastError ? (
                        <span className="break-all text-amber-200/70">error {entry.lastError}</span>
                      ) : entry.lastError ? (
                        <span className="text-amber-200/70">last refresh failed</span>
                      ) : null}
                      {refreshingEntry(entry.id) ? (
                        <span className="inline-flex items-center gap-1 text-sky-200/85">
                          <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />
                          refreshing…
                        </span>
                      ) : null}
                    </div>
                  </li>
                );
              })}
            </ul>
          )}

          {advanced && status.limits ? (
            <p className="mt-1 text-3xs leading-relaxed text-slate-600">
              limits: {status.limits.maxPages ?? '?'} pages · {status.limits.maxOutputBytes ?? '?'} B output ·{' '}
              {status.limits.defaultRefreshS ?? '?'} s default refresh · {status.limits.maxVersions ?? '?'} versions
            </p>
          ) : null}

          <div className="mt-1 flex flex-wrap items-center gap-2">
            <HelpLink topic="pages" className="text-3xs">
              How mirroring works
            </HelpLink>
            {!status.enabled ? (
              <button
                type="button"
                onClick={() => onOpenHelp('pages')}
                className="focus-ring rounded text-3xs font-medium text-slate-300 hover:underline"
              >
                Setup guidance
              </button>
            ) : null}
            {status.enabled && status.entries.length > 0 ? (
              <button
                type="button"
                onClick={() => setConfirmTarget('all')}
                disabled={busy}
                className="focus-ring rounded text-3xs font-medium text-slate-300 hover:underline disabled:opacity-50"
              >
                Refresh all due
              </button>
            ) : null}
          </div>
        </>
      ) : (
        <p className="mt-1.5 text-3xs text-slate-500">Mirror status is not available.</p>
      )}

      <ConfirmDialog
        open={confirmTarget !== null}
        onClose={() => setConfirmTarget(null)}
        onConfirm={confirmRefresh}
        busy={busy}
        title={confirmCopy.title}
        description={confirmCopy.description}
        confirmLabel={confirmCopy.confirmLabel}
        tone="primary"
        icon={RefreshCw}
      >
        <p className="text-2xs leading-relaxed text-slate-400">{confirmCopy.body}</p>
      </ConfirmDialog>
    </section>
  );
}
