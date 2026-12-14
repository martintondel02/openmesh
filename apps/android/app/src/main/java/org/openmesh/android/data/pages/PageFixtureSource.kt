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
 */
class PageFixtureSource(private val read: (String) -> ByteArray) {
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
        PageFixtureSite(
            siteKey = expected.site.lowercase(),
            version = expected.version,
            updatedMs = expected.updatedMs,
            index = expected.index,
            title = expected.pages.firstOrNull { it.path == expected.index }?.title ?: "Example site",
            manifestBodySha256 = expected.manifestBodySha256,
            manifestEnvelopeSha256 = expected.manifestEnvelopeSha256,
            manifestEnvelopeSize = expected.manifestEnvelopeSize,
            pages = expected.pages.associateBy { it.path },
        )
    }.getOrNull()

    fun loadPage(site: PageFixtureSite, path: String, base: String = "text-site"): FixturePageResult {
        val entry = site.pages[path] ?: return FixturePageResult.NotFound
        val bytes = runCatching { read("$base/blocks/$path.cbor") }.getOrNull()
            ?: return FixturePageResult.NotFound
        if (bytes.size != entry.size || !PageHashes.matches(bytes, entry.block)) {
            return FixturePageResult.HashMismatch(
                "The example page \"$path\" did not match its fixture hash.",
            )
        }
        return when (val parsed = PageParser.parseCbor(bytes)) {
            is PageDecodeResult.Success -> FixturePageResult.Loaded(
                LoadedFixturePage(
                    path = path,
                    title = entry.title,
                    blockId = entry.block,
                    size = entry.size,
                    checked = true,
                    source = FixturePageSourceKind.CANONICAL_CBOR,
                    document = parsed.document,
                ),
            )
            is PageDecodeResult.Failure -> FixturePageResult.DecodeFailure(parsed)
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

    companion object {
        /** Build a source over the APK's bundled `assets/pages/text-site` fixture. */
        fun fromAssets(assets: AssetManager): PageFixtureSource = PageFixtureSource { name ->
            assets.open("pages/$name").use { it.readBytes() }
        }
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
    val pages: Map<String, FixturePageEntry>,
) {
    val pagePaths: List<String> get() = pages.values.map { it.path }
}

data class LoadedFixturePage(
    val path: String,
    val title: String,
    val blockId: String,
    val size: Int,
    val checked: Boolean,
    val source: FixturePageSourceKind,
    val document: PageDocument,
)

enum class FixturePageSourceKind { CANONICAL_CBOR, AUTHORING_JSON }

sealed interface FixturePageResult {
    data class Loaded(val page: LoadedFixturePage) : FixturePageResult
    data object NotFound : FixturePageResult
    data class HashMismatch(val detail: String) : FixturePageResult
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
