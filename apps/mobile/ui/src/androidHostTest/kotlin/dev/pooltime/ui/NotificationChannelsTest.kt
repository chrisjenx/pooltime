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
    }

    @Test
    fun waiting_alerts_post_in_their_channel_and_group_under_a_summary() {
        val n = AndroidNotifier(app)
        n.waiting(WaitingAlert("s1", "fix-login", "Which database?"))
        val first = manager.activeNotifications.single()
        assertEquals("s1", first.tag)
        assertEquals(NotifyCategory.NeedsInput.channel, first.notification.channelId)
        assertEquals(NotifyCategory.NeedsInput.key, first.notification.group)

        n.waiting(WaitingAlert("s2", "docs", "Approve?"))
        val summary = manager.activeNotifications.single { it.tag == AndroidNotifier.SUMMARY_TAG }
        assertTrue(summary.notification.flags and android.app.Notification.FLAG_GROUP_SUMMARY != 0)
        assertEquals("needs_input", summary.notification.group)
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
}
