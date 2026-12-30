package dev.pooltime.ui

import android.Manifest
import android.app.Application
import android.app.NotificationManager
import org.robolectric.RuntimeEnvironment
import dev.pooltime.core.notify.AndroidNotifier
import dev.pooltime.core.notify.NotifyCategory
import dev.pooltime.core.notify.WaitingAlert
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

/** The app's notification channels (one per category) and how its own notifications group. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class NotificationChannelsTest {
    private val app: Application = RuntimeEnvironment.getApplication()
    private val manager = app.getSystemService(NotificationManager::class.java)

    @Before
    fun allow() {
        shadowOf(app).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
    }

    @Test
    fun creates_four_channels_keeping_waiting() {
        AndroidNotifier(app)
        val channels = manager.notificationChannels.associateBy { it.id }
        assertEquals(setOf("waiting", "reminders", "finished", "system"), channels.keys)
        assertEquals(NotificationManager.IMPORTANCE_HIGH, channels.getValue("waiting").importance)
        assertEquals("Needs you", channels.getValue("waiting").name)
        assertEquals(NotificationManager.IMPORTANCE_HIGH, channels.getValue("reminders").importance)
        assertEquals(NotificationManager.IMPORTANCE_LOW, channels.getValue("finished").importance)
        assertEquals(NotificationManager.IMPORTANCE_DEFAULT, channels.getValue("system").importance)
        assertEquals("A Claude Code session asks a question, waits for approval or needs something from you", channels.getValue("waiting").description)
    }

    @Test
    fun waiting_alerts_post_in_their_channel_and_group_under_a_summary() {
        val n = AndroidNotifier(app)
        n.waiting(WaitingAlert("s1", "fix-login", "Which database?"))
        val first = manager.activeNotifications.single()
        assertEquals("s1", first.tag)
        assertEquals(NotifyCategory.NeedsInput.channel, first.notification.channelId)
        assertEquals("pooltime", first.notification.group)

        n.waiting(WaitingAlert("s2", "docs", "Approve?"))
        val summary = manager.activeNotifications.single { it.tag == AndroidNotifier.SUMMARY_TAG }
        assertTrue(summary.notification.flags and android.app.Notification.FLAG_GROUP_SUMMARY != 0)
        assertEquals("pooltime", summary.notification.group)
        assertEquals("2 sessions need you", summary.notification.extras.getString("android.title"))

        // One answered: no summary over a single notification. The rest cleared: nothing left.
        n.clear("s1")
        assertEquals(listOf("s2"), manager.activeNotifications.map { it.tag })
        n.clearAllBut(emptySet())
        assertTrue(manager.activeNotifications.isEmpty())
    }

    @Test
    fun the_summary_never_alerts_only_its_children_do() {
        val n = AndroidNotifier(app)
        n.waiting(WaitingAlert("s1", "fix-login", "Which database?"))
        n.waiting(WaitingAlert("s2", "docs", "Approve?"))
        n.waiting(WaitingAlert("s3", "infra", "Deploy?"))
        val (summaries, children) = manager.activeNotifications.partition { it.tag == AndroidNotifier.SUMMARY_TAG }
        val summary = summaries.single().notification
        // Re-posted on each change (and on every clear) in a high-importance channel: silent.
        assertEquals(android.app.Notification.GROUP_ALERT_CHILDREN, summary.groupAlertBehavior)
        assertTrue(summary.flags and android.app.Notification.FLAG_ONLY_ALERT_ONCE != 0)
        // Each new question alerts once, by itself; the summary posted with it does not.
        assertEquals(3, children.size)
        for (c in children) assertEquals(android.app.Notification.GROUP_ALERT_CHILDREN, c.notification.groupAlertBehavior)

        // Clearing one re-posts the summary over the other two: still silent.
        n.clear("s1")
        val again = manager.activeNotifications.single { it.tag == AndroidNotifier.SUMMARY_TAG }.notification
        assertEquals("2 sessions need you", again.extras.getString("android.title"))
        assertEquals(android.app.Notification.GROUP_ALERT_CHILDREN, again.groupAlertBehavior)
        assertTrue(again.flags and android.app.Notification.FLAG_ONLY_ALERT_ONCE != 0)
    }

    private fun push(session: String, event: String, title: String, vararg extra: Pair<String, String>): Map<String, String> {
        val category = when (event) {
            "reminder" -> "reminder"
            "finished" -> "finished"
            else -> "needs_input"
        }
        val channel = NotifyCategory.ofKey(category).channel
        return mapOf(
            "event" to event,
            "session" to session,
            "url" to "pooltime://session/$session",
            "title" to title,
            "body" to "Needs your input",
            "category" to category,
            "channel" to channel,
            "group" to "pooltime",
            "silent" to "false",
        ) + extra
    }

    @Test
    fun remote_data_draws_one_per_session_and_clears() {
        val n = AndroidNotifier(app)
        n.remote(push("s1", "needs_input", "fix-login", "profile" to "Work", "group" to "Work"))
        n.remote(push("s2", "needs_input", "docs", "profile" to "Work", "group" to "Work"))
        // A later push for s1 replaces its entry, whatever its kind.
        n.remote(push("s1", "finished", "fix-login", "profile" to "Work", "group" to "Work", "silent" to "true"))
        val children = manager.activeNotifications.filter { it.tag != AndroidNotifier.SUMMARY_TAG }
        assertEquals(listOf("s1", "s2"), children.map { it.tag }.sorted())
        val s1 = children.single { it.tag == "s1" }.notification
        assertEquals("finished", s1.channelId)
        assertEquals("Work", s1.group)
        assertEquals("Work", s1.extras.getString("android.subText"))
        // The server words its pushes for a locked phone; the app's own notifications hide there.
        assertEquals(android.app.Notification.VISIBILITY_PUBLIC, s1.visibility)
        n.waiting(WaitingAlert("s3", "infra", "Deploy?"))
        val own = manager.activeNotifications.single { it.tag == "s3" }.notification
        assertEquals(android.app.Notification.VISIBILITY_PRIVATE, own.visibility)
        assertEquals("A session needs you", own.publicVersion.extras.getString("android.title"))
        n.clear("s3")
        // Silent: it never alerts by itself.
        assertEquals(android.app.Notification.GROUP_ALERT_SUMMARY, s1.groupAlertBehavior)
        val s2 = children.single { it.tag == "s2" }.notification
        assertEquals(android.app.Notification.GROUP_ALERT_CHILDREN, s2.groupAlertBehavior)
        val summary = manager.activeNotifications.single { it.tag == AndroidNotifier.SUMMARY_TAG }.notification
        assertEquals("Work", summary.group)
        assertEquals("2 updates", summary.extras.getString("android.title"))

        // Every finished one cleared (the owner is at a view): s1 goes, the summary with it.
        n.remote(mapOf("event" to "clear", "scope" to "finished"))
        assertEquals(listOf("s2"), manager.activeNotifications.map { it.tag })
        // s2 answered: gone.
        n.remote(mapOf("event" to "clear", "session" to "s2"))
        assertTrue(manager.activeNotifications.isEmpty())
    }

    @Test
    fun a_failed_update_shows_all_of_what_to_do() {
        val body = "Still on 1.70.0. 2 other machines wait. Run pooltime fleet update to try again, or the next release tries by itself."
        AndroidNotifier(app).remote(
            mapOf("event" to "update_failed", "title" to "mini-2: update to 1.71.0 failed", "body" to body, "category" to "system", "channel" to "system"),
        )
        val shown = manager.activeNotifications.single()
        assertEquals("update_failed", shown.tag)
        assertEquals("system", shown.notification.channelId)
        assertEquals(body, shown.notification.extras.getCharSequence("android.bigText").toString())
        assertEquals(null, org.robolectric.Shadows.shadowOf(shown.notification.contentIntent).savedIntent.dataString)
    }

    @Test
    fun a_push_shows_the_session_and_all_of_what_it_needs() {
        val ask = "The import is at half and slow. Do I stop it and start over with the new index, or let it run on until tomorrow? +2 more"
        AndroidNotifier(app).remote(push("s1", "needs_input", "fix-login", "body" to ask))
        val shown = manager.activeNotifications.single().notification
        assertEquals("fix-login", shown.extras.getString("android.title"))
        assertEquals(ask, shown.extras.getString("android.text"))
        assertEquals(ask, shown.extras.getCharSequence("android.bigText").toString())
    }

    @Test
    fun a_stack_of_pushes_shows_on_a_locked_phone_unless_one_in_it_hides() {
        val n = AndroidNotifier(app)
        fun summary() = manager.activeNotifications.single { it.tag == AndroidNotifier.SUMMARY_TAG }.notification
        n.remote(push("s1", "needs_input", "fix-login"))
        n.remote(push("s2", "needs_input", "docs"))
        assertEquals(android.app.Notification.VISIBILITY_PUBLIC, summary().visibility)
        n.waiting(WaitingAlert("s3", "infra", "Deploy?"))
        assertEquals(android.app.Notification.VISIBILITY_PRIVATE, summary().visibility)
    }

    @Test
    fun an_agents_news_shows_its_text_under_needs_you_and_opens_its_session() {
        val n = AndroidNotifier(app)
        n.remote(push("s1", "news", "device tests", "body" to "All 40 tests passed"))
        val shown = manager.activeNotifications.single()
        assertEquals("s1", shown.tag)
        assertEquals(NotifyCategory.NeedsInput.channel, shown.notification.channelId)
        assertEquals("device tests", shown.notification.extras.getString("android.title"))
        assertEquals("All 40 tests passed", shown.notification.extras.getString("android.text"))
        val opens = org.robolectric.Shadows.shadowOf(shown.notification.contentIntent).savedIntent
        assertEquals("pooltime://session/s1", opens.dataString)
    }

    @Test
    fun local_and_remote_share_one_entry_per_session_and_one_group() {
        val n = AndroidNotifier(app)
        n.waiting(WaitingAlert("s1", "fix-login", "Which database?"))
        n.remote(push("s1", "reminder", "fix-login"))
        n.remote(push("s2", "needs_input", "docs"))
        val children = manager.activeNotifications.filter { it.tag != AndroidNotifier.SUMMARY_TAG }
        assertEquals(2, children.size)
        assertEquals("reminders", children.single { it.tag == "s1" }.notification.channelId)
        val summary = manager.activeNotifications.single { it.tag == AndroidNotifier.SUMMARY_TAG }.notification
        assertEquals("2 sessions need you", summary.extras.getString("android.title"))
    }
}
