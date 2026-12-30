package dev.pooltime.ui.components

import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned

/**
 * Where on screen a permission prompt says what it asks, and what floats over the screen (a banner, a
 * snackbar), both in the window. What is under such a thing was not seen, and nothing is allowed while
 * it covers the prompt. What takes every touch until it is gone (a sheet, a menu) needs no place here.
 */
class PromptGuard {
    private val prompts = mutableStateMapOf<Any, Rect>()
    private val floating = mutableStateMapOf<Any, Rect>()

    /** A prompt is open on screen: the app's own banners wait. */
    val open: Boolean by derivedStateOf { prompts.isNotEmpty() }

    /** Something floats over a prompt. */
    val covered: Boolean by derivedStateOf { prompts.values.any(::covers) }

    /** Something floats over [place]. */
    fun covers(place: Rect): Boolean = !place.isEmpty && floating.values.any { !it.isEmpty && it.overlaps(place) }

    /** All that floats now. */
    fun floats(): List<Rect> = floating.values.filterNot { it.isEmpty }

    internal fun prompt(who: Any, at: Rect?) = put(prompts, who, at)
    internal fun float(who: Any, at: Rect?) = put(floating, who, at)

    private fun put(all: MutableMap<Any, Rect>, who: Any, at: Rect?) {
        if (at == null) all.remove(who) else if (all[who] != at) all[who] = at
    }
}

val LocalPromptGuard = staticCompositionLocalOf { PromptGuard() }

/** A part of what a permission prompt asks is on screen, [at] this place in the window. */
@Composable
fun SaysPrompt(at: Rect) {
    val guard = LocalPromptGuard.current
    val me = remember { Any() }
    DisposableEffect(guard, at) {
        guard.prompt(me, at)
        onDispose {}
    }
    DisposableEffect(guard) { onDispose { guard.prompt(me, null) } }
}

/** This is such a part. */
@Composable
fun Modifier.saysPrompt(): Modifier {
    var at by remember { mutableStateOf(Rect.Zero) }
    SaysPrompt(at)
    return onGloballyPositioned { at = it.boundsInWindow() }
}

/** This floats over the screen; empty, it is no matter. */
@Composable
fun Modifier.floats(): Modifier {
    val guard = LocalPromptGuard.current
    val me = remember { Any() }
    DisposableEffect(guard) { onDispose { guard.float(me, null) } }
    return onGloballyPositioned { guard.float(me, it.boundsInWindow()) }
}
