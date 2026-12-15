package org.openmesh.android.data.pages

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.openmesh.android.util.Hex
import uniffi.openmesh_ffi.FfiManifestInput
import uniffi.openmesh_ffi.FfiPageBlockBytes
import uniffi.openmesh_ffi.PageVerifyException
import uniffi.openmesh_ffi.openmeshPageDecode
import uniffi.openmesh_ffi.openmeshPageManifestVerify
import uniffi.openmesh_ffi.openmeshPageVerify
import uniffi.openmesh_ffi.openmeshPageVerifyBlocks

/**
 * Android-side provenance model for OMPage v1 (docs/design/pages.md §5, ADR-0013).
 *
 * The Rust core owns signature/hash/version verification through the UniFFI page surface. Kotlin
 * only decodes page bytes for rendering after the FFI has returned a verified page, and it never
 * receives, stores or forwards an identity seed, PSK or private key here.
 */

/** Provenance shown in the Pages screen. CHECKED is set only by the FFI verifier. */
enum class PageProvenance {
    /** The manifest signature, site key, version and this page's block hash/size all verified. */
    CHECKED,

    /** A page block did not match the manifest's hash or size. */
    TAMPER,

    /** The signed manifest belongs to a different site key than the requested address. */
    SITE_MISMATCH,

    /** The page or manifest uses a format version this app does not implement. */
    UNSUPPORTED,

    /** Page text contains control or bidirectional characters. */
    UNSAFE_TEXT,

    /** Signature, structure, bounds or linkage could not be verified. */
    VERIFICATION_FAILED,
}

/** One page entry from a manifest the FFI verified. */
data class VerifiedManifestPage(
    val path: String,
    val title: String,
    val blockIdHex: String,
    val size: Int,
)

/** One asset entry from a verified manifest (empty in v0.8). */
data class VerifiedManifestAsset(
    val blockIdHex: String,
    val mime: String,
    val size: Int,
)

/** One page's signed mirror provenance (pages-mirroring.md §5.1). */
data class VerifiedMirrorPage(
    val path: String,
    val sourceUrl: String,
)

/**
 * Signed mirror provenance from a verified manifest's additive `mirror` key (ADR-0019).
 *
 * The FFI `FfiManifestInfo` did not expose this field when this Android slice was written; the
 * envelope is already signature-verified by the Rust core before these fields are read from it,
 * so this is presentation of signed data, not a second verification path.
 */
data class VerifiedMirrorInfo(
    val operator: String,
    val sanitizer: String,
    val pages: List<VerifiedMirrorPage>,
) {
    fun sourceUrl(path: String): String? = pages.firstOrNull { it.path == path }?.sourceUrl
}

/** Verified site-manifest metadata (signature, site key, version and page list). */
data class VerifiedManifestInfo(
    val v: Int,
    val siteKeyHex: String,
    val version: Long,
    val updatedMs: Long,
    val index: String,
    val pages: List<VerifiedManifestPage>,
    val assets: List<VerifiedManifestAsset>,
    val bodySha256Hex: String,
    val envelopeSha256Hex: String,
    val envelopeSize: Int,
    /** Signed mirror provenance, or null for an authored site (ADR-0019). */
    val mirror: VerifiedMirrorInfo? = null,
)

/** Reader-validated summary of one OMPage document. */
data class VerifiedPageInfo(
    val v: Int,
    val blockIdHex: String,
    val size: Int,
    val blockCount: Int,
    val unsupportedBlocks: Int,
    val blockedLinks: List<Int>,
    val imageBlockIdsHex: List<String>,
)

/** One page whose bytes and manifest entry the FFI verified. */
data class VerifiedPage(
    val path: String,
    val title: String,
    val blockIdHex: String,
    val size: Int,
    val info: VerifiedPageInfo,
)

/** A verified page together with the verified manifest that authorises it. */
data class PageVerification(
    val manifest: VerifiedManifestInfo,
    val page: VerifiedPage,
)

/** Result of verifying one page against a signed manifest. */
sealed interface PageVerifyOutcome {
    data class Verified(val verification: PageVerification) : PageVerifyOutcome

    data class Failed(
        val provenance: PageProvenance,
        val detail: String,
        /** Set only for [PageProvenance.UNSUPPORTED]. */
        val version: Int? = null,
    ) : PageVerifyOutcome
}

/** Result of verifying a manifest without fetching pages. */
sealed interface ManifestVerifyOutcome {
    data class Verified(val manifest: VerifiedManifestInfo) : ManifestVerifyOutcome

