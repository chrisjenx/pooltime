package dev.pooltime.core.transcript

/**
 * Paging back through a conversation (oldest row at the top). Asking is driven by where the reader
 * is, as a state, not by a scroll event: whenever the first visible row is within [PREFETCH_ROWS]
 * of the oldest row loaded, and nothing is loading, nothing failed and there is more, an older page
 * is wanted. The list looks again each time a page request ends ([dev.pooltime.core.vm.TranscriptUi.olderLoads]),
 * so a reader resting at the top keeps getting pages until they are no longer near it or the start
 * is reached, and never needs to scroll away and back.
 */
const val PREFETCH_ROWS = 8

fun wantsOlder(firstVisibleRow: Int, canLoadOlder: Boolean, loading: Boolean, failed: Boolean, prefetch: Int = PREFETCH_ROWS): Boolean =
    canLoadOlder && !loading && !failed && firstVisibleRow < prefetch

/** What the list watches to decide: [wanted], and which page request ended last (a new chance to ask). */
data class OlderCheck(val wanted: Boolean, val pagesEnded: Int)
