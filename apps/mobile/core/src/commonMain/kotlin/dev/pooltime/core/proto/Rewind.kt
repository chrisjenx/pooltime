package dev.pooltime.core.proto

import kotlinx.serialization.KSerializer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder

/**
 * Rewinding a session to an earlier prompt (`src/fleet/rewind.rs`), as Claude Code's own rewind
 * (Esc Esc, `/rewind`) does. Design: `docs/superpowers/specs/2026-12-13-session-rewind-design.md`.
 */
@Serializable(with = RewindModeSerializer::class)
enum class RewindMode(val wire: String) {
    /** The conversation: the session continues from just before the prompt. */
    Conversation("conversation"),
    /** The files Claude Code changed since the prompt; the conversation stays. */
    Code("code"),
    Both("both"),
    /** A mode a newer server named; never sent. */
    Unknown("unknown"),
    ;

    val conversation: Boolean get() = this == Conversation || this == Both
    val code: Boolean get() = this == Code || this == Both
}

object RewindModeSerializer : KSerializer<RewindMode> {
    override val descriptor = PrimitiveSerialDescriptor("RewindMode", PrimitiveKind.STRING)
    override fun serialize(encoder: Encoder, value: RewindMode) = encoder.encodeString(value.wire)
    override fun deserialize(decoder: Decoder): RewindMode {
        val s = decoder.decodeString()
        return RewindMode.entries.firstOrNull { it.wire == s } ?: RewindMode.Unknown
    }
}

/** One prompt of the session's live conversation that it may be rewound to. */
@Serializable
data class RewindPoint(
    /** The prompt's row uuid: what a rewind names (and the transcript entry's uuid). */
    val uuid: String = "",
    /** When it was sent (ISO 8601). */
    val at: String? = null,
    /** Its text, redacted, at most 300 characters ([truncated] says so). */
    val text: String = "",
    val truncated: Boolean = false,
    /** Images pasted with it (they are not put back in the composer). */
    val images: Int = 0,
    /** Files a code restore to here would overwrite or delete, relative to the session's folder. */
    val files: List<String> = emptyList(),
    /** Of [files], those a git safety ref would not hold. */
    val uncovered: List<String> = emptyList(),
    val conversation: Boolean = false,
    @SerialName("conversation_unavailable") val conversationUnavailable: String? = null,
    val code: Boolean = false,
    @SerialName("code_unavailable") val codeUnavailable: String? = null,
) {
    /** Neither mode works here: shown, but not choosable. */
    val disabled: Boolean get() = !conversation && !code

    fun allows(mode: RewindMode): Boolean = when (mode) {
        RewindMode.Conversation -> conversation
        RewindMode.Code -> code
        RewindMode.Both -> conversation && code
        RewindMode.Unknown -> false
    }

    /** Why [mode] can't be used here, or null when it can. */
    fun whyNot(mode: RewindMode): String? = when (mode) {
        RewindMode.Conversation -> if (conversation) null else conversationUnavailable ?: "the conversation can't be rewound to here"
        RewindMode.Code -> if (code) null else codeUnavailable ?: "the code can't be restored to here"
        RewindMode.Both -> whyNot(RewindMode.Conversation) ?: whyNot(RewindMode.Code)
        RewindMode.Unknown -> "unknown mode"
    }
}

/** `GET /fleet/v1/sessions/{id}/rewind-points`. */
@Serializable
data class RewindPoints(
    @SerialName("session_id") val sessionId: String = "",
    val supported: Boolean = false,
    /** Why rewinding doesn't work on the session's machine (a sentence for the user). */
    val unsupported: String? = null,
    @SerialName("cc_version") val ccVersion: String? = null,
    /** A turn is running: a rewind is refused unless forced (which stops it). */
    val busy: Boolean = false,
    /** Oldest first. */
    val points: List<RewindPoint> = emptyList(),
)

/** `POST /fleet/v1/sessions/{id}/rewind`'s body. */
@Serializable
data class RewindRequest(
    @SerialName("message_uuid") val messageUuid: String,
    val mode: RewindMode,
    /** Rewind even while a turn runs (it is stopped). */
    val force: Boolean = false,
    /** Only say what would happen. */
    @SerialName("dry_run") val dryRun: Boolean = false,
)

/** What a rewind did (or, with [dryRun], would do). */
@Serializable
data class RewindOutcome(
    val mode: RewindMode = RewindMode.Unknown,
    @SerialName("message_uuid") val messageUuid: String = "",
    /** The chosen prompt's whole text, redacted: for the composer. */
    val prompt: String = "",
    @SerialName("prompt_truncated") val promptTruncated: Boolean = false,
    /** Files put back to their content at the prompt. */
    val restore: List<String> = emptyList(),
    /** Files deleted because they did not exist at the prompt. */
    val delete: List<String> = emptyList(),
    /** Of [restore] and [delete], those the safety ref does not hold. */
    val uncovered: List<String> = emptyList(),
    /** The git ref keeping the work tree from before the restore, when one was made. */
    @SerialName("safety_ref") val safetyRef: String? = null,
    @SerialName("safety_commit") val safetyCommit: String? = null,
    /** The session was running and has been started again. */
    val restarted: Boolean = false,
    @SerialName("dry_run") val dryRun: Boolean = false,
)
