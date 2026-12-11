package dev.pooltime.core

import dev.pooltime.core.store.KeychainStore
import dev.pooltime.core.store.SecureStore
import org.koin.core.module.Module
import org.koin.dsl.module

actual fun platformModule(): Module = module {
    single<SecureStore> { KeychainStore() }
}