    data class Failed(
        val provenance: PageProvenance,
        val detail: String,
        val version: Int? = null,
    ) : ManifestVerifyOutcome
}

/** One page block supplied for a site-wide verification. */
data class PageBlockBytes(val path: String, val bytes: ByteArray) {
    override fun equals(other: Any?): Boolean =
        this === other || (other is PageBlockBytes && path == other.path && bytes.contentEquals(other.bytes))

    override fun hashCode(): Int = 31 * path.hashCode() + bytes.contentHashCode()
}

/** Result of verifying a supplied set of page blocks against a manifest. */
sealed interface SiteVerifyOutcome {
    data class Verified(
        val manifest: VerifiedManifestInfo,
        val pages: List<VerifiedPage>,
        val missingPaths: List<String>,
        val complete: Boolean,
    ) : SiteVerifyOutcome

    data class Failed(
        val provenance: PageProvenance,
        val detail: String,
        val version: Int? = null,
    ) : SiteVerifyOutcome
}

/** Result of decoding one page block without a manifest (diagnostics/unsupported states). */
sealed interface PageDecodeVerification {
    data class Verified(val info: VerifiedPageInfo) : PageDecodeVerification

    data class Failed(
        val provenance: PageProvenance,
        val detail: String,
        val version: Int? = null,
    ) : PageDecodeVerification
}

/**
 * Boundary to the Rust page verifier. Implementations take only public page/site material:
 * there is deliberately no seed, PSK, identity or private-key parameter anywhere in this
 * interface.
 */
interface PageVerifier {
    fun verifyManifest(manifestEnvelope: ByteArray, siteKeyHex: String): ManifestVerifyOutcome

    fun verifyPage(
        manifestEnvelope: ByteArray,
        siteKeyHex: String,
        path: String,
        pageBytes: ByteArray,
    ): PageVerifyOutcome

    fun verifyBlocks(
        manifestEnvelope: ByteArray,
        siteKeyHex: String,
        blocks: List<PageBlockBytes>,
    ): SiteVerifyOutcome

    fun decodePage(pageBytes: ByteArray): PageDecodeVerification
}

/** UniFFI-backed verifier; all cryptography and canonical-CBOR checks stay in Rust. */
class FfiPageVerifier : PageVerifier {
    override fun verifyManifest(
        manifestEnvelope: ByteArray,
        siteKeyHex: String,
    ): ManifestVerifyOutcome = try {
        val info = openmeshPageManifestVerify(
            FfiManifestInput.Envelope(manifestEnvelope),
            siteKeyHex,
        )
        ManifestVerifyOutcome.Verified(
            mapManifest(info).copy(mirror = parseMirror(manifestEnvelope)),
        )
    } catch (error: PageVerifyException) {
        mapManifestFailure(error)
    } catch (error: LinkageError) {
        ManifestVerifyOutcome.Failed(PageProvenance.VERIFICATION_FAILED, linkageDetail(error))
    } catch (error: Exception) {
        ManifestVerifyOutcome.Failed(PageProvenance.VERIFICATION_FAILED, error.message.orEmpty())
    }

    override fun verifyPage(
        manifestEnvelope: ByteArray,
        siteKeyHex: String,
        path: String,
        pageBytes: ByteArray,
    ): PageVerifyOutcome = try {
        val result = openmeshPageVerify(
            FfiManifestInput.Envelope(manifestEnvelope),
            siteKeyHex,
            path,
            pageBytes,
        )
        PageVerifyOutcome.Verified(
            PageVerification(
                manifest = mapManifest(result.manifest)
                    .copy(mirror = parseMirror(manifestEnvelope)),
                page = mapVerifiedPage(result.page),
            ),
        )
    } catch (error: PageVerifyException) {
        PageVerifyOutcome.Failed(
            provenance = failureProvenance(error),
            detail = failureDetail(error),
            version = failureVersion(error),
        )
    } catch (error: LinkageError) {
        PageVerifyOutcome.Failed(PageProvenance.VERIFICATION_FAILED, linkageDetail(error))
    } catch (error: Exception) {
        PageVerifyOutcome.Failed(PageProvenance.VERIFICATION_FAILED, error.message.orEmpty())
    }

