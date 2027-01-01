package dev.pooltime.ui.components

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.compose.currentStateAsState
import dev.pooltime.core.update.AppUpdate
import dev.pooltime.core.update.AppUpdateUi
import dev.pooltime.core.update.AppUpdateUi.Step
import dev.pooltime.ui.platform.AppInstaller
import dev.pooltime.ui.platform.appVersion
import dev.pooltime.ui.theme.LocalStatusColors
import org.koin.compose.getKoin

/** Test tag: the bar that offers the app's own update. */
const val APP_UPDATE_BAR = "app-update-bar"

/** What the app's update says and does on a screen; null while there is none. */
class AppUpdateOffer(
    val ui: AppUpdateUi,
    /** Android's switch for installing from here is off, and an update waits for it. */
    val needsSetting: Boolean,
    val onUpdate: () -> Unit,
    val onSetting: () -> Unit,
    val onHide: () -> Unit,
)

/**
 * The app's own update for the screen it is called on, which also opens Android's installer when the
 * file is there: only while this screen is in front, never over something else.
 */
@Composable
fun rememberAppUpdate(installer: AppInstaller?): AppUpdateOffer? {
    val koin = getKoin()
    val update = remember(koin) { koin.getOrNull<AppUpdate>() } ?: return null
    installer ?: return null
    val ui by update.ui.collectAsStateWithLifecycle()
    var allowed by remember { mutableStateOf(installer.allowed()) }
    // Survives Android stopping the app, which it may do when the setting is switched on.
    var afterSetting by rememberSaveable { mutableStateOf(false) }
    LifecycleResumeEffect(installer) {
        allowed = installer.allowed()
        // Back without it: nothing goes on by itself when it is switched on some other time.
        if (!allowed) afterSetting = false
        onPauseOrDispose {}
    }
    val front = LocalLifecycleOwner.current.lifecycle.currentStateAsState().value == Lifecycle.State.RESUMED
    // Away in the setting is not elsewhere: the file is waited for.
    val waits = front || afterSetting
    DisposableEffect(update, waits) {
        if (waits) update.shown(true)
        onDispose { if (waits) update.shown(false) }
    }
    val u = ui
    LaunchedEffect(u, allowed, front) {
        if (u == null || !front) return@LaunchedEffect
        if (afterSetting && allowed && !u.wanted && u.step == Step.Offered) {
            // The app was stopped meanwhile: on with it.
            afterSetting = false
            update.update()
        } else if (u.wanted && allowed && u.step is Step.Ready) {
            afterSetting = false
            update.takeInstall()?.let { if (!installer.install(it.path)) update.notOpened() }
        }
    }
    u ?: return null
    return AppUpdateOffer(
        u,
        needsSetting = u.wanted && !allowed && u.step !is Step.Failed,
        onUpdate = update::update,
        onSetting = {
            afterSetting = true
            installer.openSetting()
        },
        onHide = update::hide,
    )
}

/** One line over the session list: a newer pooltime, and on a tap how far it is. */
@Composable
fun AppUpdateBar(o: AppUpdateOffer, modifier: Modifier = Modifier) {
    if (o.ui.hidden) return
    val scheme = MaterialTheme.colorScheme
    val amber = LocalStatusColors.current.needsInput
    val name = "pooltime ${o.ui.app.version}"
    val step = o.ui.step
    val m = modifier.testTag(APP_UPDATE_BAR)
    val words = @Composable { text: String -> Text(text, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium) }
    when {
        o.needsSetting -> ActionBar(amber, m, SETTING, o.onSetting) { words(NEEDS_OK) }
        step is Step.Failed -> ActionBar(amber, m, "Try again", o.onUpdate) { words(if (step.opening) NOT_OPENED else "Couldn't get $name") }
        step is Step.Getting || step is Step.Ready -> Box(m) {
            ActionBar(scheme.onSurfaceVariant, content = scheme.onSurface, actions = {}) {
                Box(Modifier.heightIn(min = 48.dp), contentAlignment = Alignment.CenterStart) { words("$name · ${progress(o.ui)}") }
            }
            LinearProgressIndicator(
                { part(o.ui) },
                Modifier.align(Alignment.BottomStart).fillMaxWidth().height(2.dp),
                trackColor = androidx.compose.ui.graphics.Color.Transparent,
                gapSize = 0.dp,
                drawStopIndicator = {},
            )
        }
        else -> ActionBar(scheme.onSurfaceVariant, m, content = scheme.onSurface, actions = {
            TextButton(onClick = o.onUpdate) { Text("Update", maxLines = 1) }
            IconButton(onClick = o.onHide) { Icon(Icons.Default.Close, "Later", Modifier.size(20.dp), tint = scheme.onSurfaceVariant) }
        }) { words("$name is ready") }
    }
}

/** The app's version at the foot of the settings, with its update when there is one, put away or not. */
@Composable
fun AppVersionLine(o: AppUpdateOffer?) {
    val say = @Composable { text: String ->
        Text(text, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    val mine = "pooltime ${appVersion()}"
    if (o == null) return say(mine)
    val step = o.ui.step
    val version = o.ui.app.version
    FlowRow(itemVerticalAlignment = Alignment.CenterVertically) {
        when {
            o.needsSetting -> {
                say("$mine · $NEEDS_OK")
                TextButton(onClick = o.onSetting) { Text(SETTING) }
            }
            step is Step.Failed -> {
                say("$mine · ${if (step.opening) NOT_OPENED else "Couldn't get $version"}")
                TextButton(onClick = o.onUpdate) { Text("Try again") }
            }
            step is Step.Getting || step is Step.Ready -> say("$mine · getting $version, ${progress(o.ui)}")
            else -> {
                say(mine)
                TextButton(onClick = o.onUpdate) { Text("Update to $version") }
            }
        }
    }
}

private const val NEEDS_OK = "Android needs your OK once"
private const val NOT_OPENED = "Android's installer didn't open"
private const val SETTING = "Open the setting"

private fun got(ui: AppUpdateUi): Long = (ui.step as? Step.Getting)?.got ?: ui.app.size

private fun part(ui: AppUpdateUi): Float = if (ui.app.size <= 0) 0f else (got(ui).toFloat() / ui.app.size).coerceIn(0f, 1f)

private fun progress(ui: AppUpdateUi): String = "${mb(got(ui))} of ${mb(ui.app.size)} MB"

private fun mb(n: Long): Long = (n + (1L shl 19)) shr 20
