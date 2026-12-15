package org.openmesh.android.ui.screens

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.Link
import androidx.compose.material.icons.filled.Public
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import org.openmesh.android.data.pages.AddressParseResult
import org.openmesh.android.data.pages.CatalogHint
import org.openmesh.android.data.pages.DEFAULT_INDEX_PATH
import org.openmesh.android.data.pages.FixturePageResult
import org.openmesh.android.data.pages.LoadedFixturePage
import org.openmesh.android.data.pages.PageDecodeResult
import org.openmesh.android.data.pages.PageFailureReason
import org.openmesh.android.data.pages.PageFetchErrorKind
import org.openmesh.android.data.pages.PageFetchState
import org.openmesh.android.data.pages.PageFixtureSite
import org.openmesh.android.data.pages.PageFixtureSource
import org.openmesh.android.data.pages.PageLinkTarget
import org.openmesh.android.data.pages.PageView
import org.openmesh.android.data.pages.VerifiedPageInfo
import org.openmesh.android.data.pages.formatOmAddress
import org.openmesh.android.data.pages.parseOmAddress
import org.openmesh.android.data.pages.shortSiteKey
import org.openmesh.android.data.pages.toPageView
import org.openmesh.android.data.repository.MeshRepository
import org.openmesh.android.ui.components.StatusPill
import org.openmesh.android.ui.pages.PageRenderer
import org.openmesh.android.ui.pages.PageUiState
import org.openmesh.android.ui.theme.MeshOnSurfaceVariant
import org.openmesh.android.ui.theme.MeshOutline
import org.openmesh.android.ui.theme.MeshPrimary
import org.openmesh.android.ui.theme.MeshSecondary
import org.openmesh.android.ui.theme.MeshSurfaceHigh
import org.openmesh.android.ui.theme.MeshTertiary

/**
 * OpenWeb pages surface (v0.9): `om://` address bar, on-device cache, flow-C mesh fetching,
 * provenance/mirror labels and unverified Public Mesh catalog hints.
 *
 * The bundled example site keeps working offline. No page action leaves the app: external
 * schemes stay inert, no WebView or markup sink is used, and catalog hints open only on an
 * explicit tap (never auto-fetch).
 */
