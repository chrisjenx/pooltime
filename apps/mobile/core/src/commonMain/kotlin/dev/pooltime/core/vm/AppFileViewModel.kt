package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import dev.pooltime.core.update.AppDownload
import dev.pooltime.core.update.AppDownloads

/** The screen of an APK a transcript links to: its [download], which outlives the screen. */
class AppFileViewModel(
    machine: String,
    path: String,
    session: String,
    kept: String?,
    private val downloads: AppDownloads,
) : ViewModel() {
    val download: AppDownload = downloads.show(machine, path, session, kept)

    override fun onCleared() = downloads.leave(download)
}
