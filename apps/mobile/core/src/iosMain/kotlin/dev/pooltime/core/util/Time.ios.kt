package dev.pooltime.core.util

// Wildcard: `localTimeZone` and `dateWithTimeIntervalSince1970` come from Foundation categories
// (extensions on the companions), `secondsFromGMTForDate` is a member.
import platform.Foundation.*

actual fun localOffsetMs(atMs: Long): Long =
    NSTimeZone.localTimeZone.secondsFromGMTForDate(NSDate.dateWithTimeIntervalSince1970(atMs / 1000.0)).toLong() * 1000L