@Composable
fun PagesScreen(
    repository: MeshRepository,
    onBack: () -> Unit,
    onOpenHelp: (String) -> Unit,
) {
    val context = LocalContext.current
    val fixtures = remember { PageFixtureSource.fromAssets(context.assets) }
    val exampleSite = remember { fixtures.loadTextSite() }
    val settings by repository.settings.collectAsState()
    val catalogHints by repository.catalogHints.collectAsState()
    val cacheStats by repository.pageCacheStats.collectAsState()
    val advanced = settings.uiMode == "advanced"
    val scope = rememberCoroutineScope()

    var addressInput by remember {
        mutableStateOf(exampleSite?.let { formatOmAddress(it.siteKey, it.index) } ?: "")
    }
    var addressError by remember { mutableStateOf<String?>(null) }
    var currentPage by remember { mutableStateOf<PageView?>(null) }
    var isExamplePage by remember { mutableStateOf(false) }
    var fetchState by remember { mutableStateOf<PageFetchState?>(null) }
    var fetchJob by remember { mutableStateOf<Job?>(null) }
    var lastRequestSite by remember { mutableStateOf<String?>(null) }
    var lastRequestPath by remember { mutableStateOf<String?>(null) }
    var pendingMeshLink by remember { mutableStateOf<PageLinkTarget.Mesh?>(null) }
    var confirmClearCache by remember { mutableStateOf(false) }
    var confirmClearCatalog by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        repository.refreshPageCacheStats()
    }

    fun setFailure(kind: PageFetchErrorKind, title: String, detail: String, version: Long? = null) {
        currentPage = null
        isExamplePage = false
        fetchState = PageFetchState.Failed(
            kind = kind,
            title = title,
            detail = detail,
            version = version,
        )
    }

    fun openFixturePath(path: String, fixture: PageFixtureSite) {
        fetchJob?.cancel()
        fetchJob = null
        fetchState = null
        when (val result = fixtures.loadPage(fixture, path)) {
            is FixturePageResult.Loaded -> {
                currentPage = result.page.toPageView()
                isExamplePage = true
                addressInput = formatOmAddress(fixture.siteKey, path)
                addressError = null
                lastRequestSite = fixture.siteKey
                lastRequestPath = path
            }
            FixturePageResult.NotFound -> {
                addressInput = formatOmAddress(fixture.siteKey, path)
                setFailure(
                    PageFetchErrorKind.PAGE_NOT_IN_SITE,
                    "The example site has no page named “$path”",
                    "The bundled example site contains these pages: " +
                        fixture.pages.keys.joinToString(", ") + ".",
                )
            }
            is FixturePageResult.Tamper -> setFailure(
                PageFetchErrorKind.TAMPERED,
                "This page's content was tampered with",
                result.detail,
            )
            is FixturePageResult.SiteMismatch -> setFailure(
                PageFetchErrorKind.WRONG_SITE,
                "This page belongs to a different site",
                result.detail,
            )
            is FixturePageResult.Unsupported -> setFailure(
                PageFetchErrorKind.UNSUPPORTED,
                "This page needs a newer version of OpenMesh",
                result.detail,
                result.version?.toLong(),
            )
            is FixturePageResult.UnsafeText -> setFailure(
                PageFetchErrorKind.UNSAFE_TEXT,
                "This page contains unsafe text",
                result.detail,
            )
            is FixturePageResult.VerificationFailed -> setFailure(
                PageFetchErrorKind.SECURITY_FAILED,
                "This page failed its security check",
                result.detail,
            )
            is FixturePageResult.DecodeFailure -> setFailure(
                PageFetchErrorKind.BAD_RESPONSE,
                "This page could not be opened",
                decodeFailureDetail(result.failure),
            )
        }
    }

    fun openExampleSite() {
        val site = exampleSite
        if (site == null) {
            setFailure(
                PageFetchErrorKind.BAD_RESPONSE,
                "The example site is missing from this build",
                "The bundled fixture assets were not packaged. Reinstall the app or run the debug " +
                    "build that copies content/pages fixtures.",
            )
            return
        }
        openFixturePath(site.index, site)
    }

    fun openAddress(raw: String, peerId: String? = null) {
        when (val parsed = parseOmAddress(raw)) {
            is AddressParseResult.Failure -> addressError = parsed.message
            is AddressParseResult.Ok -> {
                val site = parsed.address.site
                val path = parsed.address.path ?: DEFAULT_INDEX_PATH
                val fixture = exampleSite
                if (fixture != null && site == fixture.siteKey) {
                    openFixturePath(path, fixture)
                    return
                }
                addressError = null
                lastRequestSite = site
                lastRequestPath = path
                addressInput = formatOmAddress(site, path)
                currentPage = null
                isExamplePage = false
                fetchJob?.cancel()
                fetchJob = null
                fetchState = PageFetchState.Fetching(
                    siteKey = site,
                    path = path,
                    stage = org.openmesh.android.data.pages.PageFetchStage.CHECKING_CACHE,
                )
                fetchJob = scope.launch {
                    repository.fetchSite(site, path, peerId).collect { state ->
                        fetchState = state
                        when (state) {
                            is PageFetchState.Cached -> {
                                currentPage = state.page
                                isExamplePage = false
                            }
                            is PageFetchState.Verified -> {
                                currentPage = state.page
                                isExamplePage = false
                            }
                            is PageFetchState.Failed -> {
                                // A failed update may still offer the last verified saved copy.
                                currentPage = state.cached
                                isExamplePage = false
                            }
                            is PageFetchState.Fetching -> Unit
                        }
                    }
                }
            }
        }
    }

    fun openPath(path: String) {
        val page = currentPage
        if (page != null) {
            val fixture = exampleSite
            if (fixture != null && page.siteKey == fixture.siteKey) {
                openFixturePath(path, fixture)
            } else {
                openAddress(formatOmAddress(page.siteKey, path))
            }
        }
    }

    LaunchedEffect(exampleSite) {
        exampleSite?.let { openFixturePath(it.index, it) }
    }

    Column(Modifier.fillMaxSize()) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 4.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(onClick = onBack) {
                Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
            }
            Column(Modifier.weight(1f)) {
                Text("Pages", style = MaterialTheme.typography.headlineSmall)
                Text(
                    "Mesh sites, checked and saved on this device",
                    style = MaterialTheme.typography.bodySmall,
                    color = MeshOnSurfaceVariant,
                )
            }
            TextButton(onClick = { onOpenHelp("pages") }) { Text("Help") }
        }

        Column(
            Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 4.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            OutlinedTextField(
                value = addressInput,
                onValueChange = {
                    addressInput = it
                    addressError = null
                },
                label = { Text("Mesh address") },
                placeholder = { Text("om://<64-hex-key>/<path>") },
                singleLine = true,
                isError = addressError != null,
                supportingText = {
                    Text(
                        addressError
                            ?: "Full 64-character site key. Only om:// addresses open here.",
                    )
                },
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Go),
                keyboardActions = KeyboardActions(onGo = { openAddress(addressInput) }),
                trailingIcon = {
                    IconButton(onClick = { openAddress(addressInput) }) {
                        Icon(
                            Icons.AutoMirrored.Filled.ArrowForward,
                            contentDescription = "Open mesh address",
                        )
                    }
                },
                modifier = Modifier.fillMaxWidth(),
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    onClick = { openAddress(addressInput) },
                    modifier = Modifier.weight(1f),
                ) { Text("Open") }
                OutlinedButton(
                    onClick = { openExampleSite() },
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(Icons.Filled.Public, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("Example site")
                }
            }

            when (val state = fetchState) {
                is PageFetchState.Fetching -> FetchingCard(state) {
                    fetchJob?.cancel()
                    fetchJob = null
                    fetchState = null
                    addressInput = lastRequestSite?.let { site ->
                        formatOmAddress(site, lastRequestPath)
                    } ?: addressInput
                }
                is PageFetchState.Failed -> {
                    val copy = PageUiState.failureCopy(state)
                    InfoStateCard(
                        title = copy.title,
                        detail = copy.detail + if (state.cached != null) {
                            " A saved checked copy is shown below; it is still verified against " +
                                "the site key."
                        } else {
                            " Nothing from this response was rendered."
                        },
                        actionLabel = copy.actionLabel,
                        onAction = {
                            if (state.kind == PageFetchErrorKind.UNSUPPORTED) {
                                openExampleSite()
                            } else {
                                val site = lastRequestSite
                                val path = lastRequestPath
                                if (site != null && path != null) {
                                    openAddress(formatOmAddress(site, path))
                                } else {
                                    openAddress(addressInput)
                                }
                            }
                        },
                        helpLabel = copy.helpLabel,
                        onHelp = { onOpenHelp("pages") },
                    )
                    if (state.peers.isNotEmpty() && state.kind in PEER_RETRY_KINDS) {
                        PeerRetryRow(
                            peers = state.peers,
                            onPick = { peer ->
                                val site = lastRequestSite
                                val path = lastRequestPath
                                if (site != null && path != null) {
                                    openAddress(formatOmAddress(site, path), peer.nodeId)
                                }
                            },
                        )
                    }
                }
                else -> Unit
            }

            val page = currentPage
            if (page != null) {
                ProvenanceCard(
                    page = page,
                    isExample = isExamplePage,
                    advanced = advanced,
                    updated = (fetchState as? PageFetchState.Verified)?.updated == true,
                )
                Text(page.title, style = MaterialTheme.typography.titleLarge)
                PageRenderer(
                    document = page.document,
                    onOpenLink = { target ->
                        when (target) {
                            is PageLinkTarget.SameSite -> openPath(target.path)
                            is PageLinkTarget.Mesh -> {
                                if (target.site == page.siteKey) {
                                    openPath(target.path ?: DEFAULT_INDEX_PATH)
                                } else {
                                    pendingMeshLink = target
                                }
                            }
                            is PageLinkTarget.Blocked -> Unit
                        }
                    },
                    onOpenHelp = onOpenHelp,
                )
                PageFooter(page = page, advanced = advanced)
            } else if (fetchState == null || fetchState is PageFetchState.Fetching) {
                if (fetchState == null) {
                    InfoStateCard(
                        title = if (exampleSite == null) {
                            "The example site is missing from this build"
                        } else {
                            "Open a mesh site or the example site"
                        },
                        detail = if (exampleSite == null) {
                            "The bundled fixture assets were not packaged. Reinstall the app or " +
                                "run the debug build that copies content/pages fixtures."
                        } else {
                            "Type an om:// address to fetch a site over the mesh, or open the " +
                                "bundled example site. Saved pages open without using the radio."
                        },
                        actionLabel = "Open example site",
                        onAction = { openExampleSite() },
                        helpLabel = "Pages help",
                        onHelp = { onOpenHelp("pages") },
                    )
                }
            }

            CacheCard(
                stats = cacheStats,
                onClear = { confirmClearCache = true },
            )

            CatalogHintsCard(
                hints = catalogHints,
                onOpen = { hint ->
                    openAddress(formatOmAddress(hint.siteKey, DEFAULT_INDEX_PATH))
                },
                onClear = { confirmClearCatalog = true },
            )

            Spacer(Modifier.padding(bottom = 12.dp))
        }
    }

    pendingMeshLink?.let { mesh ->
        AlertDialog(
            onDismissRequest = { pendingMeshLink = null },
            title = { Text("Open this mesh site?") },
            text = {
                Text(
                    "This link opens ${shortSiteKey(mesh.site)} inside OpenMesh. No browser or " +
                        "website is involved. The site is fetched over the mesh if needed and " +
                        "checked on this device before it is shown.",
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        pendingMeshLink = null
                        openAddress(mesh.address)
                    },
                ) { Text("Open") }
            },
            dismissButton = {
                TextButton(onClick = { pendingMeshLink = null }) { Text("Cancel") }
            },
        )
    }

    if (confirmClearCache) {
        AlertDialog(
            onDismissRequest = { confirmClearCache = false },
            title = { Text("Clear saved pages?") },
            text = {
                Text(
                    "This removes every saved page and site manifest from this device, including " +
                        "sites saved for offline reading. Session-only private copies are cleared too.",
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmClearCache = false
                        scope.launch {
                            repository.clearPageCache()
                            fetchState = null
                            currentPage = null
                            isExamplePage = false
                        }
                    },
                ) { Text("Clear saved pages") }
            },
            dismissButton = {
                TextButton(onClick = { confirmClearCache = false }) { Text("Cancel") }
            },
        )
    }

    if (confirmClearCatalog) {
        AlertDialog(
            onDismissRequest = { confirmClearCatalog = false },
            title = { Text("Clear catalog hints?") },
            text = {
                Text(
                    "This removes the public-site hints received on the Public Mesh channel. It " +
                        "does not delete saved pages or any site itself.",
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmClearCatalog = false
                        scope.launch { repository.clearCatalogHints() }
                    },
                ) { Text("Clear hints") }
            },
            dismissButton = {
                TextButton(onClick = { confirmClearCatalog = false }) { Text("Cancel") }
            },
        )
    }
}

