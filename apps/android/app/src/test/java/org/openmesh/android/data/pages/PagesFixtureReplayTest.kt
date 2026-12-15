package org.openmesh.android.data.pages

import java.io.File
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.openmesh.android.data.help.PresetPath

/**
 * Golden-fixture replay for OMPage v1 on Android (docs/design/pages.md §10.2, ADR-0013).
 *
 * These are page fixtures, not OMP/1 protocol vectors. The test reads the repository originals
 * (never a copied asset) so drift between `content/pages/fixtures/text-site/`, the Kotlin
 * decoder and the renderer model fails here, just as it does in the Rust and web suites.
 */
class PagesFixtureReplayTest {
    private val repoRoot: File = run {
        val candidates = PresetPath.candidates()
        candidates.map(::File).firstOrNull {
            File(it, "content/pages/fixtures/text-site/expected.json").isFile
        } ?: error("content/pages/fixtures/text-site not found from ${File(".").absolutePath}")
    }
    private val fixtureRoot = File(repoRoot, "content/pages/fixtures/text-site")
    private val source = PageFixtureSource(
        read = { name -> File(fixtureRoot, name.removePrefix("text-site/")).readBytes() },
    )
    private val expected = Json { ignoreUnknownKeys = true }.decodeFromString<FixtureExpected>(
        File(fixtureRoot, "expected.json").readText(),
    )
    private val site: PageFixtureSite = source.loadTextSite()
        ?: error("text-site fixture failed to load")

    @Test
    fun `fixture site metadata matches expected json`() {
        assertEquals(expected.site, site.siteKey)
        assertEquals(expected.version, site.version)
        assertEquals(expected.updatedMs, site.updatedMs)
        assertEquals(expected.index, site.index)
        assertEquals(expected.pages.size, site.pages.size)
        assertEquals("Trail notes", site.pages["index"]?.title)
        assertEquals(5, site.pagePaths.size)
    }

    @Test
    fun `canonical cbor pages match their manifest hashes and sizes`() {
        for (entry in expected.pages) {
            val bytes = File(fixtureRoot, "blocks/${entry.path}.cbor").readBytes()
            assertEquals("${entry.path} size", entry.size, bytes.size)
            assertEquals("${entry.path} block hash", entry.block, PageHashes.sha256Hex(bytes))
            assertTrue("${entry.path} hash verifies", PageHashes.matches(bytes, entry.block))

            val decoded = PageParser.parseCbor(bytes)
            assertTrue(
                "${entry.path}: ${(decoded as? PageDecodeResult.Failure)?.detail}",
                decoded is PageDecodeResult.Success,
            )
            decoded as PageDecodeResult.Success
            assertEquals(1, decoded.document.v)
            assertEquals(0, decoded.document.unknownBlocks)
            assertEquals(0, decoded.document.invalidBlocks)
            assertTrue(decoded.document.blocks.isNotEmpty())
        }
    }

    @Test
    fun `canonical cbor and authoring json normalise to the same semantic tree`() {
        for (entry in expected.pages) {
            val cborBytes = File(fixtureRoot, "blocks/${entry.path}.cbor").readBytes()
            val jsonBytes = File(fixtureRoot, "pages/${entry.path}.json").readBytes()

            val fromCbor = PageParser.parseCbor(cborBytes)
            val fromJson = PageParser.parseJson(jsonBytes)
            assertTrue(
                "${entry.path} cbor: ${(fromCbor as? PageDecodeResult.Failure)?.detail}",
                fromCbor is PageDecodeResult.Success,
            )
            assertTrue(
                "${entry.path} json: ${(fromJson as? PageDecodeResult.Failure)?.detail}",
                fromJson is PageDecodeResult.Success,
            )
            fromCbor as PageDecodeResult.Success
            fromJson as PageDecodeResult.Success
            assertEquals("${entry.path} semantic tree", fromJson.document, fromCbor.document)
        }
    }

