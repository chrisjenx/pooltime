package dev.pooltime.core.sessions

import dev.pooltime.core.proto.FetchApproval

/** [bytes] in words, as the fleet view says them: `812 B`, `14 KiB`, `3.2 MiB`. */
fun sizeWords(bytes: Long): String = when {
    bytes < 1L shl 10 -> "$bytes B"
    bytes < 1L shl 20 -> "${(bytes + 1023) / 1024} KiB"
    else -> {
        val tenths = (bytes * 10 + (1L shl 19)) / (1L shl 20)
        "${tenths / 10}.${tenths % 10} MiB"
    }
}

/** When file request [a] stops waiting, seen at [now] (Unix ms): `expires in 12 min`, or `expired`. */
fun approvalExpiry(a: FetchApproval, now: Long): String {
    val left = a.expiresAt - now
    return if (left <= 0) "expired" else "expires in ${(left + 59_999) / 60_000} min"
}

/** File request [a]'s headline: who asks for what from where. */
fun approvalTitle(a: FetchApproval): String {
    val what = if (a.files.size == 1) "a file" else "${a.files.size} files"
    return "${a.who.replaceFirstChar { it.uppercase() }} asks for $what from ${a.target}"
}

private val FetchApproval.who: String
    get() = sessionName?.takeIf { it.isNotBlank() }?.let { "$it on $requester" } ?: "a session on $requester"
