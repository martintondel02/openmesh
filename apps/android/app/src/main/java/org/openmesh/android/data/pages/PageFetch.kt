package org.openmesh.android.data.pages

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.openmesh_ffi.openmeshPageRequestBlock
import uniffi.openmesh_ffi.openmeshPageRequestRoot

/** One page/catalog resource delivered by the engine event bridge. */
data class PageResource(
    val peerId: String,
    val channelId: String?,
    val mime: String,
    val data: ByteArray,
    val filename: String? = null,
    val messageId: Long = 0,
)

/** A known node that can be asked for a page (flow-C, pages.md §6.3). */
data class PagePeer(
    val nodeId: String,
    val name: String,
    val lastSeenMs: Long,
    val online: Boolean,
)

sealed interface PagePeerSelection {
    data class Selected(val peer: PagePeer) : PagePeerSelection
    data object NoPeer : PagePeerSelection
    data class UnknownPeer(val nodeId: String) : PagePeerSelection
    data class SelfPeer(val nodeId: String) : PagePeerSelection
}

/**
 * Peer selection for flow C: any known non-self node can be asked (the site key authenticates
 * the answer, so a wrong pick is only a denial). Online nodes are preferred; an explicit peer id
 * overrides that preference so the user can retry another node.
 */
object PagePeerSelector {
    fun select(
        peers: List<PagePeer>,
        selfNodeId: String?,
        requestedPeerId: String? = null,
        nowMs: Long = System.currentTimeMillis(),
        onlineWindowMs: Long = 5 * 60_000,
    ): PagePeerSelection {
        val candidates = peers.filter { it.nodeId.lowercase() != selfNodeId?.lowercase() }
        if (requestedPeerId != null) {
            val requested = requestedPeerId.lowercase()
            if (selfNodeId != null && requested == selfNodeId.lowercase()) {
                return PagePeerSelection.SelfPeer(requested)
            }
            val match = candidates.firstOrNull { it.nodeId.lowercase() == requested }
                ?: return PagePeerSelection.UnknownPeer(requested)
            return PagePeerSelection.Selected(match)
        }
        if (candidates.isEmpty()) return PagePeerSelection.NoPeer
        val ranked = candidates.sortedWith(
            compareByDescending<PagePeer> { it.online || nowMs - it.lastSeenMs in 0..onlineWindowMs }
                .thenByDescending { it.lastSeenMs }
                .thenBy { it.nodeId },
        )
        return PagePeerSelection.Selected(ranked.first())
    }
}

enum class PageFetchStage {
    CHECKING_CACHE,
    SELECTING_PEER,
    REQUESTING_MANIFEST,
    WAITING_FOR_MANIFEST,
    REQUESTING_BLOCK,
    WAITING_FOR_BLOCK,
    VERIFYING,
    SAVING,
}

enum class PageFetchErrorKind {
    INVALID_ADDRESS,
    NO_PEER,
    UNKNOWN_PEER,
    NO_ANSWER,
    RATE_LIMITED,
    ENGINE_UNAVAILABLE,
    WRONG_SITE,
    TAMPERED,
    UNSUPPORTED,
    UNSAFE_TEXT,
    SECURITY_FAILED,
    ROLLBACK,
    EQUIVOCATION,
    PAGE_NOT_IN_SITE,
    BAD_RESPONSE,
}

sealed interface PageFetchState {
    /** The requested page was already verified and cached; no radio use. */
    data class Cached(val page: PageView) : PageFetchState

    data class Fetching(
        val siteKey: String,
        val path: String,
        val stage: PageFetchStage,
        val peer: PagePeer? = null,
        val detail: String? = null,
    ) : PageFetchState

    data class Verified(
        val page: PageView,
        val updated: Boolean,
        val saved: Boolean,
        val saveNote: String? = null,
        val peer: PagePeer? = null,
    ) : PageFetchState

    data class Failed(
        val kind: PageFetchErrorKind,
        val title: String,
        val detail: String,
        val cached: PageView? = null,
        val version: Long? = null,
        val peer: PagePeer? = null,
        val peers: List<PagePeer> = emptyList(),
    ) : PageFetchState
}