    @Test
    fun `fixture page shapes and text match the renderer contract`() {
        val index = (PageParser.parseCbor(
            File(fixtureRoot, "blocks/index.cbor").readBytes(),
        ) as PageDecodeResult.Success).document
        assertEquals(
            listOf("heading", "paragraph", "list", "link", "divider"),
            index.blocks.map { it.blockTypeName() },
        )
        val heading = index.blocks[0] as PageBlock.Heading
        assertEquals(1, heading.level)
        assertEquals("Trail notes", heading.text)
        val list = index.blocks[2] as PageBlock.ListBlock
        assertEquals(ListVariant.BULLET, list.variant)
        assertEquals(listOf("hut", "spring", "ridge"), list.items)
        val link = index.blocks[3] as PageBlock.Link
        assertEquals(PageLinkTarget.SameSite("about"), link.target)

        val visit = (PageParser.parseCbor(
            File(fixtureRoot, "blocks/visit.cbor").readBytes(),
        ) as PageDecodeResult.Success).document
        val table = visit.blocks.filterIsInstance<PageBlock.Table>().single()
        assertEquals(listOf("Place", "Water", "Shelter"), table.columns)
        assertEquals(
            listOf(
                listOf("Trailhead", "Yes", "No"),
                listOf("Hut", "Yes", "Yes"),
                listOf("Ridge", "No", "Emergency only"),
            ),
            table.rows,
        )
        val tip = visit.blocks.filterIsInstance<PageBlock.Callout>().single()
        assertEquals(CalloutVariant.TIP, tip.variant)
        assertEquals("Before you go", tip.title)

        val contact = (PageParser.parseCbor(
            File(fixtureRoot, "blocks/contact.cbor").readBytes(),
        ) as PageDecodeResult.Success).document
        assertEquals(
            CalloutVariant.WARNING,
            contact.blocks.filterIsInstance<PageBlock.Callout>().single().variant,
        )

        val notes = (PageParser.parseCbor(
            File(fixtureRoot, "blocks/notes.cbor").readBytes(),
        ) as PageDecodeResult.Success).document
        assertEquals("text", notes.blocks.filterIsInstance<PageBlock.Code>().single().lang)

        val about = (PageParser.parseCbor(
            File(fixtureRoot, "blocks/about.cbor").readBytes(),
        ) as PageDecodeResult.Success).document
        assertEquals(
            "OpenMesh design notes",
            about.blocks.filterIsInstance<PageBlock.Quote>().single().attribution,
        )
    }

    @Test
    fun `manifest body and envelope hashes match expected json`() {
        val body = File(fixtureRoot, "manifest-body.cbor").readBytes()
        val envelope = File(fixtureRoot, "manifest-envelope.cbor").readBytes()
        assertEquals(expected.manifestBodySha256, PageHashes.sha256Hex(body))
        assertEquals(expected.manifestEnvelopeSize, envelope.size)
        assertEquals(expected.manifestEnvelopeSha256, PageHashes.sha256Hex(envelope))

        val decoded = PageCbor.decode(body) as JsonObject
        assertEquals("1", (decoded["v"] as JsonPrimitive).content)
        assertEquals(expected.site, (decoded["site"] as JsonPrimitive).content)
        assertEquals(expected.version.toString(), (decoded["version"] as JsonPrimitive).content)
        assertEquals(expected.index, (decoded["index"] as JsonPrimitive).content)
        val pages = decoded["pages"] as JsonArray
        assertEquals(expected.pages.size, pages.size)
        val blocks = expected.pages.associate { it.path to it.block }
        pages.forEach { page ->
            val entry = page as JsonObject
            val path = (entry["path"] as JsonPrimitive).content
            val block = (entry["block"] as JsonPrimitive).content
            assertEquals(blocks[path], block)
        }
    }

