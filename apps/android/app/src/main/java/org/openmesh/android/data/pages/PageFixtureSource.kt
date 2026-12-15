package org.openmesh.android.data.pages

import android.content.res.AssetManager
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Fixture-backed page source used by the demo/example site.
 *
 * Gradle copies `content/pages/fixtures/text-site/` into the app's generated assets; the JVM
 * tests point the same loader at the repository directory, so the fixture bytes replayed by the
 * renderer and the bytes asserted in tests are identical. No page is fetched over the network.
 *
 * Since v0.9 the source does not decide provenance with a local hash: [verifier] (the Rust core
 * through UniFFI) verifies the manifest signature, site key, version and the page's block
 * hash/size before a page is returned. Only that verified path sets [PageProvenance.CHECKED].
 */
class PageFixtureSource(
    private val read: (String) -> ByteArray,
    private val verifier: PageVerifier = FfiPageVerifier(),
) {
    private val json = Json { ignoreUnknownKeys = true }

    /** Load the bundled five-page text site, or null when the fixture is absent/corrupt. */
    fun loadTextSite(base: String = "text-site"): PageFixtureSite? = runCatching {
        val expected = json.decodeFromString<FixtureExpected>(
            read("$base/expected.json").toString(Charsets.UTF_8),
        )
        val descriptor = json.decodeFromString<FixtureSiteDescriptor>(
            read("$base/site.json").toString(Charsets.UTF_8),
        )
        if (descriptor.version != expected.version || descriptor.index != expected.index) return null
        val envelope = read("$base/manifest-envelope.cbor")
        val manifestVerification = verifier.verifyManifest(envelope, expected.site.lowercase())
        PageFixtureSite(
            siteKey = expected.site.lowercase(),
            version = expected.version,
            updatedMs = expected.updatedMs,
            index = expected.index,
            title = expected.pages.firstOrNull { it.path == expected.index }?.title ?: "Example site",
            manifestBodySha256 = expected.manifestBodySha256,
            manifestEnvelopeSha256 = expected.manifestEnvelopeSha256,
            manifestEnvelopeSize = expected.manifestEnvelopeSize,
            manifestEnvelope = envelope,
            manifestVerification = manifestVerification,
            pages = expected.pages.associateBy { it.path },
        )
    }.getOrNull()

    fun loadPage(site: PageFixtureSite, path: String, base: String = "text-site"): FixturePageResult {
        val entry = site.pages[path] ?: return FixturePageResult.NotFound

        // A manifest that failed verification can never authorise a page. Fail closed before
        // reading any page bytes, even if an expected hash from fixture metadata happens to
        // match the bytes on disk.
        when (val manifest = site.manifestVerification) {
            is ManifestVerifyOutcome.Failed ->
                return fixtureFailure(manifest.provenance, manifest.detail, manifest.version)
            is ManifestVerifyOutcome.Verified -> Unit
        }

        val bytes = runCatching { read("$base/blocks/$path.cbor") }.getOrNull()
            ?: return FixturePageResult.NotFound

        return when (
            val outcome = verifier.verifyPage(
                manifestEnvelope = site.manifestEnvelope,
                siteKeyHex = site.siteKey,
                path = path,
                pageBytes = bytes,
            )
        ) {
            is PageVerifyOutcome.Failed ->
                fixtureFailure(outcome.provenance, outcome.detail, outcome.version)
            is PageVerifyOutcome.Verified -> {
                // The FFI has already decoded and validated these bytes; the Kotlin parser only
                // builds the render tree the Compose renderer consumes.
                when (val parsed = PageParser.parseCbor(bytes)) {
                    is PageDecodeResult.Success -> FixturePageResult.Loaded(
                        LoadedFixturePage(
                            path = path,
                            title = entry.title,
                            blockId = outcome.verification.page.blockIdHex,
                            size = outcome.verification.page.size,
                            provenance = PageProvenance.CHECKED,
                            manifest = outcome.verification.manifest,
                            info = outcome.verification.page.info,
                            source = FixturePageSourceKind.CANONICAL_CBOR,
                            document = parsed.document,
                        ),
                    )
                    is PageDecodeResult.Failure -> FixturePageResult.DecodeFailure(parsed)
                }
            }
        }
    }

    /** Authoring-JSON path used by tests and by tooling; the wire form stays canonical CBOR. */
    fun loadAuthoringPage(
        site: PageFixtureSite,
        path: String,
        base: String = "text-site",
    ): PageDecodeResult {
        if (!site.pages.containsKey(path)) {
            return PageDecodeResult.Failure(PageFailureReason.MALFORMED, "No such fixture page.")
        }
        val bytes = runCatching { read("$base/pages/$path.json") }.getOrNull()
            ?: return PageDecodeResult.Failure(PageFailureReason.MALFORMED, "No such fixture page.")
        return PageParser.parseJson(bytes)
    }

    private fun fixtureFailure(
        provenance: PageProvenance,
        detail: String,
        version: Int?,
    ): FixturePageResult = when (provenance) {
        PageProvenance.TAMPER -> FixturePageResult.Tamper(detail)
        PageProvenance.SITE_MISMATCH -> FixturePageResult.SiteMismatch(detail)
        PageProvenance.UNSUPPORTED -> FixturePageResult.Unsupported(version, detail)
        PageProvenance.UNSAFE_TEXT -> FixturePageResult.UnsafeText(detail)
        PageProvenance.VERIFICATION_FAILED, PageProvenance.CHECKED ->
            FixturePageResult.VerificationFailed(detail)
    }

    companion object {
        /** Build a source over the APK's bundled `assets/pages/text-site` fixture. */
        fun fromAssets(assets: AssetManager): PageFixtureSource = PageFixtureSource(
            read = { name -> assets.open("pages/$name").use { it.readBytes() } },
        )
    }
}

