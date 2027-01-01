package dev.pooltime.core

import dev.pooltime.core.store.KeystoreStore
import dev.pooltime.core.store.SecureStore
import dev.pooltime.core.store.FileCache
import dev.pooltime.core.store.AndroidFileCache
import org.koin.android.ext.koin.androidContext
import org.koin.core.module.Module
import org.koin.dsl.module

/** The largest row read at once: a draft keeps its photos in one, and Android reads 2 MB unless told (told from Android 9 on). */
private const val ROW_BYTES = 64L * 1024 * 1024

fun appDatabase(context: android.content.Context): app.cash.sqldelight.db.SqlDriver =
    app.cash.sqldelight.driver.android.AndroidSqliteDriver(dev.pooltime.core.db.PooltimeDb.Schema, context, "pooltime.db", windowSizeBytes = ROW_BYTES)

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
        appDatabase(androidContext())
    }
}

actual fun defaultPushProvider(): dev.pooltime.core.push.PushProvider = dev.pooltime.core.push.NoPush
