package org.openmesh.android.data.pages

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.PreferenceDataStoreFactory
import androidx.datastore.preferences.core.Preferences
import java.io.File
import java.nio.file.Files
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.openmesh.android.data.help.PresetPath

/** Round-trip, quota/LRU, session-only privacy and clear behaviour of the on-device page cache. */
class PageCacheTest {
    private val repoRoot: File = PresetPath.candidates()
        .map(::File)
        .firstOrNull { File(it, "content/pages/fixtures/text-site/expected.json").isFile }
        ?: error("repository root not found from ${File(".").absolutePath}")
    private val tempDirs = mutableListOf<File>()
    private val scopes = mutableListOf<CoroutineScope>()

    @After
    fun cleanup() {
        scopes.forEach { it.cancel() }
        tempDirs.forEach { it.deleteRecursively() }
    }

    private fun tempDir(): File = Files.createTempDirectory("openmesh-page-cache").toFile().also {
        tempDirs += it
    }

    private fun dataStore(dir: File): DataStore<Preferences> {
        val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())
        scopes += scope
        return PreferenceDataStoreFactory.create(
            scope = scope,
            produceFile = { File(dir, "cache.preferences_pb") },
        )
    }

    private fun cache(
        dir: File = tempDir(),
        verifier: PageVerifier = FfiPageVerifier(),
        globalQuotaBytes: Long = PageCache.DEFAULT_GLOBAL_QUOTA_BYTES,
        perSiteQuotaBytes: Long = PageCache.DEFAULT_PER_SITE_QUOTA_BYTES,
        maxSites: Int = PageCache.DEFAULT_MAX_SITES,
    ): PageCache = PageCache(
        dataStore = dataStore(dir),
        blocksDir = File(dir, "blocks"),
        verifier = verifier,
        globalQuotaBytes = globalQuotaBytes,
        perSiteQuotaBytes = perSiteQuotaBytes,
        maxSites = maxSites,
        clock = { 1_000L },
    )

    private fun fixture(name: String, file: String): ByteArray =
        File(repoRoot, "content/pages/fixtures/$name/$file").readBytes()

    private fun textSite() = Triple(
        "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
        fixture("text-site", "manifest-envelope.cbor"),
        fixture("text-site", "blocks/index.cbor"),
    )

    private fun mirrorSite() = Triple(
        "62a611b472d89b0e5fc93c069b9f700b4c552d55bc0e87b56008ef17b6b2bebe",
        fixture("mirror-site", "manifest-envelope.cbor"),
        fixture("mirror-site", "blocks/index.cbor"),
    )

    @Test
    fun `verified manifest and page roundtrip and survive a disk reload`() = runTest {
        val dir = tempDir()
        val (siteKey, envelope, pageBytes) = textSite()
        val cache = cache(dir)
        val storedManifest = cache.putManifest(siteKey, envelope, nowMs = 10L)
        assertTrue("$storedManifest", storedManifest is PageCache.ManifestResult.Stored)
        assertTrue((storedManifest as PageCache.ManifestResult.Stored).saved)
        assertEquals(
            PageCache.PageResult.Stored,
            cache.putPage(siteKey, "index", pageBytes, MIME_PAGE_CBOR, nowMs = 11L),
        )
        val hit = cache.readPage(siteKey, "index", nowMs = 12L)
        assertTrue("$hit", hit is PageCache.ReadResult.Hit)
        hit as PageCache.ReadResult.Hit
        assertTrue(hit.page.fromCache)
        assertEquals("index", hit.page.path)
        assertEquals("Trail notes", hit.page.title)
        assertEquals(7L, hit.page.version)
        assertEquals(0, hit.page.document.unknownBlocks)

        val stats = cache.stats()
        assertEquals(1, stats.siteCount)
        assertEquals(0, stats.sessionSiteCount)
        assertTrue(stats.bytesUsed > 0)
        assertEquals(2, stats.blockCount)

        // Simulate an app restart: copy the DataStore file + blocks directory into a fresh dir.
        val restartDir = tempDir()
        File(dir, "cache.preferences_pb").copyTo(File(restartDir, "cache.preferences_pb"))
        File(dir, "blocks").copyRecursively(File(restartDir, "blocks"))
        val restarted = cache(restartDir)
        val reloaded = restarted.readPage(siteKey, "index", nowMs = 13L)
        assertTrue("$reloaded", reloaded is PageCache.ReadResult.Hit)
        assertEquals("Trail notes", (reloaded as PageCache.ReadResult.Hit).page.title)
    }

    @Test
    fun `per-site quota refuses an oversized site without trusting or caching it`() = runTest {
        val (siteKey, envelope, pageBytes) = textSite()
        val cache = cache(perSiteQuotaBytes = 100L)
        val result = cache.putManifest(siteKey, envelope, nowMs = 1L)
        assertTrue("$result", result is PageCache.ManifestResult.Stored)
        result as PageCache.ManifestResult.Stored
        assertFalse(result.saved)
        assertTrue(result.reason!!.contains("per-site"))
        assertEquals(0, cache.stats().siteCount)
        assertEquals(PageCache.ReadResult.Miss, cache.readPage(siteKey, "index", nowMs = 2L))
        // putPage cannot create a site on its own either.
        assertTrue(cache.putPage(siteKey, "index", pageBytes) is PageCache.PageResult.NotSaved)
    }

    @Test
    fun `lru eviction drops the least recently used public site`() = runTest {
        val verifier = FakeVerifier()
        val cache = cache(verifier = verifier, globalQuotaBytes = 2L, perSiteQuotaBytes = 1_000L)
        val a = "a".repeat(64)
        val b = "b".repeat(64)
        val c = "c".repeat(64)
        verifier.add(a, byteArrayOf(1), version = 1, bodyHash = "1".repeat(64))
        verifier.add(b, byteArrayOf(2), version = 1, bodyHash = "2".repeat(64))
        verifier.add(c, byteArrayOf(3), version = 1, bodyHash = "3".repeat(64))
        assertTrue(cache.putManifest(a, byteArrayOf(1), nowMs = 100L) is PageCache.ManifestResult.Stored)
        assertTrue(cache.putManifest(b, byteArrayOf(2), nowMs = 200L) is PageCache.ManifestResult.Stored)
        // Touch A so B becomes the least recently used site.
        assertTrue(cache.readPage(a, "index", nowMs = 300L) is PageCache.ReadResult.ManifestOnly)
        assertTrue(cache.putManifest(c, byteArrayOf(3), nowMs = 400L) is PageCache.ManifestResult.Stored)
        val sites = cache.listSites().map { it.siteKey }.toSet()
        assertEquals(setOf(a, c), sites)
        assertTrue(cache.stats().evictions >= 1L)
    }

    @Test
    fun `newer version replaces atomically while rollback and equivocation keep the cache`() = runTest {
        val siteKey = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220"
        val v7 = fixture("text-site", "manifest-envelope.cbor")
        val v8 = fixture("delta-site", "manifest-envelope.cbor")
        val cache = cache()
        assertTrue(cache.putManifest(siteKey, v7, nowMs = 10L) is PageCache.ManifestResult.Stored)
        val upgrade = cache.putManifest(siteKey, v8, nowMs = 20L)
        assertTrue("$upgrade", upgrade is PageCache.ManifestResult.Stored)
        assertTrue((upgrade as PageCache.ManifestResult.Stored).updated)
        val rollback = cache.putManifest(siteKey, v7, nowMs = 30L)
        assertTrue(rollback is PageCache.ManifestResult.Rollback)
        rollback as PageCache.ManifestResult.Rollback
        assertEquals(8L, rollback.cachedVersion)
        assertEquals(7L, rollback.offeredVersion)

        // Same version with a different body hash is equivocation, never an overwrite.
        val fake = FakeVerifier()
        val key = "d".repeat(64)
        fake.add(key, byteArrayOf(10), version = 2, bodyHash = "a".repeat(64))
        val fakeCache = cache(verifier = fake)
        assertTrue(fakeCache.putManifest(key, byteArrayOf(10), nowMs = 1L) is PageCache.ManifestResult.Stored)
        fake.add(key, byteArrayOf(11), version = 2, bodyHash = "b".repeat(64))
        val equivocation = fakeCache.putManifest(key, byteArrayOf(11), nowMs = 2L)
        assertTrue("$equivocation", equivocation is PageCache.ManifestResult.Equivocation)
        assertEquals(2L, (equivocation as PageCache.ManifestResult.Equivocation).version)
    }

    @Test
    fun `private session copy is memory-only and disappears on a fresh cache`() = runTest {
        val dir = tempDir()
        val (siteKey, envelope, pageBytes) = textSite()
        val store = dataStore(dir)
        val cache = PageCache(
            dataStore = store,
            blocksDir = File(dir, "blocks"),
            verifier = FfiPageVerifier(),
        )
        val stored = cache.putManifest(siteKey, envelope, nowMs = 1L, persist = false, source = "private")
        assertTrue("$stored", stored is PageCache.ManifestResult.Stored)
        assertEquals(
            PageCache.PageResult.Stored,
            cache.putPage(siteKey, "index", pageBytes, MIME_PAGE_CBOR, nowMs = 2L, persist = false),
        )
        val hit = cache.readPage(siteKey, "index", nowMs = 3L)
        assertTrue("$hit", hit is PageCache.ReadResult.Hit)
        assertTrue((hit as PageCache.ReadResult.Hit).page.privateSessionOnly)
        assertEquals(0, cache.stats().siteCount)
        assertEquals(1, cache.stats().sessionSiteCount)
        assertFalse(File(dir, "blocks").walkTopDown().any { it.isFile })

        val reopened = PageCache(
            dataStore = store,
            blocksDir = File(dir, "blocks"),
            verifier = FfiPageVerifier(),
        )
        assertEquals(PageCache.ReadResult.Miss, reopened.readPage(siteKey, "index", nowMs = 4L))
        assertEquals(0, reopened.stats().sessionSiteCount)
    }

    @Test
    fun `clear removes the index and every block file`() = runTest {
        val dir = tempDir()
        val (siteKey, envelope, pageBytes) = textSite()
        val cache = cache(dir)
        cache.putManifest(siteKey, envelope, nowMs = 1L)
        cache.putPage(siteKey, "index", pageBytes, MIME_PAGE_CBOR, nowMs = 2L)
        assertTrue(cache.readPage(siteKey, "index") is PageCache.ReadResult.Hit)
        cache.clear()
        assertEquals(PageCache.ReadResult.Miss, cache.readPage(siteKey, "index"))
        val stats = cache.stats()
        assertEquals(0, stats.siteCount)
        assertEquals(0, stats.bytesUsed)
        assertFalse(File(dir, "blocks").walkTopDown().any { it.isFile })
    }

    @Test
    fun `asset blocks are content-addressed and verified against the manifest`() = runTest {
        val siteKey = "772c8a442b7db06e166cfbc1ccbcbcde6f3eba76a4e98ef3ffc519502237d6ef"
        val envelope = fixture("image-site", "manifest-envelope.cbor")
        val block = "4d01524111816b3318a093b852f8da4b823b092462d290cc15e0ad401573cd9e"
        val image = fixture("image-site", "assets/$block.png")
        val cache = cache()
        assertTrue(cache.putManifest(siteKey, envelope, nowMs = 1L) is PageCache.ManifestResult.Stored)
        assertEquals(
            PageCache.PageResult.Stored,
            cache.putAsset(siteKey, block, image, "image/png", nowMs = 2L),
        )
        val read = cache.readAsset(siteKey, block, nowMs = 3L)
        assertTrue("$read", read is PageCache.AssetReadResult.Hit)
        read as PageCache.AssetReadResult.Hit
        assertTrue(read.bytes.contentEquals(image))
        assertEquals("image/png", read.mime)
        val tampered = image.copyOf().also { it[it.lastIndex] = (it[it.lastIndex] + 1).toByte() }
        assertTrue(
            cache.putAsset(siteKey, block, tampered, "image/png", nowMs = 4L) is PageCache.PageResult.Failed,
        )
    }

    @Test
    fun `tampered stored page is refused on read`() = runTest {
        val dir = tempDir()
        val (siteKey, envelope, pageBytes) = textSite()
        val cache = cache(dir)
        cache.putManifest(siteKey, envelope, nowMs = 1L)
        cache.putPage(siteKey, "index", pageBytes, MIME_PAGE_CBOR, nowMs = 2L)
        // Corrupt the content-addressed block after it was written.
        val entries = File(dir, "blocks").listFiles()!!.filter { it.name.endsWith(".bin") }
        val pageFile = entries.first { file ->
            file.readBytes().contentEquals(pageBytes)
        }
        val corrupted = pageBytes.copyOf().also { it[it.lastIndex] = (it[it.lastIndex] + 1).toByte() }
        pageFile.writeBytes(corrupted)
        val result = cache.readPage(siteKey, "index", nowMs = 3L)
        assertTrue("$result", result is PageCache.ReadResult.Corrupt)
        assertEquals(PageProvenance.TAMPER, (result as PageCache.ReadResult.Corrupt).provenance)
    }

    private class FakeVerifier : PageVerifier {
        private val manifests = HashMap<String, VerifiedManifestInfo>()

        fun add(siteKey: String, envelope: ByteArray, version: Long, bodyHash: String) {
            manifests[String(envelope, Charsets.ISO_8859_1)] = VerifiedManifestInfo(
                v = 1,
                siteKeyHex = siteKey,
                version = version,
                updatedMs = 1L,
                index = "index",
                pages = emptyList(),
                assets = emptyList(),
                bodySha256Hex = bodyHash,
                envelopeSha256Hex = PageHashes.sha256Hex(envelope),
                envelopeSize = envelope.size,
            )
        }

        override fun verifyManifest(manifestEnvelope: ByteArray, siteKeyHex: String): ManifestVerifyOutcome {
            val info = manifests[String(manifestEnvelope, Charsets.ISO_8859_1)]
                ?: return ManifestVerifyOutcome.Failed(PageProvenance.VERIFICATION_FAILED, "unknown fake manifest")
            if (info.siteKeyHex != siteKeyHex) {
                return ManifestVerifyOutcome.Failed(PageProvenance.SITE_MISMATCH, "wrong site")
            }
            return ManifestVerifyOutcome.Verified(info)
        }

        override fun verifyPage(
            manifestEnvelope: ByteArray,
            siteKeyHex: String,
            path: String,
            pageBytes: ByteArray,
        ): PageVerifyOutcome = PageVerifyOutcome.Failed(
            PageProvenance.VERIFICATION_FAILED,
            "fake verifier has no pages",
        )

        override fun verifyBlocks(
            manifestEnvelope: ByteArray,
            siteKeyHex: String,
            blocks: List<PageBlockBytes>,
        ): SiteVerifyOutcome = SiteVerifyOutcome.Failed(
            PageProvenance.VERIFICATION_FAILED,
            "fake verifier has no pages",
        )

        override fun decodePage(pageBytes: ByteArray): PageDecodeVerification =
            PageDecodeVerification.Failed(PageProvenance.VERIFICATION_FAILED, "fake verifier")
    }
}
