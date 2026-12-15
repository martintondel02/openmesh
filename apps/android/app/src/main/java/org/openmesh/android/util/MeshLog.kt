package org.openmesh.android.util

import android.util.Log
import org.openmesh.android.data.model.MessageKey

/**
 * Single logging facade for field support; tag is always "OpenMesh".
 *
 * Metadata only (ADR-0017 §2.2): every line is passed through [Redaction.scrub] before it reaches
 * logcat, and the named helpers only accept sizes/ids/kinds — never bodies, attachment bytes, PSKs,
 * seeds or tokens. [sink] is replaceable so JVM tests can assert on the exact emitted lines without
 * the Android runtime.
 */
object MeshLog {
    const val TAG = "OpenMesh"

    sealed interface Level { data object Info : Level; data object Warn : Level; data object Error : Level }

    fun interface Sink {
        fun log(level: Level, message: String, throwable: Throwable?)
    }

    private val androidSink = Sink { level, message, throwable ->
        when (level) {
            Level.Info -> if (throwable != null) Log.i(TAG, message, throwable) else Log.i(TAG, message)
            Level.Warn -> if (throwable != null) Log.w(TAG, message, throwable) else Log.w(TAG, message)
            Level.Error -> if (throwable != null) Log.e(TAG, message, throwable) else Log.e(TAG, message)
        }
    }

    @Volatile
    var sink: Sink = androidSink

    fun i(message: String, throwable: Throwable? = null) = emit(Level.Info, message, throwable)
    fun w(message: String, throwable: Throwable? = null) = emit(Level.Warn, message, throwable)
    fun e(message: String, throwable: Throwable? = null) = emit(Level.Error, message, throwable)

    /** Error path: type + redacted message only; never interpolate payload/secret values here. */
    fun error(event: String, throwable: Throwable?) {
        emit(Level.Error, "$event: ${Redaction.error(throwable)}", null)
    }

    fun error(event: String, message: String?) {
        emit(Level.Error, "$event: ${Redaction.error(message)}", null)
    }

    /** Direction is `tx`/`rx`; only ids, kind and encoded sizes are recorded. */
    fun message(
        direction: String,
        key: MessageKey,
        channel: Boolean,
        kind: String,
        bodyBytes: Int,
        attachmentMime: String? = null,
    ) {
        val target = if (channel) "channel" else "direct"
        val extra = if (attachmentMime != null) " attachment=$attachmentMime" else ""
        emit(
            Level.Info,
            "$direction message id=${key.messageId} sender=${key.senderId} target=$target kind=$kind " +
                "body_bytes=$bodyBytes$extra",
            null,
        )
    }

    /** Attachment/event metadata: mime, byte count, ids. Never bytes or filenames. */
    fun attachment(direction: String, key: MessageKey, mime: String, bytes: Int, ok: Boolean) {
        emit(
            Level.Info,
            "$direction attachment id=${key.messageId} sender=${key.senderId} mime=$mime bytes=$bytes ok=$ok",
            null,
        )
    }

    private fun emit(level: Level, message: String, throwable: Throwable?) {
        // Stack traces are not forwarded verbatim: an exception message/cause can contain payload
        // or key material. The log line keeps the type and a redacted message instead.
        val detail = throwable?.let { " [${it.javaClass.simpleName}: ${Redaction.error(it)}]" }.orEmpty()
        sink.log(level, Redaction.scrub(message + detail), null)
    }
}