    @Test
    fun `fixture source loads canonical cbor and authoring json`() {
        for (entry in expected.pages) {
            val loaded = source.loadPage(site, entry.path)
            assertTrue("${entry.path}: $loaded", loaded is FixturePageResult.Loaded)
            loaded as FixturePageResult.Loaded
            assertTrue(loaded.page.checked)
            assertEquals(PageProvenance.CHECKED, loaded.page.provenance)
            assertEquals(expected.manifestBodySha256, loaded.page.manifest.bodySha256Hex)
            assertEquals(entry.block, loaded.page.blockId)
            assertEquals(entry.size, loaded.page.size)
            assertEquals(FixturePageSourceKind.CANONICAL_CBOR, loaded.page.source)

            val authoring = source.loadAuthoringPage(site, entry.path)
            assertTrue(authoring is PageDecodeResult.Success)
            assertEquals(
                loaded.page.document,
                (authoring as PageDecodeResult.Success).document,
            )
        }
        assertTrue(source.loadPage(site, "missing") is FixturePageResult.NotFound)
    }

    @Test
    fun `fixture source refuses a page whose bytes do not match the manifest`() {
        val tampered = PageFixtureSource(
            read = { name ->
                val bytes = File(fixtureRoot, name.removePrefix("text-site/")).readBytes()
                if (name.endsWith("blocks/index.cbor")) {
                    bytes.copyOf().also { it[it.lastIndex] = (it[it.lastIndex] + 1).toByte() }
                } else {
                    bytes
                }
            },
        )
        val tamperedSite = tampered.loadTextSite()!!
        val result = tampered.loadPage(tamperedSite, "index")
        assertTrue("$result", result is FixturePageResult.Tamper)
        assertTrue((result as FixturePageResult.Tamper).detail.contains("did not match"))
    }

    @Test
    fun `ffi verifies the fixture manifest and every referenced page block`() {
        val manifest = (site.manifestVerification as ManifestVerifyOutcome.Verified).manifest
        assertEquals(expected.site, manifest.siteKeyHex)
        assertEquals(expected.version, manifest.version)
        assertEquals(expected.index, manifest.index)
        assertEquals(expected.pages.size, manifest.pages.size)
        assertEquals(expected.manifestBodySha256, manifest.bodySha256Hex)
        assertEquals(expected.manifestEnvelopeSha256, manifest.envelopeSha256Hex)
        assertEquals(expected.manifestEnvelopeSize, manifest.envelopeSize)

        val blocks = expected.pages.map { entry ->
            PageBlockBytes(
                path = entry.path,
                bytes = File(fixtureRoot, "blocks/${entry.path}.cbor").readBytes(),
            )
        }
        val verified = FfiPageVerifier().verifyBlocks(
            site.manifestEnvelope,
            site.siteKey,
            blocks,
        )
        assertTrue("$verified", verified is SiteVerifyOutcome.Verified)
        verified as SiteVerifyOutcome.Verified
        assertTrue(verified.complete)
        assertEquals(5, verified.pages.size)
        assertTrue(verified.missingPaths.isEmpty())
        assertEquals(expected.pages.map { it.path }, verified.pages.map { it.path })
        for (page in verified.pages) {
            assertEquals(1, page.info.v)
            val loaded = source.loadPage(site, page.path) as FixturePageResult.Loaded
            assertEquals(PageProvenance.CHECKED, loaded.page.provenance)
            assertEquals(page.blockIdHex, loaded.page.blockId)
        }
    }

    @Test
    fun `wrong site key maps to the site mismatch state`() {
        val other = "11".repeat(32)
        val result = source.loadPage(site.copy(siteKey = other), "index")
        assertTrue("$result", result is FixturePageResult.SiteMismatch)
        assertTrue((result as FixturePageResult.SiteMismatch).detail.contains("signed for site"))
    }

    @Test
    fun `version two page maps to the unsupported state`() {
        val v2 = TestCbor.map(
            "v" to TestCbor.uint(2),
            "blocks" to TestCbor.array(),
        )
        val decoded = FfiPageVerifier().decodePage(v2)
        assertTrue("$decoded", decoded is PageDecodeVerification.Failed)
        decoded as PageDecodeVerification.Failed
        assertEquals(PageProvenance.UNSUPPORTED, decoded.provenance)
        assertEquals(2, decoded.version)
    }

