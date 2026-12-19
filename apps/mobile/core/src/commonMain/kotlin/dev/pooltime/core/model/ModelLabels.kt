package dev.pooltime.core.model

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.ModelInfo
import dev.pooltime.core.proto.PendingModel
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot

/** The value that puts a session's model or effort back to its profile's (the flag is removed). */
const val DEFAULT_CHOICE = "default"

/** A model the sheet and the new session screen offer: one of Claude Code's aliases. */
data class ModelOption(val id: String, val label: String)

/**
 * Claude Code's aliases, in the order they are offered. No `[1m]` rows: the aliases already resolve
 * to models with 1M context. Pool routes are not offered (yet).
 */
val MODEL_OPTIONS: List<ModelOption> = listOf(
    ModelOption("opus", "Opus"),
    ModelOption("sonnet", "Sonnet"),
    ModelOption("haiku", "Haiku"),
    ModelOption("fable", "Fable"),
    ModelOption(DEFAULT_CHOICE, "Default"),
)

/** Claude Code's effort levels, lowest first. */
val EFFORT_LEVELS: List<String> = listOf("low", "medium", "high", "xhigh", "max")

/** What the effort is when nothing sets it (Claude Code's default for its models). */
const val DEFAULT_EFFORT = "medium"

/** An effort level's short name on a segment: `Low`, `Med`, `High`, `XHigh`, `Max`. */
fun effortSegmentLabel(level: String): String = when (level) {
    "low" -> "Low"
    "medium" -> "Med"
    "high" -> "High"
    "xhigh" -> "XHigh"
    "max" -> "Max"
    else -> level
}

/** An effort level's name in a radio row or picker: `Low`, `Medium`, `High`, `XHigh`, `Max`. */
fun effortLabel(level: String): String = when (level) {
    "medium" -> "Medium"
    else -> effortSegmentLabel(level)
}

/** `claude-<family>-<major>[-<minor>][-<yyyymmdd>]`, as Claude Code's full model ids are. */
private val FULL_ID = Regex("""claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?""")

/** [id] without a `[1m]`-style suffix, trimmed. */
private fun bare(id: String): String = id.trim().substringBefore('[').trim()

/**
 * A model's name for people: `claude-opus-5-5` is `Opus 5.5`, `claude-sonnet-5-5[1m]` `Sonnet 5.5`,
 * `claude-haiku-4-5-20251001` `Haiku 4.5`, the alias `opus` `Opus`. Anything else (a pool route such
 * as `gpt-6-sol`) as it is.
 */
fun modelLabel(id: String): String {
    val b = bare(id)
    MODEL_OPTIONS.firstOrNull { it.id.equals(b, ignoreCase = true) }?.let { return it.label }
    FULL_ID.matchEntire(b.lowercase())?.let { m ->
        val (family, major, minor) = m.destructured
        return family.replaceFirstChar { it.uppercase() } + " " + major + if (minor.isNotEmpty()) ".$minor" else ""
    }
    return id.trim()
}

/**
 * The family of a model id or alias (`opus`, `sonnet`, `haiku`, `fable`), to compare a session's
 * model with an alias or a profile's default; null for `default`, a pool route or anything unknown.
 */
fun modelFamily(id: String?): String? {
    if (id.isNullOrBlank()) return null
    val b = bare(id).lowercase()
    if (b != DEFAULT_CHOICE && MODEL_OPTIONS.any { it.id == b }) return b
    return FULL_ID.matchEntire(b)?.groupValues?.get(1)
}

/** A model and effort as the button shows them: `Opus 5.5` and, when set for the session, `high`. */
data class ModelLabel(val model: String, val effort: String? = null) {
    /** `Opus 5.5 · high`, or `Opus 5.5`. */
    val text: String get() = if (effort != null) "$model · $effort" else model
}

private fun String?.orNullIfBlank(): String? = this?.takeIf { it.isNotBlank() }

/**
 * The model the session runs on, as an id: the last answer's, unless what it (re)starts with is of
 * another known family (a change applied since, which the next answer will show). A pool route
 * stays as answered.
 */
fun currentModelId(info: ModelInfo): String? {
    val answer = info.model.orNullIfBlank()
    val flag = info.modelFlag.orNullIfBlank()
    if (answer != null && flag != null) {
        val a = modelFamily(answer)
        val f = modelFamily(flag)
        if (a != null && f != null && a != f) return flag
    }
    return answer ?: flag
}

/**
 * The button's label: the model (the last answer's, else the flag's alias, else `Default`), and the
 * effort only when it was set for the session (an `--effort` flag).
 */
fun buttonLabel(info: ModelInfo): ModelLabel =
    ModelLabel(currentModelId(info)?.let(::modelLabel) ?: "Default", info.effortFlag.orNullIfBlank())

/** The label of [info] once [model] and [effort] (null keeps, [DEFAULT_CHOICE] goes back) apply. */
fun choiceLabel(info: ModelInfo, model: String?, effort: String?): ModelLabel {
    val now = buttonLabel(info)
    return ModelLabel(
        model = when (model) {
            null -> now.model
            else -> modelLabel(model)
        },
        effort = when (effort) {
            null -> now.effort
            DEFAULT_CHOICE -> null
            else -> effort
        },
    )
}

/** When a change made now applies, from the session's state. */
enum class ModelApplies {
    /** Running and idle: it restarts now. */
    Now,

    /** Mid-turn: when the turn ends. */
    AfterTurn,

    /** Stopped: with the next message, which starts it. */
    NextMessage,
}

/** When a change made now applies to [s] (as the agent decides it). */
fun modelApplies(s: FleetSession): ModelApplies = when (s.state) {
    SessionState.Working, SessionState.Blocked -> ModelApplies.AfterTurn
    SessionState.Stopped -> ModelApplies.NextMessage
    else -> ModelApplies.Now
}

private fun flagAfter(cur: String?, pick: String?): String? = when (pick) {
    null -> cur
    DEFAULT_CHOICE -> null
    else -> pick
}

/**
 * [this] row as the agent will make it once a change of [model] and [effort] is taken: mid-turn a
 * pending change, else the new flags. Rows without model info are left alone.
 */
fun FleetSession.withModelChange(model: String?, effort: String?, now: Long): FleetSession {
    val info = modelInfo ?: return this
    val next = when (modelApplies(this)) {
        ModelApplies.AfterTurn -> info.copy(pending = PendingModel(model, effort, now))
        else -> info.copy(modelFlag = flagAfter(info.modelFlag, model), effortFlag = flagAfter(info.effortFlag, effort), pending = null)
    }
    return copy(modelInfo = next)
}

/**
 * The model pill of a list row: the session's model when its family differs from its profile's
 * default model (both known); null otherwise. Never the effort.
 */
fun modelPill(s: FleetSession, snap: Snapshot?): String? {
    val info = s.modelInfo ?: return null
    val id = currentModelId(info) ?: return null
    val family = modelFamily(id) ?: return null
    val profiles = snap?.machines?.firstOrNull { it.name == s.machine }?.profiles.orEmpty()
    val profile = if (s.profile != null) profiles.firstOrNull { it.id == s.profile } else profiles.firstOrNull { it.default }
    val wanted = modelFamily(profile?.defaultModel) ?: return null
    return if (family != wanted) modelLabel(id) else null
}
