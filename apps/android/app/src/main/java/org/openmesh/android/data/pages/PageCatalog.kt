package org.openmesh.android.data.pages

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.openmesh.android.util.Hex

const val PAGE_CATALOG_FORMAT_VERSION = 1
const val MAX_CATALOG_BYTES = 2_048
const val MAX_CATALOG_ENTRIES = 8
const val MAX_CATALOG_TITLE_CHARS = 64
const val MAX_CATALOG_DESCRIPTION_CHARS = 160
const val MAX_CATALOG_ENTRY_PAGES = 8
const val MAX_CATALOG_ENTRY_BYTES = 65_536
const val MAX_CATALOG_TRACKED_HINTS = 256

/** One unauthenticated public-site hint from a Public Mesh catalog (pages-catalog.md §4). */
@Serializable
data class CatalogHint(
    val siteKey: String,
    val version: Long,
    val title: String,
    val pages: Int,
    val bytes: Int,
    val updatedMs: Long,
    val expiresMs: Long? = null,
    val channel: String? = null,
    val description: String? = null,
    val firstSeenMs: Long = 0,
    val lastSeenMs: Long = 0,
    val sourceNodeId: String? = null,
) {
    fun isExpired(nowMs: Long): Boolean = expiresMs != null && expiresMs <= nowMs

    fun sameMetadata(other: CatalogHint): Boolean =
        siteKey == other.siteKey &&
            version == other.version &&
            title == other.title &&
            pages == other.pages &&
            bytes == other.bytes &&
            updatedMs == other.updatedMs &&
            expiresMs == other.expiresMs &&
            channel == other.channel &&
            description == other.description
}

data class CatalogDocument(
    val entries: List<CatalogHint>,
    val rawBytesId: String,
)

sealed interface CatalogParseResult {
    data class Ok(val document: CatalogDocument) : CatalogParseResult
    data class Rejected(val reason: String) : CatalogParseResult
}

/** Strict canonical-CBOR reader for `page-catalog` (pages-catalog.md §4). Never signed. */
object PageCatalogParser {
    fun parse(bytes: ByteArray): CatalogParseResult {
        if (bytes.isEmpty()) return CatalogParseResult.Rejected("catalog is empty")
        if (bytes.size > MAX_CATALOG_BYTES) {
            return CatalogParseResult.Rejected(
                "catalog is ${bytes.size} bytes, above the $MAX_CATALOG_BYTES-byte limit",
            )
        }
        val root = try {
            PageCbor.decode(bytes) as? JsonObject
        } catch (error: PageCbor.CborException) {
            return CatalogParseResult.Rejected(error.message ?: "catalog is not valid canonical CBOR")
        } ?: return CatalogParseResult.Rejected("catalog root is not an object")
        val version = root.uint("v")
            ?: return CatalogParseResult.Rejected("catalog has no valid format version")
        if (version != PAGE_CATALOG_FORMAT_VERSION.toLong()) {
            return CatalogParseResult.Rejected(
                "catalog format version $version is not supported (this app reads v1)",
            )
        }
        val rawEntries = root["entries"] as? JsonArray
            ?: return CatalogParseResult.Rejected("catalog has no entries array")
        if (rawEntries.size !in 1..MAX_CATALOG_ENTRIES) {
            return CatalogParseResult.Rejected(
                "catalog has ${rawEntries.size} entries; the limit is 1..$MAX_CATALOG_ENTRIES",
            )
        }
        val entries = ArrayList<CatalogHint>(rawEntries.size)
        val seenSites = HashSet<String>()
        for (raw in rawEntries) {
            val obj = raw as? JsonObject
                ?: return CatalogParseResult.Rejected("catalog entry is not an object")
            val siteBytes = (obj["site"] as? JsonPrimitive)?.takeIf { it.isString }?.content
                ?.let { Hex.decodeOrNull(it) }
                ?: return CatalogParseResult.Rejected("catalog entry has no valid site key")
            if (siteBytes.size != 32) {
                return CatalogParseResult.Rejected("catalog entry site key is not 32 bytes")
            }
            val siteKey = Hex.encode(siteBytes)
            if (!seenSites.add(siteKey)) {
                return CatalogParseResult.Rejected("catalog contains duplicate site key $siteKey")
            }
            val versionValue = obj.uint("version")
                ?: return CatalogParseResult.Rejected("catalog entry has no valid version")
            val title = obj.text("title", MAX_CATALOG_TITLE_CHARS)
                ?: return CatalogParseResult.Rejected("catalog entry has an invalid title")
            val pages = obj.uint("pages")
                ?: return CatalogParseResult.Rejected("catalog entry has no valid pages count")
            if (pages !in 1L..MAX_CATALOG_ENTRY_PAGES.toLong()) {
                return CatalogParseResult.Rejected("catalog entry pages must be 1..$MAX_CATALOG_ENTRY_PAGES")
            }
            val pageBytes = obj.uint("bytes")
                ?: return CatalogParseResult.Rejected("catalog entry has no valid byte count")
            if (pageBytes !in 1L..MAX_CATALOG_ENTRY_BYTES.toLong()) {
                return CatalogParseResult.Rejected("catalog entry bytes must be 1..$MAX_CATALOG_ENTRY_BYTES")
            }
            val updatedMs = obj.uint("updated_ms")
                ?: return CatalogParseResult.Rejected("catalog entry has no valid updated_ms")
            val expiresMs = if (obj.containsKey("expires_ms")) {
                val value = obj.uint("expires_ms")
                    ?: return CatalogParseResult.Rejected("catalog entry has an invalid expires_ms")
                if (value <= updatedMs) {
                    return CatalogParseResult.Rejected("catalog entry expires_ms must be greater than updated_ms")
                }
                value
            } else {
                null
            }
            val channel = if (obj.containsKey("channel")) {
                val primitive = obj["channel"] as? JsonPrimitive
                    ?: return CatalogParseResult.Rejected("catalog channel is not bytes")
                if (!primitive.isString) return CatalogParseResult.Rejected("catalog channel is not bytes")
                val decoded = Hex.decodeOrNull(primitive.content)
                    ?: return CatalogParseResult.Rejected("catalog channel is not hex bytes")
                if (decoded.size != 8) return CatalogParseResult.Rejected("catalog channel is not 8 bytes")
                Hex.encode(decoded)
            } else {
                null
            }
            val description = if (obj.containsKey("description")) {
                val primitive = obj["description"] as? JsonPrimitive
                    ?: return CatalogParseResult.Rejected("catalog description is not text")
                if (!primitive.isString) return CatalogParseResult.Rejected("catalog description is not text")
                val text = primitive.content
                if (text.isEmpty() || PageTextSafety.codePointCount(text) > MAX_CATALOG_DESCRIPTION_CHARS ||
                    !PageTextSafety.isSafe(text)
                ) {
                    return CatalogParseResult.Rejected("catalog description is invalid")
                }
                text
            } else {
                null
            }
            entries += CatalogHint(
                siteKey = siteKey,
                version = versionValue,
                title = title,
                pages = pages.toInt(),
                bytes = pageBytes.toInt(),
                updatedMs = updatedMs,
                expiresMs = expiresMs,
                channel = channel,
                description = description,
            )
        }
        // The decoder normalises an unsorted input into canonical ascending site-key order.
        entries.sortBy { it.siteKey }
        return CatalogParseResult.Ok(
            CatalogDocument(entries = entries, rawBytesId = PageHashes.sha256Hex(bytes)),
        )
    }

