package dev.pooltime.core.repo

import dev.pooltime.core.store.Preferences

/**
 * How wide the list pane may be beside the detail pane (a session or a chat), in dp. The list keeps
 * room for its rows, the detail (the conversation and its composer) keeps room to read, and the list
 * never takes more than [MAX_LIST_FRACTION] of the window.
 */
object PaneSplit {
    const val MIN_LIST_DP = 240f
    const val MIN_DETAIL_DP = 320f
    const val MAX_LIST_FRACTION = 0.6f

    /**
     * [want] (the list's width) within the limits for a scaffold [total] wide with a [gap] between
     * the panes. A window too narrow for both minimums splits in half.
     */
    fun clampListWidth(want: Float, total: Float, gap: Float): Float {
        val usable = (total - gap).coerceAtLeast(0f)
        val lo = MIN_LIST_DP
        val hi = minOf(usable - MIN_DETAIL_DP, total * MAX_LIST_FRACTION)
        if (hi < lo) return usable / 2
        return want.coerceIn(lo, hi)
    }

    /**
     * The posture and size bucket a width is saved under, so an unfolded foldable, a tablet, a phone
     * in landscape and a half-open (tabletop) foldable each keep their own split.
     */
    fun bucket(widthDp: Float, heightDp: Float, tabletop: Boolean): String {
        val width = when {
            widthDp < 600f -> "compact"
            widthDp < 840f -> "medium"
            widthDp < 1200f -> "expanded"
            widthDp < 1600f -> "large"
            else -> "xlarge"
        }
        val posture = when {
            tabletop -> "-tabletop"
            heightDp < 480f -> "-short"
            else -> ""
        }
        return width + posture
    }
}

/** The list pane's width the user dragged to, per [PaneSplit.bucket], kept on the device. */
class PaneWidthStore(private val prefs: Preferences) {
    private fun key(bucket: String) = "pane.list.$bucket"

    /** The saved list width in dp, or null for the default split. */
    fun get(bucket: String): Float? = prefs.get(key(bucket))?.toFloatOrNull()?.takeIf { it.isFinite() && it > 0f }

    fun set(bucket: String, listWidthDp: Float) = prefs.set(key(bucket), listWidthDp.toString())

    /** Back to the default split. */
    fun clear(bucket: String) = prefs.set(key(bucket), null)
}
