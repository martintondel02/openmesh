package org.openmesh.android.util

import java.util.ArrayDeque

/**
 * Central redaction policy for everything the app writes to logcat (ADR-0017 §2.2).
 *
 * Rule: log metadata only — event, direction, sizes, durations, message/node ids. Message bodies,
 * attachment bytes, channel PSKs, identity seeds and tokens are never logged. Error paths call the
 * helpers here instead of interpolating raw values.
 *
 * As defence in depth, [registerSecret] records secret values (seed/base64/PSK/token) and
 * [scrub] masks any occurrence in an outgoing log line, so a future careless `"$value"` interpolation
 * cannot leak a registered secret.
 */
object Redaction {
    private const val MASK = "<redacted>"
    private const val MAX_REGISTERED = 64

    private val lock = Any()
    /** Most recently seen secret values; bounded so a long session cannot grow it without limit. */
    private val secrets = ArrayDeque<String>()
    private val secretSet = HashSet<String>()

    /**
     * Register a secret value that must never appear in logcat. Values shorter than 8 chars are
     * ignored (too likely to occur incidentally in metadata).
     */
    fun registerSecret(value: String?) {
        val trimmed = value?.trim().orEmpty()
        if (trimmed.length >= 8) remember(trimmed)
    }

    /**
     * Register a message body/caption so that an engine error which echoes it is masked by
     * [scrub]. Bounded to the most recent bodies; bodies are only retained in memory and never
     * written anywhere.
     */
    fun registerMessageBody(value: String?) {
        val trimmed = value?.trim().orEmpty()
        if (trimmed.length >= 4) remember(trimmed)
    }

    private fun remember(value: String) {
        synchronized(lock) {
            if (!secretSet.add(value)) {
                secrets.remove(value)
                secrets.addLast(value)
                return
            }
            secrets.addLast(value)
            while (secrets.size > MAX_REGISTERED) {
                secretSet.remove(secrets.removeFirst())
            }
        }
    }

    /** Register a byte secret in the encodings it is usually logged in (base64, hex). */
    fun registerSecret(bytes: ByteArray?) {
        if (bytes == null || bytes.isEmpty()) return
        registerSecret(java.util.Base64.getEncoder().encodeToString(bytes))
        registerSecret(bytes.joinToString("") { "%02x".format(it) })
    }

    /** Mask registered secret values plus common secret-bearing query parameters. */
    fun scrub(line: String): String {
        var out = line
        val snapshot = synchronized(lock) { secrets.toList() }
        for (secret in snapshot) {
            if (out.contains(secret)) out = out.replace(secret, MASK)
        }
        // Invite URLs carry the channel key in `psk=...`; also redact token/password style params.
        out = QUERY_SECRET.replace(out) { match -> "${match.groupValues[1]}$MASK" }
        return out
    }

    /** Message body replacement: only the encoded size is metadata (never the text itself). */
    fun body(value: String?): String = if (value.isNullOrEmpty()) "0B" else "${value.toByteArray(Charsets.UTF_8).size}B"

    /** Attachment/media payload replacement. */
    fun payloadBytes(bytes: ByteArray?): String = "${bytes?.size ?: 0}B"

    /** Key material / seed / PSK / token replacement: presence + size only. */
    fun secret(value: String?): String =
        if (value.isNullOrEmpty()) "<none>" else "<secret:${value.length} chars>"

    fun secret(bytes: ByteArray?): String =
        if (bytes == null || bytes.isEmpty()) "<none>" else "<secret:${bytes.size}B>"

    /**
     * Error text is safe by default, but engine/exception messages can echo payload fragments.
     * Registered secrets are masked and long opaque tokens are shortened so a stack-trace style
     * line cannot become a body dump.
     */
    fun error(throwable: Throwable?): String {
        if (throwable == null) return "<none>"
        val raw = throwable.message ?: return throwable.javaClass.simpleName
        return error(raw)
    }

    fun error(message: String?): String {
        val safe = scrub(message.orEmpty())
        return safe.take(200)
    }
}

/** `psk=`, `token=`, `password=` and `secret=` query/JSON values, quoted or bare. */
private val QUERY_SECRET = Regex(
    "(?i)(\\b(?:psk|token|password|secret|auth)[\"']?\\s*[=:]\\s*[\"']?)([^&\\s\"',}]+)",
)