    private fun JsonObject.uint(key: String): Long? {
        val primitive = this[key] as? JsonPrimitive ?: return null
        if (primitive is kotlinx.serialization.json.JsonNull || primitive.isString) return null
        val value = primitive.content.toLongOrNull() ?: return null
        return if (value >= 0) value else null
    }

    private fun JsonObject.text(key: String, maxChars: Int): String? {
        val primitive = this[key] as? JsonPrimitive ?: return null
        if (!primitive.isString) return null
        val text = primitive.content
        if (text.isEmpty() || PageTextSafety.codePointCount(text) > maxChars ||
            !PageTextSafety.isSafe(text)
        ) {
            return null
        }
        return text
    }
}

data class CatalogMergeReport(
    val added: Int = 0,
    val updated: Int = 0,
    val unchanged: Int = 0,
    val stale: Int = 0,
    val conflicts: Int = 0,
    val expired: Int = 0,
    val duplicateDocument: Boolean = false,
)

/**
 * Hint merge rules (pages-catalog.md §6.3): expiry skip, stale reject, equal-version conflict
 * keeps the tracked hint, newer version replaces; a verified manifest version always outranks a
 * lower-version hint. Hints are never authority.
 */
object PageCatalogMerge {
    fun merge(
        tracked: Map<String, CatalogHint>,
        document: CatalogDocument,
        nowMs: Long,
        verifiedVersions: Map<String, Long> = emptyMap(),
        seenDocumentIds: Set<String> = emptySet(),
        sourceNodeId: String? = null,
    ): Pair<Map<String, CatalogHint>, CatalogMergeReport> {
        if (document.rawBytesId in seenDocumentIds) {
            return tracked to CatalogMergeReport(duplicateDocument = true)
        }
        val working = LinkedHashMap<String, CatalogHint>(tracked)
        var added = 0
        var updated = 0
        var unchanged = 0
        var stale = 0
        var conflicts = 0
        var expired = 0
        for (incoming in document.entries) {
            if (incoming.isExpired(nowMs)) {
                expired += 1
                continue
            }
            val verifiedVersion = verifiedVersions[incoming.siteKey]
            if (verifiedVersion != null && incoming.version < verifiedVersion) {
                stale += 1
                continue
            }
            val existing = working[incoming.siteKey]
            if (existing == null) {
                working[incoming.siteKey] = incoming.copy(
                    firstSeenMs = nowMs,
                    lastSeenMs = nowMs,
                    sourceNodeId = sourceNodeId,
                )
                added += 1
                continue
            }
            when {
                incoming.version < existing.version -> stale += 1
                incoming.version == existing.version && incoming.sameMetadata(existing) -> {
                    working[incoming.siteKey] = existing.copy(lastSeenMs = nowMs)
                    unchanged += 1
                }
                incoming.version == existing.version -> conflicts += 1
                else -> {
                    working[incoming.siteKey] = incoming.copy(
                        firstSeenMs = existing.firstSeenMs,
                        lastSeenMs = nowMs,
                        sourceNodeId = sourceNodeId,
                    )
                    updated += 1
                }
            }
        }
        return working to CatalogMergeReport(
            added = added,
            updated = updated,
            unchanged = unchanged,
            stale = stale,
            conflicts = conflicts,
            expired = expired,
        )
    }
}

