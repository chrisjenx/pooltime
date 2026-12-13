package dev.pooltime.core.transcript

/** A transcript row: one item, or a run of back-to-back tool calls collapsed into one (D54). */
sealed interface Row {
    val key: String

    data class One(val item: Item) : Row {
        override val key: String get() = item.key
    }

    /**
     * Tool calls with no text between them ([members] also holds any thinking between two calls).
     * Keyed by its first call, so calls streaming into it keep its identity (and an open group open).
     */
    data class Group(override val key: String, val members: List<Item>, val calls: List<ToolCall>) : Row {
        /** The call still running, shown in the collapsed row. */
        val running: ToolCall? get() = calls.lastOrNull { it.active }
    }
}

/** Calls that are always shown on their own: subagents, questions, plans and todo lists. */
private val ALONE = setOf(ToolKind.Agent, ToolKind.AskUserQuestion, ToolKind.ExitPlanMode, ToolKind.TodoWrite)

private fun Item.groupable(): Boolean = this is Item.Tool && call.kind !in ALONE

/** [items] as rows, with every run of at least [min] groupable tool calls collapsed into a [Row.Group]. */
fun groupTools(items: List<Item>, min: Int = 2): List<Row> {
    val out = ArrayList<Row>(items.size)
    var i = 0
    while (i < items.size) {
        if (!items[i].groupable()) {
            out += Row.One(items[i])
            i++
            continue
        }
        // A run: groupable calls, with thinking allowed only between two of them.
        var end = i + 1
        var j = i + 1
        while (j < items.size) {
            val it = items[j]
            if (it.groupable()) {
                end = j + 1
            } else if (it !is Item.Thinking && !(it is Item.Notice && it.kind == NoticeKind.Reminder)) {
                break
            }
            j++
        }
        val run = items.subList(i, end)
        val calls = run.filterIsInstance<Item.Tool>().map { it.call }
        if (calls.size >= min) out += Row.Group("g:" + run.first().key, run.toList(), calls)
        else run.forEach { out += Row.One(it) }
        i = end
    }
    return out
}

/** "6 tool calls · Bash ×3, Read ×2, Edit": most used first, then in order of first use. */
fun groupSummary(calls: List<ToolCall>): String {
    val counts = LinkedHashMap<String, Int>()
    for (c in calls) counts[c.shortName] = (counts[c.shortName] ?: 0) + 1
    val names = counts.entries.sortedByDescending { it.value }.joinToString(", ") { (n, k) -> if (k > 1) "$n ×$k" else n }
    return "${calls.size} tool calls · $names"
}
