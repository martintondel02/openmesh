package org.openmesh.android.ui.screens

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
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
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
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import org.openmesh.android.data.pages.AddressParseResult
import org.openmesh.android.data.pages.FixturePageResult
import org.openmesh.android.data.pages.LoadedFixturePage
import org.openmesh.android.data.pages.PageDecodeResult
import org.openmesh.android.data.pages.PageFailureReason
import org.openmesh.android.data.pages.PageFixtureSite
import org.openmesh.android.data.pages.PageFixtureSource
import org.openmesh.android.data.pages.PageLinkTarget
import org.openmesh.android.data.pages.PageProvenance
import org.openmesh.android.data.pages.VerifiedPageInfo
import org.openmesh.android.data.pages.formatOmAddress
import org.openmesh.android.data.pages.parseOmAddress
import org.openmesh.android.data.pages.shortSiteKey
import org.openmesh.android.data.repository.MeshRepository
import org.openmesh.android.ui.components.StatusPill
import org.openmesh.android.ui.pages.PageRenderer
import org.openmesh.android.ui.theme.MeshOnSurfaceVariant
import org.openmesh.android.ui.theme.MeshOutline
import org.openmesh.android.ui.theme.MeshPrimary
import org.openmesh.android.ui.theme.MeshSecondary
import org.openmesh.android.ui.theme.MeshSurfaceHigh
import org.openmesh.android.ui.theme.MeshTertiary

