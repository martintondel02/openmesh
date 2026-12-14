package org.openmesh.android.data.pages

import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.openmesh.android.util.Hex

/**
 * Minimal strict reader for the OMPage v1 canonical-CBOR subset (pages.md §4.4).
 *
 * Accepted: definite-length maps/arrays/byte strings/text strings, unsigned and negative
 * integers, booleans and null (unknown keys may carry them). Rejected: indefinite lengths, tags,
 * floats, non-text map keys, duplicate keys, trailing bytes, invalid UTF-8, oversized
 * lengths/items, deep nesting and out-of-range integers. The result is a [JsonElement] so the
 * authoring-JSON path and the wire path share one normaliser and produce the same typed tree.
 *
 * Byte strings become lowercase hex text in that intermediate view. This is the JSON rendering of
 * a SHA-256 block id (pages.md §4.4), which is the only binary field a v1 block can contain.
 */
object PageCbor {
    private const val MAX_DEPTH = 16
    private const val MAX_ITEMS = 512

    class CborException(message: String) : IllegalArgumentException(message)

    fun decode(bytes: ByteArray): JsonElement {
        if (bytes.size > PageLimits.MAX_PAGE_BLOCK_BYTES) {
            throw CborException(
                "block is too large to decode (${bytes.size} bytes, limit " +
                    "${PageLimits.MAX_PAGE_BLOCK_BYTES})",
            )
        }
        val reader = Reader(bytes)
        val value = reader.readValue(0)
        if (!reader.atEnd()) throw CborException("trailing bytes after the CBOR value")
        return value
    }

    /** Strict UTF-8: invalid byte sequences and unpaired surrogates are rejected, not replaced. */
    fun decodeUtf8Strict(bytes: ByteArray): String {
        val decoder = Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
        return try {
            decoder.decode(ByteBuffer.wrap(bytes)).toString()
        } catch (_: CharacterCodingException) {
            throw CborException("text is not valid UTF-8")
        }
    }

    private class Reader(private val data: ByteArray) {
        private var pos = 0
        private var items = 0

        fun atEnd(): Boolean = pos >= data.size

        fun readValue(depth: Int): JsonElement {
            items += 1
            if (items > MAX_ITEMS) throw CborException("CBOR item budget exceeded")
            if (depth > MAX_DEPTH) throw CborException("CBOR nesting is too deep")

            val initial = readByte()
            val major = initial ushr 5
            val additional = initial and 0x1F
            return when (major) {
                0 -> JsonPrimitive(readArgument(additional))
                1 -> {
                    val argument = readArgument(additional)
                    JsonPrimitive(-1L - argument)
                }
                2 -> {
                    val length = countArgument(additional, max = data.size)
                    JsonPrimitive(Hex.encode(readBytes(length)))
                }
                3 -> {
                    val length = countArgument(additional, max = data.size)
                    JsonPrimitive(decodeUtf8Strict(readBytes(length)))
                }
                4 -> {
                    val count = countArgument(additional, max = MAX_ITEMS)
                    JsonArray(List(count) { readValue(depth + 1) })
                }
                5 -> {
                    val count = countArgument(additional, max = MAX_ITEMS)
                    val map = LinkedHashMap<String, JsonElement>(count)
                    repeat(count) {
                        val key = readValue(depth + 1)
                        val text = (key as? JsonPrimitive)?.takeIf { it.isString }?.content
                            ?: throw CborException("CBOR map keys must be text")
                        if (map.containsKey(text)) {
                            throw CborException("duplicate CBOR map key \"$text\"")
                        }
                        map[text] = readValue(depth + 1)
                    }
                    JsonObject(map)
                }
                6 -> throw CborException("CBOR tags are not allowed in canonical page blocks")
                7 -> when (additional) {
                    20 -> JsonPrimitive(false)
                    21 -> JsonPrimitive(true)
                    22 -> JsonNull
                    25, 26, 27 ->
                        throw CborException("floating-point values are not allowed in canonical page blocks")
                    24 -> throw CborException("unsupported CBOR simple value")
                    31 -> throw CborException("indefinite-length CBOR is not canonical")
                    else -> throw CborException("unsupported CBOR simple value $additional")
                }
                else -> throw CborException("invalid CBOR major type $major")
            }
        }

        private fun readArgument(additional: Int): Long {
            if (additional < 24) return additional.toLong()
            if (additional == 24) {
                val value = readByte()
                if (value < 24) throw CborException("non-minimal CBOR integer/length encoding")
                return value.toLong()
            }
            if (additional == 25) {
                need(2)
                val value = ((data[pos].toInt() and 0xFF) shl 8) or
                    (data[pos + 1].toInt() and 0xFF)
                pos += 2
                if (value <= 0xFF) throw CborException("non-minimal CBOR integer/length encoding")
                return value.toLong()
            }
            if (additional == 26) {
                need(4)
                var value = 0L
                repeat(4) {
                    value = (value shl 8) or (data[pos++].toInt() and 0xFF).toLong()
                }
                if (value <= 0xFFFF) throw CborException("non-minimal CBOR integer/length encoding")
                return value
            }
            if (additional == 27) {
                need(8)
                var value = 0L
                repeat(8) {
                    value = (value shl 8) or (data[pos++].toInt() and 0xFF).toLong()
                }
                // Values above Long.MAX_VALUE cannot be represented; no v1 field needs them.
                if (value < 0) throw CborException("CBOR integer exceeds the supported range")
                if (value <= 0xFFFF_FFFFL) {
                    throw CborException("non-minimal CBOR integer/length encoding")
                }
                return value
            }
            if (additional == 31) throw CborException("indefinite-length CBOR is not canonical")
            throw CborException("reserved CBOR additional information $additional")
        }

        private fun countArgument(additional: Int, max: Int): Int {
            val argument = readArgument(additional)
            if (argument < 0 || argument > max || argument > Int.MAX_VALUE) {
                throw CborException("CBOR length is out of range")
            }
            return argument.toInt()
        }

        private fun readBytes(count: Int): ByteArray {
            need(count)
            val out = data.copyOfRange(pos, pos + count)
            pos += count
            return out
        }

        private fun need(count: Int) {
            if (count < 0 || pos + count > data.size) {
                throw CborException("unexpected end of block")
            }
        }

        private fun readByte(): Int {
            if (pos >= data.size) throw CborException("unexpected end of block")
            return data[pos++].toInt() and 0xFF
        }
    }
}
