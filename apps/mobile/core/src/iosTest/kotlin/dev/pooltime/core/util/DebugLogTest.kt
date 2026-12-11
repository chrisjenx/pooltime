package dev.pooltime.core.util

import kotlin.test.Test

class DebugLogTest {
    /** Regression: logging crashed the app (SIGSEGV in NSLog) when the message went through varargs. */
    @Test
    fun logsFormatSpecifiersVerbatim() {
        debugLog("snapshot received (2 sessions)")
        debugLog("user text with %@ %s %n %d %1\$@ and a trailing %")
    }
}
