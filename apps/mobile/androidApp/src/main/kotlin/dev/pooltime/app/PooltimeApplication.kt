package dev.pooltime.app

import android.app.Application
import dev.pooltime.core.coreModule
import dev.pooltime.core.platformModule
import org.koin.android.ext.koin.androidContext
import org.koin.core.context.startKoin
import org.koin.dsl.module
import dev.pooltime.core.push.PushProvider
import dev.pooltime.core.notify.AppForeground
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner

class PooltimeApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        startKoin {
            androidContext(this@PooltimeApplication)
            // FCM replaces the core module's no-push default.
            modules(platformModule(), coreModule, module { single<PushProvider> { FcmPushProvider(androidContext()) } })
        }
        kotlin.concurrent.thread(isDaemon = true) { dev.pooltime.core.update.AndroidAppPackages.clearOld(this) }
        // Foreground: any of the app's activities started (split screen included). The process
        // lifecycle waits a moment before "stopped", so turning the phone or switching activities
        // does not count as leaving.
        ProcessLifecycleOwner.get().lifecycle.addObserver(
            object : DefaultLifecycleObserver {
                override fun onStart(owner: LifecycleOwner) = AppForeground.set(true)

                override fun onStop(owner: LifecycleOwner) = AppForeground.set(false)
            },
        )
    }
}