data class PageFixtureSite(
    val siteKey: String,
    val version: Long,
    val updatedMs: Long,
    val index: String,
    val title: String,
    val manifestBodySha256: String,
    val manifestEnvelopeSha256: String,
    val manifestEnvelopeSize: Int,
    val manifestEnvelope: ByteArray,
    val manifestVerification: ManifestVerifyOutcome,
    val pages: Map<String, FixturePageEntry>,
) {
    val pagePaths: List<String> get() = pages.values.map { it.path }
}

data class LoadedFixturePage(
    val path: String,
    val title: String,
    val blockId: String,
    val size: Int,
    val provenance: PageProvenance,
    val manifest: VerifiedManifestInfo,
    val info: VerifiedPageInfo,
    val source: FixturePageSourceKind,
    val document: PageDocument,
) {
    /** True only when the Rust FFI verified the manifest and this page's block. */
    val checked: Boolean get() = provenance == PageProvenance.CHECKED
}

enum class FixturePageSourceKind { CANONICAL_CBOR, AUTHORING_JSON }

sealed interface FixturePageResult {
    data class Loaded(val page: LoadedFixturePage) : FixturePageResult
    data object NotFound : FixturePageResult

    /** Page bytes did not match the signed manifest's hash or size. */
    data class Tamper(val detail: String) : FixturePageResult

    /** The signed manifest belongs to another site key. */
    data class SiteMismatch(val detail: String) : FixturePageResult

    /** The page or manifest format version is not implemented by this app. */
    data class Unsupported(val version: Int?, val detail: String) : FixturePageResult

    /** Page text contains forbidden control or bidi characters. */
    data class UnsafeText(val detail: String) : FixturePageResult

    /** Signature, structure, bounds or linkage could not be verified. */
    data class VerificationFailed(val detail: String) : FixturePageResult

    data class DecodeFailure(val failure: PageDecodeResult.Failure) : FixturePageResult
}

@Serializable
data class FixtureExpected(
    @SerialName("updated_ms") val updatedMs: Long,
    val version: Long,
    val index: String,
    val site: String,
    val pages: List<FixturePageEntry>,
    @SerialName("manifest_body_sha256") val manifestBodySha256: String,
    @SerialName("manifest_envelope_sha256") val manifestEnvelopeSha256: String,
    @SerialName("manifest_envelope_size") val manifestEnvelopeSize: Int,
)

@Serializable
data class FixturePageEntry(
    val path: String,
    val title: String,
    val block: String,
    val size: Int,
)

@Serializable
private data class FixtureSiteDescriptor(
    val version: Long,
    @SerialName("updated_ms") val updatedMs: Long,
    val index: String,
)
