package dev.pooltime.core.notify

/**
 * The kinds of notification, as the fleet server labels its pushes (`data.group`, the APNs
 * `thread-id`). Each is its own Android channel ([channel]; Needs you keeps the `waiting` channel
 * earlier builds created), so its sound and importance can be changed in the system settings, and
 * notifications stack per category.
 */
enum class NotifyCategory(val key: String, val channel: String, val label: String, val description: String) {
    NeedsInput("needs_input", "waiting", "Needs you", "A Claude Code session asks a question, waits for approval or needs something from you"),
    Reminder("reminder", "reminders", "Reminders", "A session still waits for you some minutes later"),
    Finished("finished", "finished", "Finished", "A session finished its work"),
    System("system", "system", "System", "Updates that failed, moves that got stuck, and test notifications"),
    ;

    companion object {
        /** The category of a push's `data.group`; Needs you for pushes from servers without categories. */
        fun ofKey(key: String?): NotifyCategory = entries.firstOrNull { it.key == key } ?: NeedsInput
    }
}
