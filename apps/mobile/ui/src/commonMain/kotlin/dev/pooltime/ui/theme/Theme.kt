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
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.pooltime.core.repo.ThemeMode

/** pooltime's own palette: warm sand paper and pool-water teal, with state colours for sessions. */
private val Teal = Color(0xFF1F6F7F)
private val TealLight = Color(0xFF7CC4D1)
private val Sand = Color(0xFFF6F2EA)
private val SandDeep = Color(0xFFECE6DA)
private val Ink = Color(0xFF22201C)
private val Night = Color(0xFF17191B)
private val NightRaised = Color(0xFF212427)

private val Light = lightColorScheme(
    primary = Teal,
    onPrimary = Color.White,
    primaryContainer = Color(0xFFCDE8EC),
    onPrimaryContainer = Color(0xFF0B3740),
    secondary = Color(0xFF8A5A3C),
    onSecondary = Color.White,
    secondaryContainer = Color(0xFFF1DFD2),
    onSecondaryContainer = Color(0xFF3A2416),
    tertiary = Color(0xFF5B6B3A),
    background = Sand,
    onBackground = Ink,
    surface = Sand,
    onSurface = Ink,
    surfaceVariant = SandDeep,
    onSurfaceVariant = Color(0xFF5C574E),
    surfaceContainerLowest = Color.White,
    surfaceContainerLow = Color(0xFFFBF8F3),
    surfaceContainer = Color(0xFFF1ECE2),
    surfaceContainerHigh = Color(0xFFEAE4D8),
    surfaceContainerHighest = Color(0xFFE3DCCE),
    outline = Color(0xFFB9B0A1),
    outlineVariant = Color(0xFFDCD4C6),
    error = Color(0xFFB3261E),
)

private val Dark = darkColorScheme(
    primary = TealLight,
    onPrimary = Color(0xFF00363F),
    primaryContainer = Color(0xFF184E59),
    onPrimaryContainer = Color(0xFFCDE8EC),
    secondary = Color(0xFFE2B596),
    onSecondary = Color(0xFF442A18),
    secondaryContainer = Color(0xFF5C3F2C),
    onSecondaryContainer = Color(0xFFF1DFD2),
    tertiary = Color(0xFFBCCB98),
    background = Night,
    onBackground = Color(0xFFE8E4DC),
    surface = Night,
    onSurface = Color(0xFFE8E4DC),
    surfaceVariant = Color(0xFF2C2F33),
    onSurfaceVariant = Color(0xFFB8B2A7),
    surfaceContainerLowest = Color(0xFF111315),
    surfaceContainerLow = Color(0xFF1C1F21),
    surfaceContainer = NightRaised,
    surfaceContainerHigh = Color(0xFF2A2D31),
    surfaceContainerHighest = Color(0xFF34383C),
    outline = Color(0xFF5E625F),
    outlineVariant = Color(0xFF3B3F42),
    error = Color(0xFFF2B8B5),
)

/** Colours for session states and PR tones, tuned per theme. */
@Immutable
data class StatusColors(
    val needsInput: Color,
    val working: Color,
    val done: Color,
    val failed: Color,
    val muted: Color,
    val merged: Color,
)

private val LightStatus = StatusColors(
    needsInput = Color(0xFFC8622F),
    working = Teal,
    done = Color(0xFF3F7D4E),
    failed = Color(0xFFB3261E),
    muted = Color(0xFF8C867B),
    merged = Color(0xFF7B4FB3),
)

private val DarkStatus = StatusColors(
    needsInput = Color(0xFFF0A070),
    working = TealLight,
    done = Color(0xFF8FCB9B),
    failed = Color(0xFFF2B8B5),
    muted = Color(0xFF8E897F),
    merged = Color(0xFFC3A4F0),
)

val LocalStatusColors = staticCompositionLocalOf { LightStatus }

/** Headings in the system serif for a calm, editorial feel; body text in the system sans. */
private fun typography(): Typography {
    val base = Typography()
    val serif = FontFamily.Serif
    return base.copy(
        displaySmall = base.displaySmall.copy(fontFamily = serif, fontWeight = FontWeight.Medium),
        headlineLarge = base.headlineLarge.copy(fontFamily = serif, fontWeight = FontWeight.Medium),
        headlineMedium = base.headlineMedium.copy(fontFamily = serif, fontWeight = FontWeight.Medium),
        headlineSmall = base.headlineSmall.copy(fontFamily = serif, fontWeight = FontWeight.Medium),
        titleLarge = base.titleLarge.copy(fontFamily = serif, fontWeight = FontWeight.Medium),
        bodyLarge = base.bodyLarge.copy(fontSize = 16.sp, lineHeight = 24.sp),
        bodyMedium = base.bodyMedium.copy(fontSize = 14.5.sp, lineHeight = 21.sp),
    )
}

val Mono = TextStyle(fontFamily = FontFamily.Monospace, fontSize = 13.sp, lineHeight = 19.sp)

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