/**
 * Flow-C mesh page fetch (pages.md §6.3 C, §6.5; pages-catalog.md never triggers it).
 *
 * The pipeline is transport-agnostic: [sendRequest] sends one `MessageKind::Control` request and
 * [onPageResource] receives responses that the repository routes here from the engine event
 * bridge. It checks the cache first, requests the signed manifest and then only the requested
 * block, verifies both with the Rust core, caches verified bytes and returns a render model.
 * Requests are paced (1/s per peer, the server rule) and each answer waits at most [timeoutMs].
 */
class PageFetchPipeline(
    private val cache: PageCache,
    private val verifier: PageVerifier = FfiPageVerifier(),
    private val peers: () -> List<PagePeer>,
    private val selfNodeId: () -> String?,
    private val sendRequest: (peerId: String, siteKeyHex: String, blockIdHex: String?, nowMs: Long) -> Result<Unit>,
    private val clock: () -> Long = { System.currentTimeMillis() },
    private val timeoutMs: Long = DEFAULT_TIMEOUT_MS,
    private val requestIntervalMs: Long = DEFAULT_REQUEST_INTERVAL_MS,
    private val maxRequestsPerMinute: Int = DEFAULT_MAX_REQUESTS_PER_MINUTE,
    private val onlineWindowMs: Long = DEFAULT_ONLINE_WINDOW_MS,
) {
    private enum class WaiterKind { MANIFEST, PAGE }

    private data class Waiter(
        val peerId: String,
        val kind: WaiterKind,
        val deferred: CompletableDeferred<PageResource>,
    )

    private sealed interface RequestOutcome {
        data class Received(val resource: PageResource) : RequestOutcome
        data object Timeout : RequestOutcome
        data class Failed(val message: String) : RequestOutcome
        data object RateLimited : RequestOutcome
    }

    private val fetchMutex = Mutex()
    private val waiterLock = Any()
    private var waiter: Waiter? = null
    private val requestTimes = HashMap<String, ArrayDeque<Long>>()
    private var nextAllowedAtMs = 0L

    /** Feed one page MIME resource from the engine event bridge. Thread-safe. */
    fun onPageResource(resource: PageResource) {
        val active = synchronized(waiterLock) { waiter } ?: return
        if (!active.peerId.equals(resource.peerId, ignoreCase = true)) return
        val matches = when (active.kind) {
            WaiterKind.MANIFEST -> isPageManifestMime(resource.mime)
            WaiterKind.PAGE -> isPageDocumentMime(resource.mime)
        }
        if (!matches) return
        active.deferred.complete(resource)
    }

    /**
     * Fetch [pagePath] from [siteKey] as a cold flow of progress and terminal states. Only one
     * fetch is in flight at a time; a cache hit emits [PageFetchState.Cached] without any send.
     */
    fun fetch(
        siteKey: String,
        pagePath: String,
        requestedPeerId: String? = null,
        sessionOnly: Boolean = false,
    ): Flow<PageFetchState> = flow {
        fetchMutex.withLock {
            this@flow.emitFetch(siteKey, pagePath, requestedPeerId, sessionOnly)
        }
    }

    private suspend fun kotlinx.coroutines.flow.FlowCollector<PageFetchState>.emitFetch(
        siteKey: String,
        pagePath: String,
        requestedPeerId: String?,
        sessionOnly: Boolean,
    ) {
        if (!isValidSiteKey(siteKey) || !isValidPagePath(pagePath)) {
            emit(
                PageFetchState.Failed(
                    kind = PageFetchErrorKind.INVALID_ADDRESS,
                    title = "That mesh address is not valid",
                    detail = "Check the 64-character site key and the page path, then try again.",
                ),
            )
            return
        }
        emit(
            PageFetchState.Fetching(
                siteKey = siteKey,
                path = pagePath,
                stage = PageFetchStage.CHECKING_CACHE,
            ),
        )

        var cachedManifest: VerifiedManifestInfo? = null
        var cachedEnvelope: ByteArray? = null
        val previousVersion: Long?
        when (val read = cache.readPage(siteKey, pagePath, clock())) {
            is PageCache.ReadResult.Hit -> {
                emit(PageFetchState.Cached(read.page))
                return
            }
            is PageCache.ReadResult.ManifestOnly -> {
                cachedManifest = read.manifest
                cachedEnvelope = read.envelope
            }
            is PageCache.ReadResult.Corrupt -> {
                // Never render a stored copy that failed verification. Drop the corrupt site so a
                // later explicit retry can fetch it again, and surface the failure now.
                cache.removeSite(siteKey)
                emit(
                    verificationFailure(
                        read.provenance,
                        "The saved copy failed its security check: ${read.detail}",
                        null,
                        null,
                    ),
                )
                return
            }
            PageCache.ReadResult.Miss -> Unit
        }
        previousVersion = cachedManifest?.version

        emit(
            PageFetchState.Fetching(
                siteKey = siteKey,
                path = pagePath,
                stage = PageFetchStage.SELECTING_PEER,
            ),
        )
        val now = clock()
        val peer = when (
            val selection = PagePeerSelector.select(
                peers = peers(),
                selfNodeId = selfNodeId(),
                requestedPeerId = requestedPeerId,
                nowMs = now,
                onlineWindowMs = onlineWindowMs,
            )
        ) {
            is PagePeerSelection.Selected -> selection.peer
            PagePeerSelection.NoPeer -> {
                emit(
                    PageFetchState.Failed(
                        kind = PageFetchErrorKind.NO_PEER,
                        title = "No peer can be asked for this site",
                        detail = "No known node is available. Connect a radio and wait for nodes to " +
                            "appear, or ask the person who shared the address.",
                        peers = sortedPeers(),
                    ),
                )
                return
            }
            is PagePeerSelection.UnknownPeer -> {
                emit(
                    PageFetchState.Failed(
                        kind = PageFetchErrorKind.UNKNOWN_PEER,
                        title = "That peer is not known yet",
                        detail = "The chosen node ${selection.nodeId.take(8)}… is not in the node " +
                            "list. Wait for it to announce, then try again.",
                        peers = sortedPeers(),
                    ),
                )
                return
            }
            is PagePeerSelection.SelfPeer -> {
                emit(
                    PageFetchState.Failed(
                        kind = PageFetchErrorKind.UNKNOWN_PEER,
                        title = "This node cannot ask itself",
                        detail = "Choose another known node for the page request.",
                        peers = sortedPeers(),
                    ),
                )
                return
            }
        }

        var manifest = cachedManifest
        var envelope = cachedEnvelope
        var manifestSaved = true
        var saveNote: String? = null

        val needsManifest = manifest == null || manifest.pages.none { it.path == pagePath }
        if (needsManifest) {
            emit(
                PageFetchState.Fetching(
                    siteKey = siteKey,
                    path = pagePath,
                    stage = PageFetchStage.REQUESTING_MANIFEST,
                    peer = peer,
                    detail = "OM/page/1 root",
                ),
            )
            val outcome = requestResource(peer, WaiterKind.MANIFEST, siteKey, null, now)
            when (outcome) {
                RequestOutcome.Timeout -> {
                    emit(
                        PageFetchState.Failed(
                            kind = PageFetchErrorKind.NO_ANSWER,
                            title = "No answer from ${peer.name.ifBlank { peer.nodeId.take(8) }}",
                            detail = "The site may still be available on another node. Try again or " +
                                "choose a different peer.",
                            peer = peer,
                            peers = sortedPeers(),
                        ),
                    )
                    return
                }
                is RequestOutcome.Failed -> {
                    emit(sendFailure(peer, outcome.message))
                    return
                }
                RequestOutcome.RateLimited -> {
                    emit(rateLimited(peer))
                    return
                }
                is RequestOutcome.Received -> {
                    val resource = outcome.resource
                    emit(
                        PageFetchState.Fetching(
                            siteKey = siteKey,
                            path = pagePath,
                            stage = PageFetchStage.WAITING_FOR_MANIFEST,
                            peer = peer,
                            detail = "manifest received",
                        ),
                    )
                    val verified = when (val result = verifier.verifyManifest(resource.data, siteKey)) {
                        is ManifestVerifyOutcome.Failed -> {
                            emit(verificationFailure(result.provenance, result.detail, result.version, peer))
                            return
                        }
                        is ManifestVerifyOutcome.Verified -> result.manifest
                    }
                    emit(
                        PageFetchState.Fetching(
                            siteKey = siteKey,
                            path = pagePath,
                            stage = PageFetchStage.VERIFYING,
                            peer = peer,
                            detail = "manifest verified",
                        ),
                    )
                    when (
                        val stored = cache.putManifest(
                            siteKey = siteKey,
                            envelope = resource.data,
                            nowMs = clock(),
                            persist = !sessionOnly,
                            source = "flow-c:${peer.nodeId}",
                        )
                    ) {
                        is PageCache.ManifestResult.Rollback -> {
                            emit(
                                PageFetchState.Failed(
                                    kind = PageFetchErrorKind.ROLLBACK,
                                    title = "The copy you have is newer",
                                    detail = "The saved copy is version ${stored.cachedVersion}; this " +
                                        "peer offered older version ${stored.offeredVersion}. The saved " +
                                        "copy was kept.",
                                    cached = cachedPageOrNull(siteKey, pagePath),
                                    version = stored.cachedVersion,
                                    peer = peer,
                                    peers = sortedPeers(),
                                ),
                            )
                            return
                        }
                        is PageCache.ManifestResult.Equivocation -> {
                            emit(
                                PageFetchState.Failed(
                                    kind = PageFetchErrorKind.EQUIVOCATION,
                                    title = "This site published two different versions",
                                    detail = "Version ${stored.version} was signed with two different " +
                                        "manifest bodies. The saved copy was kept and nothing was overwritten.",
                                    cached = cachedPageOrNull(siteKey, pagePath),
                                    version = stored.version,
                                    peer = peer,
                                    peers = sortedPeers(),
                                ),
                            )
                            return
                        }
                        is PageCache.ManifestResult.Rejected -> {
                            emit(verificationFailure(stored.provenance, stored.detail, null, peer))
                            return
                        }
                        is PageCache.ManifestResult.Stored -> {
                            manifest = verified
                            envelope = resource.data
                            manifestSaved = stored.saved
                            saveNote = stored.reason
                        }
                    }
                }
            }
        }

        val currentManifest = checkNotNull(manifest) { "site manifest missing after fetch" }
        val manifestEnvelope = checkNotNull(envelope) { "site manifest envelope missing after fetch" }
        val pageEntry = currentManifest.pages.firstOrNull { it.path == pagePath }
        if (pageEntry == null) {
            emit(
                PageFetchState.Failed(
                    kind = PageFetchErrorKind.PAGE_NOT_IN_SITE,
                    title = "This site has no page named “$pagePath”",
                    detail = "The signed manifest lists: " +
                        currentManifest.pages.joinToString(", ") { it.path } + ".",
                    version = currentManifest.version,
                    peer = peer,
                    peers = sortedPeers(),
                ),
            )
            return
        }

        emit(
            PageFetchState.Fetching(
                siteKey = siteKey,
                path = pagePath,
                stage = PageFetchStage.REQUESTING_BLOCK,
                peer = peer,
                detail = "OM/page/1 block ${pageEntry.blockIdHex.take(8)}…",
            ),
        )
        val blockOutcome = requestResource(
            peer,
            WaiterKind.PAGE,
            siteKey,
            pageEntry.blockIdHex,
            clock(),
        )
        when (blockOutcome) {
            RequestOutcome.Timeout -> {
                emit(
                    PageFetchState.Failed(
                        kind = PageFetchErrorKind.NO_ANSWER,
                        title = "No answer from ${peer.name.ifBlank { peer.nodeId.take(8) }}",
                        detail = "The manifest arrived, but page “$pagePath” did not. The site may " +
                            "still be available on another node.",
                        version = currentManifest.version,
                        peer = peer,
                        peers = sortedPeers(),
                    ),
                )
                return
            }
            is RequestOutcome.Failed -> {
                emit(sendFailure(peer, blockOutcome.message))
                return
            }
            RequestOutcome.RateLimited -> {
                emit(rateLimited(peer))
                return
            }
            is RequestOutcome.Received -> {
                val resource = blockOutcome.resource
                emit(
                    PageFetchState.Fetching(
                        siteKey = siteKey,
                        path = pagePath,
                        stage = PageFetchStage.VERIFYING,
                        peer = peer,
                        detail = "page received",
                    ),
                )
                val verification = when (
                    val result = verifier.verifyPage(manifestEnvelope, siteKey, pagePath, resource.data)
                ) {
                    is PageVerifyOutcome.Failed -> {
                        emit(verificationFailure(result.provenance, result.detail, result.version, peer))
                        return
                    }
                    is PageVerifyOutcome.Verified -> result.verification
                }
                val document = if (resource.mime.equals(MIME_PAGE_JSON, ignoreCase = true)) {
                    (PageParser.parseJson(resource.data) as? PageDecodeResult.Success)?.document
                } else {
                    (PageParser.parseCbor(resource.data) as? PageDecodeResult.Success)?.document
                }
                if (document == null) {
                    emit(
                        PageFetchState.Failed(
                            kind = PageFetchErrorKind.BAD_RESPONSE,
                            title = "This page could not be read",
                            detail = "The verified page bytes were not a valid OMPage v1 document.",
                            peer = peer,
                            peers = sortedPeers(),
                        ),
                    )
                    return
                }
                emit(
                    PageFetchState.Fetching(
                        siteKey = siteKey,
                        path = pagePath,
                        stage = PageFetchStage.SAVING,
                        peer = peer,
                    ),
                )
                var saved = manifestSaved
                var note = saveNote
                when (
                    val put = cache.putPage(
                        siteKey = siteKey,
                        path = pagePath,
                        bytes = resource.data,
                        mime = resource.mime,
                        nowMs = clock(),
                        persist = !sessionOnly,
                    )
                ) {
                    PageCache.PageResult.Stored -> Unit
                    is PageCache.PageResult.NotSaved -> {
                        saved = false
                        note = put.reason
                    }
                    is PageCache.PageResult.Failed -> {
                        emit(verificationFailure(put.provenance, put.detail, null, peer))
                        return
                    }
                }
                val page = PageView(
                    siteKey = siteKey,
                    path = pagePath,
                    title = verification.page.title,
                    version = currentManifest.version,
                    updatedMs = currentManifest.updatedMs,
                    index = currentManifest.index,
                    manifest = verification.manifest,
                    page = verification.page,
                    document = document,
                    mirror = verification.manifest.mirror,
                    fromCache = false,
                    cachedAtMs = if (saved && !sessionOnly) clock() else null,
                    verifiedAtMs = clock(),
                    privateSessionOnly = sessionOnly,
                    savedToCache = saved,
                )
                emit(
                    PageFetchState.Verified(
                        page = page,
                        updated = previousVersion == null || currentManifest.version > previousVersion,
                        saved = saved,
                        saveNote = note,
                        peer = peer,
                    ),
                )
            }
        }
    }

    private suspend fun requestResource(
        peer: PagePeer,
        kind: WaiterKind,
        siteKeyHex: String,
        blockIdHex: String?,
        nowMs: Long,
    ): RequestOutcome {
        if (!pace(peer.nodeId, nowMs)) return RequestOutcome.RateLimited
        val deferred = CompletableDeferred<PageResource>()
        synchronized(waiterLock) {
            waiter = Waiter(peer.nodeId, kind, deferred)
        }
        val sendResult = try {
            sendRequest(peer.nodeId, siteKeyHex, blockIdHex, nowMs)
        } catch (error: Exception) {
            Result.failure(error)
        }
        if (sendResult.isFailure) {
            synchronized(waiterLock) {
                if (waiter?.deferred === deferred) waiter = null
            }
            return RequestOutcome.Failed(sendResult.exceptionOrNull()?.message ?: "request could not be sent")
        }
        val resource = try {
            withTimeoutOrNull(timeoutMs) { deferred.await() }
        } finally {
            synchronized(waiterLock) {
                if (waiter?.deferred === deferred) waiter = null
            }
        }
        return if (resource == null) RequestOutcome.Timeout else RequestOutcome.Received(resource)
    }

    /** Pacing matching the serving node's 1 request/s, 60 requests/min per sender rule. */
    private suspend fun pace(peerId: String, nowMs: Long): Boolean {
        val times = requestTimes.getOrPut(peerId) { ArrayDeque() }
        val cutoff = nowMs - 60_000L
        while (times.isNotEmpty() && times.first() <= cutoff) times.removeFirst()
        if (times.size >= maxRequestsPerMinute) return false
        val wait = nextAllowedAtMs - nowMs
        if (wait > 0) delay(wait)
        nextAllowedAtMs = maxOf(nowMs, nextAllowedAtMs) + requestIntervalMs.coerceAtLeast(0)
        times.addLast(nowMs)
        return true
    }

    private suspend fun cachedPageOrNull(siteKey: String, pagePath: String): PageView? =
        when (val read = cache.readPage(siteKey, pagePath, clock())) {
            is PageCache.ReadResult.Hit -> read.page
            else -> null
        }

    private fun sortedPeers(): List<PagePeer> =
        peers().filter { it.nodeId.lowercase() != selfNodeId()?.lowercase() }
            .sortedWith(compareByDescending<PagePeer> { it.online }.thenByDescending { it.lastSeenMs })

    private fun sendFailure(peer: PagePeer, message: String): PageFetchState.Failed {
        val unavailable = message.contains("not supported", ignoreCase = true) ||
            message.contains("not running", ignoreCase = true) ||
            message.contains("not linked", ignoreCase = true) ||
            message.contains("newer engine", ignoreCase = true) ||
            message.contains("flow-c page request", ignoreCase = true) ||
            message.contains("cannot ask the mesh", ignoreCase = true) ||
            message.contains("demo", ignoreCase = true)
        return if (unavailable) {
            PageFetchState.Failed(
                kind = PageFetchErrorKind.ENGINE_UNAVAILABLE,
                title = "This build cannot ask the mesh for pages",
                detail = "The engine in this app build has no flow-C control request function. " +
                    "Use a build with the page request FFI or read saved pages offline. ($message)",
                peer = peer,
                peers = sortedPeers(),
            )
        } else {
            PageFetchState.Failed(
                kind = PageFetchErrorKind.NO_ANSWER,
                title = "The request could not be sent",
                detail = "No page request reached ${peer.name.ifBlank { peer.nodeId.take(8) }}. " +
                    "Check the radio link, then try again. ($message)",
                peer = peer,
                peers = sortedPeers(),
            )
        }
    }

    private fun rateLimited(peer: PagePeer): PageFetchState.Failed = PageFetchState.Failed(
        kind = PageFetchErrorKind.RATE_LIMITED,
        title = "Too many page requests",
        detail = "This peer allows about one page request per second (60 per minute). Wait a " +
            "moment, then try again.",
        peer = peer,
        peers = sortedPeers(),
    )

    private fun verificationFailure(
        provenance: PageProvenance,
        detail: String,
        version: Int?,
        peer: PagePeer?,
    ): PageFetchState.Failed {
        val kind = when (provenance) {
            PageProvenance.TAMPER -> PageFetchErrorKind.TAMPERED
            PageProvenance.SITE_MISMATCH -> PageFetchErrorKind.WRONG_SITE
            PageProvenance.UNSUPPORTED -> PageFetchErrorKind.UNSUPPORTED
            PageProvenance.UNSAFE_TEXT -> PageFetchErrorKind.UNSAFE_TEXT
            PageProvenance.VERIFICATION_FAILED, PageProvenance.CHECKED -> PageFetchErrorKind.SECURITY_FAILED
        }
        val title = when (kind) {
            PageFetchErrorKind.TAMPERED -> "This page failed its security check"
            PageFetchErrorKind.WRONG_SITE -> "This page belongs to a different site"
            PageFetchErrorKind.UNSUPPORTED -> "This site needs a newer version of OpenMesh"
            PageFetchErrorKind.UNSAFE_TEXT -> "This page contains unsafe text"
            else -> "This site failed its security check"
        }
        return PageFetchState.Failed(
            kind = kind,
            title = title,
            detail = detail,
            version = version?.toLong(),
            peer = peer,
            peers = sortedPeers(),
        )
    }

    companion object {
        const val DEFAULT_TIMEOUT_MS: Long = 20_000L
        const val DEFAULT_REQUEST_INTERVAL_MS: Long = 1_100L
        const val DEFAULT_MAX_REQUESTS_PER_MINUTE: Int = 60
        const val DEFAULT_ONLINE_WINDOW_MS: Long = 5 * 60_000L

        fun rootRequestText(siteKey: String): String = try {
            openmeshPageRequestRoot(siteKey)
        } catch (_: LinkageError) {
            "OM/page/1 root $siteKey"
        } catch (_: Exception) {
            "OM/page/1 root $siteKey"
        }

        fun blockRequestText(blockIdHex: String): String = try {
            openmeshPageRequestBlock(blockIdHex)
        } catch (_: LinkageError) {
            "OM/page/1 block $blockIdHex"
        } catch (_: Exception) {
            "OM/page/1 block $blockIdHex"
        }
    }
}
