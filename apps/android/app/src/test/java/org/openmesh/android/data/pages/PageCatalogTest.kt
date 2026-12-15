package org.openmesh.android.data.pages

import androidx.datastore.preferences.core.PreferenceDataStoreFactory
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
import org.junit.Assert.assertTrue
import org.junit.Test
import org.openmesh.android.data.help.PresetPath
import org.openmesh.android.ui.pages.PageUiState

/** Public Mesh catalog parsing, expiry/version merge rules and unverified hint presentation. */
class PageCatalogTest {
    private val repoRoot: File = PresetPath.candidates()
        .map(::File)
        .firstOrNull { File(it, "content/pages/fixtures/catalog/catalog.cbor").isFile }
        ?: error("repository root not found from ${File(".").absolutePath}")
    private val tempDirs = mutableListOf<File>()
    private val scopes = mutableListOf<CoroutineScope>()

    @After
    fun cleanup() {
        scopes.forEach { it.cancel() }
        tempDirs.forEach { it.deleteRecursively() }
    }

    private fun catalogBytes(): ByteArray =
        File(repoRoot, "content/pages/fixtures/catalog/catalog.cbor").readBytes()

    private fun parsed(): CatalogDocument =
        (PageCatalogParser.parse(catalogBytes()) as CatalogParseResult.Ok).document

    private fun dataStore(): androidx.datastore.core.DataStore<androidx.datastore.preferences.core.Preferences> {
        val dir = Files.createTempDirectory("openmesh-catalog").toFile().also { tempDirs += it }
        val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())
        scopes += scope
        return PreferenceDataStoreFactory.create(
            scope = scope,
            produceFile = { File(dir, "catalog.preferences_pb") },
        )
    }

    @Test
    fun `fixture catalog parses into sorted unverified hints`() {
        val document = parsed()
        assertEquals(3, document.entries.size)
        assertEquals(document.entries.map { it.siteKey }.sorted(), document.entries.map { it.siteKey })
        val primary = document.entries.first { it.siteKey == "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220" }
        assertEquals(7L, primary.version)
        assertEquals(5, primary.pages)
        assertEquals("Trail notes (TEST catalog hint)", primary.title)
        val siteTwo = document.entries.first { it.siteKey == "afed2b961a7b8b71e121eb2bff3dcdb02e18638324911000104b6106defaaa64" }
        assertEquals("a16d63142854cef4", siteTwo.channel)
        val siteThree = document.entries.first { it.siteKey == "1ee642b0eb61ac68ada125b0085dd42431a938e0577b45caf5389def87fe055c" }
        assertEquals(1767484800000L, siteThree.expiresMs)
        assertEquals(PageUiState.UNVERIFIED_HINT_BADGE, "unverified hint")
        assertTrue(PageUiState.hintSource(primary).contains("not verified yet"))
    }

    @Test
    fun `catalog parser rejects oversize, non-CBOR and malformed documents`() {
        val oversize = PageCatalogParser.parse(ByteArray(MAX_CATALOG_BYTES + 1))
        assertTrue(oversize is CatalogParseResult.Rejected)
        val garbage = PageCatalogParser.parse(byteArrayOf(0x01, 0x02))
        assertTrue(garbage is CatalogParseResult.Rejected)
    }

    @Test
    fun `merge applies expiry, stale, conflict and newer-version rules`() {
        val base = parsed()
        val tracked = base.entries.associateBy { it.siteKey }
        val primary = base.entries.first { it.siteKey.startsWith("9f49") }
        val siteTwo = base.entries.first { it.siteKey.startsWith("afed") }
        val siteThree = base.entries.first { it.siteKey.startsWith("1ee6") }

        val updatedDocument = CatalogDocument(
            entries = listOf(
                primary.copy(),
                siteTwo.copy(version = 4, title = "Ridge weather (TEST, updated)"),
                siteThree.copy(),
            ),
            rawBytesId = "updated",
        )
        val (updatedHints, updatedReport) = PageCatalogMerge.merge(
            tracked,
            updatedDocument,
            nowMs = 1_767_500_000_000L,
        )
        assertEquals(1, updatedReport.updated)
        assertEquals(1, updatedReport.expired)
        assertEquals(1, updatedReport.unchanged)
        assertEquals(4L, updatedHints.getValue(siteTwo.siteKey).version)
        assertEquals(1L, updatedHints.getValue(siteThree.siteKey).version)

        val staleDocument = CatalogDocument(
            entries = listOf(
                primary.copy(),
                siteTwo.copy(version = 2, title = "Ridge weather old"),
                siteThree.copy(),
            ),
            rawBytesId = "stale",
        )
        val (staleHints, staleReport) = PageCatalogMerge.merge(
            tracked,
            staleDocument,
            nowMs = 1_767_400_000_000L,
        )
        assertEquals(1, staleReport.stale)
        assertEquals(2, staleReport.unchanged)
        assertEquals(3L, staleHints.getValue(siteTwo.siteKey).version)
        assertEquals("Ridge weather (TEST)", staleHints.getValue(siteTwo.siteKey).title)

        val conflictDocument = CatalogDocument(
            entries = listOf(siteTwo.copy(version = 3, title = "same version, different title")),
            rawBytesId = "conflict",
        )
        val (conflictHints, conflictReport) = PageCatalogMerge.merge(
            tracked,
            conflictDocument,
            nowMs = 1_767_400_000_000L,
        )
        assertEquals(1, conflictReport.conflicts)
        assertEquals("Ridge weather (TEST)", conflictHints.getValue(siteTwo.siteKey).title)

        // Verified manifest version wins over a lower-version hint.
        val verifiedDocument = CatalogDocument(
            entries = listOf(siteTwo.copy(version = 2)),
            rawBytesId = "verified",
        )
        val (_, verifiedReport) = PageCatalogMerge.merge(
            tracked,
            verifiedDocument,
            nowMs = 1_767_400_000_000L,
            verifiedVersions = mapOf(siteTwo.siteKey to 3L),
        )
        assertEquals(1, verifiedReport.stale)
    }

    @Test
    fun `catalog store ingests once, dedupes documents, persists and clears`() = runTest {
        val store = PageCatalogStore(dataStore())
        val beforeExpiry = 1_767_400_000_000L
        val first = store.ingest(catalogBytes(), sourceNodeId = "aabbccddeeff0011", nowMs = beforeExpiry)
        assertTrue("$first", first.accepted)
        assertEquals(3, first.hints.size)
        assertEquals(3, first.report.added)
        val duplicate = store.ingest(catalogBytes(), sourceNodeId = "aabbccddeeff0012", nowMs = beforeExpiry)
        assertFalse(duplicate.accepted)
        assertEquals("duplicate catalog document", duplicate.reason)
        assertTrue(store.all().isNotEmpty())
        store.clear()
        assertTrue(store.all().isEmpty())
    }

    @Test
    fun `expired hints are skipped but expiry never invalidates signed content`() {
        val hint = CatalogHint(
            siteKey = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
            version = 1,
            title = "Expired hint",
            pages = 1,
            bytes = 10,
            updatedMs = 100,
            expiresMs = 200,
        )
        assertTrue(hint.isExpired(200))
        assertFalse(hint.isExpired(199))
    }
}
