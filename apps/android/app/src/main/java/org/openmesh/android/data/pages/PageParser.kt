package org.openmesh.android.data.pages

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/**
 * OMPage v1 normaliser shared by the canonical-CBOR and authoring-JSON readers.
 *
 * Reader rules (pages.md §4.5, §4.6):
 * - an unknown format version is refused before any block is interpreted;
 * - unknown block types are skipped, counted and rendered as a placeholder;
 * - known blocks with malformed fields become an inline fallback, never a page crash;
 * - blocked link targets stay readable but inert;
 * - forbidden control/bidi characters reject the whole page (they are never silently stripped);
 * - v1 limits are enforced; a page above the block or byte cap is rejected.
 *
 * Canonical-CBOR key order is checked for known document/block fields. Unknown keys are ignored
 * and may appear anywhere, as the contract requires readers to tolerate extensions.
 */
object PageParser {
    private val json = Json {
        ignoreUnknownKeys = true
        isLenient = false
    }

    fun parseCbor(bytes: ByteArray): PageDecodeResult {
        if (bytes.size > PageLimits.MAX_PAGE_BLOCK_BYTES) {
            return PageDecodeResult.Failure(
                PageFailureReason.TOO_LARGE,
                "This page block is ${bytes.size} bytes, above the " +
                    "${PageLimits.MAX_PAGE_BLOCK_BYTES}-byte decode limit.",
            )
        }
        val value = try {
            PageCbor.decode(bytes)
        } catch (error: PageCbor.CborException) {
            return PageDecodeResult.Failure(PageFailureReason.MALFORMED, error.message ?: "Invalid CBOR.")
        }
        return normalize(value, canonicalCbor = true)
    }

    fun parseJson(bytes: ByteArray): PageDecodeResult {
        if (bytes.size > PageLimits.MAX_PAGE_BLOCK_BYTES) {
            return PageDecodeResult.Failure(
                PageFailureReason.TOO_LARGE,
                "This page document is ${bytes.size} bytes, above the " +
                    "${PageLimits.MAX_PAGE_BLOCK_BYTES}-byte decode limit.",
            )
        }
        val text = try {
            PageCbor.decodeUtf8Strict(bytes)
        } catch (error: PageCbor.CborException) {
            return PageDecodeResult.Failure(PageFailureReason.MALFORMED, error.message ?: "Invalid UTF-8.")
        }
        return parseJson(text)
    }

    fun parseJson(text: String): PageDecodeResult {
        val value = try {
            json.parseToJsonElement(text)
        } catch (error: Exception) {
            return PageDecodeResult.Failure(
                PageFailureReason.MALFORMED,
                "This page is not valid JSON: ${error.message ?: "parse error"}",
            )
        }
        return normalize(value, canonicalCbor = false)
    }

    fun normalize(value: JsonElement, canonicalCbor: Boolean = false): PageDecodeResult {
        val root = value as? JsonObject
            ?: return PageDecodeResult.Failure(
                PageFailureReason.NOT_OBJECT,
                "The page is not a document object.",
            )

        val version = root.intValue("v")
            ?: return PageDecodeResult.Failure(PageFailureReason.MALFORMED, "The page has no format version.")
        if (version != PAGE_FORMAT_VERSION.toLong()) {
            val asInt = if (version in Int.MIN_VALUE..Int.MAX_VALUE) version.toInt() else Int.MAX_VALUE
            return PageDecodeResult.Failure(
                PageFailureReason.UNSUPPORTED_VERSION,
                "This page uses format version $version; this app only reads version " +
                    "$PAGE_FORMAT_VERSION.",
                asInt,
            )
        }

        val rawBlocks = root["blocks"] as? JsonArray
            ?: return PageDecodeResult.Failure(PageFailureReason.MALFORMED, "The page has no block list.")
        if (rawBlocks.size > PageLimits.MAX_BLOCKS_PER_PAGE) {
            return PageDecodeResult.Failure(
                PageFailureReason.TOO_LARGE,
                "This page has ${rawBlocks.size} blocks; the v1 limit is " +
                    "${PageLimits.MAX_BLOCKS_PER_PAGE}.",
            )
        }

        if (canonicalCbor && !hasCanonicalFieldOrder(root, ROOT_FIELD_ORDER)) {
            return PageDecodeResult.Failure(
                PageFailureReason.MALFORMED,
                "CBOR map keys are not in canonical page field order.",
            )
        }

        val blocks = ArrayList<PageBlock>(rawBlocks.size)
        try {
            rawBlocks.forEachIndexed { index, raw ->
                if (canonicalCbor && raw is JsonObject) {
                    val type = raw.stringValue("type")
                    val order = type?.let { BLOCK_FIELD_ORDER[it] }
                    if (order != null && !hasCanonicalFieldOrder(raw, order)) {
                        throw CanonicalOrderException()
                    }
                }
                blocks += normalizeBlock(raw, index)
            }
        } catch (_: UnsafePageTextException) {
            return PageDecodeResult.Failure(
                PageFailureReason.UNSAFE_TEXT,
                "This page contains control or bidirectional text characters and was not rendered.",
            )
        } catch (_: CanonicalOrderException) {
            return PageDecodeResult.Failure(
                PageFailureReason.MALFORMED,
                "CBOR map keys are not in canonical page field order.",
            )
        }
        return PageDecodeResult.Success(PageDocument(v = PAGE_FORMAT_VERSION, blocks = blocks))
    }

