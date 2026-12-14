import { CheckCircle2, FlaskConical, Info, RefreshCw, ShieldCheck, ShieldQuestion } from 'lucide-react';
import type { PageProvenance, PageSiteUpdate } from '../../types/pages';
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
  onOpenSiteInfo,
  onCheckForNewer,
  onUpdate,
}: {
  provenance: PageProvenance;
  advanced: boolean;
  refreshing?: boolean;
  update?: PageSiteUpdate | null;
  onOpenSiteInfo: () => void;
  onCheckForNewer: () => void;
  onUpdate: () => void;
}) {
  const verified = provenance.verified;
  const demo = provenance.demo;
  const label = verificationLabel(verified, demo);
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
        title="Site details and full site key"
      >
        From site {provenance.shortSite}
        <Info className="h-3 w-3 text-slate-500" aria-hidden="true" />
      </button>

      {verified ? (
        <Badge tone="accent" icon={CheckCircle2}>
          {label}
        </Badge>
      ) : demo ? (
        <Badge tone="amber" icon={FlaskConical}>
          {label}
        </Badge>
      ) : (
        <Badge tone="slate" icon={ShieldQuestion}>
          {label}
        </Badge>
      )}
      <HelpTip helpKey="pages.provenance" label="Checked page provenance" />

      {updateAvailable ? (
        <Badge tone="amber" icon={RefreshCw}>
          Update available
        </Badge>
      ) : null}

      <span className="text-3xs text-slate-500">{sourceText}</span>
      <span className="text-3xs text-slate-600" title="Manifest version for this page body">
        v{provenance.version}
      </span>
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