private val PEER_RETRY_KINDS = setOf(
    PageFetchErrorKind.NO_PEER,
    PageFetchErrorKind.NO_ANSWER,
    PageFetchErrorKind.UNKNOWN_PEER,
    PageFetchErrorKind.RATE_LIMITED,
    PageFetchErrorKind.ENGINE_UNAVAILABLE,
)

private fun decodeFailureDetail(failure: PageDecodeResult.Failure): String = when (failure.reason) {
    PageFailureReason.UNSUPPORTED_VERSION ->
        "This page needs a newer version of OpenMesh (format v${failure.version ?: "?"}). " +
            "This app reads OMPage v1."
    PageFailureReason.UNSAFE_TEXT ->
        "This page contains control or bidirectional text characters, so it was not rendered."
    PageFailureReason.TOO_LARGE ->
        "This page is too large for this app to render safely."
    else -> failure.detail
}

@Composable
private fun FetchingCard(state: PageFetchState.Fetching, onCancel: () -> Unit) {
    val copy = PageUiState.fetchingCopy(state)
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Filled.Link, contentDescription = null, tint = MeshSecondary)
                Spacer(Modifier.width(8.dp))
                Text(copy.title, style = MaterialTheme.typography.titleMedium)
            }
            LinearProgressIndicator(Modifier.fillMaxWidth(), color = MeshSecondary)
            Text(copy.detail, style = MaterialTheme.typography.bodyMedium)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = onCancel) { Text(copy.actionLabel) }
            }
        }
    }
}