    private fun normalizeBlock(raw: JsonElement, index: Int): PageBlock {
        val obj = raw as? JsonObject ?: return PageBlock.Invalid(index)
        val type = obj.stringValue("type") ?: return PageBlock.Invalid(index)
        return try {
            when (type) {
                "heading" -> {
                    val level = obj.intValue("level")?.toInt()
                        ?: throw MalformedBlockException()
                    if (level !in 1..4) throw MalformedBlockException()
                    PageBlock.Heading(level, obj.requiredText("text", PageLimits.MAX_HEADING_CHARS))
                }
                "paragraph" -> PageBlock.Paragraph(
                    obj.requiredText("text", PageLimits.MAX_PARAGRAPH_CHARS),
                )
                "list" -> {
                    val variant = when (obj.stringValue("variant")) {
                        "bullet" -> ListVariant.BULLET
                        "number" -> ListVariant.NUMBER
                        else -> throw MalformedBlockException()
                    }
                    val rawItems = obj["items"] as? JsonArray ?: throw MalformedBlockException()
                    if (rawItems.isEmpty() || rawItems.size > PageLimits.MAX_LIST_ITEMS) {
                        throw MalformedBlockException()
                    }
                    val items = rawItems.map { item ->
                        val text = item.stringValueOrNull() ?: throw MalformedBlockException()
                        checkedText(text, PageLimits.MAX_LIST_ITEM_CHARS)
                    }
                    PageBlock.ListBlock(variant, items)
                }
                "quote" -> {
                    val text = obj.requiredText("text", PageLimits.MAX_QUOTE_CHARS)
                    val attribution = obj.optionalText("attribution", PageLimits.MAX_ATTRIBUTION_CHARS)
                    PageBlock.Quote(text, attribution)
                }
                "code" -> {
                    val text = obj.requiredText("text", PageLimits.MAX_CODE_CHARS)
                    val lang = obj.optionalText("lang", PageLimits.MAX_CODE_LANG_CHARS)
                    PageBlock.Code(text, lang)
                }
                "table" -> {
                    val rawColumns = obj["columns"] as? JsonArray ?: throw MalformedBlockException()
                    if (rawColumns.size !in PageLimits.MIN_TABLE_COLUMNS..PageLimits.MAX_TABLE_COLUMNS) {
                        throw MalformedBlockException()
                    }
                    val columns = rawColumns.map { column ->
                        val text = column.stringValueOrNull() ?: throw MalformedBlockException()
                        checkedText(text, PageLimits.MAX_TABLE_CELL_CHARS)
                    }
                    val rawRows = obj["rows"] as? JsonArray ?: throw MalformedBlockException()
                    if (rawRows.size !in PageLimits.MIN_TABLE_ROWS..PageLimits.MAX_TABLE_ROWS) {
                        throw MalformedBlockException()
                    }
                    val rows = rawRows.map { row ->
                        val cells = row as? JsonArray ?: throw MalformedBlockException()
                        if (cells.size != columns.size) throw MalformedBlockException()
                        cells.map { cell ->
                            val text = cell.stringValueOrNull() ?: throw MalformedBlockException()
                            checkedText(text, PageLimits.MAX_TABLE_CELL_CHARS)
                        }
                    }
                    PageBlock.Table(columns, rows)
                }
                "image" -> {
                    val block = blockId(obj["block"]) ?: throw MalformedBlockException()
                    val alt = obj.requiredText("alt", PageLimits.MAX_IMAGE_ALT_CHARS)
                    val caption = obj.optionalText("caption", PageLimits.MAX_IMAGE_CAPTION_CHARS)
                    PageBlock.Image(block, alt, caption)
                }
                "link" -> {
                    val text = obj.requiredText("text", PageLimits.MAX_LINK_TEXT_CHARS)
                    val to = obj.stringValue("to") ?: throw MalformedBlockException()
                    // The target may be blocked (external/invalid), but it must still be safe
                    // text; a blocked target stays in the tree as inert text and is never
                    // navigated. No length rejection here: an over-long target becomes a
                    // blocked link with an explanation instead of losing the whole block.
                    checkTextSafety(to)
                    PageBlock.Link(text, parsePageLinkTarget(to))
                }
                "divider" -> PageBlock.Divider
                "callout" -> {
                    val variant = when (obj.stringValue("variant")) {
                        "info" -> CalloutVariant.INFO
                        "tip" -> CalloutVariant.TIP
                        "warning" -> CalloutVariant.WARNING
                        else -> throw MalformedBlockException()
                    }
                    val title = obj.optionalText("title", PageLimits.MAX_CALLOUT_TITLE_CHARS)
                    val text = obj.requiredText("text", PageLimits.MAX_CALLOUT_TEXT_CHARS)
                    PageBlock.Callout(variant, title, text)
                }
                else -> PageBlock.Unknown(index)
            }
        } catch (_: MalformedBlockException) {
            PageBlock.Invalid(index)
        }
    }

