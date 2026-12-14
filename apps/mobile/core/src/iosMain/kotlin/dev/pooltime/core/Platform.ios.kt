package dev.pooltime.core

import dev.pooltime.core.store.KeychainStore
import dev.pooltime.core.store.SecureStore
import dev.pooltime.core.store.FileCache
import dev.pooltime.core.store.IosFileCache
import org.koin.core.module.Module
import org.koin.dsl.module

actual fun platformModule(): Module = module {
    single<FileCache> { IosFileCache() }
    single { dev.pooltime.core.media.MediaCache(dev.pooltime.core.media.IosMediaFiles()) }
    single<SecureStore> { KeychainStore().also { it.wipeIfFreshInstall() } }
    single<dev.pooltime.core.notify.Notifier> { dev.pooltime.core.notify.IosNotifier() }
    single<app.cash.sqldelight.db.SqlDriver> {
        app.cash.sqldelight.driver.native.NativeSqliteDriver(dev.pooltime.core.db.PooltimeDb.Schema, "pooltime.db")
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
