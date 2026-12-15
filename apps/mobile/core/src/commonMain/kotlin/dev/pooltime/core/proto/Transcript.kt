package dev.pooltime.core.proto

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement

/**
 * A session's transcript as the fleet sends it (`src/fleet/transcript.rs`): the agent builds this
 * from Claude Code's JSONL, already redacted and capped. Offsets are byte positions in the file.
 */
@Serializable
data class TranscriptEntry(
    val offset: Long = 0,
    val uuid: String = "",
    val at: String? = null,
    /** `user`, `assistant`, or `system` (only a [compact] entry). */
    val role: String = "",
    /** Set for a subagent's own entries. */
    @SerialName("agent_id") val agentId: String? = null,
    val blocks: List<Block> = emptyList(),
    /** Who wrote a user row, as Claude Code records it (`origin.kind`): `task-notification`, … */
    val origin: String? = null,
    /** How a person's prompt came in (Claude Code's `promptSource`), when it says. */
    @SerialName("prompt_source") val promptSource: String? = null,
    /** A row Claude Code marks as meta (only a background task's notification is sent). */
    val meta: Boolean = false,
    /** A message the user sent while Claude was working, handed to Claude mid-turn (queued). */
    val queued: Boolean = false,
    /** The summary Claude Code wrote at a compaction (a user row, not the user's words). */
    @SerialName("compact_summary") val compactSummary: Boolean = false,
    /** A compaction (`/compact` or automatic): a `system` entry with no blocks. */
    val compact: Compaction? = null,
)

/** What Claude Code recorded about a compaction. */
@Serializable
data class Compaction(
    /** `auto` or `manual`, when it says. */
    val trigger: String? = null,
    @SerialName("pre_tokens") val preTokens: Long? = null,
    @SerialName("post_tokens") val postTokens: Long? = null,
)

/** One piece of a message; [type] says which fields apply. Unknown types are kept and skipped. */
@Serializable
data class Block(
    val type: String = "",
    val text: String = "",
    val truncated: Boolean = false,
    /** `tool_use`. */
    val id: String = "",
    val name: String = "",
    val input: JsonElement? = null,
    /** `tool_result`. */
    @SerialName("tool_use_id") val toolUseId: String = "",
    @SerialName("is_error") val isError: Boolean = false,
    val images: Int = 0,
    @SerialName("agent_id") val agentId: String? = null,
    /** `image`. */
    @SerialName("media_type") val mediaType: String = "",
) {
    companion object {
        const val TEXT = "text"
        const val THINKING = "thinking"
        const val TOOL_USE = "tool_use"
        const val TOOL_RESULT = "tool_result"
        const val IMAGE = "image"
    }
}

@Serializable
data class TranscriptPage(
    val entries: List<TranscriptEntry> = emptyList(),
    /** Where an older page ends; null at the start of the file. */
    val before: Long? = null,
    /** Resume live updates from here. */
    val after: Long = 0,
    val more: Boolean = false,
    val reset: Boolean = false,
    @SerialName("agent_id") val agentId: String? = null,
)

/** A live batch: new entries (the session's and its subagents'); [after] is the main file's end. */
@Serializable
data class TranscriptPush(
    val entries: List<TranscriptEntry> = emptyList(),
    val after: Long = 0,
)

@Serializable
data class FileList(val files: List<String> = emptyList())
