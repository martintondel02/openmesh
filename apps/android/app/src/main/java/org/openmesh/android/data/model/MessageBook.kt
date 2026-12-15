package org.openmesh.android.data.model

/**
 * Pure cache operations keyed by [MessageKey] (ADR-0017 §2.1).
 *
 * A message is identified strictly by `(sender, id)`. A loopback echo of an own frame carries the
 * local sender id and therefore lands on the same key; a different sender reusing the same numeric
 * id is a different message and must never be merged into or overwrite the first one.
 */
object MessageBook {

    fun upsert(thread: List<Message>, message: Message): List<Message> =
        (thread.filterNot { it.key == message.key } + message).sortedBy { it.sentAtMs }

    fun find(threads: Iterable<List<Message>>, key: MessageKey): Message? =
        threads.asSequence().flatten().firstOrNull { it.key == key }

    /** Existing row for an inbound event: strictly sender-scoped. */
    fun findForIncoming(thread: List<Message>?, incoming: Message): Message? =
        thread.orEmpty().firstOrNull { it.key == incoming.key }

    /** True when a delivery/read update for our own send applies to [message]. */
    fun isOwnSend(message: Message, id: Long, selfSender: String): Boolean =
        message.id == id && message.key == MessageKey.of(selfSender, id)
}
