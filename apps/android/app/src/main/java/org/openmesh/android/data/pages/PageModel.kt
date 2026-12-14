package org.openmesh.android.data.pages

/**
 * OMPage v1 document model (docs/design/pages.md §4, ADR-0013).
 *
 * Both the canonical-CBOR wire form and the authoring-JSON form normalise into this same typed
 * block tree. The renderer only ever sees these data classes: no block field is interpreted as
 * markup and the model carries no URLs that could open an external viewer.
 */

/** Format major version implemented by this client (pages.md §4.1). */
const val PAGE_FORMAT_VERSION = 1

/** Normative v1 schema limits (pages.md §4.2). Characters are Unicode scalar values. */
object PageLimits {
    const val MAX_BLOCKS_PER_PAGE = 64
    const val MAX_HEADING_CHARS = 120
    const val MAX_PARAGRAPH_CHARS = 1_000
    const val MAX_LIST_ITEMS = 20
    const val MAX_LIST_ITEM_CHARS = 200
    const val MAX_QUOTE_CHARS = 1_000
    const val MAX_ATTRIBUTION_CHARS = 80
    const val MAX_CODE_CHARS = 2_000
    const val MAX_CODE_LANG_CHARS = 16
    const val MIN_TABLE_COLUMNS = 2
    const val MAX_TABLE_COLUMNS = 4
    const val MIN_TABLE_ROWS = 1
    const val MAX_TABLE_ROWS = 16
    const val MAX_TABLE_CELL_CHARS = 120
    const val MAX_IMAGE_ALT_CHARS = 160

    /** Renderer guard matching the web client; the contract sets no caption cap. */
    const val MAX_IMAGE_CAPTION_CHARS = 400
    const val MAX_LINK_TEXT_CHARS = 80
    const val MAX_CALLOUT_TITLE_CHARS = 80
    const val MAX_CALLOUT_TEXT_CHARS = 500

    /** Hard decoder cap for one transported page block (64 KiB). */
    const val MAX_PAGE_BLOCK_BYTES = 64 * 1024

    /** Maximum page path length in bytes (pages.md §7.1). */
    const val MAX_PAGE_PATH_BYTES = 64
    const val MAX_PAGE_PATH_SEGMENT_CHARS = 32

    /** Maximum canonical `om://` address length (64 + 6 + 1 + 64). */
    const val MAX_ADDRESS_CHARS = 135
}

/** Result of decoding one transported page block or authoring document. */
sealed interface PageDecodeResult {
    data class Success(val document: PageDocument) : PageDecodeResult
    data class Failure(
        val reason: PageFailureReason,
        val detail: String,
        /** Set for [PageFailureReason.UNSUPPORTED_VERSION]. */
        val version: Int? = null,
    ) : PageDecodeResult
}

enum class PageFailureReason {
    /** The root value is not a document object. */
    NOT_OBJECT,

    /** `v` names a format this client does not implement. */
    UNSUPPORTED_VERSION,

    /** Not valid CBOR/JSON or not a v1 document shape. */
    MALFORMED,

    /** Above a hard page limit (bytes or block count). */
    TOO_LARGE,

    /** Forbidden control or bidi-spoofing characters in page text. */
    UNSAFE_TEXT,
}

/** One decoded page document. */
data class PageDocument(
    val v: Int = PAGE_FORMAT_VERSION,
    val blocks: List<PageBlock>,
) {
    val unknownBlocks: Int get() = blocks.count { it is PageBlock.Unknown }
    val invalidBlocks: Int get() = blocks.count { it is PageBlock.Invalid }

    /** Render-order indices of links whose target could never be navigated. */
    val blockedLinks: List<Int>
        get() = blocks.mapIndexedNotNull { index, block ->
            if (block is PageBlock.Link && block.target is PageLinkTarget.Blocked) index else null
        }
}

/** A flat, non-nesting v1 page block (pages.md §4.2). */
sealed interface PageBlock {
    data class Heading(val level: Int, val text: String) : PageBlock
    data class Paragraph(val text: String) : PageBlock
    data class ListBlock(val variant: ListVariant, val items: List<String>) : PageBlock
    data class Quote(val text: String, val attribution: String? = null) : PageBlock
    data class Code(val text: String, val lang: String? = null) : PageBlock
    data class Table(val columns: List<String>, val rows: List<List<String>>) : PageBlock
    data class Image(val block: String, val alt: String, val caption: String? = null) : PageBlock
    data class Link(val text: String, val target: PageLinkTarget) : PageBlock
    data object Divider : PageBlock
    data class Callout(
        val variant: CalloutVariant,
        val title: String? = null,
        val text: String,
    ) : PageBlock

    /** A block type from a newer OMPage version: never interpreted, rendered as a placeholder. */
    data class Unknown(val index: Int) : PageBlock

    /** A known block type whose fields were malformed: rendered as an inline fallback. */
    data class Invalid(val index: Int) : PageBlock
}

enum class ListVariant { BULLET, NUMBER }

enum class CalloutVariant { INFO, TIP, WARNING }

/** A validated link target. Only same-site paths and `om://` addresses can ever be activated. */
sealed interface PageLinkTarget {
    data class SameSite(val path: String) : PageLinkTarget
    data class Mesh(val site: String, val path: String?, val address: String) : PageLinkTarget
    data class Blocked(val reason: BlockedLinkReason, val raw: String) : PageLinkTarget
}

enum class BlockedLinkReason { EXTERNAL, SCHEME, INVALID }

/** Plain-language explanation shown next to an inert blocked link (pages.md §4.6). */
fun blockedLinkReason(reason: BlockedLinkReason): String = when (reason) {
    BlockedLinkReason.EXTERNAL -> "External web link blocked — mesh pages cannot open websites."
    BlockedLinkReason.SCHEME -> "This link uses an address type OpenMesh does not open."
    BlockedLinkReason.INVALID -> "This link target is not valid, so it was not made clickable."
}