    private fun blockId(value: JsonElement?): String? {
        val text = value?.stringValueOrNull() ?: return null
        val normalized = text.trim().lowercase()
        return if (normalized.matches(Regex("^[0-9a-f]{64}$"))) normalized else null
    }

    private fun JsonObject.requiredText(key: String, limit: Int): String {
        val text = stringValueOrNull(key) ?: throw MalformedBlockException()
        return checkedText(text, limit)
    }

    private fun JsonObject.optionalText(key: String, limit: Int): String? {
        val text = stringValueOrNull(key) ?: return null
        val checked = checkedText(text, limit)
        return checked.ifEmpty { null }
    }

    private fun JsonObject.stringValue(key: String): String? = stringValueOrNull(key)

    private fun checkedText(text: String, limit: Int): String {
        checkTextSafety(text)
        if (text.codePointCount(0, text.length) > limit) throw MalformedBlockException()
        return text
    }

    /** Reject U+0000, C0 (except \n and \t), C1, DEL and Unicode Bidi_Control characters. */
    private fun checkTextSafety(text: String) {
        var index = 0
        while (index < text.length) {
            val character = text[index]
            if (Character.isHighSurrogate(character)) {
                if (index + 1 >= text.length || !Character.isLowSurrogate(text[index + 1])) {
                    throw UnsafePageTextException()
                }
                index += 2
                continue
            }
            if (Character.isLowSurrogate(character)) throw UnsafePageTextException()
            val code = character.code
            val forbidden = code in 0x00..0x08 ||
                code == 0x0B || code == 0x0C ||
                code in 0x0E..0x1F ||
                code == 0x7F ||
                code in 0x80..0x9F ||
                code == 0x061C || code == 0x200E || code == 0x200F ||
                code in 0x202A..0x202E ||
                code in 0x2066..0x2069
            if (forbidden) throw UnsafePageTextException()
            index += 1
        }
    }

    private fun hasCanonicalFieldOrder(obj: JsonObject, order: List<String>): Boolean {
        var last = -1
        for (key in obj.keys) {
            val position = order.indexOf(key)
            if (position < 0) continue
            if (position < last) return false
            last = position
        }
        return true
    }

    private fun JsonObject.intValue(key: String): Long? {
        val primitive = this[key] as? JsonPrimitive ?: return null
        if (primitive is JsonNull || primitive.isString) return null
        return primitive.content.toLongOrNull()
    }

    private fun JsonObject.stringValueOrNull(key: String): String? =
        (this[key] as? JsonPrimitive)?.takeIf { it.isString }?.content

    private fun JsonElement.stringValueOrNull(): String? =
        (this as? JsonPrimitive)?.takeIf { it.isString }?.content

    private class MalformedBlockException : Exception()
    private class UnsafePageTextException : Exception()
    private class CanonicalOrderException : Exception()

    private val ROOT_FIELD_ORDER = listOf("v", "blocks")

    /** Canonical CBOR field order for every v1 block type (pages.md §4.4). */
    private val BLOCK_FIELD_ORDER = mapOf(
        "heading" to listOf("type", "level", "text"),
        "paragraph" to listOf("type", "text"),
        "list" to listOf("type", "variant", "items"),
        "quote" to listOf("type", "text", "attribution"),
        "code" to listOf("type", "text", "lang"),
        "table" to listOf("type", "columns", "rows"),
        "image" to listOf("type", "block", "alt", "caption"),
        "link" to listOf("type", "text", "to"),
        "divider" to listOf("type"),
        "callout" to listOf("type", "variant", "title", "text"),
    )
}
