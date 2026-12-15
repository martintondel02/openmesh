package org.openmesh.android.data.model

import java.security.MessageDigest

/**
 * Sender-scoped message identity (ADR-0017 §2.1).
 *
 * Message ids are chosen by the sender and are only meaningful together with the sender's node id.
 * A second sender that reuses an id must never overwrite the first sender's cached message row,
 * in-memory entry or attachment file. Every cache/lookup/persistence key in the app is therefore
 * the pair `(sender_node_id, msg_id)`.
 */
data class MessageKey(val senderId: String, val messageId: Long) {

    /** Stable 16-hex-char token used in on-disk attachment names (never the raw sender string). */
    val senderToken: String get() = senderToken(senderId)

    /** File name of this message's attachment inside `files/attachments`. */
    val attachmentId: String get() = attachmentId(senderId, messageId)

    companion object {
        const val UNKNOWN_SENDER = "unknown"

        /** Sender ids are lower-case hex node ids; normalise so lookups are case-insensitive. */
        fun normalizeSender(senderId: String?): String {
            val trimmed = senderId?.trim().orEmpty()
            return if (trimmed.isEmpty()) UNKNOWN_SENDER else trimmed.lowercase()
        }

        fun of(senderId: String?, messageId: Long): MessageKey =
            MessageKey(normalizeSender(senderId), messageId)

        fun of(message: Message): MessageKey = of(message.fromId, message.id)

        /**
         * Deterministic, filesystem-safe sender token. A hash keeps arbitrary/legacy sender values
         * (e.g. `self`, demo ids) from producing unsafe or colliding path segments.
         */
        fun senderToken(senderId: String?): String {
            val normalized = normalizeSender(senderId)
            val digest = MessageDigest.getInstance("SHA-256")
                .digest(normalized.toByteArray(Charsets.UTF_8))
            return buildString(16) {
                for (i in 0 until 8) append("%02x".format(digest[i]))
            }
        }

        fun attachmentId(senderId: String?, messageId: Long): String =
            "att_${senderToken(senderId)}_$messageId"

        /** Pre-ADR-0017 attachment name (`att_<id>`); still readable for legacy rows. */
        fun legacyAttachmentId(messageId: Long): String = "att_$messageId"
    }
}

/** Sender-scoped key of this message (the sender is [Message.fromId]). */
val Message.key: MessageKey get() = MessageKey.of(fromId, id)
