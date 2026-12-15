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
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.openmesh.android.data.help.PresetPath

/** Fake-transport flow-C pipeline tests: happy path, cache hit, failures and peer selection. */
class PageFetchPipelineTest {
    private val repoRoot: File = PresetPath.candidates()
        .map(::File)
        .firstOrNull { File(it, "content/pages/fixtures/text-site/expected.json").isFile }
        ?: error("repository root not found from ${File(".").absolutePath}")
    private val tempDirs = mutableListOf<File>()
    private val scopes = mutableListOf<CoroutineScope>()

    private val textKey = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220"
    private val mirrorKey = "62a611b472d89b0e5fc93c069b9f700b4c552d55bc0e87b56008ef17b6b2bebe"
    private val peer = PagePeer(
        nodeId = "aabbccddeeff0011",
        name = "Trail relay",
        lastSeenMs = 1_000L,
        online = true,
    )

    @After
    fun cleanup() {
        scopes.forEach { it.cancel() }
        tempDirs.forEach { it.deleteRecursively() }
    }

    private fun tempDir(): File = Files.createTempDirectory("openmesh-page-fetch").toFile().also {
        tempDirs += it
    }

    private fun newCache(verifier: PageVerifier = FfiPageVerifier()): PageCache {
        val dir = tempDir()
        val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())
        scopes += scope
        return PageCache(
            dataStore = PreferenceDataStoreFactory.create(
                scope = scope,
                produceFile = { File(dir, "cache.preferences_pb") },
            ),
            blocksDir = File(dir, "blocks"),
            verifier = verifier,
        )
    }

    private fun fixture(name: String, file: String): ByteArray =
        File(repoRoot, "content/pages/fixtures/$name/$file").readBytes()

    private fun textEnvelope() = fixture("text-site", "manifest-envelope.cbor")
    private fun textIndex() = fixture("text-site", "blocks/index.cbor")
    private fun mirrorEnvelope() = fixture("mirror-site", "manifest-envelope.cbor")
    private fun deltaTargetEnvelope() = fixture("delta-site", "manifest-envelope.cbor")

    private fun pipeline(
        cache: PageCache,
        peers: List<PagePeer> = listOf(peer),
        verifier: PageVerifier = FfiPageVerifier(),
        timeoutMs: Long = 2_000L,
        maxRequestsPerMinute: Int = 60,
        selfId: String? = "ffeeddccbbaa9988",
        responder: (String) -> Pair<String, ByteArray>? = { null },
    ): Pair<PageFetchPipeline, MutableList<String>> {
        val sent = mutableListOf<String>()
        lateinit var pagePipeline: PageFetchPipeline
        pagePipeline = PageFetchPipeline(
            cache = cache,
            verifier = verifier,
            peers = { peers },
            selfNodeId = { selfId },
            sendRequest = { _, siteKeyHex, blockIdHex, _ ->
                val text = if (blockIdHex == null) {
                    PageFetchPipeline.rootRequestText(siteKeyHex)
                } else {
                    PageFetchPipeline.blockRequestText(blockIdHex)
                }
                sent += text
                responder(text)?.let { (mime, bytes) ->
                    pagePipeline.onPageResource(
                        PageResource(
                            peerId = peer.nodeId,
                            channelId = null,
                            mime = mime,
                            data = bytes,
                        ),
                    )
                }
                Result.success(Unit)
            },
            clock = { System.currentTimeMillis() },
            timeoutMs = timeoutMs,
            requestIntervalMs = 0L,
            maxRequestsPerMinute = maxRequestsPerMinute,
        )
        return pagePipeline to sent
    }

    @Test
    fun `happy path requests root then only the index block and caches both`() = runTest {
        val cache = newCache()
        val (pipeline, sent) = pipeline(cache) { text ->
            when {
                text.startsWith("OM/page/1 root ") ->
                    MIME_PAGE_MANIFEST_CBOR to textEnvelope()
                text.startsWith("OM/page/1 block ") ->
                    MIME_PAGE_CBOR to textIndex()
                else -> null
            }
        }
        val states = pipeline.fetch(textKey, "index").toList()
        val terminal = states.last()
        assertTrue("$states", terminal is PageFetchState.Verified)
        terminal as PageFetchState.Verified
        assertEquals("Trail notes", terminal.page.title)
        assertEquals("index", terminal.page.path)
        assertTrue(terminal.updated)
        assertTrue(terminal.saved)
        assertFalse(terminal.page.fromCache)
        assertEquals(0, terminal.page.document.unknownBlocks)
        assertEquals(
            listOf(
                "OM/page/1 root $textKey",
                "OM/page/1 block 1a5533e856e9867fe97e78aff15cb46bcd671e93754ac098f8123286bcab8224",
            ),
            sent,
        )
        // Second open is a cache hit with no radio request.
        val second = pipeline.fetch(textKey, "index").toList()
        assertTrue("$second", second.last() is PageFetchState.Cached)
        assertEquals(2, sent.size)
    }

    @Test
    fun `no known peer reports a no-peer state without sending`() = runTest {
        val cache = newCache()
        val (pipeline, sent) = pipeline(cache, peers = emptyList())
        val terminal = pipeline.fetch(textKey, "index").toList().last()
        assertTrue("$terminal", terminal is PageFetchState.Failed)
        assertEquals(PageFetchErrorKind.NO_PEER, (terminal as PageFetchState.Failed).kind)
        assertTrue(sent.isEmpty())
    }

    @Test
    fun `silent peer times out with the honest no-answer state`() = runTest {
        val cache = newCache()
        val (pipeline, sent) = pipeline(cache, timeoutMs = 50L) { null }
        val terminal = pipeline.fetch(textKey, "index").toList().last()
        assertTrue("$terminal", terminal is PageFetchState.Failed)
        terminal as PageFetchState.Failed
        assertEquals(PageFetchErrorKind.NO_ANSWER, terminal.kind)
        assertEquals(1, sent.size)
        assertTrue(terminal.detail.contains("another node") || terminal.detail.contains("different peer"))
    }

    @Test
    fun `manifest for another site is rejected as wrong site`() = runTest {
        val cache = newCache()
        val (pipeline, _) = pipeline(cache) { text ->
            if (text.startsWith("OM/page/1 root ")) {
                MIME_PAGE_MANIFEST_CBOR to mirrorEnvelope()
            } else {
                null
            }
        }
        val terminal = pipeline.fetch(textKey, "index").toList().last()
        assertTrue("$terminal", terminal is PageFetchState.Failed)
        assertEquals(PageFetchErrorKind.WRONG_SITE, (terminal as PageFetchState.Failed).kind)
        assertEquals(0, cache.stats().siteCount)
    }

    @Test
    fun `tampered page block is rejected and never cached or rendered`() = runTest {
        val cache = newCache()
        val tampered = textIndex().copyOf().also { it[it.lastIndex] = (it[it.lastIndex] + 1).toByte() }
        val (pipeline, _) = pipeline(cache) { text ->
            when {
                text.startsWith("OM/page/1 root ") -> MIME_PAGE_MANIFEST_CBOR to textEnvelope()
                text.startsWith("OM/page/1 block ") -> MIME_PAGE_CBOR to tampered
                else -> null
            }
        }
        val terminal = pipeline.fetch(textKey, "index").toList().last()
        assertTrue("$terminal", terminal is PageFetchState.Failed)
        val failed = terminal as PageFetchState.Failed
        assertEquals(PageFetchErrorKind.TAMPERED, failed.kind)
        // Manifest is verified and may be saved, but no page block survives cache verification.
        assertEquals(0, cache.stats().blockCount.let { if (cache.readPage(textKey, "index") is PageCache.ReadResult.Hit) 1 else 0 })
    }

    @Test
    fun `unsupported manifest version has a versioned state`() = runTest {
        val cache = newCache()
        val unsupported = object : PageVerifier by FfiPageVerifier() {
            override fun verifyManifest(
                manifestEnvelope: ByteArray,
                siteKeyHex: String,
            ): ManifestVerifyOutcome = ManifestVerifyOutcome.Failed(
                PageProvenance.UNSUPPORTED,
                "This site manifest uses format version 2; this app reads v1.",
                version = 2,
            )
        }
        val (pipeline, _) = pipeline(cache, verifier = unsupported) { text ->
            if (text.startsWith("OM/page/1 root ")) MIME_PAGE_MANIFEST_CBOR to textEnvelope() else null
        }
        val terminal = pipeline.fetch(textKey, "index").toList().last()
        assertTrue("$terminal", terminal is PageFetchState.Failed)
        val failed = terminal as PageFetchState.Failed
        assertEquals(PageFetchErrorKind.UNSUPPORTED, failed.kind)
        assertEquals(2L, failed.version)
    }

    @Test
    fun `rollback to an older offered manifest keeps the cached newer version`() = runTest {
        val cache = newCache()
        val stored = cache.putManifest(textKey, deltaTargetEnvelope(), nowMs = 10L)
        assertTrue("$stored", stored is PageCache.ManifestResult.Stored)
        val (pipeline, sent) = pipeline(cache) { text ->
            if (text.startsWith("OM/page/1 root ")) MIME_PAGE_MANIFEST_CBOR to textEnvelope() else null
        }
        // "newpage" is not in the cached v8 manifest, so the pipeline asks a peer for the root;
        // the peer only offers the older v7 manifest -> rollback, never a downgrade.
        val terminal = pipeline.fetch(textKey, "newpage").toList().last()
        assertTrue("$terminal", terminal is PageFetchState.Failed)
        val failed = terminal as PageFetchState.Failed
        assertEquals(PageFetchErrorKind.ROLLBACK, failed.kind)
        assertEquals(8L, failed.version)
        assertEquals(listOf("OM/page/1 root $textKey"), sent)
        assertEquals(8L, cache.listSites().single().version)
    }

    @Test
    fun `explicit unknown peer and rate limit are honest failures`() = runTest {
        val cache = newCache()
        val (pipeline, _) = pipeline(cache) { null }
        val unknown = pipeline.fetch(textKey, "index", requestedPeerId = "9999999999999999")
            .toList().last()
        assertEquals(PageFetchErrorKind.UNKNOWN_PEER, (unknown as PageFetchState.Failed).kind)

        val rateCache = newCache()
        val (ratePipeline, _) = pipeline(rateCache, maxRequestsPerMinute = 0) { null }
        val limited = ratePipeline.fetch(textKey, "index").toList().last()
        assertEquals(PageFetchErrorKind.RATE_LIMITED, (limited as PageFetchState.Failed).kind)
    }

    @Test
    fun `peer selection prefers an online node and honours an explicit choice`() {
        val offline = PagePeer("1111111111111111", "offline", lastSeenMs = 1L, online = false)
        val online = PagePeer("2222222222222222", "online", lastSeenMs = 100L, online = true)
        val selected = PagePeerSelector.select(
            peers = listOf(offline, online),
            selfNodeId = "ffffffffffffffff",
            nowMs = 200L,
        )
        assertEquals("2222222222222222", (selected as PagePeerSelection.Selected).peer.nodeId)
        val explicit = PagePeerSelector.select(
            peers = listOf(offline, online),
            selfNodeId = "ffffffffffffffff",
            requestedPeerId = "1111111111111111",
            nowMs = 200L,
        )
        assertEquals("1111111111111111", (explicit as PagePeerSelection.Selected).peer.nodeId)
        val self = PagePeerSelector.select(
            peers = listOf(offline),
            selfNodeId = "1111111111111111",
            requestedPeerId = "1111111111111111",
        )
        assertTrue(self is PagePeerSelection.SelfPeer)
    }
}
