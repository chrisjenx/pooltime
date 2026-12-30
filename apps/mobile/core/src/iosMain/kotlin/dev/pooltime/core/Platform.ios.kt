package dev.pooltime.core

import dev.pooltime.core.store.KeychainStore
import dev.pooltime.core.store.SecureStore
import dev.pooltime.core.store.FileCache
import dev.pooltime.core.store.IosFileCache
import org.koin.core.module.Module
import org.koin.dsl.module
import platform.UIKit.UIApplication
import platform.UIKit.UIBackgroundTaskInvalid

actual fun platformModule(): Module = module {
    single<FileCache> { IosFileCache() }
    single { dev.pooltime.core.media.MediaCache(dev.pooltime.core.media.IosMediaFiles()) }
    single<SecureStore> { KeychainStore().also { it.wipeIfFreshInstall() } }
    single<dev.pooltime.core.notify.Notifier> { dev.pooltime.core.notify.IosNotifier() }
    single<app.cash.sqldelight.db.SqlDriver> {
        app.cash.sqldelight.driver.native.NativeSqliteDriver(dev.pooltime.core.db.PooltimeDb.Schema, "pooltime.db")
    }
    single<dev.pooltime.core.repo.ExtraTime> { IosExtraTime() }
}

/** The system's background task: without one iOS stops the app as soon as it is out of sight. */
private class IosExtraTime : dev.pooltime.core.repo.ExtraTime {
    override fun ask(): () -> Unit {
        val app = UIApplication.sharedApplication
        var task = UIBackgroundTaskInvalid
        val end = {
            if (task != UIBackgroundTaskInvalid) {
                app.endBackgroundTask(task)
                task = UIBackgroundTaskInvalid
            }
        }
        // Not ending it when its time is up would have the system kill the app.
        task = app.beginBackgroundTaskWithExpirationHandler { end() }
        return end
    }
}

actual fun defaultPushProvider(): dev.pooltime.core.push.PushProvider = IosPushProvider

/**
 * iOS: the Swift shell (built with Firebase, see docs/push.md) hands Firebase's token to
 * [dev.pooltime.core.push.PushTokens]; without Firebase there is none and push stays off.
 */
object IosPushProvider : dev.pooltime.core.push.PushProvider {
    override val platform = "ios"
    override suspend fun token(config: dev.pooltime.core.push.PushConfig): String? = dev.pooltime.core.push.PushTokens.token.value
}