/**
 * Minimal Pages surface for v0.9: an `om://` address bar, a natively rendered page, and a
 * provenance label. It is fed by the bundled `content/pages/fixtures/text-site` fixture through
 * [PageFixtureSource]; there is no bridge REST client in this pass (documented gap).
 *
 * No page action leaves the app: links are resolved in this screen's state, external schemes are
 * inert, and page text is never handed to a WebView or any other markup sink.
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
    val advanced = settings.uiMode == "advanced"

    var addressInput by remember {
        mutableStateOf(exampleSite?.let { formatOmAddress(it.siteKey, it.index) } ?: "")
    }
    var addressError by remember { mutableStateOf<String?>(null) }
    var page by remember { mutableStateOf<LoadedFixturePage?>(null) }
    var pageError by remember { mutableStateOf<String?>(null) }
    var securityTitle by remember { mutableStateOf<String?>(null) }
    var securityError by remember { mutableStateOf<String?>(null) }
    var demoUnavailableAddress by remember { mutableStateOf<String?>(null) }
    var pendingMeshLink by remember { mutableStateOf<PageLinkTarget.Mesh?>(null) }

    fun showFailure(failure: PageDecodeResult.Failure) {
        page = null
        securityTitle = null
        securityError = null
        pageError = when (failure.reason) {
            PageFailureReason.UNSUPPORTED_VERSION ->
                "This page needs a newer version of OpenMesh (format v${failure.version ?: "?"}). " +
                    "This app reads OMPage v1."
            PageFailureReason.UNSAFE_TEXT ->
                "This page contains control or bidirectional text characters, so it was not " +
                    "rendered."
            PageFailureReason.TOO_LARGE ->
                "This page is too large for this app to render safely."
            else -> failure.detail
        }
    }

    fun openPath(path: String) {
        val site = exampleSite
        if (site == null) {
            page = null
            pageError = "The bundled example site is missing from this build."
            return
        }
        when (val result = fixtures.loadPage(site, path)) {
            is FixturePageResult.Loaded -> {
                page = result.page
                pageError = null
                securityTitle = null
                securityError = null
                demoUnavailableAddress = null
                addressInput = formatOmAddress(site.siteKey, path)
                addressError = null
            }
            FixturePageResult.NotFound -> {
                page = null
                securityTitle = null
                securityError = null
                pageError = "The example site has no page named “$path”."
                demoUnavailableAddress = null
                addressInput = formatOmAddress(site.siteKey, path)
                addressError = null
            }
            is FixturePageResult.Tamper -> {
                page = null
                pageError = null
                securityTitle = "This page's content was tampered with"
                securityError = result.detail
            }
            is FixturePageResult.SiteMismatch -> {
                page = null
                pageError = null
                securityTitle = "This page belongs to a different site"
                securityError = result.detail
            }
            is FixturePageResult.Unsupported -> {
                page = null
                pageError = null
                securityTitle = "This page needs a newer version of OpenMesh"
                securityError = result.detail
            }
            is FixturePageResult.UnsafeText -> {
                page = null
                pageError = null
                securityTitle = "This page contains unsafe text"
                securityError = result.detail
            }
            is FixturePageResult.VerificationFailed -> {
                page = null
                pageError = null
                securityTitle = "This page failed its security check"
                securityError = result.detail
            }
            is FixturePageResult.DecodeFailure -> showFailure(result.failure)
        }
    }

    fun openAddress(raw: String) {
        when (val parsed = parseOmAddress(raw)) {
            is AddressParseResult.Failure -> addressError = parsed.message
            is AddressParseResult.Ok -> {
                val site = exampleSite
                if (site == null) {
                    addressError = "The bundled example site is missing from this build."
                    return
                }
                if (parsed.address.site != site.siteKey) {
                    // Still an in-app state: nothing is fetched or opened outside OpenMesh.
                    page = null
                    pageError = null
                    securityTitle = null
                    securityError = null
                    demoUnavailableAddress = parsed.address.raw
                    addressInput = parsed.address.raw
                    addressError = null
                    return
                }
                openPath(parsed.address.path ?: site.index)
            }
        }
    }

    fun openExampleSite() {
        val site = exampleSite
        if (site == null) {
            pageError = "The bundled example site is missing from this build."
            return
        }
        pageError = null
        securityTitle = null
        securityError = null
        demoUnavailableAddress = null
        openPath(site.index)
    }

    LaunchedEffect(exampleSite) {
        exampleSite?.let { openPath(it.index) }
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
                    "Mesh sites, rendered on this device",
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

            val site = exampleSite
            if (site != null && demoUnavailableAddress == null) {
                ProvenanceCard(site = site, page = page, advanced = advanced)
            }

            when {
                demoUnavailableAddress != null -> {
                    InfoStateCard(
                        title = "Only the example site is bundled",
                        detail = "This build has no bridge connection, so the address " +
                            "${demoUnavailableAddress!!.take(22)}… was not fetched. The demo " +
                            "contains one five-page example site.",
                        actionLabel = "Open example site",
                        onAction = { openExampleSite() },
                        helpLabel = "About mesh sites",
                        onHelp = { onOpenHelp("pages") },
                    )
                }
                securityError != null -> {
                    InfoStateCard(
                        title = securityTitle ?: "This page failed its security check",
                        detail = securityError!! +
                            " Nothing from this page was rendered.",
                        actionLabel = "Open the example site",
                        onAction = { openExampleSite() },
                        helpLabel = "How checking works",
                        onHelp = { onOpenHelp("pages") },
                    )
                }
                pageError != null -> {
                    InfoStateCard(
                        title = "This page could not be opened",
                        detail = pageError!!,
                        actionLabel = "Open the example index",
                        onAction = { openExampleSite() },
                        helpLabel = "Pages help",
                        onHelp = { onOpenHelp("pages") },
                    )
                }
                page != null -> {
                    Text(
                        page!!.title,
                        style = MaterialTheme.typography.titleLarge,
                    )
                    PageRenderer(
                        document = page!!.document,
                        onOpenLink = { target ->
                            when (target) {
                                is PageLinkTarget.SameSite -> openPath(target.path)
                                is PageLinkTarget.Mesh -> {
                                    val current = exampleSite
                                    if (current != null && target.site == current.siteKey) {
                                        openPath(target.path ?: current.index)
                                    } else {
                                        pendingMeshLink = target
                                    }
                                }
                                is PageLinkTarget.Blocked -> Unit
                            }
                        },
                        onOpenHelp = onOpenHelp,
                    )
                    PageFooter(page = page!!, advanced = advanced)
                }
                else -> {
                    InfoStateCard(
                        title = if (exampleSite == null) {
                            "The example site is missing from this build"
                        } else {
                            "Loading the example site…"
                        },
                        detail = if (exampleSite == null) {
                            "The bundled fixture assets were not packaged. Reinstall the app or " +
                                "run the debug build that copies content/pages fixtures."
                        } else {
                            "The bundled fixture is read from this device; no radio or network " +
                                "request is made."
                        },
                        actionLabel = "Open example site",
                        onAction = { openExampleSite() },
                        helpLabel = "Pages help",
                        onHelp = { onOpenHelp("pages") },
                    )
                }
            }
            Spacer(Modifier.padding(bottom = 12.dp))
        }
    }

    pendingMeshLink?.let { mesh ->
        AlertDialog(
            onDismissRequest = { pendingMeshLink = null },
            title = { Text("Open this mesh site?") },
            text = {
                Text(
                    "This link opens ${shortSiteKey(mesh.site)} inside OpenMesh. No browser " +
                        "or website is involved. This demo has no bridge connection, so only the " +
                        "bundled example site can actually load.",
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
}

@Composable
private fun ProvenanceCard(site: PageFixtureSite, page: LoadedFixturePage?, advanced: Boolean) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                val provenance = page?.provenance
                StatusPill(
                    when (provenance) {
                        PageProvenance.CHECKED -> "checked"
                        null -> "example site"
                        else -> provenance.name.lowercase().replace('_', ' ')
                    },
                    when (provenance) {
                        PageProvenance.CHECKED -> MeshPrimary
                        null -> MeshTertiary
                        else -> MaterialTheme.colorScheme.error
                    },
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    "From site ${shortSiteKey(page?.manifest?.siteKeyHex ?: site.siteKey)}",
                    style = MaterialTheme.typography.titleMedium,
                )
            }
            Text(
                "Example site · bundled fixture · no airtime · ${site.pagePaths.size} pages",
                style = MaterialTheme.typography.bodySmall,
                color = MeshOnSurfaceVariant,
            )
            Text(
                "Checked means the Rust core verified the site manifest signature, this site's " +
                    "key, the manifest version and this page's SHA-256 and size. It does not " +
                    "mean the content is safe: signing only proves who published it.",
                style = MaterialTheme.typography.bodySmall,
                color = MeshOnSurfaceVariant,
            )
            if (advanced) {
                androidx.compose.material3.HorizontalDivider(
                    Modifier.padding(vertical = 4.dp),
                    color = MeshOutline,
                )
                val manifest = page?.manifest
                Text(
                    "Site key: ${manifest?.siteKeyHex ?: site.siteKey}",
                    fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.labelSmall,
                )
                Text(
                    "Manifest v${manifest?.version ?: site.version} · index " +
                        "“${manifest?.index ?: site.index}” · envelope " +
                        "${manifest?.envelopeSize ?: site.manifestEnvelopeSize} B · " +
                        "${manifest?.pages?.size ?: site.pagePaths.size} pages",
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshOnSurfaceVariant,
                )
                manifest?.let {
                    Text(
                        "Body SHA-256 ${it.bodySha256Hex.take(16)}… · envelope SHA-256 " +
                            "${it.envelopeSha256Hex.take(16)}…",
                        style = MaterialTheme.typography.labelSmall,
                        color = MeshOnSurfaceVariant,
                    )
                }
                page?.let {
                    Text(
                        "Page ${it.path} · ${it.size} B · block ${it.blockId}",
                        style = MaterialTheme.typography.labelSmall,
                        color = MeshOnSurfaceVariant,
                    )
                    Text(
                        "Verifier: Rust core (Ed25519 + SHA-256) · ${it.info.blockCount} blocks · " +
                            "${it.info.unknownOrInvalidSummary()}",
                        style = MaterialTheme.typography.labelSmall,
                        color = MeshOnSurfaceVariant,
                    )
                }
            }
        }
    }
}

private fun VerifiedPageInfo.unknownOrInvalidSummary(): String {
    val unknown = unsupportedBlocks
    val blocked = blockedLinks.size
    return buildString {
        append("$unknown unsupported · $blocked blocked links")
    }
}


@Composable
private fun PageFooter(page: LoadedFixturePage, advanced: Boolean) {
    val unknown = page.document.unknownBlocks
    val invalid = page.document.invalidBlocks
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(
            "Rendered locally · no remote content · links stay in OpenMesh",
            style = MaterialTheme.typography.labelSmall,
            color = MeshOnSurfaceVariant,
        )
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
                "Page block SHA-256 ${page.blockId}",
                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                color = MeshOnSurfaceVariant,
            )
        }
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