    @Test
    fun `unsupported page verification maps to the unsupported state`() {
        val unsupported = object : PageVerifier by FfiPageVerifier() {
            override fun verifyPage(
                manifestEnvelope: ByteArray,
                siteKeyHex: String,
                path: String,
                pageBytes: ByteArray,
            ): PageVerifyOutcome = PageVerifyOutcome.Failed(
                PageProvenance.UNSUPPORTED,
                "This page uses format version 2; this app reads OMPage v1.",
                version = 2,
            )
        }
        val unsupportedSource = PageFixtureSource(
            read = { name -> File(fixtureRoot, name.removePrefix("text-site/")).readBytes() },
            verifier = unsupported,
        )
        val unsupportedSite = unsupportedSource.loadTextSite()!!
        val result = unsupportedSource.loadPage(unsupportedSite, "index")
        assertTrue("$result", result is FixturePageResult.Unsupported)
        result as FixturePageResult.Unsupported
        assertEquals(2, result.version)
        assertTrue(result.detail.contains("format version 2"))
    }

    @Test
    fun `unsafe text is rejected by the ffi verifier`() {
        val unsafe = TestCbor.map(
            "v" to TestCbor.uint(1),
            "blocks" to TestCbor.array(
                TestCbor.map(
                    "type" to TestCbor.text("paragraph"),
                    "text" to TestCbor.text("a\u0000b"),
                ),
            ),
        )
        val decoded = FfiPageVerifier().decodePage(unsafe)
        assertTrue("$decoded", decoded is PageDecodeVerification.Failed)
        assertEquals(PageProvenance.UNSAFE_TEXT, (decoded as PageDecodeVerification.Failed).provenance)
    }

    @Test
    fun `blocked link targets are reported but do not reject the page`() {
        val blocked = TestCbor.map(
            "v" to TestCbor.uint(1),
            "blocks" to TestCbor.array(
                TestCbor.map(
                    "type" to TestCbor.text("link"),
                    "text" to TestCbor.text("External"),
                    "to" to TestCbor.text("https://example.com"),
                ),
            ),
        )
        val decoded = FfiPageVerifier().decodePage(blocked)
        assertTrue("$decoded", decoded is PageDecodeVerification.Verified)
        assertEquals(listOf(0), (decoded as PageDecodeVerification.Verified).info.blockedLinks)
        assertTrue(PageParser.parseJson(
            """{"v":1,"blocks":[{"type":"link","text":"External","to":"https://example.com"}]}""",
        ) is PageDecodeResult.Success)
    }

    @Test
    fun `manifest failure is fail closed before page bytes are read`() {
        val tamperedManifest = PageFixtureSource(
            read = { name ->
                val bytes = File(fixtureRoot, name.removePrefix("text-site/")).readBytes()
                if (name.endsWith("manifest-envelope.cbor")) {
                    bytes.copyOf().also { it[it.lastIndex] = (it[it.lastIndex] + 1).toByte() }
                } else {
                    bytes
                }
            },
        )
        val tamperedSite = tamperedManifest.loadTextSite()!!
        assertTrue(tamperedSite.manifestVerification is ManifestVerifyOutcome.Failed)
        val result = tamperedManifest.loadPage(tamperedSite, "index")
        assertTrue("$result", result is FixturePageResult.VerificationFailed)
    }

    @Test
    fun `unknown block types are skipped and counted`() {
        val json = """
            {"v":1,"blocks":[
              {"type":"paragraph","text":"before"},
              {"type":"holo","payload":{"nested":true}},
              {"type":"paragraph","text":"after"}
            ]}
        """.trimIndent()
        val parsed = PageParser.parseJson(json)
        assertTrue((parsed as? PageDecodeResult.Failure)?.detail, parsed is PageDecodeResult.Success)
        parsed as PageDecodeResult.Success
        assertEquals(1, parsed.document.unknownBlocks)
        assertEquals(0, parsed.document.invalidBlocks)
        assertEquals(
            listOf("paragraph", "unknown", "paragraph"),
            parsed.document.blocks.map { it.blockTypeName() },
        )

        val cbor = TestCbor.map(
            "v" to TestCbor.uint(1),
            "blocks" to TestCbor.array(TestCbor.map("type" to TestCbor.text("holo"))),
        )
        val fromCbor = PageParser.parseCbor(cbor) as PageDecodeResult.Success
        assertEquals(1, fromCbor.document.unknownBlocks)
    }