@Composable
private fun PeerRetryRow(
    peers: List<org.openmesh.android.data.pages.PagePeer>,
    onPick: (org.openmesh.android.data.pages.PagePeer) -> Unit,
) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text("Ask a different peer", style = MaterialTheme.typography.titleSmall)
            Row(
                Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                peers.take(6).forEach { peer ->
                    OutlinedButton(onClick = { onPick(peer) }) {
                        Text(
                            (peer.name.ifBlank { peer.nodeId.take(8) }) +
                                if (peer.online) " · online" else "",
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun ProvenanceCard(
    page: PageView,
    isExample: Boolean,
    advanced: Boolean,
    updated: Boolean,
) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                StatusPill(
                    if (isExample) "example site" else PageUiState.statusBadge(page),
                    if (isExample || page.fromCache) MeshPrimary else MeshTertiary,
                )
                if (updated && !isExample) {
                    Spacer(Modifier.width(8.dp))
                    StatusPill("updated", MeshPrimary)
                }
                Spacer(Modifier.width(8.dp))
                Text(
                    PageUiState.provenanceLine(page),
                    style = MaterialTheme.typography.titleMedium,
                )
            }
            Text(
                if (isExample) {
                    "Bundled example site · no airtime · ${page.manifest.pages.size} pages"
                } else {
                    PageUiState.sourceLine(page)
                },
                style = MaterialTheme.typography.bodySmall,
                color = MeshOnSurfaceVariant,
            )
            PageUiState.mirrorLabel(page)?.let { label ->
                Text(label, style = MaterialTheme.typography.bodySmall, color = MeshTertiary)
                PageUiState.mirrorDetail(page)?.let {
                    Text(it, style = MaterialTheme.typography.bodySmall, color = MeshOnSurfaceVariant)
                }
            }
            if (!isExample && page.privateSessionOnly) {
                Text(
                    "Private/session-only copy: this page is kept only for this app session and " +
                        "is not saved to the device.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MeshTertiary,
                )
            }
            if (!isExample && !page.savedToCache) {
                Text(
                    "This verified page was not saved on the device (cache limit or disk error). " +
                        "Opening it again may need the mesh.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MeshTertiary,
                )
            }
            Text(
                "Checked means the Rust core verified the site manifest signature, this site's " +
                    "key, the manifest version and this page's SHA-256 and size. It does not " +
                    "mean the content is safe: signing only proves who published it.",
                style = MaterialTheme.typography.bodySmall,
                color = MeshOnSurfaceVariant,
            )
            if (advanced) {
                HorizontalDivider(
                    Modifier.padding(vertical = 4.dp),
                    color = MeshOutline,
                )
                val manifest = page.manifest
                Text(
                    "Site key: ${manifest.siteKeyHex}",
                    fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.labelSmall,
                )
                Text(
                    "Manifest v${manifest.version} · index “${manifest.index}” · envelope " +
                        "${manifest.envelopeSize} B · ${manifest.pages.size} pages",
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshOnSurfaceVariant,
                )
                Text(
                    "Body SHA-256 ${manifest.bodySha256Hex.take(16)}… · envelope SHA-256 " +
                        "${manifest.envelopeSha256Hex.take(16)}…",
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshOnSurfaceVariant,
                )
                page.mirror?.let { mirror ->
                    Text(
                        "Mirror: ${mirror.operator} · ${mirror.sanitizer} · " +
                            (page.sourceUrl ?: "no source URL for this page"),
                        style = MaterialTheme.typography.labelSmall,
                        color = MeshOnSurfaceVariant,
                    )
                }
                Text(
                    "Page ${page.path} · ${page.page.size} B · block ${page.page.blockIdHex}",
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshOnSurfaceVariant,
                )
                Text(
                    "Verifier: Rust core (Ed25519 + SHA-256) · ${page.page.info.blockCount} blocks · " +
                        "${page.page.info.unknownOrInvalidSummary()}",
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshOnSurfaceVariant,
                )
            }
        }
    }
}

