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
}