    override fun verifyBlocks(
        manifestEnvelope: ByteArray,
        siteKeyHex: String,
        blocks: List<PageBlockBytes>,
    ): SiteVerifyOutcome = try {
        val result = openmeshPageVerifyBlocks(
            FfiManifestInput.Envelope(manifestEnvelope),
            siteKeyHex,
            blocks.map { FfiPageBlockBytes(path = it.path, bytes = it.bytes) },
        )
        SiteVerifyOutcome.Verified(
            manifest = mapManifest(result.manifest)
                .copy(mirror = parseMirror(manifestEnvelope)),
            pages = result.pages.map(::mapVerifiedPage),
            missingPaths = result.missingPaths,
            complete = result.complete,
        )
    } catch (error: PageVerifyException) {
        SiteVerifyOutcome.Failed(
            provenance = failureProvenance(error),
            detail = failureDetail(error),
            version = failureVersion(error),
        )
    } catch (error: LinkageError) {
        SiteVerifyOutcome.Failed(PageProvenance.VERIFICATION_FAILED, linkageDetail(error))
    } catch (error: Exception) {
        SiteVerifyOutcome.Failed(PageProvenance.VERIFICATION_FAILED, error.message.orEmpty())
    }

    override fun decodePage(pageBytes: ByteArray): PageDecodeVerification = try {
        PageDecodeVerification.Verified(mapPageInfo(openmeshPageDecode(pageBytes)))
    } catch (error: PageVerifyException) {
        PageDecodeVerification.Failed(
            provenance = failureProvenance(error),
            detail = failureDetail(error),
            version = failureVersion(error),
        )
    } catch (error: LinkageError) {
        PageDecodeVerification.Failed(PageProvenance.VERIFICATION_FAILED, linkageDetail(error))
    } catch (error: Exception) {
        PageDecodeVerification.Failed(PageProvenance.VERIFICATION_FAILED, error.message.orEmpty())
    }

    private fun mapManifestFailure(error: PageVerifyException): ManifestVerifyOutcome =
        ManifestVerifyOutcome.Failed(
            provenance = failureProvenance(error),
            detail = failureDetail(error),
            version = failureVersion(error),
        )

    private fun linkageDetail(error: LinkageError): String =
        "The Rust page verifier is not linked in this build. Run " +
            "apps/android/scripts/build-ffi.sh and rebuild the app. (${error.message.orEmpty()})"

    /**
     * Read the additive `mirror` map from an envelope the Rust core already verified.
     *
     * Any shape problem yields null instead of an exception: the page itself is still verified,
     * and a manifest with malformed mirror provenance is rejected by the core before reaching
     * here. The byte-string fields become hex through [PageCbor], so the body is decoded back.
     */
    private fun parseMirror(envelope: ByteArray): VerifiedMirrorInfo? = runCatching {
        val envelopeObject = PageCbor.decode(envelope) as? JsonObject ?: return@runCatching null
        val bodyHex = (envelopeObject["body"] as? JsonPrimitive)
            ?.takeIf { it.isString }?.content ?: return@runCatching null
        val bodyBytes = Hex.decodeOrNull(bodyHex) ?: return@runCatching null
        val body = PageCbor.decode(bodyBytes) as? JsonObject ?: return@runCatching null
        val mirror = body["mirror"] as? JsonObject ?: return@runCatching null
        val operator = (mirror["operator"] as? JsonPrimitive)
            ?.takeIf { it.isString }?.content ?: return@runCatching null
        val sanitizer = (mirror["sanitizer"] as? JsonPrimitive)
            ?.takeIf { it.isString }?.content ?: return@runCatching null
        val rawPages = mirror["pages"] as? JsonArray ?: return@runCatching null
        val pages = rawPages.mapNotNull { element ->
            val page = element as? JsonObject ?: return@mapNotNull null
            val path = (page["path"] as? JsonPrimitive)?.takeIf { it.isString }?.content
                ?: return@mapNotNull null
            val source = (page["source_url"] as? JsonPrimitive)?.takeIf { it.isString }?.content
                ?: return@mapNotNull null
            if (!PageTextSafety.isSafe(path) || !PageTextSafety.isSafe(source)) {
                return@mapNotNull null
            }
            VerifiedMirrorPage(path = path, sourceUrl = source)
        }
        if (pages.size != rawPages.size) return@runCatching null
        VerifiedMirrorInfo(operator = operator, sanitizer = sanitizer, pages = pages)
    }.getOrNull()

    private fun mapManifest(info: uniffi.openmesh_ffi.FfiManifestInfo): VerifiedManifestInfo =
        VerifiedManifestInfo(
            v = info.v.toInt(),
            siteKeyHex = info.siteKeyHex,
            version = info.version.toLong(),
            updatedMs = info.updatedMs.toLong(),
            index = info.index,
            pages = info.pages.map {
                VerifiedManifestPage(
                    path = it.path,
                    title = it.title,
                    blockIdHex = it.blockIdHex,
                    size = it.size.toInt(),
                )
            },
            assets = info.assets.map {
                VerifiedManifestAsset(
                    blockIdHex = it.blockIdHex,
                    mime = it.mime,
                    size = it.size.toInt(),
                )
            },
            bodySha256Hex = info.bodySha256Hex,
            envelopeSha256Hex = info.envelopeSha256Hex,
            envelopeSize = info.envelopeSize.toInt(),
        )