    @Test
    fun `format versions other than one are rejected`() {
        val json = PageParser.parseJson("""{"v":2,"blocks":[{"type":"future"}]}""")
        assertTrue(json is PageDecodeResult.Failure)
        json as PageDecodeResult.Failure
        assertEquals(PageFailureReason.UNSUPPORTED_VERSION, json.reason)
        assertEquals(2, json.version)

        val cbor = TestCbor.map(
            "v" to TestCbor.uint(2),
            "blocks" to TestCbor.array(),
        )
        val fromCbor = PageParser.parseCbor(cbor)
        assertTrue(fromCbor is PageDecodeResult.Failure)
        assertEquals(
            PageFailureReason.UNSUPPORTED_VERSION,
            (fromCbor as PageDecodeResult.Failure).reason,
        )
    }

    @Test
    fun `control and bidi characters are rejected in json and cbor`() {
        val forbidden = listOf(
            "\\u0000", "\\u0007", "\\u000b", "\\u001f", "\\u007f", "\\u0085", "\\u009f",
            "\\u061c", "\\u200e", "\\u200f", "\\u202a", "\\u202e", "\\u2066", "\\u2069",
        )
        for (escape in forbidden) {
            val json = "{\"v\":1,\"blocks\":[{\"type\":\"paragraph\",\"text\":\"a${escape}b\"}]}"
            val parsed = PageParser.parseJson(json)
            assertTrue("$escape must be rejected", parsed is PageDecodeResult.Failure)
            assertEquals(
                PageFailureReason.UNSAFE_TEXT,
                (parsed as PageDecodeResult.Failure).reason,
            )
        }
        // Newlines and tabs are allowed C0 controls.
        val ok = PageParser.parseJson(
            "{\"v\":1,\"blocks\":[{\"type\":\"paragraph\",\"text\":\"line\\nnext\\ttab\"}]}",
        )
        assertTrue(ok is PageDecodeResult.Success)

        val cbor = TestCbor.map(
            "v" to TestCbor.uint(1),
            "blocks" to TestCbor.array(
                TestCbor.map(
                    "type" to TestCbor.text("paragraph"),
                    "text" to TestCbor.text("a\u0000b"),
                ),
            ),
        )
        val fromCbor = PageParser.parseCbor(cbor)
        assertTrue(fromCbor is PageDecodeResult.Failure)
        assertEquals(
            PageFailureReason.UNSAFE_TEXT,
            (fromCbor as PageDecodeResult.Failure).reason,
        )
    }

