package dev.pooltime.core.util

actual fun localOffsetMs(atMs: Long): Long = java.util.TimeZone.getDefault().getOffset(atMs).toLong()
