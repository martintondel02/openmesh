import { useEffect, useMemo, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import {
  AlertTriangle,
  ArrowRight,
  BookOpen,
  CheckCircle2,
  ChevronRight,
  Compass,
  FlaskConical,
  Globe2,
  HardDrive,
  Inbox,
  Loader2,
  RefreshCw,
  Server,
  ShieldAlert,
  ShieldCheck,
  ShieldQuestion,
  Trash2,
  X,
} from 'lucide-react';
import { useAppStore } from '../store/app';
import { Badge, Button, EmptyState, IconButton, SegmentedControl } from '../components/ui/primitives';
import { ConfirmDialog, Modal } from '../components/ui/overlay';
import { HelpLink, HelpTip } from '../components/ui/help';
import { CopyButton } from '../components/ui/signals';
import { PageRenderer } from '../components/pages/PageRenderer';
import { PageProvenanceBar } from '../components/pages/PageProvenance';
import { MirrorStatusCard } from '../components/pages/MirrorStatusCard';
import { CatalogDiscovery } from '../components/pages/CatalogDiscovery';
import { FetchOverRadio } from '../components/pages/FetchOverRadio';
import { formatOmAddress, parseOmAddress, shortSiteKey } from '../lib/pages/address';
import { fetchPeerCandidates } from '../lib/pages/fetch';
import { reconcileMirrorProvenance, mirrorProvenanceFromStatus } from '../lib/pages/mirror';
import { EXAMPLE_SITE_EXPLANATION, MIRRORED_COPY_EXPLANATION, VERIFICATION_EXPLANATION } from '../lib/pages/failures';
import { DEMO_FIXTURE_TEST_KEY_NOTE, DEMO_SITE_INDEX, DEMO_SITE_KEY } from '../lib/pages/demo';
import { cn } from '../lib/utils';
import type { PageFailure, PageMirrorProvenance, PageSiteSummary } from '../types/pages';

/**
 * OpenWeb Pages screen (v0.8).
 *
 * In-app `om://` address bar + site catalog + native page renderer. Navigation is
 * explicit (never auto-fetch), saved pages open offline with zero radio use, and every
 * empty/error state offers a next action. Reachable from the nav rail, the shell
 * `om://` button, `/pages` and `?site=<key>&path=<page>`.
 */
export function PagesScreen() {
  const uiMode = useAppStore((state) => state.uiMode);
  const mode = useAppStore((state) => state.mode);
  const connection = useAppStore((state) => state.connection);
  const config = useAppStore((state) => state.config);
  const sites = useAppStore((state) => state.pagesSites);
  const sitesLoading = useAppStore((state) => state.pagesSitesLoading);
  const sitesFailure = useAppStore((state) => state.pagesSitesFailure);
  const sitesCacheOnly = useAppStore((state) => state.pagesSitesCacheOnly);
  const activeSite = useAppStore((state) => state.pagesActiveSite);
  const activePage = useAppStore((state) => state.pagesActivePage);
  const activeDocument = useAppStore((state) => state.pagesActiveDocument);
  const provenance = useAppStore((state) => state.pagesActiveProvenance);
  const activeAddress = useAppStore((state) => state.pagesActiveAddress);
  const pageLoading = useAppStore((state) => state.pagesPageLoading);
  const pageFailure = useAppStore((state) => state.pagesPageFailure);
  const fetchProgress = useAppStore((state) => state.pagesFetch);
  const fetchTarget = useAppStore((state) => state.pagesFetchTarget);
  const confirmAddress = useAppStore((state) => state.pagesConfirmAddress);
  const nodes = useAppStore((state) => state.nodes);
  const ownNodeId = useAppStore((state) => state.ownNodeId);
  const cache = useAppStore((state) => state.pagesCache);
  const bridgeCache = useAppStore((state) => state.pagesBridgeCache);
  const bridgeCacheFailure = useAppStore((state) => state.pagesBridgeCacheFailure);
  const cacheLoading = useAppStore((state) => state.pagesCacheLoading);
  const pagesUpdates = useAppStore((state) => state.pagesUpdates);
  const catalogHints = useAppStore((state) => state.pagesCatalog);
  const catalogUpdatedMs = useAppStore((state) => state.pagesCatalogUpdatedMs);
  const catalogLoading = useAppStore((state) => state.pagesCatalogLoading);
  const catalogFailure = useAppStore((state) => state.pagesCatalogFailure);
  const catalogClearing = useAppStore((state) => state.pagesCatalogClearing);
  const catalogHidden = useAppStore((state) => state.pagesCatalogHidden);
  const catalogBlocked = useAppStore((state) => state.pagesCatalogBlocked);
  const mirror = useAppStore((state) => state.pagesMirror);
  const mirrorLoading = useAppStore((state) => state.pagesMirrorLoading);
  const mirrorFailure = useAppStore((state) => state.pagesMirrorFailure);
  const mirrorRefreshing = useAppStore((state) => state.pagesMirrorRefreshing);

  const openPageAddress = useAppStore((state) => state.openPageAddress);
  const loadPagesCatalog = useAppStore((state) => state.loadPagesCatalog);
  const hideCatalogHint = useAppStore((state) => state.hideCatalogHint);
  const blockCatalogHint = useAppStore((state) => state.blockCatalogHint);
  const unhideAllCatalogHints = useAppStore((state) => state.unhideAllCatalogHints);
  const unblockCatalogHint = useAppStore((state) => state.unblockCatalogHint);
  const clearBridgeCatalog = useAppStore((state) => state.clearBridgeCatalog);
  const loadPagesMirror = useAppStore((state) => state.loadPagesMirror);
  const refreshPagesMirror = useAppStore((state) => state.refreshPagesMirror);
  const openPageAt = useAppStore((state) => state.openPageAt);
  const startPageFetch = useAppStore((state) => state.startPageFetch);
  const requestConfirmOpenPage = useAppStore((state) => state.requestConfirmOpenPage);
  const clearConfirmOpenPage = useAppStore((state) => state.clearConfirmOpenPage);
  const loadPageImage = useAppStore((state) => state.loadPageImage);
  const loadPagesSites = useAppStore((state) => state.loadPagesSites);
  const checkPagesUpdate = useAppStore((state) => state.checkPagesUpdate);
  const updatePagesSite = useAppStore((state) => state.updatePagesSite);
  const loadPagesCache = useAppStore((state) => state.loadPagesCache);
  const clearPagesCache = useAppStore((state) => state.clearPagesCache);
  const consumePagesAddressFocus = useAppStore((state) => state.consumePagesAddressFocus);
  const focusAddress = useAppStore((state) => state.pagesFocusAddress);
  const openHelp = useAppStore((state) => state.openHelp);
  const setScreen = useAppStore((state) => state.setScreen);

  const advanced = uiMode === 'advanced';
  const [asideTab, setAsideTab] = useState<'sites' | 'discover'>('discover');
  const [addressInput, setAddressInput] = useState(activeAddress ?? '');
  const [fetchPeer, setFetchPeer] = useState<string | null>(null);
  const [siteInfoOpen, setSiteInfoOpen] = useState(false);
  const [clearOpen, setClearOpen] = useState(false);
  const [cacheInfoOpen, setCacheInfoOpen] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const bootstrapped = useRef(false);

  useEffect(() => {
    if (activeAddress) setAddressInput(activeAddress);
  }, [activeAddress]);

  useEffect(() => {
    if (connection === 'idle' || connection === 'connecting') return;
    void loadPagesSites();
    void loadPagesCache();
    void loadPagesCatalog();
  }, [connection, mode, loadPagesSites, loadPagesCache, loadPagesCatalog]);

  // Mirror status is bridge-local metadata: read it only while a live bridge is
  // connected, and never in demo mode (demo content is Example, not a mirror).
  useEffect(() => {
    if (connection === 'connected' && mode !== 'demo') void loadPagesMirror();
  }, [connection, mode, loadPagesMirror]);

  // Deep link (?site=<key>&path=<page>) or the bundled demo example, once per visit.
  useEffect(() => {
    if (bootstrapped.current) return;
    if (connection === 'idle' || connection === 'connecting') return;
    bootstrapped.current = true;
    if (useAppStore.getState().pagesActiveAddress) return;
    try {
      const params = new URLSearchParams(window.location.search);
      const site = params.get('site');
      if (site) {
        const page = params.get('path');
        void openPageAddress(page ? `om://${site}/${page}` : `om://${site}`);
        return;
      }
    } catch {
      // Sandboxed webview without URL access: demo still works, live needs an address.
    }
    if (mode === 'demo') void openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX);
  }, [connection, mode, openPageAddress, openPageAt]);

  useEffect(() => {
    if (!focusAddress) return;
    inputRef.current?.focus();
    inputRef.current?.select();
    consumePagesAddressFocus();
  }, [focusAddress, consumePagesAddressFocus]);

  const parsedInput = useMemo(() => (addressInput.trim() ? parseOmAddress(addressInput) : null), [addressInput]);
  const fetchPeers = useMemo(
    () => fetchPeerCandidates(nodes, ownNodeId, Date.now()),
    [nodes, ownNodeId],
  );
  useEffect(() => {
    if (fetchPeers.length === 0) {
      setFetchPeer(null);
      return;
    }
    if (!fetchPeer || !fetchPeers.some((peer) => peer.nodeId === fetchPeer)) {
      setFetchPeer(fetchPeers[0].nodeId);
    }
  }, [fetchPeer, fetchPeers]);
  const addressFailure =
    pageFailure?.kind === 'invalid-address' || pageFailure?.kind === 'invalid-path' ? pageFailure : null;
  const contentFailure = pageFailure && !addressFailure ? pageFailure : null;
  const activeFailure = activeDocument ? pageFailure : contentFailure;
  const showFetchPanel = Boolean(
    mode !== 'demo' &&
      fetchTarget &&
      activeFailure &&
      (activeFailure.kind === 'site-not-found' || activeFailure.kind === 'not-cached'),
  );
  const fetchPanel =
    showFetchPanel && fetchTarget ? (
      <FetchOverRadio
        target={fetchTarget}
        progress={fetchProgress}
        peers={fetchPeers}
        selectedPeer={fetchPeer}
        bridgeConnected={connection === 'connected'}
        onSelectPeer={setFetchPeer}
        onFetch={() => {
          if (fetchPeer) void startPageFetch(fetchTarget.site, fetchTarget.path, fetchPeer);
        }}
      />
    ) : null;
  const activeUpdate = activeSite ? pagesUpdates[activeSite.site] ?? null : null;
  const activeUpdateAvailable = activeUpdate?.status === 'update-available';

  // Signed provenance is authoritative. The live bridge mirror registry is a documented
  // fallback while a bridge build does not expose the signed map on site detail; when both
  // are present they must agree, or the page is labelled "Provenance could not be verified".
  const registryMirror = useMemo<PageMirrorProvenance | null>(
    () => (mirror ? mirrorProvenanceFromStatus(mirror, activeSite?.site ?? '', activePage?.path) : null),
    [activeSite?.site, activePage?.path, mirror],
  );
  const reconciledMirror = reconcileMirrorProvenance(activeSite?.mirror, registryMirror);
  const mirrorMismatch = reconciledMirror.mismatch;
  const activeMirror = reconciledMirror.mirror;
  const displayProvenance = provenance
    ? {
        ...provenance,
        mirror: activeMirror,
        mirrorUnverified: provenance.mirrorUnverified === true || mirrorMismatch,
      }
    : null;
  const activeMirrorPage =
    activeMirror && activePage
      ? (activeMirror.pages.find((entry) => entry.path === activePage.path) ?? null)
      : null;
  const activeMirrorState =
    activeMirror && mirror && mirror.siteKey === activeSite?.site && activePage
      ? (mirror.entries.find((entry) => entry.path === activePage.path) ?? null)
      : null;

  const updateAvailableFor = (site: string): { update: boolean; stalePages: number } => {
    const fromState = pagesUpdates[site]?.status === 'update-available';
    const fromCache = cache.siteVersions.find((entry) => entry.site === site);
    return {
      update: fromState || fromCache?.updateAvailable === true,
      stalePages: fromCache?.stalePages ?? 0,
    };
  };

  const submitAddress = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const value = addressInput.trim();
    if (!value) {
      inputRef.current?.focus();
      return;
    }
    void openPageAddress(value);
  };

  const openCatalogEntry = (entry: PageSiteSummary) => {
    void openPageAt(entry.site, entry.index || 'index');
  };

  /** Catalog hints use the existing address flow, which fetches and verifies the manifest. */
  const openCatalogHint = (site: string) => {
    void openPageAddress(formatOmAddress(site));
  };

  const refreshAside = () => {
    if (asideTab === 'discover') {
      void loadPagesCatalog({ fresh: true });
      return;
    }
    void loadPagesSites();
    void loadPagesCache();
  };

  const retry = () => {
    if (activeAddress) void openPageAddress(activeAddress);
    else if (addressInput.trim()) void openPageAddress(addressInput.trim());
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden lg:flex-row">
      {/* Site catalog */}
      <aside className="flex w-full shrink-0 flex-col border-b border-white/[0.06] bg-ink-925/40 lg:w-[306px] lg:border-b-0 lg:border-r">
        <div className="px-4 py-3">
          <div className="flex items-center gap-2">
            <div className="min-w-0 flex-1">
              <h2 className="flex items-center gap-1.5 text-[13px] font-semibold text-slate-100">
                {asideTab === 'discover' ? 'Discover' : 'Mesh sites'}
                <HelpTip
                  helpKey={asideTab === 'discover' ? 'pages.catalog' : 'pages.address'}
                  label={asideTab === 'discover' ? 'Public site catalog' : 'Mesh site addresses'}
                />
              </h2>
              <p className="mt-0.5 truncate text-3xs text-slate-500">
                {asideTab === 'discover'
                  ? mode === 'demo'
                    ? 'Bundled hints — no bridge needed'
                    : 'Unsigned Public Mesh hints'
                  : mode === 'demo'
                    ? 'Bundled example — no bridge needed'
                    : 'Known to this bridge, plus saved pages'}
              </p>
            </div>
            <IconButton
              icon={RefreshCw}
              label={asideTab === 'discover' ? 'Refresh public site hints' : 'Refresh mesh sites'}
              size="sm"
              onClick={refreshAside}
            />
          </div>
          <SegmentedControl<'sites' | 'discover'>
            value={asideTab}
            onChange={setAsideTab}
            ariaLabel="Sites or Discover"
            className="mt-2"
            options={[
              { value: 'sites', label: 'Sites', icon: HardDrive, count: sites?.length },
              { value: 'discover', label: 'Discover', icon: Compass, count: catalogHints?.length },
            ]}
          />
        </div>

        <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
          {asideTab === 'discover' ? (
            <div className="pt-1">
              <CatalogDiscovery
                mode={mode}
                bridgeConnected={connection === 'connected'}
                hints={catalogHints}
                loading={catalogLoading}
                clearing={catalogClearing}
                failure={catalogFailure}
                updatedMs={catalogUpdatedMs}
                hidden={catalogHidden}
                blocked={catalogBlocked}
                verifiedSites={sites}
                advanced={advanced}
                onOpen={openCatalogHint}
                onHide={hideCatalogHint}
                onBlock={blockCatalogHint}
                onUnhideAll={unhideAllCatalogHints}
                onUnblock={unblockCatalogHint}
                onRefresh={() => void loadPagesCatalog({ fresh: true })}
                onClearBridge={() => void clearBridgeCatalog()}
                onOpenSettings={() => setScreen('settings')}
                onFocusAddress={() => {
                  inputRef.current?.focus();
                  inputRef.current?.select();
                }}
              />
            </div>
          ) : (
            <>
          {sitesLoading && !sites ? (
            <div className="flex items-center gap-2 px-2 py-6 text-2xs text-slate-500">
              <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
              Looking for mesh sites…
            </div>
          ) : null}

          {sitesFailure && sitesCacheOnly ? (
            <div className="mx-1 mb-2 rounded-lg border border-amber-400/20 bg-amber-400/[0.06] px-2.5 py-2 text-3xs leading-relaxed text-amber-200/85">
              <div className="flex items-center gap-1.5 font-medium">
                <AlertTriangle className="h-3 w-3" aria-hidden="true" />
                {sitesFailure.title}
              </div>
              <p className="mt-0.5 text-amber-100/70">
                Showing saved sites only.{sitesFailure.retryable ? ' Retry when the bridge is back.' : ''}
              </p>
              <div className="mt-1 flex items-center gap-2">
                {sitesFailure.retryable ? (
                  <button
                    type="button"
                    onClick={() => void loadPagesSites()}
                    className="focus-ring rounded text-3xs font-medium text-amber-200 hover:underline"
                  >
                    Retry
                  </button>
                ) : null}
                <HelpLink topic={sitesFailure.helpTopic} className="text-3xs">
                  Why?
                </HelpLink>
              </div>
            </div>
          ) : null}

          {sites && sites.length > 0 ? (
            <ul className="space-y-1">
              {sites.map((entry) => {
                const selected = activeSite?.site === entry.site;
                const siteUpdate = updateAvailableFor(entry.site);
                return (
                  <li key={entry.site}>
                    <button
                      type="button"
                      onClick={() => openCatalogEntry(entry)}
                      aria-current={selected ? 'true' : undefined}
                      className={cn(
                        'focus-ring group flex w-full items-start gap-2 rounded-lg px-2 py-2 text-left transition-colors',
                        selected ? 'bg-white/[0.07]' : 'hover:bg-white/[0.04]',
                      )}
                    >
                      <span
                        className={cn(
                          'mt-0.5 grid h-7 w-7 shrink-0 place-items-center rounded-lg border',
                          entry.demo
                            ? 'border-amber-400/25 bg-amber-400/10 text-amber-200'
                            : entry.cached
                              ? 'border-emerald-400/20 bg-emerald-400/[0.08] text-emerald-200'
                              : 'border-white/[0.08] bg-white/[0.03] text-slate-400',
                        )}
                      >
                        {entry.demo ? (
                          <FlaskConical className="h-3.5 w-3.5" aria-hidden="true" />
                        ) : entry.cached ? (
                          <HardDrive className="h-3.5 w-3.5" aria-hidden="true" />
                        ) : (
                          <Compass className="h-3.5 w-3.5" aria-hidden="true" />
                        )}
                      </span>
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-xs font-medium text-slate-200">{entry.title}</span>
                        <span className="mt-0.5 flex items-center gap-1.5 font-mono text-3xs text-slate-500">
                          {shortSiteKey(entry.site)}
                          <span className="font-sans text-slate-600">v{entry.version}</span>
                          {siteUpdate.update ? (
                            <span className="font-sans text-amber-300/90">
                              {siteUpdate.stalePages > 0 ? `${siteUpdate.stalePages} saved from an older version` : 'update available'}
                            </span>
                          ) : null}
                        </span>
                        <span className="mt-1 flex flex-wrap items-center gap-1">
                          {entry.demo ? (
                            <Badge tone="amber" size="sm">
                              example
                            </Badge>
                          ) : entry.verified ? (
                            <Badge tone="accent" size="sm">
                              checked
                            </Badge>
                          ) : (
                            <Badge tone="slate" size="sm">
                              not checked
                            </Badge>
                          )}
                          {entry.cached ? (
                            <Badge tone="neutral" size="sm">
                              saved
                            </Badge>
                          ) : null}
                          {siteUpdate.update ? (
                            <Badge tone="amber" size="sm">
                              update
                            </Badge>
                          ) : null}
                          <span className="text-3xs text-slate-600">
                            {entry.pageCount} page{entry.pageCount === 1 ? '' : 's'}
                          </span>
                        </span>
                      </span>
                      <ChevronRight
                        className="mt-1 h-3.5 w-3.5 shrink-0 text-slate-600 group-hover:text-slate-400"
                        aria-hidden="true"
                      />
                    </button>
                  </li>
                );
              })}
            </ul>
          ) : null}

          {!sitesLoading && (!sites || sites.length === 0) ? (
            <div className="px-2 py-4">
              <EmptyState
                icon={Inbox}
                title="No mesh sites yet"
                description="Paste a full om:// address above, or ask someone to send you one. Nothing loads automatically."
                helpTopic="faq"
                className="py-8"
                action={
                  mode === 'demo' ? (
                    <Button
                      size="sm"
                      variant="secondary"
                      icon={FlaskConical}
                      onClick={() => void openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX)}
                    >
                      Open the example site
                    </Button>
                  ) : null
                }
              />
            </div>
          ) : null}
            </>
          )}
        </div>

        {mode !== 'demo' && connection === 'connected' ? (
          <MirrorStatusCard
            status={mirror}
            loading={mirrorLoading}
            failure={mirrorFailure}
            refreshing={mirrorRefreshing}
            advanced={advanced}
            onRetry={() => void loadPagesMirror()}
            onRefresh={(entryId) => void refreshPagesMirror(entryId)}
            onOpenHelp={openHelp}
            onOpenSettings={() => setScreen('settings')}
          />
        ) : null}

        <div className="border-t border-white/[0.06] px-3 py-2.5">
          <div className="flex items-center justify-between gap-2">
            <p className="flex items-center gap-1 text-3xs font-medium uppercase tracking-[0.12em] text-slate-500">
              Saved on this device
              <HelpTip helpKey="pages.cache" label="Saved pages" />
            </p>
            <button
              type="button"
              onClick={() => {
                void loadPagesCache();
                setCacheInfoOpen(true);
              }}
              className="focus-ring rounded text-3xs text-slate-500 hover:text-slate-300"
            >
              {cacheLoading ? 'Checking…' : 'Details'}
            </button>
          </div>
          <p className="mt-1 text-3xs leading-relaxed text-slate-500">
            {cache.entries === 0
              ? 'Nothing saved yet. Verified pages (and the bundled example) are saved automatically.'
              : `${cache.entries} page${cache.entries === 1 ? '' : 's'} · ${formatBytes(cache.bytes)} · ${cache.privateEntries} private (session only)`}
          </p>
          {advanced && bridgeCache ? (
            <p className="mt-1 flex items-center gap-1 text-3xs text-slate-600">
              <Server className="h-3 w-3" aria-hidden="true" />
              bridge: {formatBytes(bridgeCache.bytes)} of {formatBytes(bridgeCache.quotaBytes)} · {bridgeCache.sites} sites
            </p>
          ) : advanced && bridgeCacheFailure ? (
            <p className="mt-1 text-3xs text-slate-600">Bridge cache details unavailable.</p>
          ) : null}
          <div className="mt-1.5 flex items-center gap-3">
            <button
              type="button"
              onClick={() => setClearOpen(true)}
              className="focus-ring inline-flex items-center gap-1 rounded text-3xs font-medium text-slate-400 hover:text-rose-300"
            >
              <Trash2 className="h-3 w-3" aria-hidden="true" />
              Clear saved pages
            </button>
            <HelpLink topic="security" className="text-3xs">
              Privacy
            </HelpLink>
          </div>
        </div>
      </aside>

      {/* Page + address bar */}
      <section className="flex min-h-0 min-w-0 flex-1 flex-col">
        <form onSubmit={submitAddress} className="border-b border-white/[0.06] px-4 py-3 sm:px-6">
          <div className="flex items-center gap-2">
            <div className="relative flex h-9 min-w-0 flex-1 items-center gap-2 rounded-xl border border-white/[0.09] bg-ink-950/60 px-3 focus-within:border-emerald-400/40">
              <Compass className="h-3.5 w-3.5 shrink-0 text-slate-500" aria-hidden="true" />
              <input
                ref={inputRef}
                value={addressInput}
                onChange={(event) => setAddressInput(event.target.value)}
                placeholder="om://<site-key>/index"
                aria-label="Mesh site address"
                spellCheck={false}
                autoCapitalize="none"
                autoCorrect="off"
                className="h-full min-w-0 flex-1 bg-transparent font-mono text-xs text-slate-200 placeholder:text-slate-600 focus:outline-none"
              />
              {addressInput ? (
                <button
                  type="button"
                  onClick={() => {
                    setAddressInput('');
                    inputRef.current?.focus();
                  }}
                  aria-label="Clear address"
                  className="focus-ring grid h-5 w-5 shrink-0 place-items-center rounded text-slate-500 hover:bg-white/[0.06] hover:text-slate-300"
                >
                  <X className="h-3 w-3" />
                </button>
              ) : null}
            </div>
            <Button type="submit" variant="primary" icon={ArrowRight} disabled={pageLoading}>
              Open
            </Button>
          </div>
          <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-3xs text-slate-500">
            <span>Mesh addresses only — web links open in your browser.</span>
            <HelpLink topic="faq" className="text-3xs">
              How addresses work
            </HelpLink>
            {mode === 'demo' ? (
              <button
                type="button"
                onClick={() => void openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX)}
                className="focus-ring rounded text-3xs font-medium text-amber-300/90 hover:text-amber-200"
              >
                Open the example site
              </button>
            ) : parsedInput?.ok && parsedInput.address.path === null ? (
              <span className="text-3xs text-slate-600">Opens the site’s start page.</span>
            ) : null}
          </div>
          {addressFailure ? (
            <div role="alert" className="mt-2 rounded-lg border border-rose-400/25 bg-rose-400/[0.07] px-2.5 py-2 text-2xs text-rose-100/85">
              <p className="font-medium">{addressFailure.title}</p>
              <p className="mt-0.5 leading-relaxed text-rose-100/70">{addressFailure.message}</p>
              <HelpLink topic={addressFailure.helpTopic} className="mt-1 text-3xs">
                How addresses work
              </HelpLink>
            </div>
          ) : null}
        </form>

        <div className="min-h-0 flex-1 overflow-y-auto">
          {activeDocument && activeSite && activePage && provenance && displayProvenance ? (
            <>
              <PageProvenanceBar
                provenance={displayProvenance}
                advanced={advanced}
                refreshing={pageLoading}
                update={activeUpdate}
                mirrorState={activeMirrorState}
                onOpenSiteInfo={() => setSiteInfoOpen(true)}
                onCheckForNewer={() => void checkPagesUpdate()}
                onUpdate={() => void updatePagesSite()}
              />

              {activeUpdateAvailable ? (
                <div className="border-b border-amber-400/20 bg-amber-400/[0.06] px-4 py-2 text-2xs text-amber-100/85 sm:px-6">
                  <div className="flex flex-wrap items-center gap-2">
                    <RefreshCw className="h-3.5 w-3.5 shrink-0 text-amber-300" aria-hidden="true" />
                    <p className="min-w-0 flex-1 leading-relaxed">
                      This site has a newer version (v{activeUpdate?.cachedVersion} → v{activeUpdate?.availableVersion}).
                      {activeUpdate && activeUpdate.changedPaths.length > 0
                        ? ` ${activeUpdate.changedPaths.length} saved page${activeUpdate.changedPaths.length === 1 ? ' is' : 's are'} from the older version`
                        : ' Your saved pages are unchanged'}
                      {activeUpdate && activeUpdate.removedPaths.length > 0
                        ? `; ${activeUpdate.removedPaths.length} page${activeUpdate.removedPaths.length === 1 ? ' was' : 's were'} removed by the site`
                        : ''}
                      . Saved pages still open offline until you update, and nothing is replaced until the bridge verifies the new copy.
                    </p>
                    <Button size="sm" variant="primary" icon={RefreshCw} onClick={() => void updatePagesSite()}>
                      Update now
                    </Button>
                  </div>
                </div>
              ) : null}

              <div className="border-b border-white/[0.06] px-4 py-2 sm:px-6">
                <div className="flex flex-wrap items-baseline gap-2">
                  <p className="truncate text-2xs text-slate-500">{activeSite.title}</p>
                  <span className="text-3xs text-slate-700">/</span>
                  <p className="truncate text-xs font-medium text-slate-200">{activePage.title}</p>
                  <span className="ml-auto text-3xs text-slate-600">
                    {activeSite.pages.length || activeSite.pageCount} page
                    {(activeSite.pages.length || activeSite.pageCount) === 1 ? '' : 's'} in this site
                  </span>
                </div>
                {activeSite.pages.length > 1 ? (
                  <nav aria-label="Pages in this site" className="no-scrollbar mt-1.5 flex gap-1 overflow-x-auto">
                    {activeSite.pages.map((page) => {
                      const current = page.path === activePage.path;
                      return (
                        <button
                          key={page.path}
                          type="button"
                          onClick={() => void openPageAt(activeSite.site, page.path)}
                          aria-current={current ? 'page' : undefined}
                          className={cn(
                            'focus-ring shrink-0 rounded-full border px-2.5 py-0.5 text-3xs transition-colors',
                            current
                              ? 'border-emerald-400/30 bg-emerald-400/10 text-emerald-200'
                              : 'border-white/[0.07] bg-white/[0.02] text-slate-400 hover:text-slate-200',
                          )}
                        >
                          {page.title || page.path}
                        </button>
                      );
                    })}
                  </nav>
                ) : null}
              </div>

              {pageLoading ? (
                <div className="flex items-center gap-2 border-b border-sky-400/15 bg-sky-400/[0.05] px-4 py-1.5 text-2xs text-sky-200/85 sm:px-6">
                  <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />
                  Checking your bridge for this page…
                </div>
              ) : null}

              {pageFailure ? (
                <FailureBanner
                  failure={pageFailure}
                  showingSavedCopy={provenance.fromCache}
                  onRetry={pageFailure.retryable ? retry : undefined}
                  onHelp={() => openHelp(pageFailure.helpTopic)}
                  onSettings={() => setScreen('settings')}
                />
              ) : null}
              {fetchPanel}

              <PageRenderer
                document={activeDocument}
                advanced={advanced}
                onOpenSameSite={(path) => void openPageAt(activeSite.site, path)}
                onOpenMeshAddress={(address) => requestConfirmOpenPage(address)}
                onOpenHelp={openHelp}
                imageAssets={activeSite.assets}
                profileId={config?.radio.profile}
                regionId={config?.radio.region}
                onLoadImage={(block) => loadPageImage(activeSite.site, block)}
              />

              <footer className="mx-auto w-full max-w-2xl border-t border-white/[0.06] px-4 py-4 text-3xs text-slate-600 sm:px-6">
                <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                  <span>End of page</span>
                  <span>·</span>
                  <span className="font-mono">/{activePage.path}</span>
                  <span>·</span>
                  <span>site version {provenance.version}</span>
                  {provenance.updatedMs !== null ? <span>· site says updated {formatDate(provenance.updatedMs)}</span> : null}
                  <span className="ml-auto flex items-center gap-1">
                    Radio use
                    <HelpTip helpKey="pages.airtime" label="Radio use for pages" />
                  </span>
                </div>
                {advanced ? (
                  <div className="mt-2 space-y-0.5 font-mono text-3xs text-slate-700">
                    <p className="break-all">site key {activeSite.site}</p>
                    {activePage.block ? <p className="break-all">block {activePage.block}</p> : null}
                    {activeSite.manifestSha256 ? <p className="break-all">manifest {activeSite.manifestSha256}</p> : null}
                    <p>
                      {activeDocument.blocks.length} blocks · {activeDocument.unknownBlocks} unknown ·{' '}
                      {activeDocument.invalidBlocks} unreadable · {activeDocument.truncatedFields} shortened
                    </p>
                  </div>
                ) : null}
              </footer>
            </>
          ) : (
            <div className="px-4 py-8 sm:px-6">
              {pageLoading ? (
                <div className="mx-auto max-w-md rounded-2xl border border-white/[0.07] bg-white/[0.02] px-5 py-8 text-center">
                  <Loader2 className="mx-auto h-5 w-5 animate-spin text-slate-500" aria-hidden="true" />
                  <p className="mt-3 text-xs font-medium text-slate-300">Checking saved pages and your bridge…</p>
                  <p className="mt-1 text-2xs leading-relaxed text-slate-500">
                    A saved page opens instantly with no radio use. Otherwise the bridge looks for a copy it can verify.
                  </p>
                </div>
              ) : contentFailure ? (
                <div className="mx-auto max-w-lg">
                  <FailureBanner
                    failure={contentFailure}
                    showingSavedCopy={false}
                    onRetry={contentFailure.retryable ? retry : undefined}
                    onHelp={() => openHelp(contentFailure.helpTopic)}
                    onSettings={() => setScreen('settings')}
                  />
                  {fetchPanel}
                </div>
              ) : (
                <EmptyState
                  icon={Compass}
                  title="Open a mesh site"
                  description="Paste a full om:// address above. Pages you open are saved on this device, so they open again offline with no radio use."
                  helpTopic="faq"
                  action={
                    mode === 'demo' ? (
                      <Button
                        size="sm"
                        variant="secondary"
                        icon={FlaskConical}
                        onClick={() => void openPageAt(DEMO_SITE_KEY, DEMO_SITE_INDEX)}
                      >
                        Open the example site
                      </Button>
                    ) : null
                  }
                />
              )}
            </div>
          )}
        </div>
      </section>

      {/* om:// link confirmation (never navigates the browser document) */}
      <Modal
        open={Boolean(confirmAddress)}
        onClose={() => clearConfirmOpenPage()}
        title="Open this mesh site?"
        description="Links on a page never open automatically. This stays inside OpenMesh and uses radio time only if the page is not saved."
        size="sm"
        footer={
          <>
            <Button variant="ghost" onClick={() => clearConfirmOpenPage()}>
              Cancel
            </Button>
            <Button
              variant="primary"
              icon={ArrowRight}
              onClick={() => {
                const address = confirmAddress;
                clearConfirmOpenPage();
                if (address) void openPageAddress(address);
              }}
            >
              Open site
            </Button>
          </>
        }
      >
        <p className="break-all rounded-lg border border-white/[0.07] bg-ink-950/60 px-2.5 py-2 font-mono text-2xs text-slate-300">
          {confirmAddress}
        </p>
        <p className="mt-2 text-2xs leading-relaxed text-slate-500">
          Mesh sites are hosted by their publisher’s key. Open it only if you trust who sent the link.
        </p>
      </Modal>

      {/* Site info / full key */}
      <Modal
        open={siteInfoOpen && Boolean(activeSite)}
        onClose={() => setSiteInfoOpen(false)}
        title="Site info"
        description={activeSite?.title}
        icon={ShieldCheck}
        footer={
          <>
            {activeAddress ? <CopyButton value={activeAddress} label="Copy address" variant="surface" /> : null}
            <Button variant="ghost" onClick={() => setSiteInfoOpen(false)}>
              Close
            </Button>
          </>
        }
      >
        {activeSite ? (
          <div className="space-y-3 text-xs text-slate-400">
            <div>
              <p className="text-3xs font-medium uppercase tracking-[0.12em] text-slate-500">Full site key</p>
              <div className="mt-1 flex items-start gap-2">
                <code className="min-w-0 flex-1 break-all rounded-lg border border-white/[0.07] bg-ink-950/60 px-2.5 py-2 font-mono text-2xs text-slate-300">
                  {activeSite.site}
                </code>
                <CopyButton value={activeSite.site} label="Copy" variant="surface" />
              </div>
              <p className="mt-1 text-3xs leading-relaxed text-slate-500">
                The full key is required in an address. The short form ({shortSiteKey(activeSite.site)}) is only for
                display.
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              {activeMirror ? (
                <Badge tone="sky" icon={Globe2}>
                  Mirrored copy
                </Badge>
              ) : null}
              {activeSite.verified ? (
                <Badge tone="accent" icon={CheckCircle2}>
                  Checked
                </Badge>
              ) : activeSite.demo ? (
                <Badge tone="amber" icon={FlaskConical}>
                  Example site
                </Badge>
              ) : (
                <Badge tone="slate" icon={ShieldQuestion}>
                  Not checked
                </Badge>
              )}
              {activeSite.private ? (
                <Badge tone="violet" icon={ShieldAlert}>
                  private
                </Badge>
              ) : null}
              <span className="text-3xs text-slate-500">version {activeSite.version}</span>
              {activeSite.private ? <span className="text-3xs text-slate-500">private · session only</span> : null}
              {activeUpdateAvailable ? (
                <span className="text-3xs text-amber-200/85">
                  update available (v{activeUpdate?.cachedVersion} saved → v{activeUpdate?.availableVersion})
                </span>
              ) : null}
              {activeSite.updatedMs !== null ? (
                <span className="text-3xs text-slate-500">site says updated {formatDate(activeSite.updatedMs)}</span>
              ) : null}
            </div>
            <p className="rounded-lg border border-white/[0.06] bg-white/[0.025] px-2.5 py-2 text-2xs leading-relaxed text-slate-400">
              {activeMirror
                ? MIRRORED_COPY_EXPLANATION
                : activeSite.mirrorUnverified
                  ? 'This copy claims to be mirrored, but its signed source could not be verified. Do not treat it as an authored site; treat its text as untrusted.'
                  : activeSite.verified
                    ? VERIFICATION_EXPLANATION
                    : activeSite.demo
                      ? `${EXAMPLE_SITE_EXPLANATION} ${DEMO_FIXTURE_TEST_KEY_NOTE}`
                      : 'This copy was not signature-checked. Treat it as untrusted text; nothing from it was used to authorise an action.'}
            </p>

            {activeMirror ? (
              <div className="rounded-lg border border-sky-400/20 bg-sky-400/[0.04] px-2.5 py-2">
                <p className="flex flex-wrap items-center gap-2 text-2xs text-slate-300">
                  <Globe2 className="h-3 w-3 text-sky-300" aria-hidden="true" />
                  Mirrored by <span className="font-medium text-slate-100">{activeMirror.operator}</span>
                  {activeMirrorPage?.sourceHost ? (
                    <>
                      from <span className="font-mono text-slate-300">{activeMirrorPage.sourceHost}</span>
                    </>
                  ) : null}
                  <span className="text-3xs text-slate-500">
                    {activeMirror.sourceGone
                      ? 'source gone — the saved copy still works'
                      : activeMirror.stale
                        ? 'source unavailable — showing the saved copy'
                        : 'this copy may be out of date'}
                  </span>
                </p>
                {advanced ? (
                  <div className="mt-1.5 space-y-1 font-mono text-3xs text-slate-500">
                    <p>sanitizer {activeMirror.sanitizer}</p>
                    {activeMirror.lastCheckedMs ? <p>last checked {formatDate(activeMirror.lastCheckedMs)}</p> : null}
                    {activeMirror.lastSuccessMs ? <p>last success {formatDate(activeMirror.lastSuccessMs)}</p> : null}
                    {activeMirror.lastError ? <p className="break-all text-amber-200/70">last error {activeMirror.lastError}</p> : null}
                    {activeMirror.consecutiveFailures ? (
                      <p>{activeMirror.consecutiveFailures} consecutive failure(s)</p>
                    ) : null}
                    {activeMirror.sourceSha256 ? (
                      <p className="break-all">source sha256 {activeMirror.sourceSha256}</p>
                    ) : null}
                  </div>
                ) : null}
                {activeMirrorPage ? (
                  <div className="mt-1.5 flex items-start gap-2">
                    <span className="min-w-0 flex-1 break-all rounded border border-white/[0.06] bg-ink-950/50 px-2 py-1 font-mono text-3xs text-slate-400">
                      {activeMirrorPage.sourceUrl}
                    </span>
                    <CopyButton value={activeMirrorPage.sourceUrl} label="Copy source address" variant="surface" />
                  </div>
                ) : (
                  <p className="mt-1.5 text-3xs text-slate-500">
                    The signed source address for this page is not available.
                  </p>
                )}
                <p className="mt-1.5 text-3xs leading-relaxed text-slate-500">
                  The source address is text only. This app never opens a mirrored source as a web link.
                </p>
              </div>
            ) : activeSite.mirrorUnverified ? (
              <div className="rounded-lg border border-amber-400/20 bg-amber-400/[0.05] px-2.5 py-2 text-2xs leading-relaxed text-amber-100/80">
                Provenance could not be verified, so no source is claimed. Open a saved copy or check the bridge’s mirror
                state; nothing here is treated as authored content.
              </div>
            ) : null}

            <div>
              <p className="text-3xs font-medium uppercase tracking-[0.12em] text-slate-500">Pages ({activeSite.pages.length})</p>
              <ul className="mt-1 space-y-1">
                {activeSite.pages.map((page) => (
                  <li key={page.path} className="flex items-center justify-between gap-2 rounded-lg bg-white/[0.02] px-2.5 py-1.5">
                    <button
                      type="button"
                      onClick={() => {
                        setSiteInfoOpen(false);
                        void openPageAt(activeSite.site, page.path);
                      }}
                      className="focus-ring min-w-0 truncate rounded text-left text-2xs text-slate-300 hover:text-white"
                    >
                      {page.title || page.path}
                      <span className="ml-1.5 font-mono text-3xs text-slate-600">/{page.path}</span>
                    </button>
                    <span className="shrink-0 text-3xs text-slate-600">{page.size !== null && page.size !== undefined ? formatBytes(page.size) : ''}</span>
                  </li>
                ))}
              </ul>
            </div>

            {advanced ? (
              <div className="space-y-0.5 border-t border-white/[0.06] pt-2 font-mono text-3xs text-slate-600">
                {activeSite.manifestSha256 ? <p className="break-all">manifest {activeSite.manifestSha256}</p> : null}
                {activeSite.bodyHash ? <p className="break-all">manifest body {activeSite.bodyHash}</p> : null}
                <p>
                  cache {cache.entries} pages · {formatBytes(cache.bytes)} · quota {formatBytes(cache.quotaBytes)}
                </p>
                {bridgeCache ? (
                  <p>
                    bridge {formatBytes(bridgeCache.bytes)} · {bridgeCache.sites} sites · {bridgeCache.blocks} blocks ·{' '}
                    {bridgeCache.evictions} evictions
                  </p>
                ) : null}
              </div>
            ) : null}

            <div className="flex items-center gap-2">
              <HelpLink topic="security">What “checked” means</HelpLink>
              <span className="text-slate-700">·</span>
              <HelpLink topic="faq">Pages help</HelpLink>
            </div>
          </div>
        ) : null}
      </Modal>

      {/* Saved-pages details (local + optional bridge diagnostics) */}
      <Modal
        open={cacheInfoOpen}
        onClose={() => setCacheInfoOpen(false)}
        title="Saved pages"
        description="Pages kept on this device open instantly and work offline."
        icon={HardDrive}
        size="md"
        footer={
          <>
            <Button
              variant="danger"
              icon={Trash2}
              onClick={() => {
                setCacheInfoOpen(false);
                setClearOpen(true);
              }}
            >
              Clear saved pages
            </Button>
            <Button variant="ghost" onClick={() => setCacheInfoOpen(false)}>
              Close
            </Button>
          </>
        }
      >
        <dl className="space-y-2 text-xs">
          <div className="flex items-center justify-between gap-3">
            <dt className="text-slate-500">Saved pages</dt>
            <dd className="tabular-nums text-slate-200">{cache.entries}</dd>
          </div>
          <div className="flex items-center justify-between gap-3">
            <dt className="text-slate-500">Sites</dt>
            <dd className="tabular-nums text-slate-200">{cache.sites}</dd>
          </div>
          <div className="flex items-center justify-between gap-3">
            <dt className="text-slate-500">Space used</dt>
            <dd className="tabular-nums text-slate-200">
              {formatBytes(cache.bytes)} of {formatBytes(cache.quotaBytes)}
            </dd>
          </div>
          <div className="flex items-center justify-between gap-3">
            <dt className="text-slate-500">Private (session only)</dt>
            <dd className="tabular-nums text-slate-200">{cache.privateEntries}</dd>
          </div>
          <div className="flex items-center justify-between gap-3">
            <dt className="text-slate-500">Storage</dt>
            <dd className="text-slate-200">{cache.persistent ? 'On this device' : 'This session only'}</dd>
          </div>
        </dl>
        <p className="mt-3 text-2xs leading-relaxed text-slate-500">
          Private pages are never written to disk. Clearing removes the local copies only; your bridge keeps its own
          copy.
        </p>
        {cache.siteVersions.length > 0 ? (
          <div className="mt-3">
            <p className="text-3xs font-medium uppercase tracking-[0.12em] text-slate-500">Saved site versions</p>
            <ul className="mt-1 space-y-1">
              {cache.siteVersions.map((entry) => (
                <li
                  key={entry.site}
                  className="flex items-center justify-between gap-2 rounded-lg bg-white/[0.02] px-2.5 py-1.5 text-2xs"
                >
                  <span className="min-w-0 truncate font-mono text-slate-300">{shortSiteKey(entry.site)}</span>
                  <span className="flex shrink-0 items-center gap-2 text-3xs text-slate-500">
                    <span>v{entry.version}</span>
                    <span>
                      {entry.pages} page{entry.pages === 1 ? '' : 's'}
                    </span>
                    {entry.private ? <span className="text-violet-300/80">private · session</span> : null}
                    {entry.stalePages > 0 ? (
                      <span className="text-amber-200/85">{entry.stalePages} older</span>
                    ) : null}
                    {entry.updateAvailable ? <span className="text-amber-300/90">update</span> : null}
                  </span>
                </li>
              ))}
            </ul>
          </div>
        ) : null}
        {advanced ? (
          <div className="mt-3 rounded-lg border border-white/[0.06] bg-white/[0.02] px-3 py-2 text-2xs text-slate-400">
            <p className="flex items-center gap-1.5 font-medium text-slate-300">
              <Server className="h-3 w-3" aria-hidden="true" />
              Bridge page cache
            </p>
            {bridgeCache ? (
              <p className="mt-1 font-mono text-3xs leading-relaxed text-slate-500">
                {formatBytes(bridgeCache.bytes)} of {formatBytes(bridgeCache.quotaBytes)} · {bridgeCache.sites} sites ·{' '}
                {bridgeCache.blocks} blocks · {bridgeCache.evictions} evictions · {bridgeCache.privatePages} private
              </p>
            ) : bridgeCacheFailure ? (
              <p className="mt-1 text-3xs text-slate-500">{bridgeCacheFailure.message}</p>
            ) : (
              <p className="mt-1 text-3xs text-slate-500">
                {cacheLoading ? 'Reading bridge cache…' : 'Bridge cache details are not available.'}
              </p>
            )}
          </div>
        ) : null}
        <div className="mt-3 flex items-center gap-2">
          <HelpLink topic="security">How saved pages stay private</HelpLink>
        </div>
      </Modal>

      {/* Manual cache clear */}
      <ConfirmDialog
        open={clearOpen}
        onClose={() => setClearOpen(false)}
        onConfirm={() => {
          clearPagesCache();
          setClearOpen(false);
        }}
        title="Clear saved pages?"
        description="This removes pages saved on this device. Your bridge keeps its own copy, and private pages were already session-only."
        confirmLabel="Clear saved pages"
        tone="danger"
        icon={Trash2}
      >
        <p className="text-2xs leading-relaxed text-slate-400">
          {cache.entries === 0
            ? 'Nothing is saved right now.'
            : `${cache.entries} page${cache.entries === 1 ? '' : 's'} (${formatBytes(cache.bytes)}) will be removed. Pages open again only when the bridge can serve them.`}
        </p>
      </ConfirmDialog>
    </div>
  );
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1).replace(/\.0$/, '')} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1).replace(/\.0$/, '')} MiB`;
}

function formatDate(timestampMs: number): string {
  const date = new Date(timestampMs);
  if (Number.isNaN(date.getTime())) return 'unknown';
  return date.toISOString().slice(0, 10);
}

function failureTone(kind: PageFailure['kind']): { wrapper: string; title: string; text: string } {
  if (kind === 'tamper' || kind === 'invalid-address' || kind === 'invalid-path') {
    return {
      wrapper: 'border-rose-400/25 bg-rose-400/[0.07]',
      title: 'text-rose-100',
      text: 'text-rose-100/75',
    };
  }
  if (kind === 'offline' || kind === 'not-cached' || kind === 'site-not-found' || kind === 'page-not-found') {
    return {
      wrapper: 'border-amber-400/25 bg-amber-400/[0.07]',
      title: 'text-amber-100',
      text: 'text-amber-100/80',
    };
  }
  if (kind === 'rollback' || kind === 'equivocation') {
    return {
      wrapper: 'border-amber-400/25 bg-amber-400/[0.07]',
      title: 'text-amber-100',
      text: 'text-amber-100/80',
    };
  }
  return {
    wrapper: 'border-sky-400/20 bg-sky-400/[0.06]',
    title: 'text-sky-100',
    text: 'text-sky-100/80',
  };
}

function FailureIcon({ kind }: { kind: PageFailure['kind'] }) {
  if (kind === 'tamper' || kind === 'equivocation' || kind === 'rollback') {
    return <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />;
  }
  if (kind === 'offline' || kind === 'not-cached' || kind === 'site-not-found' || kind === 'page-not-found') {
    return <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />;
  }
  return <ShieldQuestion className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />;
}

function FailureBanner({
  failure,
  showingSavedCopy,
  onRetry,
  onHelp,
  onSettings,
}: {
  failure: PageFailure;
  showingSavedCopy: boolean;
  onRetry?: () => void;
  onHelp: () => void;
  onSettings: () => void;
}) {
  const tone = failureTone(failure.kind);
  return (
    <div className={cn('mx-4 my-3 rounded-xl border px-3 py-2.5 sm:mx-6', tone.wrapper)}>
      <div className={cn('flex gap-2 text-xs', tone.title)}>
        <FailureIcon kind={failure.kind} />
        <div className="min-w-0 flex-1">
          <p className="font-medium">{failure.title}</p>
          <p className={cn('mt-0.5 leading-relaxed', tone.text)}>{failure.message}</p>
          {showingSavedCopy ? (
            <p className="mt-1 text-2xs font-medium text-emerald-200/90">
              Showing the saved copy from an earlier visit; nothing was replaced.
            </p>
          ) : null}
          <div className="mt-1.5 flex flex-wrap items-center gap-2">
            {onRetry ? (
              <button
                type="button"
                onClick={onRetry}
                className="focus-ring inline-flex items-center gap-1 rounded border border-white/10 bg-white/[0.05] px-2 py-0.5 text-3xs font-medium text-slate-200 hover:bg-white/[0.09]"
              >
                <RefreshCw className="h-3 w-3" aria-hidden="true" />
                Retry
              </button>
            ) : null}
            {failure.kind === 'offline' || failure.kind === 'unauthorized' || failure.kind === 'unsupported' ? (
              <button
                type="button"
                onClick={onSettings}
                className="focus-ring rounded text-3xs font-medium text-slate-300 hover:underline"
              >
                Bridge settings
              </button>
            ) : null}
            <button
              type="button"
              onClick={onHelp}
              className="focus-ring inline-flex items-center gap-1 rounded text-3xs font-medium text-slate-300 hover:underline"
            >
              <BookOpen className="h-3 w-3" aria-hidden="true" />
              Read help
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
