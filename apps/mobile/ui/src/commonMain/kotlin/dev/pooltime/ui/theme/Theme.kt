package dev.pooltime.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.pooltime.core.repo.ThemeMode

private val Light = Palette.Light.run {
    lightColorScheme(
        primary = accent,
        onPrimary = Color.White,
        primaryContainer = Color(0xFFDCE6FA),
        onPrimaryContainer = Color(0xFF0F2D63),
        secondary = muted,
        onSecondary = Color.White,
        secondaryContainer = Palette.lavender.copy(alpha = 0.28f).compositeOver(panel),
        onSecondaryContainer = text,
        tertiary = Palette.orange,
        onTertiary = Color.White,
        background = bg,
        onBackground = text,
        surface = bg,
        onSurface = text,
        surfaceVariant = track,
        onSurfaceVariant = muted,
        surfaceContainerLowest = panel,
        surfaceContainerLow = panel,
        surfaceContainer = panel,
        surfaceContainerHigh = Color(0xFFEFF1F4),
        surfaceContainerHighest = track,
        outline = Color(0xFFAEB5BF),
        outlineVariant = line,
        error = bad,
        onError = Color.White,
        errorContainer = badBg,
        onErrorContainer = bad,
        inverseSurface = Palette.Dark.panel,
        inverseOnSurface = Palette.Dark.text,
        inversePrimary = Palette.Dark.accent,
    )
}

private val Dark = Palette.Dark.run {
    darkColorScheme(
        primary = accent,
        onPrimary = Color(0xFF0B1F45),
        primaryContainer = Color(0xFF223A66),
        onPrimaryContainer = Color(0xFFDCE6FA),
        secondary = Palette.lavender,
        onSecondary = Color(0xFF1B1F3D),
        secondaryContainer = Palette.lavender.copy(alpha = 0.18f).compositeOver(panel),
        onSecondaryContainer = text,
        tertiary = Palette.orange,
        onTertiary = Color.Black,
        background = bg,
        onBackground = text,
        surface = bg,
        onSurface = text,
        surfaceVariant = track,
        onSurfaceVariant = muted,
        surfaceContainerLowest = bg,
        surfaceContainerLow = panel,
        surfaceContainer = panel,
        surfaceContainerHigh = Color(0xFF222830),
        surfaceContainerHighest = track,
        outline = Color(0xFF4A535E),
        outlineVariant = line,
        error = bad,
        onError = Color.Black,
        errorContainer = badBg,
        onErrorContainer = bad,
        inverseSurface = Palette.Light.panel,
        inverseOnSurface = Palette.Light.text,
        inversePrimary = Palette.Light.accent,
    )
}

/** Colours for session states and PR tones, tuned per theme (the dashboard's status colours). */
@Immutable
data class StatusColors(
    val needsInput: Color,
    val working: Color,
    val done: Color,
    val failed: Color,
    val muted: Color,
    val merged: Color,
    /** The selected row (the terminal view's lavender highlight). */
    val selected: Color,
    /** Claude Code's session colours by name ([Palette.SessionColors]). */
    val sessionColors: Map<String, Color>,
)

private val LightStatus = Palette.Light.run {
    StatusColors(needsInput = warn, working = accent, done = ok, failed = bad, muted = Color(0xFF8A929D), merged = info, selected = Palette.lavender.copy(alpha = 0.28f), sessionColors = Palette.SessionColors.light)
}

private val DarkStatus = Palette.Dark.run {
    StatusColors(needsInput = warn, working = accent, done = ok, failed = bad, muted = Color(0xFF7D8793), merged = info, selected = Palette.lavender.copy(alpha = 0.16f), sessionColors = Palette.SessionColors.dark)
}

val LocalStatusColors = staticCompositionLocalOf { LightStatus }

/** The system sans with semibold headings, like the dashboard. */
private fun typography(): Typography {
    val base = Typography()
    return base.copy(
        headlineSmall = base.headlineSmall.copy(fontWeight = FontWeight.SemiBold),
        titleLarge = base.titleLarge.copy(fontWeight = FontWeight.SemiBold, fontSize = 20.sp),
        bodyLarge = base.bodyLarge.copy(fontSize = 16.sp, lineHeight = 24.sp),
        bodyMedium = base.bodyMedium.copy(fontSize = 14.5.sp, lineHeight = 21.sp),
    )
}

val Mono = TextStyle(fontFamily = FontFamily.Monospace, fontSize = 13.sp, lineHeight = 19.sp)

/**
 * The one spacing scale for paddings and gaps (multiples of 4 dp). Screens use these rather than
 * ad-hoc numbers so edges line up across screens.
 */
object Spacing {
    val xxs = 2.dp
    val xs = 4.dp
    val s = 8.dp
    val m = 12.dp
    val l = 16.dp
    val xl = 24.dp
    val xxl = 32.dp

    /** Horizontal edge of screen content. */
    val edge = l

    /** Room under a list's last row so an extended FAB (56 dp + its 16 dp margin) never covers it. */
    val fabClearance = 88.dp
}

private val AppShapes = Shapes(
    extraSmall = RoundedCornerShape(6.dp),
    small = RoundedCornerShape(10.dp),
    medium = RoundedCornerShape(14.dp),
    large = RoundedCornerShape(20.dp),
    extraLarge = RoundedCornerShape(28.dp),
)

@Composable
fun PooltimeTheme(mode: ThemeMode = ThemeMode.System, content: @Composable () -> Unit) {
    val dark = when (mode) {
        ThemeMode.System -> isSystemInDarkTheme()
        ThemeMode.Light -> false
        ThemeMode.Dark -> true
    }
    val scheme: ColorScheme = if (dark) Dark else Light
    dev.pooltime.ui.platform.SystemBarsEffect(dark)
    androidx.compose.runtime.CompositionLocalProvider(LocalStatusColors provides if (dark) DarkStatus else LightStatus) {
        MaterialTheme(colorScheme = scheme, typography = typography(), shapes = AppShapes, content = content)
    }
}