private fun VerifiedPageInfo.unknownOrInvalidSummary(): String =
    "$unsupportedBlocks unsupported · ${blockedLinks.size} blocked links"

@Composable
private fun PageFooter(page: PageView, advanced: Boolean) {
    val unknown = page.document.unknownBlocks
    val invalid = page.document.invalidBlocks
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(
            "Rendered locally · no remote content · links stay in OpenMesh",
            style = MaterialTheme.typography.labelSmall,
            color = MeshOnSurfaceVariant,
        )
        if (page.updatedMs > 0) {
            Text(
                "Site says updated ${PageUiState.ageLabel((System.currentTimeMillis() - page.updatedMs).coerceAtLeast(0))} " +
                    "(author's claim, not checked)",
                style = MaterialTheme.typography.labelSmall,
                color = MeshOnSurfaceVariant,
            )
        }
        if (unknown > 0 || invalid > 0) {
            Text(
                buildString {
                    if (unknown > 0) append("$unknown newer block${if (unknown == 1) "" else "s"} skipped")
                    if (unknown > 0 && invalid > 0) append(" · ")
                    if (invalid > 0) append("$invalid malformed block${if (invalid == 1) "" else "s"} replaced")
                },
                style = MaterialTheme.typography.labelSmall,
                color = MeshTertiary,
            )
        }
        if (advanced) {
            Text(
                "Page block SHA-256 ${page.page.blockIdHex}",
                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                color = MeshOnSurfaceVariant,
            )
        }
    }
}

