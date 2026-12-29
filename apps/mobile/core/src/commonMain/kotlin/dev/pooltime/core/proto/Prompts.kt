package dev.pooltime.core.proto

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

/*
 * A session's permission prompts as the server gives them to a view that asks (`docs/fleet.md`,
 * Allow and Deny from a view). What a call says is only ever in memory: none of these has a text of
 * its own (`toString`) that repeats it, for a log or an error to pick up.
 */

/** A character that may only look like another: [at] counts the characters (code points) before it. */
@Serializable
class OddChar(val at: Int = -1, val char: String = "") {
    override fun toString() = "OddChar($at)"
}

/** One field of the call. */
@Serializable
class PromptField(
    val name: String = "",
    /** What [text] was: `string`, `number`, `boolean`, `null`, `array` or `object`. */
    val type: String = "",
    val text: String = "",
    val length: Int = 0,
    val lines: Int = 0,
    val odd: List<OddChar> = emptyList(),
    /** There are more than [odd] names. */
    @SerialName("odd_more") val oddMore: Boolean = false,
    /** Such a character is in [name]. */
    @SerialName("odd_name") val oddName: Boolean = false,
    /** The lines (from 1) that seem to delete something for good. */
    val deletes: List<Int> = emptyList(),
) {
    override fun toString() = "PromptField"
}

/** The session asked for the very same call a short while ago: [times] before this one. */
@Serializable
class AskedBefore(
    val times: Int = 0,
    /** When it was last allowed from a view: Unix ms. */
    @SerialName("allowed_at") val allowedAt: Long? = null,
)

@Serializable
class PermissionPrompt(
    val id: String = "",
    val digest: String = "",
    val tool: String = "",
    val input: List<PromptField> = emptyList(),
    val cwd: String = "",
    /** The kind of subagent that asks; null for the session itself. */
    val agent: String? = null,
    /** Unix ms. */
    @SerialName("asked_at") val askedAt: Long = 0,
    /** False (also where the server doesn't say): this is not all of it. */
    val allowable: Boolean = false,
    /** Why not: `hidden`, `unseen` or `cut`. */
    val gap: String? = null,
    /** What is easily overlooked: `blank_run`, `odd_characters`, or one this build doesn't know. */
    val hints: List<String> = emptyList(),
    /** The parts besides [input] with an odd character in them: `tool`, `cwd`, `agent`. */
    @SerialName("odd_in") val oddIn: List<String> = emptyList(),
    @SerialName("asked_before") val askedBefore: AskedBefore? = null,
) {
    override fun toString() = "PermissionPrompt"
}

@Serializable
class PromptList(val prompts: List<PermissionPrompt> = emptyList()) {
    override fun toString() = "PromptList(${prompts.size})"
}

/** What a view sends: for exactly the prompt it showed, by [id] and [digest]. */
@Serializable
internal class PromptAnswer(
    val id: String,
    val digest: String,
    val decision: String,
    /** With a Deny only. */
    val words: String? = null,
) {
    override fun toString() = "PromptAnswer"
}
