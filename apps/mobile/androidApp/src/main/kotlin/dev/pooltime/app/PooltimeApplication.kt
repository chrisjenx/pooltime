package dev.pooltime.app

import android.app.Application
import dev.pooltime.core.coreModule
import dev.pooltime.core.platformModule
import org.koin.android.ext.koin.androidContext
import org.koin.core.context.startKoin
import org.koin.dsl.module
import dev.pooltime.core.push.PushProvider

class PooltimeApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        startKoin {
            androidContext(this@PooltimeApplication)
            // FCM replaces the core module's no-push default.
            modules(platformModule(), coreModule, module { single<PushProvider> { FcmPushProvider(androidContext()) } })
        }
    }
}
