package org.openmesh.android.util

import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.openmesh.android.data.model.MessageKey
import java.util.Base64

/**
 * ADR-0017 §2.2: logcat is metadata only. These tests assert that representative send/receive/
 * attachment/error paths never contain a message body, PSK/base64 key material, seed or token.
 */
class RedactionTest {

    private val logLines = mutableListOf<Pair<MeshLog.Level, String>>()

    private val recordingSink = MeshLog.Sink { level, message, _ -> logLines += level to message }

    @After
    fun restoreSink() {
        MeshLog.sink = MeshLog.Sink { _, _, _ -> }
    }

    private fun installSink() {
        logLines.clear()
        MeshLog.sink = recordingSink
    }

    @Test
    fun `registered secrets are masked wherever they appear`() {
        installSink()
        val seed = ByteArray(32) { it.toByte() }
        val psk = Base64.getUrlEncoder().withoutPadding().encodeToString(ByteArray(32) { (it + 1).toByte() })
        val token = "bridge-token-0123456789abcdef"
        Redaction.registerSecret(seed)
        Redaction.registerSecret(psk)
        Redaction.registerSecret(token)

        val seedHex = seed.joinToString("") { "%02x".format(it) }
        MeshLog.e("unexpected diagnostic seed_hex=$seedHex psk=$psk token=$token")
        val line = logLines.single().second
        assertFalse(line.contains(seed.joinToString("") { "%02x".format(it) }))
        assertFalse(line.contains(Base64.getEncoder().encodeToString(seed)))
        assertFalse(line.contains(psk))
        assertFalse(line.contains(token))
        assertTrue(line.contains("<redacted>"))
    }

    @Test
    fun `invite URLs never log their psk parameter`() {
        val url = "openmesh://channel?name=Field&id=aabbccddeeff0011&psk=super-secret-psk-value"
        val scrubbed = Redaction.scrub("channel invite $url")
        assertFalse(scrubbed.contains("super-secret-psk-value"))
        assertTrue(scrubbed.contains("psk=<redacted>"))
        // The rest of the metadata remains useful for support.
        assertTrue(scrubbed.contains("Field"))
        assertTrue(scrubbed.contains("aabbccddeeff0011"))
    }

    @Test
    fun `body and payload helpers return sizes only`() {
        val body = "meet me at the north gate at 21:00"
        assertEquals("${body.toByteArray().size}B", Redaction.body(body))
        assertEquals("0B", Redaction.body(null))
        assertEquals("4B", Redaction.payloadBytes(byteArrayOf(1, 2, 3, 4)))
        assertFalse(Redaction.body(body).contains("north"))
        assertFalse(Redaction.payloadBytes(byteArrayOf(1, 2, 3, 4)).contains("1"))
    }

    @Test
    fun `representative message and attachment logs contain ids and sizes only`() {
        installSink()
        val sender = "aaaaaaaaaaaaaaaa"
        val body = "the drop is behind the blue container"
        // A received body is registered so an error that echoes it is masked too.
        Redaction.registerMessageBody(body)
        val key = MessageKey.of(sender, 42)

        MeshLog.message("tx", key, channel = false, kind = "TEXT", bodyBytes = body.toByteArray().size)
        MeshLog.message("rx", key, channel = true, kind = "TEXT", bodyBytes = body.toByteArray().size)
        MeshLog.attachment("tx", key, mime = "image/webp", bytes = 6_018, ok = true)
        MeshLog.attachment("rx", key, mime = "audio/c2-1300", bytes = 308, ok = false)
        MeshLog.error("engine error", "decrypt failed for payload $body")

        assertEquals(5, logLines.size)
        val all = logLines.joinToString("\n") { it.second }
        assertFalse(all.contains(body))
        assertFalse(all.contains("blue container"))
        assertTrue(all.contains("body_bytes=${body.toByteArray().size}"))
        assertTrue(all.contains("id=42"))
        assertTrue(all.contains("sender=$sender"))
        assertTrue(all.contains("bytes=6018"))
        assertTrue(all.contains("mime=image/webp"))
    }

    @Test
    fun `error helper redacts secrets and truncates huge messages`() {
        Redaction.registerSecret("psk-abcdefgh12345678")
        val text = Redaction.error("handshake rejected psk=psk-abcdefgh12345678 " + "x".repeat(5_000))
        assertFalse(text.contains("psk-abcdefgh12345678"))
        assertTrue(text.length <= 200)
    }

    @Test
    fun `scrub leaves ordinary metadata untouched`() {
        val line = "rx message id=99 sender=aabbccddeeff0011 kind=TEXT body_bytes=12"
        assertEquals(line, Redaction.scrub(line))
        assertEquals("tx frame size=240", Redaction.scrub("tx frame size=240"))
    }
}