    @Test
    fun `every v1 field limit is enforced without crashing the page`() {
        val longText = "x".repeat(PageLimits.MAX_HEADING_CHARS + 1)
        val cases = listOf(
            "heading" to """{"type":"heading","level":1,"text":"$longText"}""",
            "paragraph" to """{"type":"paragraph","text":"${"x".repeat(PageLimits.MAX_PARAGRAPH_CHARS + 1)}"}""",
            "list items" to """{"type":"list","variant":"bullet","items":[${
                (0..PageLimits.MAX_LIST_ITEMS).joinToString(",") { "\"x\"" }
            }]}""",
            "list item" to """{"type":"list","variant":"bullet","items":["${
                "x".repeat(PageLimits.MAX_LIST_ITEM_CHARS + 1)
            }"]}""",
            "quote" to """{"type":"quote","text":"${"x".repeat(PageLimits.MAX_QUOTE_CHARS + 1)}"}""",
            "attribution" to """{"type":"quote","text":"ok","attribution":"${
                "x".repeat(PageLimits.MAX_ATTRIBUTION_CHARS + 1)
            }"}""",
            "code" to """{"type":"code","text":"${"x".repeat(PageLimits.MAX_CODE_CHARS + 1)}"}""",
            "code lang" to """{"type":"code","text":"ok","lang":"${
                "x".repeat(PageLimits.MAX_CODE_LANG_CHARS + 1)
            }"}""",
            "table columns" to """{"type":"table","columns":["a","b","c","d","e"],"rows":[["1","2","3","4","5"]]}""",
            "table rows" to """{"type":"table","columns":["a","b"],"rows":[${
                (0..PageLimits.MAX_TABLE_ROWS).joinToString(",") { "[\"x\",\"y\"]" }
            }]}""",
            "table cell" to """{"type":"table","columns":["${
                "x".repeat(PageLimits.MAX_TABLE_CELL_CHARS + 1)
            }","b"],"rows":[["x","y"]]}""",
            "image alt" to """{"type":"image","block":"${"a".repeat(64)}","alt":"${
                "x".repeat(PageLimits.MAX_IMAGE_ALT_CHARS + 1)
            }"}""",
            "link text" to """{"type":"link","text":"${
                "x".repeat(PageLimits.MAX_LINK_TEXT_CHARS + 1)
            }","to":"index"}""",
            "callout title" to """{"type":"callout","variant":"info","title":"${
                "x".repeat(PageLimits.MAX_CALLOUT_TITLE_CHARS + 1)
            }","text":"ok"}""",
            "callout text" to """{"type":"callout","variant":"info","text":"${
                "x".repeat(PageLimits.MAX_CALLOUT_TEXT_CHARS + 1)
            }"}""",
        )
        for ((name, block) in cases) {
            val parsed = PageParser.parseJson("""{"v":1,"blocks":[$block]}""")
            assertTrue("$name: ${(parsed as? PageDecodeResult.Failure)?.detail}", parsed is PageDecodeResult.Success)
            parsed as PageDecodeResult.Success
            assertEquals("$name invalid count", 1, parsed.document.invalidBlocks)
            assertTrue("$name fallback", parsed.document.blocks.single() is PageBlock.Invalid)
        }

        // A page exactly at the block limit is accepted; one over is tested above.
        val atLimit = (0 until PageLimits.MAX_BLOCKS_PER_PAGE)
            .joinToString(",") { """{"type":"divider"}""" }
        val accepted = PageParser.parseJson("""{"v":1,"blocks":[$atLimit]}""")
        assertTrue(accepted is PageDecodeResult.Success)
        assertEquals(
            PageLimits.MAX_BLOCKS_PER_PAGE,
            (accepted as PageDecodeResult.Success).document.blocks.size,
        )
    }

    @Test
    fun `oversized pages and block lists are rejected`() {
        val huge = PageParser.parseCbor(ByteArray(PageLimits.MAX_PAGE_BLOCK_BYTES + 1))
        assertTrue(huge is PageDecodeResult.Failure)
        assertEquals(PageFailureReason.TOO_LARGE, (huge as PageDecodeResult.Failure).reason)

        val blocks = (0..PageLimits.MAX_BLOCKS_PER_PAGE)
            .joinToString(",") { """{"type":"divider"}""" }
        val tooMany = PageParser.parseJson("""{"v":1,"blocks":[$blocks]}""")
        assertTrue(tooMany is PageDecodeResult.Failure)
        assertEquals(PageFailureReason.TOO_LARGE, (tooMany as PageDecodeResult.Failure).reason)
    }

    @Test
    fun `malformed known blocks become inline fallbacks`() {
        val json = """
            {"v":1,"blocks":[
              {"type":"heading","level":9,"text":"bad level"},
              {"type":"table","columns":["only one"],"rows":[["x"]]},
              {"type":"link","text":"no target"},
              {"type":"image","block":"not-hex","alt":"x"},
              {"type":"paragraph","text":"still renders"}
            ]}
        """.trimIndent()
        val parsed = PageParser.parseJson(json)
        assertTrue((parsed as? PageDecodeResult.Failure)?.detail, parsed is PageDecodeResult.Success)
        parsed as PageDecodeResult.Success
        assertEquals(4, parsed.document.invalidBlocks)
        assertEquals(
            listOf("invalid", "invalid", "invalid", "invalid", "paragraph"),
            parsed.document.blocks.map { it.blockTypeName() },
        )
    }

