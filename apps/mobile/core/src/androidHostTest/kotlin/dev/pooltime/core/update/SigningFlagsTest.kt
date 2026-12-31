package dev.pooltime.core.update

import kotlin.test.Test
import kotlin.test.assertEquals

class SigningFlagsTest {
    /** Without the old flag, Android 9, 10 and 13 say a signed file has no signature. */
    @Test
    fun theOldFlagIsAlwaysAskedForToo() {
        assertEquals(0x40, AndroidAppPackages.signingFlags(26))
        for (sdk in 28..37) assertEquals(0x08000040, AndroidAppPackages.signingFlags(sdk), "$sdk")
    }
}
