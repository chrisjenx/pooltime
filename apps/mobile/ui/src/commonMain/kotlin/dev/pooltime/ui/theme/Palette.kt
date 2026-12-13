package dev.pooltime.ui.theme

import androidx.compose.ui.graphics.Color

/**
 * pooltime's palette, shared with the dashboard and the terminal view (D55): every colour the app
 * uses comes from here. Names follow the dashboard's CSS variables in `web/style.css`; the state
 * colours are the same roles as the terminal view's GREEN / AMBER / RED / PURPLE
 * (`src/fleet/view/ui.rs`), and LAVENDER is its selection colour.
 */
internal object Palette {
    object Light {
        val bg = Color(0xFFF6F7F9) // --bg
        val panel = Color(0xFFFFFFFF) // --panel
        val text = Color(0xFF1B1F24) // --text
        val muted = Color(0xFF5D6673) // --muted
        val line = Color(0xFFDDE1E6) // --line
        val track = Color(0xFFE7EAEE) // --track
        val accent = Color(0xFF2F6FDE) // --accent
        val ok = Color(0xFF1F8A4C) // --ok
        val okBg = Color(0xFFE3F4EA) // --ok-bg
        val warn = Color(0xFF9A6200) // --warn
        val warnBg = Color(0xFFFDF1D8) // --warn-bg
        val bad = Color(0xFFB42318) // --bad
        val badBg = Color(0xFFFDE7E5) // --bad-bg
        val info = Color(0xFF5B3CC4) // --info
        val infoBg = Color(0xFFECE7FB) // --info-bg
    }

    object Dark {
        val bg = Color(0xFF111418)
        val panel = Color(0xFF1A1F25)
        val text = Color(0xFFE6E9ED)
        val muted = Color(0xFF98A2AE)
        val line = Color(0xFF2C333C)
        val track = Color(0xFF2A3038)
        val accent = Color(0xFF6C9CF0)
        val ok = Color(0xFF4CC283)
        val okBg = Color(0xFF173325)
        val warn = Color(0xFFE5B04A)
        val warnBg = Color(0xFF3A2D12)
        val bad = Color(0xFFF2766B)
        val badBg = Color(0xFF3D1C1A)
        val info = Color(0xFFA993F2)
        val infoBg = Color(0xFF2A2340)
    }

    /** The terminal view's selection colour (`LAVENDER`). */
    val lavender = Color(0xFFB1B9F9)

    /** The terminal view's logo colour (`ORANGE`), used sparingly as a tertiary accent. */
    val orange = Color(0xFFD77757)

    /**
     * Claude Code's session colours (`/color`), by name, as the list's colour bar and the session's
     * header show them. The same hues as Claude Code's, darkened for the light theme and lightened
     * for the dark one so each keeps at least 3:1 against the background and a selected row (WCAG's
     * minimum for a graphic you need to see), and they stay apart from one another.
     */
    object SessionColors {
        val light = mapOf(
            "red" to Color(0xFFDC2626),
            "orange" to Color(0xFFD9520B),
            "yellow" to Color(0xFFA16207),
            "green" to Color(0xFF15803D),
            "cyan" to Color(0xFF0E7490),
            "blue" to Color(0xFF3D7CC0),
            "purple" to Color(0xFF9333EA),
            "pink" to Color(0xFFBE4F7C),
        )
        val dark = mapOf(
            "red" to Color(0xFFF05454),
            "orange" to Color(0xFFF97316),
            "yellow" to Color(0xFFEAB308),
            "green" to Color(0xFF22C55E),
            "cyan" to Color(0xFF22B8D6),
            "blue" to Color(0xFF7AAEE0),
            "purple" to Color(0xFFB07AF5),
            "pink" to Color(0xFFE07AA0),
        )
    }
}
