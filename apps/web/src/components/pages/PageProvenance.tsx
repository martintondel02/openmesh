import { AlertTriangle, CheckCircle2, FlaskConical, Globe2, Info, RefreshCw, ShieldCheck, ShieldQuestion } from 'lucide-react';
import type { PageMirrorState, PageProvenance, PageSiteUpdate } from '../../types/pages';
import { Badge, Button, IconButton } from '../ui/primitives';
import { HelpTip } from '../ui/help';
import { formatDayLabel, formatRelativeTime } from '../../lib/utils';
import { verificationLabel } from '../../lib/pages/failures';

/**
 * Provenance strip shown on every page (docs/design/pages.md §7.3, §7.5).
 *
 * "Checked" always means *signed by this site key and hash-matched*, never "safe".
 * The full key lives in the site-info sheet; the short form here is display-only.
 *
 * v0.9: when a verified newer manifest exists, a saved page from the older version is
 * labelled as stale and the action becomes an explicit "Update now". It is never shown
 * as the current version and is never replaced silently (pages-deltas.md §8.4).
 */
export function PageProvenanceBar({
  provenance,
  advanced,
  refreshing = false,
  update = null,
  mirrorState = null,
  onOpenSiteInfo,
  onCheckForNewer,
  onUpdate,
}: {
  provenance: PageProvenance;
  advanced: boolean;
  refreshing?: boolean;
  update?: PageSiteUpdate | null;
  /** Bridge-local state for this mirror entry (never signed; fetched separately). */
  mirrorState?: PageMirrorState | null;
  onOpenSiteInfo: () => void;
  onCheckForNewer: () => void;
  onUpdate: () => void;
}) {
  const verified = provenance.verified;
  const demo = provenance.demo;
  const label = verificationLabel(verified, demo);
  const mirror = provenance.mirror
    ? { ...provenance.mirror, ...(mirrorState ?? {}) }
    : null;
  const mirrored = Boolean(mirror) && !demo;
  const mirrorPage =
    mirror?.pages.find((entry) => entry.path === provenance.path) ??
    (mirror?.pages.length === 1 ? mirror.pages[0] : null);
  const mirrorHost = mirrorPage?.sourceHost ?? null;
  const mirrorFetchedMs = mirror?.lastSuccessMs ?? mirror?.lastCheckedMs ?? null;
  const updateAvailable = update?.status === 'update-available';
  const sourceText =
    provenance.storage === 'session'
      ? 'Private · this session only'
      : provenance.fromCache
        ? provenance.cachedAtMs
          ? `Saved ${formatRelativeTime(provenance.cachedAtMs)} · opens offline`
          : 'Saved on this device · opens offline'
        : demo
          ? 'Bundled example · no bridge or radio'
          : provenance.storage === 'none'
            ? 'Not saved — this copy was not checked'
            : 'Fetched from your bridge just now';

  return (
    <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5 border-b border-white/[0.06] bg-white/[0.015] px-4 py-2 sm:px-6">
      <button
        type="button"
        onClick={onOpenSiteInfo}
        className="focus-ring inline-flex items-center gap-1 rounded font-mono text-2xs text-slate-300 underline-offset-2 hover:text-white hover:underline"
        title={mirrored ? 'Mirror site details and full site key' : 'Site details and full site key'}
      >
        {mirrored ? 'Mirror site' : 'From site'} {provenance.shortSite}
        <Info className="h-3 w-3 text-slate-500" aria-hidden="true" />
      </button>

      {mirrored ? (
        <>
          <Badge tone="sky" icon={Globe2}>
            Mirrored copy
          </Badge>
          <span className="min-w-0 text-3xs text-slate-400">
            by <span className="font-medium text-slate-200">{mirror?.operator}</span>
            {mirrorHost ? (
              <>
                {' '}
                from{' '}
                <span
                  className="break-all font-mono text-slate-300"
                  title={mirrorPage?.sourceUrl ?? 'Source address shown in Site info'}
                >
                  {mirrorHost}
                </span>
              </>
            ) : (
              ' — source host not reported'
            )}
            {' · '}
            <span className="text-slate-500">may be out of date</span>
          </span>
          <HelpTip helpKey="pages.mirror" label="Mirrored copy provenance" />
        </>
      ) : !demo && provenance.mirrorUnverified ? (
        <>
          <Badge tone="slate" icon={ShieldQuestion}>
            Provenance could not be verified
          </Badge>
          <span className="text-3xs text-slate-500">
            This copy claims to be mirrored, but its signed source could not be verified. Do not treat it as authored.
          </span>
          <HelpTip helpKey="pages.mirror" label="Unverified mirror provenance" />
        </>
      ) : demo ? (
        <Badge tone="amber" icon={FlaskConical}>
          {label}
        </Badge>
      ) : verified ? (
        <Badge tone="accent" icon={CheckCircle2}>
          {label}
        </Badge>
      ) : (
        <Badge tone="slate" icon={ShieldQuestion}>
          {label}
        </Badge>
      )}
      {!mirrored && (demo || !provenance.mirrorUnverified) ? (
        <HelpTip helpKey="pages.provenance" label="Checked page provenance" />
      ) : null}

      {mirrored && (mirror?.sourceGone || mirror?.stale) ? (
        <Badge tone="amber" icon={AlertTriangle}>
          {mirror?.sourceGone ? 'Source gone — showing saved copy' : 'Source unavailable — showing saved copy'}
        </Badge>
      ) : null}

      {updateAvailable ? (
        <Badge tone="amber" icon={RefreshCw}>
          Update available
        </Badge>
      ) : null}

      {mirrored ? (
        <span className="w-full text-3xs leading-relaxed text-slate-500">
          <span className="font-medium text-slate-400">Mirrored, not authored.</span> The operator saved this copy; it is
          not the original site. “Checked” would mean the mirror signed what it saved — it does not prove the source is
          correct or current.
        </span>
      ) : (
        <span className="text-3xs text-slate-500">{sourceText}</span>
      )}
      <span className="text-3xs text-slate-600" title="Manifest version for this page body">
        v{mirrored ? (mirror?.publishedVersion ?? provenance.version) : provenance.version}
      </span>
      {mirrored ? (
        <span className="text-3xs text-slate-600">
          {mirrorFetchedMs
            ? `Fetched ${formatRelativeTime(mirrorFetchedMs)}`
            : provenance.fromCache && provenance.cachedAtMs
              ? `Saved ${formatRelativeTime(provenance.cachedAtMs)}; fetch time not reported`
              : 'Fetch time not reported'}
          {advanced && mirror?.lastError ? (
            <span className="ml-1 text-amber-200/70">last error: {mirror.lastError}</span>
          ) : null}
        </span>
      ) : null}
      {provenance.stale && update?.availableVersion !== null && update?.availableVersion !== undefined ? (
        <span className="text-3xs text-amber-200/80">
          saved copy is v{provenance.version}; the site offers v{update.availableVersion}
        </span>
      ) : null}
      {provenance.updatedMs !== null ? (
        <span className="hidden text-3xs text-slate-600 sm:inline" title="The site author claims this update time">
          site says updated {formatDayLabel(provenance.updatedMs)}
        </span>
      ) : null}

      <div className="ml-auto flex items-center gap-1">
        {advanced ? (
          <span className="hidden items-center gap-1 font-mono text-3xs text-slate-600 lg:inline-flex">
            <ShieldCheck className="h-3 w-3" aria-hidden="true" />
            {provenance.site.slice(0, 12)}…
          </span>
        ) : null}
        <IconButton icon={Info} label="Site info" size="sm" onClick={onOpenSiteInfo} />
        <Button
          size="sm"
          variant={updateAvailable ? 'primary' : 'ghost'}
          icon={RefreshCw}
          loading={refreshing}
          onClick={updateAvailable ? onUpdate : onCheckForNewer}
          title={
            updateAvailable
              ? 'Fetch only the changed saved pages, then replace them after the bridge verifies them'
              : 'Ask the bridge whether a newer version exists (uses radio time only if a page must be fetched)'
          }
        >
          {updateAvailable ? 'Update now' : 'Check for newer'}
        </Button>
      </div>
    </div>
  );
}
