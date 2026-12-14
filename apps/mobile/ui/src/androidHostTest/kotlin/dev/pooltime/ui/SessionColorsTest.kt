package dev.pooltime.ui

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.luminance
import dev.pooltime.ui.theme.Palette
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The session colours stay visible: at least 3:1 (WCAG's minimum for graphics) in both themes. */
class SessionColorsTest {
    private fun contrast(a: Color, b: Color): Float {
        val la = a.luminance()
        val lb = b.luminance()
        return (maxOf(la, lb) + 0.05f) / (minOf(la, lb) + 0.05f)
    }

    private fun check(colors: Map<String, Color>, bg: Color, selected: Color) {
        for ((name, c) in colors) {
            assertTrue("$name on the background: ${contrast(c, bg)}", contrast(c, bg) >= 3f)
            assertTrue("$name on a selected row: ${contrast(c, selected)}", contrast(c, selected) >= 3f)
        }
    }

    @Test
    fun everyClaudeCodeColourIsThere() {
        val names = setOf("red", "orange", "yellow", "green", "cyan", "blue", "purple", "pink")
        assertEquals(names, Palette.SessionColors.light.keys)
        assertEquals(names, Palette.SessionColors.dark.keys)
    }

    @Test
    fun lightThemeContrast() =
        check(Palette.SessionColors.light, Palette.Light.bg, Palette.lavender.copy(alpha = 0.28f).compositeOver(Palette.Light.bg))

    @Test
    fun darkThemeContrast() =
        check(Palette.SessionColors.dark, Palette.Dark.bg, Palette.lavender.copy(alpha = 0.16f).compositeOver(Palette.Dark.bg))
}