@Composable
private fun CacheCard(
    stats: org.openmesh.android.data.pages.PageCache.PageCacheStats,
    onClear: () -> Unit,
) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Saved pages", style = MaterialTheme.typography.titleMedium)
                Spacer(Modifier.weight(1f))
                if (stats.totalSiteCount > 0) {
                    TextButton(onClick = onClear) { Text("Clear") }
                }
            }
            Text(
                PageUiState.cacheSummary(stats),
                style = MaterialTheme.typography.bodySmall,
                color = MeshOnSurfaceVariant,
            )
            Text(
                "Saved pages open offline without using the radio. Private pages stay in memory " +
                    "for this session only. The limit protects this device from one huge site.",
                style = MaterialTheme.typography.bodySmall,
                color = MeshOnSurfaceVariant,
            )
        }
    }
}

@Composable
private fun CatalogHintsCard(
    hints: List<CatalogHint>,
    onOpen: (CatalogHint) -> Unit,
    onClear: () -> Unit,
) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Public Mesh catalog hints", style = MaterialTheme.typography.titleMedium)
                Spacer(Modifier.weight(1f))
                if (hints.isNotEmpty()) {
                    TextButton(onClick = onClear) { Text("Clear") }
                }
            }
            if (hints.isEmpty()) {
                Text(
                    "No public site hints have arrived yet. Hints are broadcast on the Public " +
                        "Mesh channel and are never verified by themselves.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MeshOnSurfaceVariant,
                )
            } else {
                Text(
                    PageUiState.hintSource(hints.first()),
                    style = MaterialTheme.typography.bodySmall,
                    color = MeshOnSurfaceVariant,
                )
                hints.forEach { hint ->
                    CatalogHintRow(hint = hint, onOpen = { onOpen(hint) })
                }
            }
        }
    }
}

@Composable
private fun CatalogHintRow(hint: CatalogHint, onOpen: () -> Unit) {
    Column(
        Modifier.fillMaxWidth().padding(top = 4.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(
                PageUiState.hintTitle(hint),
                style = MaterialTheme.typography.titleSmall,
                modifier = Modifier.weight(1f),
            )
            StatusPill(PageUiState.UNVERIFIED_HINT_BADGE, MeshTertiary)
        }
        Text(
            "From site ${shortSiteKey(hint.siteKey)} · ${PageUiState.hintSummary(hint)}",
            style = MaterialTheme.typography.bodySmall,
            color = MeshOnSurfaceVariant,
        )
        PageUiState.hintDescription(hint)?.let {
            Text(it, style = MaterialTheme.typography.bodySmall, color = MeshOnSurfaceVariant)
        }
        OutlinedButton(onClick = onOpen) { Text("Open") }
        HorizontalDivider(color = MeshOutline)
    }
}

@Composable
private fun InfoStateCard(
    title: String,
    detail: String,
    actionLabel: String,
    onAction: () -> Unit,
    helpLabel: String,
    onHelp: () -> Unit,
) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Filled.Link, contentDescription = null, tint = MeshSecondary)
                Spacer(Modifier.width(8.dp))
                Text(title, style = MaterialTheme.typography.titleMedium)
            }
            Text(detail, style = MaterialTheme.typography.bodyMedium)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = onAction) { Text(actionLabel) }
                TextButton(onClick = onHelp) { Text(helpLabel) }
            }
        }
    }
}
