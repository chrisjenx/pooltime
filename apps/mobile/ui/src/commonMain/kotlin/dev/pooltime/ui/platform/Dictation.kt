package dev.pooltime.ui.platform

import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.staticCompositionLocalOf
import dev.pooltime.core.repo.VoiceInput
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp

/**
 * Returns a function that starts the system speech recognizer, or null where the keyboard's own
 * dictation is the way (iOS) or no recognizer is installed. [onText] gets what was said.
 */
@Composable
expect fun rememberDictation(onText: (String) -> Unit): (() -> Unit)?

/** What was said goes in at the cursor, spaced from the words around it. */
fun TextFieldValue.withSpoken(spoken: String): TextFieldValue {
    val s = spoken.trim()
    if (s.isEmpty()) return this
    val at = selection.max
    val before = text.substring(0, selection.min)
    val after = text.substring(at)
    val lead = if (before.isNotEmpty() && !before.last().isWhitespace()) " " else ""
    val trail = if (after.isNotEmpty() && !after.first().isWhitespace()) " " else ""
    val insert = lead + s + trail
    return TextFieldValue(before + insert + after, TextRange(before.length + lead.length + s.length))
}

/**
 * What the composer's mic does (Settings): the keyboard's own voice typing (no button here; the
 * default, as only the keyboard can start Gboard's Rambler) or the built-in speech recogniser.
 */
val LocalVoiceInput = staticCompositionLocalOf { VoiceInput.Keyboard }

/** Whether this platform has a speech recogniser the app can start itself (Android), for Settings. */
@Composable
fun hasBuiltinDictation(): Boolean = rememberDictation {} != null

/** A mic button for a composer when built-in dictation is chosen and available; nothing otherwise. */
@Composable
fun DictateButton(value: TextFieldValue, onValue: (TextFieldValue) -> Unit, enabled: Boolean = true) {
    if (LocalVoiceInput.current != VoiceInput.Builtin) return
    val current by rememberUpdatedState(value)
    val dictate = rememberDictation { onValue(current.withSpoken(it)) } ?: return
    IconButton(onClick = dictate, enabled = enabled) { Icon(MicIcon, "Dictate") }
}

private val MicIcon: ImageVector by lazy {
    ImageVector.Builder("Mic", 24.dp, 24.dp, 24f, 24f).addPath(
        addPathNodes(
            "M12,14c1.66,0 3,-1.34 3,-3V5c0,-1.66 -1.34,-3 -3,-3S9,3.34 9,5v6c0,1.66 1.34,3 3,3z" +
                "M17.3,11c0,3 -2.54,5.1 -5.3,5.1S6.7,14 6.7,11H5c0,3.41 2.72,6.23 6,6.72V21h2v-3.28c3.28,-0.48 6,-3.3 6,-6.72h-1.7z",
        ),
        fill = SolidColor(Color.Black),
    ).build()
}