    private fun mapPageInfo(info: uniffi.openmesh_ffi.FfiPageInfo): VerifiedPageInfo =
        VerifiedPageInfo(
            v = info.v.toInt(),
            blockIdHex = info.blockIdHex,
            size = info.size.toInt(),
            blockCount = info.blockCount.toInt(),
            unsupportedBlocks = info.unsupportedBlocks.toInt(),
            blockedLinks = info.blockedLinks.map { it.toInt() },
            imageBlockIdsHex = info.imageBlockIdsHex,
        )

    private fun mapVerifiedPage(page: uniffi.openmesh_ffi.FfiVerifiedPage): VerifiedPage =
        VerifiedPage(
            path = page.path,
            title = page.title,
            blockIdHex = page.blockIdHex,
            size = page.size.toInt(),
            info = mapPageInfo(page.page),
        )

    private fun failureProvenance(error: PageVerifyException): PageProvenance = when (error) {
        is PageVerifyException.BlockHashMismatch,
        is PageVerifyException.BlockSizeMismatch,
        -> PageProvenance.TAMPER

        is PageVerifyException.SiteMismatch -> PageProvenance.SITE_MISMATCH
        is PageVerifyException.UnsupportedPageVersion,
        is PageVerifyException.UnsupportedManifestVersion,
        -> PageProvenance.UNSUPPORTED

        is PageVerifyException.UnsafeText -> PageProvenance.UNSAFE_TEXT
        is PageVerifyException.SignatureInvalid,
        is PageVerifyException.MalformedManifest,
        is PageVerifyException.MalformedPage,
        is PageVerifyException.ManifestTooLarge,
        is PageVerifyException.PageTooLarge,
        is PageVerifyException.InvalidSiteKey,
        is PageVerifyException.InvalidInput,
        is PageVerifyException.UnknownPage,
        is PageVerifyException.DuplicatePage,
        -> PageProvenance.VERIFICATION_FAILED
    }

    private fun failureVersion(error: PageVerifyException): Int? = when (error) {
        is PageVerifyException.UnsupportedPageVersion -> error.version.toInt()
        is PageVerifyException.UnsupportedManifestVersion -> error.version.toInt()
        else -> null
    }

    private fun failureDetail(error: PageVerifyException): String = when (error) {
        is PageVerifyException.BlockHashMismatch ->
            "Page \"${error.path}\" did not match its manifest hash. Expected " +
                "${error.expected.take(8)}…, computed ${error.actual.take(8)}…."

        is PageVerifyException.BlockSizeMismatch ->
            "Page \"${error.path}\" is ${error.actual} bytes, but the manifest says " +
                "${error.expected} bytes."

        is PageVerifyException.SiteMismatch ->
            "This manifest is signed for site ${error.manifestSite.take(8)}…, not the " +
                "requested site ${error.requestedSite.take(8)}…."

        is PageVerifyException.UnsupportedPageVersion ->
            "This page uses format version ${error.version}; this app reads OMPage v1."

        is PageVerifyException.UnsupportedManifestVersion ->
            "This site manifest uses format version ${error.version}; this app reads v1."

        is PageVerifyException.UnsafeText -> error.detail
        is PageVerifyException.MalformedManifest -> "The site manifest is malformed: ${error.detail}"
        is PageVerifyException.MalformedPage -> "The page is malformed: ${error.detail}"
        is PageVerifyException.SignatureInvalid ->
            "The site manifest signature did not verify. The bytes were modified or signed by " +
                "a different key."

        is PageVerifyException.ManifestTooLarge ->
            "The site manifest is ${error.size} bytes, above the ${error.max}-byte limit."
        is PageVerifyException.PageTooLarge ->
            "The page is ${error.size} bytes, above the ${error.max}-byte limit."
        is PageVerifyException.InvalidSiteKey -> "The site key is not valid: ${error.detail}"
        is PageVerifyException.InvalidInput -> "The page verifier rejected its input: ${error.detail}"
        is PageVerifyException.UnknownPage ->
            "Page \"${error.path}\" is not listed in this site's signed manifest."
        is PageVerifyException.DuplicatePage ->
            "Page \"${error.path}\" was supplied more than once."
    }
}
