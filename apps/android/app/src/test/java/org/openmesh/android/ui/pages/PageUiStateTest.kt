package org.openmesh.android.ui.pages

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.openmesh.android.data.help.PresetPath
import org.openmesh.android.data.pages.CatalogHint
import org.openmesh.android.data.pages.FixturePageResult
import org.openmesh.android.data.pages.PageCache
import org.openmesh.android.data.pages.PageFetchErrorKind
import org.openmesh.android.data.pages.PageFetchStage
import org.openmesh.android.data.pages.PageFetchState
import org.openmesh.android.data.pages.PageFixtureSource
import org.openmesh.android.data.pages.PagePeer
import org.openmesh.android.data.pages.toPageView

/** Honest labels/states for cached, fetched, private, mirror and failed page surfaces. */
class PageUiStateTest {
    private val repoRoot: File = PresetPath.candidates()
        .map(::File)
        .firstOrNull { File(it, "content/pages/fixtures/text-site/expected.json").isFile }
        ?: error("repository root not found from ${File(".").absolutePath}")

    private fun fixtureSource(base: String): PageFixtureSource {
        val root = File(repoRoot, "content/pages/fixtures/$base")
        return PageFixtureSource(
            read = { name -> File(root, name.removePrefix("$base/")).readBytes() },
        )
    }

    private fun textPage() = run {
        val source = fixtureSource("text-site")
        val site = source.loadTextSite() ?: error("text-site fixture failed to load")
        val loaded = source.loadPage(site, "index") as FixturePageResult.Loaded
        loaded.page.toPageView()
    }

    @Test
    fun `cached, fetched and session-only pages have distinct honest labels`() {
        val cached = textPage()
        assertEquals("saved", PageUiState.statusBadge(cached))
        assertTrue(PageUiState.sourceLine(cached, cached.verifiedAtMs ?: 0L).contains("read offline"))
        assertTrue(PageUiState.sourceLine(cached).contains("no radio use"))

        val fetched = cached.copy(
            fromCache = false,
            cachedAtMs = null,
            savedToCache = true,
        )
        assertEquals("checked", PageUiState.statusBadge(fetched))
        assertTrue(PageUiState.sourceLine(fetched).startsWith("Fetched now"))
        assertTrue(PageUiState.sourceLine(fetched).contains("saved on this device"))

        val unsaved = fetched.copy(savedToCache = false)
        assertTrue(PageUiState.sourceLine(unsaved).contains("not saved"))

        val session = fetched.copy(privateSessionOnly = true)
        assertEquals("session only", PageUiState.statusBadge(session))
        assertTrue(PageUiState.sourceLine(session).contains("session only"))
        assertEquals(PageUiState.VERIFIED_BADGE, "checked")
    }

    @Test
    fun `mirror provenance is labelled as a mirror, not as the source author`() {
        val source = fixtureSource("mirror-site")
        val site = source.loadTextSite("mirror-site") ?: error("mirror-site fixture failed to load")
        val loaded = source.loadPage(site, "index", "mirror-site") as FixturePageResult.Loaded
        val page = loaded.page.toPageView()
        assertEquals("Mirrored copy · oslo-backbone", PageUiState.mirrorLabel(page))
        val detail = PageUiState.mirrorDetail(page)!!
        assertTrue(detail.contains("https://example.org/trails/notes"))
        assertTrue(detail.contains("source did not sign"))
        assertEquals(
            "https://example.org/trails/notes",
            page.sourceUrl,
        )
    }

    @Test
    fun `failure copy maps every failure kind to a no-dead-end state`() {
        for (kind in PageFetchErrorKind.values()) {
            val copy = PageUiState.failureCopy(
                PageFetchState.Failed(
                    kind = kind,
                    title = "",
                    detail = "explanation",
                    peers = listOf(PagePeer("aabbccddeeff0011", "peer", 1L, true)),
                ),
            )
            assertTrue("$kind title", copy.title.isNotBlank())
            assertEquals("explanation", copy.detail)
            assertTrue("$kind action", copy.actionLabel.isNotBlank())
            assertEquals(
                if (kind == PageFetchErrorKind.UNSUPPORTED) "Open the example site" else "Try again",
                copy.actionLabel,
            )
        }
    }

    @Test
    fun `fetching progress and cache summary use the normative stages and units`() {
        val copy = PageUiState.fetchingCopy(
            PageFetchState.Fetching(
                siteKey = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
                path = "index",
                stage = PageFetchStage.VERIFYING,
                peer = PagePeer("aabbccddeeff0011", "Trail relay", 1L, true),
            ),
        )
        assertTrue(copy.title.contains("Fetching"))
        assertTrue(copy.detail.contains("Checking the signature and hashes"))
        assertTrue(copy.detail.contains("Trail relay"))
        assertEquals("Cancel", copy.actionLabel)

        val summary = PageUiState.cacheSummary(
            PageCache.PageCacheStats(
                globalQuotaBytes = 64L * 1024 * 1024,
                siteCount = 2,
                sessionSiteCount = 1,
                bytesUsed = 3L * 1024 * 1024,
            ),
        )
        assertTrue(summary.contains("3 saved sites"))
        assertTrue(summary.contains("MiB"))
        assertTrue(summary.contains("session-only"))
    }

    @Test
    fun `catalog hints are always labelled unverified`() {
        val hint = CatalogHint(
            siteKey = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
            version = 7,
            title = "Trail notes (TEST catalog hint)",
            pages = 5,
            bytes = 1794,
            updatedMs = 1_767_225_600_000L,
            description = "A hint, not authority",
        )
        assertEquals("unverified hint", PageUiState.UNVERIFIED_HINT_BADGE)
        assertFalse(PageUiState.hintSource(hint).contains("checked"))
        assertTrue(PageUiState.hintSource(hint).contains("not verified yet"))
        assertEquals("Trail notes (TEST catalog hint)", PageUiState.hintTitle(hint))
        assertTrue(PageUiState.hintSummary(hint, 1_767_225_660_000L).contains("Version 7"))
        assertEquals("A hint, not authority", PageUiState.hintDescription(hint))
        assertEquals("just now", PageUiState.ageLabel(0))
        assertEquals("2 min ago", PageUiState.ageLabel(120_000))
        assertNull(PageUiState.mirrorLabel(textPage()))
    }
}
