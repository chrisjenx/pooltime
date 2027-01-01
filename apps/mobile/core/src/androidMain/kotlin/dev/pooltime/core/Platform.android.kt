package dev.pooltime.core

import dev.pooltime.core.store.KeystoreStore
import dev.pooltime.core.store.SecureStore
import dev.pooltime.core.store.FileCache
import dev.pooltime.core.store.AndroidFileCache
import org.koin.android.ext.koin.androidContext
import org.koin.core.module.Module
import org.koin.dsl.module

actual fun platformModule(): Module = module {
    single<FileCache> { AndroidFileCache(androidContext()) }
    single { dev.pooltime.core.media.MediaCache(dev.pooltime.core.media.AndroidMediaFiles(androidContext()), io = kotlinx.coroutines.Dispatchers.IO) }
    single {
        dev.pooltime.core.update.AppUpdate(
            get(), get(), dev.pooltime.core.update.AndroidAppPackages(androidContext(), dev.pooltime.core.update.AndroidAppPackages.OWN),
            get<dev.pooltime.core.repo.SessionsRepository>().state,
            kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.SupervisorJob() + kotlinx.coroutines.Dispatchers.Main),
        )
    }
    single<dev.pooltime.core.update.AppPackages> { dev.pooltime.core.update.AndroidAppPackages(androidContext()) }
    single<SecureStore> { KeystoreStore(androidContext()) }
    single<dev.pooltime.core.notify.Notifier> { dev.pooltime.core.notify.AndroidNotifier(androidContext()) }
    single<app.cash.sqldelight.db.SqlDriver> {
        app.cash.sqldelight.driver.android.AndroidSqliteDriver(dev.pooltime.core.db.PooltimeDb.Schema, androidContext(), "pooltime.db")
    }
}

actual fun defaultPushProvider(): dev.pooltime.core.push.PushProvider = dev.pooltime.core.push.NoPush