@Serializable
data class CatalogIndex(
    val v: Int = 1,
    val hints: List<CatalogHint> = emptyList(),
    val seenDocumentIds: List<String> = emptyList(),
)

data class CatalogIngestOutcome(
    val accepted: Boolean,
    val reason: String? = null,
    val report: CatalogMergeReport = CatalogMergeReport(),
    val hints: List<CatalogHint> = emptyList(),
)

/**
 * Clearable, durable hint list learned from Public Mesh `page-catalog` resources. It is separate
 * from cached pages: clearing hints never clears pages and hints never trigger a fetch.
 */
class PageCatalogStore(
    private val dataStore: DataStore<Preferences>,
    private val clock: () -> Long = { System.currentTimeMillis() },
    private val maxHints: Int = MAX_CATALOG_TRACKED_HINTS,
) {
    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }
    private val mutex = Mutex()
    private var loaded = false
    private var index = CatalogIndex()

    suspend fun load(nowMs: Long = clock()): List<CatalogHint> = mutex.withLock {
        ensureLoadedLocked()
        val pruned = index.hints.filterNot { it.isExpired(nowMs) }
        if (pruned.size != index.hints.size) {
            index = index.copy(hints = pruned)
            persistIndex()
        }
        index.hints.sortedByDescending { it.updatedMs }
    }

    suspend fun ingest(
        bytes: ByteArray,
        sourceNodeId: String?,
        nowMs: Long = clock(),
        verifiedVersions: Map<String, Long> = emptyMap(),
    ): CatalogIngestOutcome = mutex.withLock {
        ensureLoadedLocked()
        val parsed = when (val result = PageCatalogParser.parse(bytes)) {
            is CatalogParseResult.Rejected -> return@withLock CatalogIngestOutcome(
                accepted = false,
                reason = result.reason,
                hints = currentHints(),
            )
            is CatalogParseResult.Ok -> result.document
        }
        val tracked = index.hints.associateBy { it.siteKey }
        val (merged, report) = PageCatalogMerge.merge(
            tracked = tracked,
            document = parsed,
            nowMs = nowMs,
            verifiedVersions = verifiedVersions,
            seenDocumentIds = index.seenDocumentIds.toSet(),
            sourceNodeId = sourceNodeId,
        )
        if (report.duplicateDocument) {
            return@withLock CatalogIngestOutcome(
                accepted = false,
                reason = "duplicate catalog document",
                report = report,
                hints = currentHints(),
            )
        }
        var hints = merged.values.toList()
        if (hints.size > maxHints) {
            hints = hints.sortedBy { it.lastSeenMs }.takeLast(maxHints)
        }
        val seen = (index.seenDocumentIds + parsed.rawBytesId).takeLast(MAX_SEEN_DOCUMENTS)
        index = index.copy(hints = hints.sortedBy { it.siteKey }, seenDocumentIds = seen)
        persistIndex()
        CatalogIngestOutcome(
            accepted = true,
            report = report,
            hints = currentHints(),
        )
    }

    suspend fun clear() = mutex.withLock {
        loaded = true
        index = CatalogIndex()
        dataStore.edit { it.remove(INDEX_KEY) }
    }

    suspend fun all(): List<CatalogHint> = mutex.withLock {
        ensureLoadedLocked()
        currentHints()
    }

    private fun currentHints(): List<CatalogHint> =
        index.hints.sortedByDescending { it.updatedMs }

    private suspend fun ensureLoadedLocked() {
        if (loaded) return
        loaded = true
        val stored = dataStore.data.first()[INDEX_KEY]
        if (stored != null) {
            index = runCatching { json.decodeFromString<CatalogIndex>(stored) }
                .getOrElse { CatalogIndex() }
        }
    }

    private suspend fun persistIndex() {
        dataStore.edit { preferences ->
            preferences[INDEX_KEY] = json.encodeToString(index)
        }
    }

    companion object {
        private val INDEX_KEY = stringPreferencesKey("page_catalog_hints_v1")
        private const val MAX_SEEN_DOCUMENTS = 256
    }
}
