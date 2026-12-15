package org.openmesh.android.data.pages

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.openmesh.android.data.help.PresetPath

/**
 * Guards the page-verification boundary: it takes only public manifest/page bytes and the site
 * public key. No identity seed, PSK, private key or other secret may be passed to the FFI for
 * page verification, and Kotlin must not implement crypto itself.
 */
class PageFfiContractTest {
    private val repoRoot: File = PresetPath.candidates()
        .map(::File)
        .firstOrNull { File(it, "content/pages/fixtures/text-site/expected.json").isFile }
        ?: error("repository root not found from ${File(".").absolutePath}")

    @Test
    fun `page verification FFI entry points take no secret material`() {
        val bindings = File(
            repoRoot,
            "apps/android/app/src/main/java/uniffi/openmesh_ffi/openmesh_ffi.kt",
        )
        assertTrue(
            "Generated UniFFI bindings missing; run apps/android/scripts/build-ffi.sh",
            bindings.isFile,
        )
        val declarations = bindings.readLines().filter { line ->
            line.contains("fun `openmeshPage") && line.contains("(")
        }
        assertEquals(
            "expected decode/manifest/page/blocks plus request/block-id helpers",
            8,
            declarations.size,
        )
        val forbidden = Regex("(?i)seed|secret|psk|private|identity")
        for (declaration in declarations) {
            assertFalse(declaration, forbidden.containsMatchIn(declaration))
        }
        assertTrue(declarations.any { it.contains("openmeshPageVerify") })
        assertTrue(declarations.any { it.contains("openmeshPageVerifyBlocks") })
        assertTrue(declarations.any { it.contains("openmeshPageBlockIdHex") })
        assertTrue(declarations.any { it.contains("openmeshPageRequestRoot") })
        assertTrue(declarations.any { it.contains("openmeshPageRequestBlock") })
        assertTrue(declarations.any { it.contains("openmeshPageRequestParse") })
    }

    @Test
    fun `Android page verifier interface takes public material only`() {
        val source = File(
            repoRoot,
            "apps/android/app/src/main/java/org/openmesh/android/data/pages/PageVerification.kt",
        ).readText()
        val start = source.indexOf("interface PageVerifier")
        val end = source.indexOf("\n}", start)
        assertTrue("PageVerifier interface not found", start >= 0 && end > start)
        val interfaceSource = source.substring(start, end)
        assertFalse(interfaceSource, Regex("(?i)seed|secret|psk|private").containsMatchIn(interfaceSource))
        assertTrue(interfaceSource.contains("siteKeyHex: String"))
        assertTrue(interfaceSource.contains("pageBytes: ByteArray"))
    }
}
