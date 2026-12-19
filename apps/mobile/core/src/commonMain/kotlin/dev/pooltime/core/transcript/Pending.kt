package dev.pooltime.core.transcript

/**
 * A reply sent from this device that the transcript does not show yet. Sent while Claude works,
 * Claude Code queues it and hands it over mid-turn (often minutes later); until then it shows as
 * a pending bubble at the end of the conversation. [known]: keys of the prompts it cannot be
 * (those already saying the same thing when it was sent, and those other replies took).
 * [after]: the key of the transcript's last row when it was sent, so a prompt after it is new
 * (null when the transcript showed nothing yet).
 */
data class PendingReply(
    val id: Long,
    val text: String,
    val images: Int,
    val sentAt: Long,
    val known: Set<String>,
    val after: String? = null,
)

/** Text as compared between a reply and the transcript: image tags out, whitespace collapsed. */
private fun norm(text: String): String =
    text.replace(IMAGE_TAG, " ").trim().split(WHITESPACE).filter { it.isNotEmpty() }.joinToString(" ")

/** `[Image #n]`, and the `[Image: source: <path>]` an older agent left in a queued message's text. */
private val IMAGE_TAG = Regex("""\[Image(?: #\d+|: source: [^\]]*)]""")
private val WHITESPACE = Regex("""\s+""")

/** What a reply can arrive as: a person's prompt (queued or not), or a slash command they ran. */
private fun promptText(item: Item): String? = when {
    item is Item.UserText -> item.text.takeIf { !item.pending && item.person }
    item is Item.Notice && item.kind == NoticeKind.Command -> item.text
    else -> null
}

/** The prompts of [items] that say [text]. */
private fun matching(items: List<Item>, text: String): List<Item> {
    val want = norm(text)
    return items.filter { promptText(it)?.let(::norm) == want }
}

/** A [PendingReply] for [text] sent at [now], given what the transcript shows now. */
fun pendingReply(id: Long, text: String, images: Int, now: Long, items: List<Item>): PendingReply =
    PendingReply(id, text, images, now, matching(items, text).mapTo(HashSet()) { it.key }, items.lastOrNull()?.key)

/**
 * The replies of [pending] the transcript ([items]) does not show yet, each with the prompts the
 * others took added to its [PendingReply.known] (keep the returned copies).
 *
 * A reply arrived once a prompt saying the same thing shows up. Claude Code may write it
 * differently (a masked secret, a long paste cut short, a file's path for its tag), so a new
 * prompt no reply's words claim also counts, for the oldest reply waiting: Claude Code hands
 * queued messages over in the order they were sent. A reply also stops being pending once
 * [settleMs] passed since it was sent with the session not working: Claude Code then started a
 * turn with it or dropped it.
 */
fun unseenReplies(pending: List<PendingReply>, items: List<Item>, now: Long, working: Boolean, settleMs: Long = 30_000): List<PendingReply> {
    if (pending.isEmpty()) return pending
    val taken = HashSet<String>()
    val arrived = HashSet<Long>()
    val index = items.withIndex().associate { (i, it) -> it.key to i }
    // The rows after the one last shown when it was sent (null: that row is not loaded, or there was none).
    fun newRows(p: PendingReply): List<Item>? = p.after?.let(index::get)?.let { items.subList(it + 1, items.size) }
    // Its own words first, so a reply never takes another's prompt.
    for (p in pending) {
        val row = matching(newRows(p) ?: items, p.text).firstOrNull { it.key !in p.known && it.key !in taken } ?: continue
        taken += row.key
        arrived += p.id
    }
    // Then the oldest reply still waiting takes the first new prompt nobody claimed.
    for (p in pending) {
        if (p.id in arrived) continue
        val row = newRows(p)?.firstOrNull { promptText(it) != null && it.key !in p.known && it.key !in taken } ?: continue
        taken += row.key
        arrived += p.id
    }
    return pending.filter { p ->
        val settled = !working && now - p.sentAt >= settleMs
        p.id !in arrived && !settled
    }.map { p -> if (taken.isEmpty() || p.known.containsAll(taken)) p else p.copy(known = p.known + taken) }
}

/** [pending] as the rows shown after the conversation. */
fun pendingItems(pending: List<PendingReply>): List<Item.UserText> =
    pending.map { Item.UserText("pending:${it.id}", it.text.trim(), it.images, null, pending = true) }