    @Test
    fun `blocked link targets stay readable and inert`() {
        val json = """
            {"v":1,"blocks":[
              {"type":"link","text":"External","to":"https://example.com"},
              {"type":"link","text":"Script","to":"javascript:alert(1)"},
              {"type":"link","text":"Broken","to":".."},
              {"type":"link","text":"Another site","to":"om://${"a".repeat(64)}/about"},
              {"type":"link","text":"Too long","to":"${"a".repeat(200)}"}
            ]}
        """.trimIndent()
        val parsed = PageParser.parseJson(json) as PageDecodeResult.Success
        val links = parsed.document.blocks.filterIsInstance<PageBlock.Link>()
        assertEquals(BlockedLinkReason.EXTERNAL, (links[0].target as PageLinkTarget.Blocked).reason)
        assertEquals(BlockedLinkReason.SCHEME, (links[1].target as PageLinkTarget.Blocked).reason)
        assertEquals(BlockedLinkReason.INVALID, (links[2].target as PageLinkTarget.Blocked).reason)
        val mesh = links[3].target as PageLinkTarget.Mesh
        assertEquals("a".repeat(64), mesh.site)
        assertEquals("about", mesh.path)
        // An over-long target is a blocked/inert link, not a malformed block.
        assertEquals(BlockedLinkReason.INVALID, (links[4].target as PageLinkTarget.Blocked).reason)
        assertEquals(listOf(0, 1, 2, 4), parsed.document.blockedLinks)
    }

    @Test
    fun `canonical cbor key order is validated but json order is tolerated`() {
        val outOfOrder = TestCbor.map(
            "blocks" to TestCbor.array(),
            "v" to TestCbor.uint(1),
        )
        val parsed = PageParser.parseCbor(outOfOrder)
        assertTrue(parsed is PageDecodeResult.Failure)
        assertEquals(PageFailureReason.MALFORMED, (parsed as PageDecodeResult.Failure).reason)

        // The authoring form is JSON, where field order is not part of the contract.
        val json = PageParser.parseJson("""{"blocks":[],"v":1}""")
        assertTrue(json is PageDecodeResult.Success)
    }

    @Test
    fun `strict cbor decoder rejects unsafe wire shapes`() {
        val cases = mapOf(
            "indefinite" to byteArrayOf(0xBF.toByte(), 0xFF.toByte()),
            "tag" to byteArrayOf(0xC1.toByte(), 0x01),
            "float" to byteArrayOf(
                0xA1.toByte(), 0x61, 0x76, 0xFB.toByte(),
                0x3F, 0xF0.toByte(), 0, 0, 0, 0, 0, 0,
            ),
            "duplicate key" to byteArrayOf(0xA2.toByte(), 0x61, 0x76, 0x01, 0x61, 0x76, 0x01),
            "non-minimal int" to byteArrayOf(
                0xA2.toByte(), 0x61, 0x76, 0x18, 0x01, 0x66, 0x62, 0x6C, 0x6F, 0x63, 0x6B, 0x73, 0x80.toByte(),
            ),
            "invalid utf8" to byteArrayOf(0xA1.toByte(), 0x61, 0x61, 0x61, 0xFF.toByte()),
            "non-text key" to byteArrayOf(0xA1.toByte(), 0x01, 0x01),
        )
        for ((name, bytes) in cases) {
            val result = PageParser.parseCbor(bytes)
            assertTrue("$name must fail", result is PageDecodeResult.Failure)
            assertEquals(
                "$name reason",
                PageFailureReason.MALFORMED,
                (result as PageDecodeResult.Failure).reason,
            )
        }

        val trailing = File(fixtureRoot, "blocks/index.cbor").readBytes() + byteArrayOf(0x00)
        assertTrue(PageParser.parseCbor(trailing) is PageDecodeResult.Failure)

        val rootInt = PageParser.parseCbor(byteArrayOf(0x01))
        assertTrue(rootInt is PageDecodeResult.Failure)
        assertEquals(PageFailureReason.NOT_OBJECT, (rootInt as PageDecodeResult.Failure).reason)
    }

