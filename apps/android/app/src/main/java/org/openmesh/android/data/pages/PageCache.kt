package org.openmesh.android.data.pages

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import java.io.File
import java.io.FileOutputStream
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json

/** One page entry as stored in the on-device site index. */
@Serializable
data class CachedPageRecord(
    val path: String,
    val title: String,
    val blockIdHex: String,
    val size: Int,
    val mime: String? = null,
)

/** One asset entry as stored in the on-device site index (empty in v0.8 manifests). */
@Serializable
data class CachedAssetRecord(
    val blockIdHex: String,
    val mime: String,
    val size: Int,
)

@Serializable
data class CachedMirrorPageRecord(val path: String, val sourceUrl: String)

@Serializable
data class CachedMirrorRecord(
    val operator: String,
    val sanitizer: String,
    val pages: List<CachedMirrorPageRecord> = emptyList(),
)

/**
 * Persistent site index record (pages.md §8.2): site key, manifest version and body hash, the
 * verified manifest envelope reference, page/asset block references, and cache policy metadata.
 */
@Serializable
data class CachedSiteRecord(
    val siteKey: String,
    val version: Long,
    val bodySha256: String,
    val envelopeSha256: String,
    val envelopeSize: Int,
    val title: String,
    val index: String,
    val updatedMs: Long,
    val fetchedAtMs: Long,
    val lastUsedMs: Long,
    val pages: List<CachedPageRecord> = emptyList(),
    val assets: List<CachedAssetRecord> = emptyList(),
    val channel: String? = null,
    val mirror: CachedMirrorRecord? = null,
    val totalBytes: Long = 0,
    val pinned: Boolean = false,
    val source: String? = null,
) {
    fun referencesBlock(blockIdHex: String): Boolean =
        envelopeSha256 == blockIdHex ||
            pages.any { it.blockIdHex == blockIdHex } ||
            assets.any { it.blockIdHex == blockIdHex }
}

@Serializable
data class PageCacheIndex(
    val v: Int = 1,
    val sites: List<CachedSiteRecord> = emptyList(),
    val evictions: Long = 0,
)

/**
 * On-device OMPage cache (pages.md §8, ADR-0013 §9 items 3/4).
 *
 * Layout:
 *  * `blocks/<sha256>.bin` — content-addressed manifest envelopes and page/asset blocks, written
 *    temp+fsync+rename and re-hashed before every use;
 *  * a DataStore Preferences key holding the small site index (site key, version, body hash,
 *    envelope hash/size, title, page/asset list, fetched and last-used times);
 *  * private/session-only copies live only in memory and disappear on restart.
 *
 * Quotas match the normative product defaults in pages.md §8.3: 64 MiB global, 1 MiB per site,
 * 1 024 sites, LRU eviction of live blocks only, pinned sites exempt up to 25 % of the quota.
 * The cache only ever stores bytes that the Rust verifier accepted; reads verify the envelope
 * and the requested block again before returning a render model.
 */
