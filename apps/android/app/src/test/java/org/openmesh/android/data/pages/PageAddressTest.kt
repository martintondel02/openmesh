package org.openmesh.android.data.pages

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Address grammar, link classification and provenance short form (pages.md §5.1, §7.1, §4.6). */
class PageAddressTest {
    private val key = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220"

    @Test
    fun `canonical addresses parse and normalize`() {
        val index = parseOmAddress("om://$key/index") as AddressParseResult.Ok
        assertEquals(key, index.address.site)
        assertEquals("index", index.address.path)
        assertEquals("om://$key/index", index.address.raw)

        val bare = parseOmAddress("  OM://${key.uppercase()}  ") as AddressParseResult.Ok
        assertEquals(key, bare.address.site)
        assertNull(bare.address.path)
        assertEquals("om://$key", bare.address.raw)

        val trailing = parseOmAddress("om://$key/") as AddressParseResult.Ok
        assertNull(trailing.address.path)
        assertEquals("om://$key", trailing.address.raw)
    }

    @Test
    fun `address parser rejects other schemes and malformed keys`() {
        val empty = parseOmAddress(" ") as AddressParseResult.Failure
        assertEquals(AddressFailureReason.EMPTY, empty.reason)

        val http = parseOmAddress("https://example.com") as AddressParseResult.Failure
        assertEquals(AddressFailureReason.HTTP, http.reason)

        val other = parseOmAddress("mailto:someone@example.com") as AddressParseResult.Failure
        assertEquals(AddressFailureReason.SCHEME, other.reason)

        val short = parseOmAddress("om://abc123") as AddressParseResult.Failure
        assertEquals(AddressFailureReason.SITE_KEY, short.reason)

        val badPath = parseOmAddress("om://$key/Upper") as AddressParseResult.Failure
        assertEquals(AddressFailureReason.PATH, badPath.reason)

        val query = parseOmAddress("om://$key/index?x=1") as AddressParseResult.Failure
        assertEquals(AddressFailureReason.PATH, query.reason)

        val long = parseOmAddress("om://$key/" + "a".repeat(80)) as AddressParseResult.Failure
        assertEquals(AddressFailureReason.TOO_LONG, long.reason)
    }

    @Test
    fun `page path grammar matches the contract`() {
        for (valid in listOf("index", "about", "notes/2026", "a-b_c.d/e")) {
            assertTrue(valid, isValidPagePath(valid))
        }
        for (invalid in listOf("", "/index", "index/", "a//b", "..", ".hidden", "Upper", "a?b", "a#b")) {
            assertFalse(invalid, isValidPagePath(invalid))
        }
    }

    @Test
    fun `link targets only allow same-site paths and om addresses`() {
        assertTrue(parsePageLinkTarget("index") is PageLinkTarget.SameSite)

        val mesh = parsePageLinkTarget("om://$key/about") as PageLinkTarget.Mesh
        assertEquals(key, mesh.site)
        assertEquals("about", mesh.path)

        val external = parsePageLinkTarget("https://example.com") as PageLinkTarget.Blocked
        assertEquals(BlockedLinkReason.EXTERNAL, external.reason)

        val script = parsePageLinkTarget("javascript:alert(1)") as PageLinkTarget.Blocked
        assertEquals(BlockedLinkReason.SCHEME, script.reason)

        val relative = parsePageLinkTarget("//example.com") as PageLinkTarget.Blocked
        assertEquals(BlockedLinkReason.INVALID, relative.reason)

        val query = parsePageLinkTarget("index?x=1") as PageLinkTarget.Blocked
        assertEquals(BlockedLinkReason.INVALID, query.reason)

        val hidden = parsePageLinkTarget(".hidden") as PageLinkTarget.Blocked
        assertEquals(BlockedLinkReason.INVALID, hidden.reason)
    }

    @Test
    fun `blocked link explanations are plain language`() {
        assertTrue(blockedLinkReason(BlockedLinkReason.EXTERNAL).startsWith("External web link blocked"))
        assertTrue(blockedLinkReason(BlockedLinkReason.SCHEME).contains("does not open"))
        assertTrue(blockedLinkReason(BlockedLinkReason.INVALID).contains("not made clickable"))
    }

    @Test
    fun `short site key is display only`() {
        assertEquals("9f49439e…", shortSiteKey(key))
        assertEquals("abc", shortSiteKey("abc"))
        assertEquals("om://$key/about", formatOmAddress(key, "about"))
        assertEquals("om://$key", formatOmAddress(key, null))
    }
}
