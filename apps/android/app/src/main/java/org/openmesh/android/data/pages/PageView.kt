package org.openmesh.android.data.pages

/**
 * Wire MIME strings for OMPage resources (pages.md §6.1, pages-catalog.md §4.1).
 */
const val MIME_PAGE_MANIFEST_CBOR: String = "application/openmesh-page-manifest+cbor"
const val MIME_PAGE_CBOR: String = "application/openmesh-page+cbor"
const val MIME_PAGE_JSON: String = "application/openmesh-page+json"
const val MIME_PAGE_CATALOG_CBOR: String = "application/openmesh-page-catalog+cbor"

/** True for every resource the page pipeline may receive (catalog included). */
fun isPageWireMime(mime: String): Boolean =
    mime.equals(MIME_PAGE_MANIFEST_CBOR, ignoreCase = true) ||
        mime.equals(MIME_PAGE_CBOR, ignoreCase = true) ||
        mime.equals(MIME_PAGE_JSON, ignoreCase = true) ||
        mime.equals(MIME_PAGE_CATALOG_CBOR, ignoreCase = true)

fun isPageManifestMime(mime: String): Boolean =
    mime.equals(MIME_PAGE_MANIFEST_CBOR, ignoreCase = true)

fun isPageDocumentMime(mime: String): Boolean =
    mime.equals(MIME_PAGE_CBOR, ignoreCase = true) ||
        mime.equals(MIME_PAGE_JSON, ignoreCase = true)

/**
 * One rendered page whose manifest and page block were verified by the Rust core.
 *
 * Both the bundled fixture source and the on-device/mesh cache path produce this model, so the
 * Compose surface renders and labels them identically.
 */
data class PageView(
    val siteKey: String,
    val path: String,
    val title: String,
    val version: Long,
    val updatedMs: Long,
    val index: String,
    val manifest: VerifiedManifestInfo,
    val page: VerifiedPage,
    val document: PageDocument,
    val mirror: VerifiedMirrorInfo? = manifest.mirror,
    val fromCache: Boolean = false,
    /** Time this copy was first saved on device, when known. */
    val cachedAtMs: Long? = null,
    /** Time this fetch verified the copy (cached reads use the cache time). */
    val verifiedAtMs: Long? = null,
    /** True for a private/session-only copy that is intentionally not written to disk. */
    val privateSessionOnly: Boolean = false,
    /** False when the verified page could not be saved because of a cache quota/disk error. */
    val savedToCache: Boolean = true,
) {
    val sourceUrl: String? get() = mirror?.sourceUrl(path)
}

/** Convert a bundled fixture page into the shared render model. */
fun LoadedFixturePage.toPageView(nowMs: Long = System.currentTimeMillis()): PageView {
    val verified = VerifiedPage(
        path = path,
        title = title,
        blockIdHex = blockId,
        size = size,
        info = info,
    )
    return PageView(
        siteKey = manifest.siteKeyHex,
        path = path,
        title = title,
        version = manifest.version,
        updatedMs = manifest.updatedMs,
        index = manifest.index,
        manifest = manifest,
        page = verified,
        document = document,
        mirror = manifest.mirror,
        fromCache = true,
        cachedAtMs = null,
        verifiedAtMs = nowMs,
        privateSessionOnly = false,
        savedToCache = true,
    )
}