class PageCache(
    private val dataStore: DataStore<Preferences>,
    private val blocksDir: File,
    private val verifier: PageVerifier = FfiPageVerifier(),
    private val globalQuotaBytes: Long = DEFAULT_GLOBAL_QUOTA_BYTES,
    private val perSiteQuotaBytes: Long = DEFAULT_PER_SITE_QUOTA_BYTES,
    private val maxSites: Int = DEFAULT_MAX_SITES,
    private val clock: () -> Long = { System.currentTimeMillis() },
) {
    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }
    private val mutex = Mutex()
    private var loaded = false
    private var index = PageCacheIndex()
    private val sessionSites = LinkedHashMap<String, CachedSiteRecord>()
    private val sessionBlocks = HashMap<String, ByteArray>()

    sealed interface ReadResult {
        data class Hit(val page: PageView) : ReadResult

        /** The verified manifest is cached but the requested page block is not (or not listed). */
        data class ManifestOnly(
            val site: CachedSiteRecord,
            val envelope: ByteArray,
            val manifest: VerifiedManifestInfo,
        ) : ReadResult

        data object Miss : ReadResult

        /** Stored bytes failed verification or a stored file disappeared. */
        data class Corrupt(val provenance: PageProvenance, val detail: String) : ReadResult
    }

    sealed interface ManifestResult {
        data class Stored(
            val site: CachedSiteRecord,
            val updated: Boolean,
            val saved: Boolean,
            val reason: String? = null,
        ) : ManifestResult

        data class Rollback(val cachedVersion: Long, val offeredVersion: Long) : ManifestResult
        data class Equivocation(val version: Long) : ManifestResult
        data class Rejected(val provenance: PageProvenance, val detail: String) : ManifestResult
    }

    sealed interface PageResult {
        data object Stored : PageResult
        data class NotSaved(val reason: String) : PageResult
        data class Failed(val provenance: PageProvenance, val detail: String) : PageResult
    }

    sealed interface AssetReadResult {
        data class Hit(val bytes: ByteArray, val mime: String, val size: Int) : AssetReadResult
        data object Missing : AssetReadResult
        data class Corrupt(val provenance: PageProvenance, val detail: String) : AssetReadResult
    }

    data class CachedSiteSummary(
        val siteKey: String,
        val version: Long,
        val title: String,
        val index: String,
        val updatedMs: Long,
        val fetchedAtMs: Long,
        val lastUsedMs: Long,
        val totalBytes: Long,
        val pageCount: Int,
        val privateSessionOnly: Boolean,
        val pinned: Boolean,
        val mirrorOperator: String?,
    )

    data class PageCacheStats(
        val globalQuotaBytes: Long = DEFAULT_GLOBAL_QUOTA_BYTES,
        val perSiteQuotaBytes: Long = DEFAULT_PER_SITE_QUOTA_BYTES,
        val maxSites: Int = DEFAULT_MAX_SITES,
        val siteCount: Int = 0,
        val sessionSiteCount: Int = 0,
        val blockCount: Int = 0,
        val bytesUsed: Long = 0,
        val sessionBytesUsed: Long = 0,
        val pinnedBytes: Long = 0,
        val evictions: Long = 0,
    ) {
        val totalSiteCount: Int get() = siteCount + sessionSiteCount
        val totalBytesUsed: Long get() = bytesUsed + sessionBytesUsed
    }

    /** Verify a manifest and cache it when it is acceptable for the site's current version. */
    suspend fun putManifest(
        siteKey: String,
        envelope: ByteArray,
        nowMs: Long = clock(),
        persist: Boolean = true,
        source: String? = null,
    ): ManifestResult = mutex.withLock {
        ensureLoadedLocked()
        val manifest = when (val outcome = verifier.verifyManifest(envelope, siteKey)) {
            is ManifestVerifyOutcome.Failed ->
                return@withLock ManifestResult.Rejected(outcome.provenance, outcome.detail)
            is ManifestVerifyOutcome.Verified -> outcome.manifest
        }
        val record = buildRecord(siteKey, envelope, manifest, nowMs, source)
        val existing = if (persist) {
            persistentSite(siteKey) ?: sessionSites[siteKey]
        } else {
            sessionSites[siteKey] ?: persistentSite(siteKey)
        }
        if (existing != null) {
            if (existing.version > record.version) {
                return@withLock ManifestResult.Rollback(existing.version, record.version)
            }
            if (existing.version == record.version && existing.bodySha256 != record.bodySha256) {
                return@withLock ManifestResult.Equivocation(existing.version)
            }
            if (existing.version == record.version) {
                val touched = existing.copy(lastUsedMs = nowMs)
                if (persist) {
                    if (persistentSite(siteKey) == null) writeBlock(touched.envelopeSha256, envelope)
                    replacePersistent(touched)
                    persistIndex()
                } else {
                    sessionSites[siteKey] = touched
                    sessionBlocks[touched.envelopeSha256] = envelope
                }
                return@withLock ManifestResult.Stored(touched, updated = false, saved = true)
            }
        }
        if (record.totalBytes > perSiteQuotaBytes) {
            return@withLock ManifestResult.Stored(
                record,
                updated = false,
                saved = false,
                reason = "This site is larger than the ${formatBytes(perSiteQuotaBytes)} per-site cache limit.",
            )
        }
        if (persist) {
            if (!writeBlock(record.envelopeSha256, envelope)) {
                return@withLock ManifestResult.Stored(
                    record,
                    updated = false,
                    saved = false,
                    reason = "The page could not be saved on this device.",
                )
            }
            replacePersistent(record)
            gcBlocksLocked()
            enforceQuotaLocked(nowMs)
            persistIndex()
        } else {
            sessionSites[siteKey] = record
            sessionBlocks[record.envelopeSha256] = envelope
            enforceQuotaLocked(nowMs, protectedSite = siteKey)
        }
        ManifestResult.Stored(record, updated = existing != null, saved = true)
    }

    /** Verify one page block against the cached manifest and store it. */
    suspend fun putPage(
        siteKey: String,
        path: String,
        bytes: ByteArray,
        mime: String = MIME_PAGE_CBOR,
        nowMs: Long = clock(),
        persist: Boolean = true,
    ): PageResult = mutex.withLock {
        ensureLoadedLocked()
        val sessionSite = sessionSites[siteKey]
        val persistentSite = persistentSite(siteKey)
        val inSession = !persist
        val record = if (inSession) {
            val existing = sessionSite ?: persistentSite
            if (existing != null && sessionSite == null) sessionSites[siteKey] = existing
            existing
        } else {
            persistentSite ?: sessionSite
        } ?: return@withLock PageResult.NotSaved(
            "The site manifest is not saved, so this page was not saved either.",
        )
        val envelope = readBlock(record.envelopeSha256, inSession = inSession)
            ?: return@withLock PageResult.Failed(
                PageProvenance.VERIFICATION_FAILED,
                "The cached site manifest is missing from this device.",
            )
        when (val outcome = verifier.verifyPage(envelope, siteKey, path, bytes)) {
            is PageVerifyOutcome.Failed -> return@withLock PageResult.Failed(outcome.provenance, outcome.detail)
            is PageVerifyOutcome.Verified -> {
                val blockId = outcome.verification.page.blockIdHex
                if (!PageHashes.matches(bytes, blockId)) {
                    return@withLock PageResult.Failed(
                        PageProvenance.TAMPER,
                        "The page block did not match its manifest hash.",
                    )
                }
                if (record.pages.none { it.path == path }) {
                    return@withLock PageResult.Failed(
                        PageProvenance.VERIFICATION_FAILED,
                        "The page is not listed in the cached site manifest.",
                    )
                }
                val stored = if (inSession) {
                    sessionBlocks[blockId] = bytes
                    true
                } else {
                    writeBlock(blockId, bytes)
                }
                if (!stored) {
                    return@withLock PageResult.NotSaved("The page could not be saved on this device.")
                }
                val updatedRecord = record.copy(
                    lastUsedMs = nowMs,
                    pages = record.pages.map {
                        if (it.path == path) it.copy(mime = mime) else it
                    },
                ).let(::withTotalBytes)
                if (inSession) {
                    sessionSites[siteKey] = updatedRecord
                    enforceQuotaLocked(nowMs, protectedSite = siteKey)
                } else {
                    replacePersistent(updatedRecord)
                    enforceQuotaLocked(nowMs)
                    persistIndex()
                }
                PageResult.Stored
            }
        }
    }

    /**
     * Verify and cache one image/asset block listed in the cached site manifest. The manifest
     * entry's MIME, size and SHA-256 content address are all checked; bytes are stored once.
     */
    suspend fun putAsset(
        siteKey: String,
        blockIdHex: String,
        bytes: ByteArray,
        mime: String,
        nowMs: Long = clock(),
        persist: Boolean = true,
    ): PageResult = mutex.withLock {
        ensureLoadedLocked()
        val inSession = !persist
        val record = if (inSession) {
            sessionSites[siteKey] ?: persistentSite(siteKey)?.also { sessionSites[siteKey] = it }
        } else {
            persistentSite(siteKey) ?: sessionSites[siteKey]
        } ?: return@withLock PageResult.NotSaved(
            "The site manifest is not saved, so this asset was not saved either.",
        )
        val asset = record.assets.firstOrNull {
            it.blockIdHex.equals(blockIdHex, ignoreCase = true) && it.mime.equals(mime, ignoreCase = true)
        } ?: return@withLock PageResult.Failed(
            PageProvenance.VERIFICATION_FAILED,
            "The asset is not listed in the cached site manifest with this MIME.",
        )
        if (bytes.size != asset.size) {
            return@withLock PageResult.Failed(
                PageProvenance.TAMPER,
                "The asset is ${bytes.size} bytes, but the manifest says ${asset.size} bytes.",
            )
        }
        if (!PageHashes.matches(bytes, asset.blockIdHex)) {
            return@withLock PageResult.Failed(
                PageProvenance.TAMPER,
                "The asset block did not match its manifest hash.",
            )
        }
        val stored = if (inSession) {
            sessionBlocks[asset.blockIdHex] = bytes
            true
        } else {
            writeBlock(asset.blockIdHex, bytes)
        }
        if (!stored) {
            return@withLock PageResult.NotSaved("The asset could not be saved on this device.")
        }
        val touched = record.copy(lastUsedMs = nowMs)
        if (inSession) {
            sessionSites[siteKey] = touched
            enforceQuotaLocked(nowMs, protectedSite = siteKey)
        } else {
            replacePersistent(touched)
            enforceQuotaLocked(nowMs)
            persistIndex()
        }
        PageResult.Stored
    }

    /** Read one cached asset block and re-verify its size and content address. */
    suspend fun readAsset(
        siteKey: String,
        blockIdHex: String,
        nowMs: Long = clock(),
    ): AssetReadResult = mutex.withLock {
        ensureLoadedLocked()
        val session = sessionSites[siteKey]
        val persistent = persistentSite(siteKey)
        val candidates = buildList {
            if (session != null) add(session to true)
            if (persistent != null) add(persistent to false)
        }
        for ((record, inSession) in candidates) {
            val envelope = readBlock(record.envelopeSha256, inSession = inSession)
                ?: continue
            if (!PageHashes.matches(envelope, record.envelopeSha256)) {
                return@withLock AssetReadResult.Corrupt(
                    PageProvenance.TAMPER,
                    "The cached site manifest did not match its saved hash.",
                )
            }
            if (verifier.verifyManifest(envelope, siteKey) is ManifestVerifyOutcome.Failed) {
                return@withLock AssetReadResult.Corrupt(
                    PageProvenance.VERIFICATION_FAILED,
                    "The cached site manifest did not verify.",
                )
            }
            val asset = record.assets.firstOrNull { it.blockIdHex.equals(blockIdHex, ignoreCase = true) }
                ?: continue
            val bytes = readBlock(asset.blockIdHex, inSession = inSession)
                ?: return@withLock AssetReadResult.Missing
            if (bytes.size != asset.size || !PageHashes.matches(bytes, asset.blockIdHex)) {
                return@withLock AssetReadResult.Corrupt(
                    PageProvenance.TAMPER,
                    "The cached asset did not match its manifest size or hash.",
                )
            }
            touchRecord(record, inSession, nowMs)
            return@withLock AssetReadResult.Hit(bytes = bytes, mime = asset.mime, size = asset.size)
        }
        AssetReadResult.Missing
    }

    /** Read and re-verify a cached page. Cache hits never send radio traffic. */
    suspend fun readPage(
        siteKey: String,
        path: String,
        nowMs: Long = clock(),
    ): ReadResult = mutex.withLock {
        ensureLoadedLocked()
        val session = sessionSites[siteKey]
        val persistent = persistentSite(siteKey)
        if (session == null && persistent == null) return@withLock ReadResult.Miss
        val candidates = buildList {
            if (session != null) add(session to true)
            if (persistent != null) add(persistent to false)
        }
        for ((record, inSession) in candidates) {
            val envelope = readBlock(record.envelopeSha256, inSession = inSession)
            if (envelope == null) {
                if (!inSession && persistent != null) removePersistent(siteKey)
                continue
            }
            if (!PageHashes.matches(envelope, record.envelopeSha256)) {
                if (!inSession && persistent != null) removePersistent(siteKey)
                return@withLock ReadResult.Corrupt(
                    PageProvenance.TAMPER,
                    "The cached site manifest did not match its saved hash.",
                )
            }
            val manifest = when (val outcome = verifier.verifyManifest(envelope, siteKey)) {
                is ManifestVerifyOutcome.Failed -> {
                    if (!inSession && persistent != null) removePersistent(siteKey)
                    return@withLock ReadResult.Corrupt(outcome.provenance, outcome.detail)
                }
                is ManifestVerifyOutcome.Verified -> outcome.manifest
            }
            val entry = record.pages.firstOrNull { it.path == path }
                ?: return@withLock ReadResult.ManifestOnly(
                    touchRecord(record, inSession, nowMs),
                    envelope,
                    manifest,
                )
            val bytes = readBlock(entry.blockIdHex, inSession = inSession)
                ?: return@withLock ReadResult.ManifestOnly(
                    touchRecord(record, inSession, nowMs),
                    envelope,
                    manifest,
                )
            when (val outcome = verifier.verifyPage(envelope, siteKey, path, bytes)) {
                is PageVerifyOutcome.Failed -> return@withLock ReadResult.Corrupt(
                    outcome.provenance,
                    outcome.detail,
                )
                is PageVerifyOutcome.Verified -> {
                    val document = parseVerifiedPage(bytes, entry.mime)
                        ?: return@withLock ReadResult.Corrupt(
                            PageProvenance.VERIFICATION_FAILED,
                            "The cached page could not be parsed for rendering.",
                        )
                    val touched = record.copy(lastUsedMs = nowMs)
                    if (inSession) {
                        sessionSites[siteKey] = touched
                    } else {
                        replacePersistent(touched)
                        persistIndex()
                    }
                    return@withLock ReadResult.Hit(
                        PageView(
                            siteKey = siteKey,
                            path = path,
                            title = entry.title,
                            version = manifest.version,
                            updatedMs = manifest.updatedMs,
                            index = manifest.index,
                            manifest = manifest,
                            page = outcome.verification.page,
                            document = document,
                            mirror = manifest.mirror,
                            fromCache = true,
                            cachedAtMs = record.fetchedAtMs,
                            verifiedAtMs = nowMs,
                            privateSessionOnly = inSession,
                            savedToCache = true,
                        ),
                    )
                }
            }
        }
        ReadResult.Miss
    }

    suspend fun stats(): PageCacheStats = mutex.withLock {
        ensureLoadedLocked()
        val blocks = blocksDir.listFiles { file -> file.isFile && file.name.endsWith(BLOCK_SUFFIX) }?.size ?: 0
        PageCacheStats(
            globalQuotaBytes = globalQuotaBytes,
            perSiteQuotaBytes = perSiteQuotaBytes,
            maxSites = maxSites,
            siteCount = index.sites.size,
            sessionSiteCount = sessionSites.size,
            blockCount = blocks,
            bytesUsed = index.sites.sumOf { it.totalBytes },
            sessionBytesUsed = sessionSites.values.sumOf { it.totalBytes },
            pinnedBytes = index.sites.filter { it.pinned }.sumOf { it.totalBytes },
            evictions = index.evictions,
        )
    }

    suspend fun listSites(): List<CachedSiteSummary> = mutex.withLock {
        ensureLoadedLocked()
        (index.sites.map { it.toSummary(false) } + sessionSites.values.map { it.toSummary(true) })
            .sortedByDescending { it.lastUsedMs }
    }

    /** Drop every cached site and block (explicit Clear action / factory reset). */
    suspend fun clear() = mutex.withLock {
        loaded = true
        index = PageCacheIndex()
        sessionSites.clear()
        sessionBlocks.clear()
        dataStore.edit { it.remove(INDEX_KEY) }
        runCatching { blocksDir.listFiles()?.forEach { it.delete() } }
    }

    /** Remove one corrupted site so a later fetch starts from a clean cache. */
    suspend fun removeSite(siteKey: String) = mutex.withLock {
        ensureLoadedLocked()
        sessionSites.remove(siteKey)
        sessionBlocks.keys.toList().forEach { key ->
            if (sessionSites.values.none { it.referencesBlock(key) } && !persistentSitesReference(key)) {
                sessionBlocks.remove(key)
            }
        }
        if (removePersistent(siteKey)) {
            gcBlocksLocked()
            persistIndex()
        }
    }

    private suspend fun ensureLoadedLocked() {
        if (loaded) return
        loaded = true
        val stored = dataStore.data.first()[INDEX_KEY]
        if (stored != null) {
            index = runCatching { json.decodeFromString<PageCacheIndex>(stored) }
                .getOrElse { PageCacheIndex() }
        }
        discardStaleParts()
        gcBlocksLocked()
    }

    private fun persistentSite(siteKey: String): CachedSiteRecord? =
        index.sites.firstOrNull { it.siteKey == siteKey }

    private fun persistentSitesReference(blockIdHex: String): Boolean =
        index.sites.any { it.referencesBlock(blockIdHex) }

    private fun replacePersistent(record: CachedSiteRecord) {
        index = index.copy(
            sites = index.sites.filterNot { it.siteKey == record.siteKey } + record,
        )
    }

    private fun removePersistent(siteKey: String): Boolean {
        if (index.sites.none { it.siteKey == siteKey }) return false
        index = index.copy(sites = index.sites.filterNot { it.siteKey == siteKey })
        return true
    }

    private suspend fun persistIndex() {
        dataStore.edit { preferences ->
            preferences[INDEX_KEY] = json.encodeToString(index)
        }
    }

    private fun buildRecord(
        siteKey: String,
        envelope: ByteArray,
        manifest: VerifiedManifestInfo,
        nowMs: Long,
        source: String?,
    ): CachedSiteRecord {
        val record = CachedSiteRecord(
            siteKey = siteKey,
            version = manifest.version,
            bodySha256 = manifest.bodySha256Hex,
            envelopeSha256 = manifest.envelopeSha256Hex.ifBlank { PageHashes.sha256Hex(envelope) },
            envelopeSize = envelope.size,
            title = manifest.pages.firstOrNull { it.path == manifest.index }?.title
                ?: manifest.pages.firstOrNull()?.title
                ?: shortSiteKey(siteKey),
            index = manifest.index,
            updatedMs = manifest.updatedMs,
            fetchedAtMs = nowMs,
            lastUsedMs = nowMs,
            pages = manifest.pages.map {
                CachedPageRecord(it.path, it.title, it.blockIdHex, it.size)
            },
            assets = manifest.assets.map {
                CachedAssetRecord(it.blockIdHex, it.mime, it.size)
            },
            channel = null,
            mirror = manifest.mirror?.let { mirror ->
                CachedMirrorRecord(
                    operator = mirror.operator,
                    sanitizer = mirror.sanitizer,
                    pages = mirror.pages.map { CachedMirrorPageRecord(it.path, it.sourceUrl) },
                )
            },
            source = source,
        )
        return withTotalBytes(record)
    }

    private fun withTotalBytes(record: CachedSiteRecord): CachedSiteRecord {
        val sizes = HashMap<String, Long>()
        for (page in record.pages) sizes[page.blockIdHex] = maxOf(sizes[page.blockIdHex] ?: 0L, page.size.toLong())
        for (asset in record.assets) sizes[asset.blockIdHex] = maxOf(sizes[asset.blockIdHex] ?: 0L, asset.size.toLong())
        val total = record.envelopeSize.toLong() + sizes.values.sum()
        return record.copy(totalBytes = total)
    }

    private fun enforceQuotaLocked(nowMs: Long, protectedSite: String? = null) {
        // Session-only copies never evict persistent public sites; if memory pressure is high,
        // drop the least-recently-used private site first (never the one just stored).
        while (sessionSites.isNotEmpty() &&
            (index.sites.sumOf { it.totalBytes } + sessionSites.values.sumOf { it.totalBytes } > globalQuotaBytes ||
                index.sites.size + sessionSites.size > maxSites)
        ) {
            val victim = sessionSites.values
                .filter { it.siteKey != protectedSite }
                .minByOrNull { it.lastUsedMs } ?: break
            sessionSites.remove(victim.siteKey)
            sessionBlocks.keys.toList().forEach { key ->
                if (sessionSites.values.none { it.referencesBlock(key) } && !persistentSitesReference(key)) {
                    sessionBlocks.remove(key)
                }
            }
        }
        while (index.sites.isNotEmpty() &&
            (index.sites.sumOf { it.totalBytes } > globalQuotaBytes || index.sites.size > maxSites)
        ) {
            val pinnedBytes = index.sites.filter { it.pinned }.sumOf { it.totalBytes }
            val allowPinned = pinnedBytes > globalQuotaBytes / 4
            val victim = index.sites
                .filter { allowPinned || !it.pinned }
                .minByOrNull { it.lastUsedMs } ?: break
            index = index.copy(
                sites = index.sites.filterNot { it.siteKey == victim.siteKey },
                evictions = index.evictions + 1,
            )
            gcBlocksLocked()
        }
    }

    private fun gcBlocksLocked() {
        val referenced = HashSet<String>()
        for (site in index.sites) {
            referenced += site.envelopeSha256
            for (page in site.pages) referenced += page.blockIdHex
            for (asset in site.assets) referenced += asset.blockIdHex
        }
        for (site in sessionSites.values) {
            referenced += site.envelopeSha256
            for (page in site.pages) referenced += page.blockIdHex
            for (asset in site.assets) referenced += asset.blockIdHex
        }
        val files = blocksDir.listFiles() ?: return
        for (file in files) {
            if (!file.isFile) continue
            val name = file.name
            if (name.endsWith(PART_SUFFIX)) {
                runCatching { file.delete() }
                continue
            }
            if (!name.endsWith(BLOCK_SUFFIX)) continue
            val id = name.removeSuffix(BLOCK_SUFFIX)
            if (id !in referenced) runCatching { file.delete() }
        }
        sessionBlocks.keys.toList().forEach { key ->
            if (!sessionSites.values.any { it.referencesBlock(key) } && !persistentSitesReference(key)) {
                sessionBlocks.remove(key)
            }
        }
    }

    private fun discardStaleParts() {
        blocksDir.listFiles()?.forEach { file ->
            if (file.isFile && file.name.endsWith(PART_SUFFIX)) runCatching { file.delete() }
        }
    }

    private fun writeBlock(blockIdHex: String, bytes: ByteArray): Boolean {
        if (!isBlockIdHex(blockIdHex) || !PageHashes.matches(bytes, blockIdHex)) return false
        return runCatching {
            blocksDir.mkdirs()
            val target = File(blocksDir, "$blockIdHex$BLOCK_SUFFIX")
            if (target.isFile && target.length() == bytes.size.toLong() &&
                PageHashes.matches(target.readBytes(), blockIdHex)
            ) {
                return@runCatching true
            }
            val part = File(blocksDir, "$blockIdHex$PART_SUFFIX")
            try {
                FileOutputStream(part).use { stream ->
                    stream.write(bytes)
                    stream.flush()
                    stream.fd.sync()
                }
                if (!part.renameTo(target)) {
                    target.delete()
                    if (!part.renameTo(target)) error("could not rename page block")
                }
                true
            } catch (error: Throwable) {
                runCatching { part.delete() }
                throw error
            }
        }.getOrDefault(false)
    }

    private fun readBlock(blockIdHex: String, inSession: Boolean): ByteArray? {
        if (!isBlockIdHex(blockIdHex)) return null
        if (inSession) sessionBlocks[blockIdHex]?.let { return it }
        val file = File(blocksDir, "$blockIdHex$BLOCK_SUFFIX")
        if (!file.isFile) return null
        return runCatching { file.readBytes() }.getOrNull()
    }

    private suspend fun touchRecord(
        record: CachedSiteRecord,
        inSession: Boolean,
        nowMs: Long,
    ): CachedSiteRecord {
        val touched = record.copy(lastUsedMs = nowMs)
        if (inSession) {
            sessionSites[record.siteKey] = touched
        } else {
            replacePersistent(touched)
            persistIndex()
        }
        return touched
    }

    private fun parseVerifiedPage(bytes: ByteArray, mime: String?): PageDocument? {
        if (mime.equals(MIME_PAGE_JSON, ignoreCase = true)) {
            return (PageParser.parseJson(bytes) as? PageDecodeResult.Success)?.document
        }
        val cbor = PageParser.parseCbor(bytes)
        if (cbor is PageDecodeResult.Success) return cbor.document
        if (mime == null) {
            return (PageParser.parseJson(bytes) as? PageDecodeResult.Success)?.document
        }
        return null
    }

    private fun CachedSiteRecord.toSummary(session: Boolean): CachedSiteSummary = CachedSiteSummary(
        siteKey = siteKey,
        version = version,
        title = title,
        index = index,
        updatedMs = updatedMs,
        fetchedAtMs = fetchedAtMs,
        lastUsedMs = lastUsedMs,
        totalBytes = totalBytes,
        pageCount = pages.size,
        privateSessionOnly = session,
        pinned = pinned,
        mirrorOperator = mirror?.operator,
    )

    companion object {
        const val DEFAULT_GLOBAL_QUOTA_BYTES: Long = 64L * 1024 * 1024
        const val DEFAULT_PER_SITE_QUOTA_BYTES: Long = 1024L * 1024
        const val DEFAULT_MAX_SITES: Int = 1024
        const val BLOCK_SUFFIX: String = ".bin"
        const val PART_SUFFIX: String = ".part"
        private val INDEX_KEY = stringPreferencesKey("page_cache_index_v1")
        private val BLOCK_ID_RE = Regex("^[0-9a-f]{64}$")

        fun isBlockIdHex(value: String): Boolean = BLOCK_ID_RE.matches(value)

        fun formatBytes(bytes: Long): String = when {
            bytes >= 1024L * 1024 * 1024 -> String.format(java.util.Locale.US, "%.1f GiB", bytes / (1024.0 * 1024 * 1024))
            bytes >= 1024L * 1024 -> String.format(java.util.Locale.US, "%.1f MiB", bytes / (1024.0 * 1024))
            bytes >= 1024L -> String.format(java.util.Locale.US, "%.1f KiB", bytes / 1024.0)
            else -> "$bytes B"
        }
    }
}