    @Test
    fun `image references accept a canonical cbor byte string block id`() {
        val blockId = ByteArray(32) { it.toByte() }
        val cbor = TestCbor.map(
            "v" to TestCbor.uint(1),
            "blocks" to TestCbor.array(
                TestCbor.map(
                    "type" to TestCbor.text("image"),
                    "block" to TestCbor.bytes(blockId),
                    "alt" to TestCbor.text("A ridge map"),
                ),
            ),
        )
        val parsed = PageParser.parseCbor(cbor)
        assertTrue((parsed as? PageDecodeResult.Failure)?.detail, parsed is PageDecodeResult.Success)
        val image = (parsed as PageDecodeResult.Success).document.blocks.single() as PageBlock.Image
        assertEquals("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f", image.block)
        assertEquals("A ridge map", image.alt)
    }

    @Test
    fun `schema limit constants match the v1 contract`() {
        assertEquals(64, PageLimits.MAX_BLOCKS_PER_PAGE)
        assertEquals(120, PageLimits.MAX_HEADING_CHARS)
        assertEquals(1_000, PageLimits.MAX_PARAGRAPH_CHARS)
        assertEquals(20, PageLimits.MAX_LIST_ITEMS)
        assertEquals(200, PageLimits.MAX_LIST_ITEM_CHARS)
        assertEquals(2, PageLimits.MIN_TABLE_COLUMNS)
        assertEquals(4, PageLimits.MAX_TABLE_COLUMNS)
        assertEquals(16, PageLimits.MAX_TABLE_ROWS)
        assertEquals(120, PageLimits.MAX_TABLE_CELL_CHARS)
        assertEquals(160, PageLimits.MAX_IMAGE_ALT_CHARS)
        assertEquals(80, PageLimits.MAX_LINK_TEXT_CHARS)
        assertEquals(500, PageLimits.MAX_CALLOUT_TEXT_CHARS)
        assertEquals(64 * 1024, PageLimits.MAX_PAGE_BLOCK_BYTES)
        assertEquals(135, PageLimits.MAX_ADDRESS_CHARS)
    }

    private fun PageBlock.blockTypeName(): String = when (this) {
        is PageBlock.Heading -> "heading"
        is PageBlock.Paragraph -> "paragraph"
        is PageBlock.ListBlock -> "list"
        is PageBlock.Quote -> "quote"
        is PageBlock.Code -> "code"
        is PageBlock.Table -> "table"
        is PageBlock.Image -> "image"
        is PageBlock.Link -> "link"
        PageBlock.Divider -> "divider"
        is PageBlock.Callout -> "callout"
        is PageBlock.Unknown -> "unknown"
        is PageBlock.Invalid -> "invalid"
    }
}

/** Tiny CBOR encoder for the strict-reader tests; only definite-length values. */
private object TestCbor {
    fun uint(value: Long): ByteArray {
        require(value >= 0)
        return header(0, value)
    }

    fun text(value: String): ByteArray {
        val bytes = value.toByteArray(Charsets.UTF_8)
        return header(3, bytes.size.toLong()) + bytes
    }

    fun bytes(value: ByteArray): ByteArray = header(2, value.size.toLong()) + value

    fun array(vararg items: ByteArray): ByteArray =
        header(4, items.size.toLong()) + items.fold(ByteArray(0)) { acc, item -> acc + item }

    fun map(vararg entries: Pair<String, ByteArray>): ByteArray {
        var out = header(5, entries.size.toLong())
        entries.forEach { (key, value) ->
            out += text(key)
            out += value
        }
        return out
    }

    private fun header(major: Int, value: Long): ByteArray {
        val base = major shl 5
        return when {
            value < 24 -> byteArrayOf((base or value.toInt()).toByte())
            value < 0x100 -> byteArrayOf((base or 24).toByte(), value.toByte())
            value < 0x10000 -> byteArrayOf(
                (base or 25).toByte(),
                (value ushr 8).toByte(),
                value.toByte(),
            )
            else -> byteArrayOf(
                (base or 26).toByte(),
                (value ushr 24).toByte(),
                (value ushr 16).toByte(),
                (value ushr 8).toByte(),
                value.toByte(),
            )
        }
    }
}
