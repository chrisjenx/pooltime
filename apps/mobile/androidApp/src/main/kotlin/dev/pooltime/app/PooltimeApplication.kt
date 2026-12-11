package dev.pooltime.app

import android.app.Application
import dev.pooltime.core.coreModule
import dev.pooltime.core.platformModule
import org.koin.android.ext.koin.androidContext
import org.koin.core.context.startKoin

class PooltimeApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        startKoin {
            androidContext(this@PooltimeApplication)
            modules(platformModule(), coreModule)
        }
    }
}
