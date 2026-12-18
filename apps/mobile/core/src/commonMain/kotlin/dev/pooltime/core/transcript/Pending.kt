package dev.pooltime.core.transcript

/**
 * A reply sent from this device that the transcript does not show yet. Sent while Claude works,
 * Claude Code queues it and hands it over mid-turn (often minutes later); until then it shows as
 * a pending bubble at the end of the conversation. [known]: keys of the rows already saying the
 * same thing when it was sent, so only a new one counts as its arrival.
 */
data class PendingReply(val id: Long, val text: String, val images: Int, val sentAt: Long, val known: Set<String>)

/** Text as compared between a reply and the transcript: image tags out, whitespace collapsed. */
private fun norm(text: String): String =
    text.replace(IMAGE_TAG, " ").trim().split(WHITESPACE).filter { it.isNotEmpty() }.joinToString(" ")

/** `[Image #n]`, and the `[Image: source: <path>]` an older agent left in a queued message's text. */
private val IMAGE_TAG = Regex("""\[Image(?: #\d+|: source: [^\]]*)]""")
private val WHITESPACE = Regex("""\s+""")

/** The user rows of [items] that say [text]. */
private fun matching(items: List<Item>, text: String): List<Item.UserText> {
    val want = norm(text)
    return items.filterIsInstance<Item.UserText>().filter { !it.pending && norm(it.text) == want }
}

/** A [PendingReply] for [text] sent at [now], given what the transcript shows now. */
fun pendingReply(id: Long, text: String, images: Int, now: Long, items: List<Item>): PendingReply =
    PendingReply(id, text, images, now, matching(items, text).mapTo(HashSet()) { it.key })

/**
 * The replies of [pending] the transcript ([items]) does not show yet: none has arrived as a user
 * row (queued or not). A reply also stops being pending once [settleMs] passed since it was sent
 * with the session not working: Claude Code then started a turn with it or dropped it, and a
 * transcript that wrote it differently must not leave a bubble behind forever.
 */
fun unseenReplies(pending: List<PendingReply>, items: List<Item>, now: Long, working: Boolean, settleMs: Long = 30_000): List<PendingReply> =
    pending.filter { p ->
        val arrived = matching(items, p.text).any { it.key !in p.known }
        val settled = !working && now - p.sentAt >= settleMs
        !arrived && !settled
    }

/** [pending] as the rows shown after the conversation. */
fun pendingItems(pending: List<PendingReply>): List<Item.UserText> =
    pending.map { Item.UserText("pending:${it.id}", it.text.trim(), it.images, null, pending = true) }
