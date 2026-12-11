package dev.pooltime.core

import dev.pooltime.core.store.KeystoreStore
import dev.pooltime.core.store.SecureStore
import org.koin.android.ext.koin.androidContext
import org.koin.core.module.Module
import org.koin.dsl.module

actual fun platformModule(): Module = module {
    single<SecureStore> { KeystoreStore(androidContext()) }
}
