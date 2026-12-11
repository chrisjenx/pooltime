package dev.pooltime.core

import dev.pooltime.core.store.KeychainStore
import dev.pooltime.core.store.SecureStore
import dev.pooltime.core.store.FileCache
import dev.pooltime.core.store.IosFileCache
import org.koin.core.module.Module
import org.koin.dsl.module

actual fun platformModule(): Module = module {
    single<FileCache> { IosFileCache() }
    single<SecureStore> { KeychainStore().also { it.wipeIfFreshInstall() } }
}
