package dev.pooltime.core

import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.transcript.Author
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.NOTIFICATION_TOOL
import dev.pooltime.core.transcript.NoticeKind
import dev.pooltime.core.transcript.TaskStatus
import dev.pooltime.core.transcript.UserPart
import dev.pooltime.core.transcript.WorkKind
import dev.pooltime.core.transcript.authorOf
import dev.pooltime.core.transcript.backgroundWork
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.kindOfSummary
import dev.pooltime.core.transcript.parseUserText
import dev.pooltime.core.transcript.resultView
import dev.pooltime.core.transcript.runningCount
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Background work from a transcript: starts, reports, stops and resumes. Hand-written, in Claude Code's shapes. */
class BackgroundTest {
    private var n = 0
    private fun at(sec: Int) = "2026-12-13T10:${(sec / 60).toString().padStart(2, '0')}:${(sec % 60).toString().padStart(2, '0')}.000Z"
    private fun entry(role: String, sec: Int, vararg blocks: Block, origin: String? = null) =
        TranscriptEntry(offset = (n++).toLong(), uuid = "u$n", at = at(sec), role = role, blocks = blocks.toList(), origin = origin)
    private fun text(t: String) = Block(type = Block.TEXT, text = t)
    private fun use(id: String, name: String, vararg kv: Pair<String, Any>) = Block(
        type = Block.TOOL_USE, id = id, name = name,
        input = buildJsonObject {
            for ((k, v) in kv) when (v) {
                is Boolean -> put(k, v)
                else -> put(k, v.toString())
            }
        },
    )
    private fun result(id: String, t: String, agent: String? = null, error: Boolean = false) =
        Block(type = Block.TOOL_RESULT, toolUseId = id, text = t, agentId = agent, isError = error)
    private fun notice(vararg fields: Pair<String, String>) =
        "<task-notification>\n" + fields.joinToString("\n") { (k, v) -> "<$k>$v</$k>" } + "\n</task-notification>"
    private fun harness(sec: Int, t: String) = entry("user", sec, text(t), origin = "task-notification")

    private val shellStart = listOf(
        entry("assistant", 0, use("t_sh", "Bash", "command" to "make test", "description" to "Run the tests", "run_in_background" to true)),
        entry("user", 1, result("t_sh", "Command running in background with ID: bsh0001. Output is being written to: /tmp/claude-1000/tasks/bsh0001.output")),
    )

    @Test
    fun aShellStartsRunsAndFinishes() {
        val running = backgroundWork(buildItems(shellStart))
        val sh = running.single()
        assertEquals(WorkKind.Shell, sh.kind)
        assertEquals("Run the tests", sh.title)
        assertEquals(TaskStatus.Running, sh.status)
        assertEquals("bsh0001", sh.taskId)
        assertEquals(at(0), sh.startedAt)
        assertNull(sh.endedAt)
        assertEquals(1, runningCount(running))

        val done = backgroundWork(
            buildItems(
                shellStart + harness(
                    65,
                    notice(
                        "task-id" to "bsh0001", "tool-use-id" to "t_sh", "output-file" to "/tmp/claude-1000/tasks/bsh0001.output",
                        "status" to "completed", "summary" to "Background command \"Run the tests\" completed (exit code 0)",
                    ),
                ),
            ),
        ).single()
        assertEquals(TaskStatus.Completed, done.status)
        assertEquals(at(65), done.endedAt)
        assertEquals("Background command \"Run the tests\" completed (exit code 0)", done.summary)
        assertEquals("/tmp/claude-1000/tasks/bsh0001.output", done.outputFile)
    }

    @Test
    fun aFailureAndAStop() {
        val failed = backgroundWork(
            buildItems(shellStart + harness(9, notice("task-id" to "bsh0001", "status" to "failed", "summary" to "Background command \"Run the tests\" failed with exit code 2"))),
        ).single()
        assertEquals(TaskStatus.Failed, failed.status)
        assertEquals(at(9), failed.endedAt)

        // TaskStop ends it at once, whether or not a notification follows.
        val stopped = buildItems(
            shellStart + listOf(
                entry("assistant", 20, use("t_stop", "TaskStop", "task_id" to "bsh0001")),
                entry("user", 21, result("t_stop", "{\"message\":\"Successfully stopped task: bsh0001 (make test)\",\"task_id\":\"bsh0001\",\"task_type\":\"local_bash\"}")),
            ),
        )
        val st = backgroundWork(stopped).single()
        assertEquals(TaskStatus.Killed, st.status)
        assertEquals(at(21), st.endedAt)
        // A TaskStop that failed (no such task) changes nothing.
        val missed = buildItems(
            shellStart + listOf(
                entry("assistant", 20, use("t_stop", "TaskStop", "task_id" to "bsh0001")),
                entry("user", 21, result("t_stop", "No task found with ID: bsh0001", error = true)),
            ),
        )
        assertEquals(TaskStatus.Running, backgroundWork(missed).single().status)
    }

    @Test
    fun workNeverReportedIsStillRunningAtTheEnd() {
        val items = buildItems(
            shellStart + listOf(
                entry("assistant", 2, use("t_mon", "Monitor", "description" to "Watch the deploy", "command" to "tail -f deploy.log")),
                entry("user", 3, result("t_mon", "Monitor started (task bmon0002, expires in 30m unless the source ends first). You will be notified on each event.")),
                harness(40, notice("task-id" to "bmon0002", "summary" to "Monitor event: \"deploy step 2 of 3\"", "event" to "deploy step 2 of 3")),
                entry("assistant", 41, text("Still deploying.")),
            ),
        )
        val work = backgroundWork(items)
        assertEquals(2, runningCount(work))
        val mon = work.first { it.kind == WorkKind.Monitor }
        assertEquals("Watch the deploy", mon.title)
        // A monitor's event says it still runs, and what it saw.
        assertEquals(TaskStatus.Running, mon.status)
        assertNull(mon.endedAt)
        assertEquals("Monitor event: \"deploy step 2 of 3\"", mon.summary)
        // No notification became a row of its own.
        assertTrue(items.none { it is Item.Tool && it.call.name == NOTIFICATION_TOOL })
    }

    @Test
    fun aSubagentResumedByAMessageRunsAgainUntilItsNextReport() {
        val start = listOf(
            entry("assistant", 0, use("t_ag", "Agent", "description" to "Review the diff", "prompt" to "Review it", "run_in_background" to true)),
            entry("user", 1, result("t_ag", "Async agent launched successfully.\nagentId: a1b2c3d4e5f6", agent = "a1b2c3d4e5f6")),
            harness(30, notice("task-id" to "a1b2c3d4e5f6", "status" to "completed", "summary" to "Agent \"Review the diff\" completed", "result" to "Two nits.")),
            entry("assistant", 31, use("t_msg", "SendMessage", "to" to "a1b2c3d4e5f6", "message" to "Fix the nits too")),
            entry("user", 32, result("t_msg", "{\"success\":true,\"message\":\"Resuming agent a1b2c3d4e5f6\",\"resumedAgentId\":\"a1b2c3d4e5f6\"}")),
        )
        val resumed = backgroundWork(buildItems(start)).single()
        assertEquals(WorkKind.Subagent, resumed.kind)
        assertEquals(TaskStatus.Running, resumed.status)
        assertNull(resumed.endedAt)
        val again = backgroundWork(
            buildItems(start + harness(90, notice("task-id" to "a1b2c3d4e5f6", "status" to "completed", "summary" to "Agent \"Review the diff\" completed", "result" to "Fixed."))),
        ).single()
        assertEquals(TaskStatus.Completed, again.status)
        assertEquals("Fixed.", again.result)
        assertEquals(at(90), again.endedAt)
        // A message that only queued for a running agent resumes nothing.
        val queued = buildItems(
            start.take(3) + listOf(
                entry("assistant", 31, use("t_msg", "SendMessage", "to" to "a1b2c3d4e5f6", "message" to "hi")),
                entry("user", 32, result("t_msg", "{\"success\":true,\"message\":\"Message queued for delivery to a1b2c3d4e5f6 at its next tool round.\"}")),
            ),
        )
        assertEquals(TaskStatus.Completed, backgroundWork(queued).single().status)
    }

    private val mcpResult = """{"duration_s":12,"errors":[],"exit_code":0,"id":"run-1","log_path":"/Users/me/src/app/build/run-1.log","status":"passed","tail":["> Task :app:test","BUILD SUCCESSFUL in 12s"]}"""

    @Test
    fun anMcpCallMovedToTheBackgroundAndItsReport() {
        val items = buildItems(
            listOf(
                entry("assistant", 0, use("t_mcp", "mcp__builder__gradle", "task" to "test")),
                entry(
                    "user", 120,
                    result("t_mcp", "MCP tool \"builder/gradle\" is still running after 120s. It was moved to the background as task kmcp00001 and keeps running; you'll receive a notification with the result when it completes. To stop it, use TaskStop with task_id \"kmcp00001\"."),
                ),
                harness(200, notice("task-id" to "kmcp00001", "status" to "completed", "summary" to "MCP task kmcp00001 (builder/gradle) completed.", "result" to mcpResult)),
            ),
        )
        val w = backgroundWork(items).single()
        assertEquals(WorkKind.Mcp, w.kind)
        assertEquals("builder/gradle", w.title)
        assertEquals(TaskStatus.Completed, w.status)
        assertEquals(mcpResult, w.result)
        val view = resultView(w.result!!)
        assertEquals(listOf("> Task :app:test", "BUILD SUCCESSFUL in 12s"), view.tail)
        assertTrue("\"log_path\": \"/Users/me/src/app/build/run-1.log\"" in view.fields!!)
        assertFalse("tail" in view.fields!!)
        assertEquals("plain words", resultView("plain words").text)
    }

    @Test
    fun aReportWhoseStartIsOutOfViewStandsAloneAndNamesItsKind() {
        val items = buildItems(listOf(harness(5, notice("task-id" to "kmcp00002", "status" to "completed", "summary" to "MCP task kmcp00002 (builder/ci) completed.", "result" to mcpResult))))
        val w = backgroundWork(items).single()
        assertEquals(WorkKind.Mcp, w.kind)
        assertEquals("builder/ci", w.title)
        assertEquals(TaskStatus.Completed, w.status)
        assertTrue(items.none { it is Item.UserText })
        assertEquals(WorkKind.Shell, kindOfSummary("Background command \"Agent smoke test\" completed (exit code 0)"))
        assertEquals(WorkKind.Subagent, kindOfSummary("Agent \"Run the shell checks\" completed"))
        assertEquals(WorkKind.Monitor, kindOfSummary("Monitor event: \"agent restarted\""))
        assertEquals(WorkKind.Mcp, kindOfSummary("MCP task k1 (builder/agent) completed."))
    }

    @Test
    fun aNotificationCutShortIsStillANotification() {
        // The agent caps a long row: the closing tags are gone, the result is partial.
        val long = "<task-notification>\n<task-id>kmcp00003</task-id>\n<status>completed</status>\n<summary>MCP task kmcp00003 (builder/ci) completed.</summary>\n<result>{\"tail\":[\"line 1\",\"line 2\"…"
        val n = parseUserText(long, Author.Harness).single()
        assertIs<UserPart.TaskNotice>(n)
        assertEquals("kmcp00003", n.taskId)
        assertEquals("completed", n.status)
        assertEquals("{\"tail\":[\"line 1\",\"line 2\"", n.result)
        assertTrue(n.truncated)
        val items = buildItems(listOf(harness(1, long)))
        assertTrue(items.none { it is Item.UserText })
        assertEquals(TaskStatus.Completed, backgroundWork(items).single().status)
    }

    @Test
    fun aNotificationAboutNoTaskIsANoteAndSystemPromptsAreTheHarness() {
        val goal = "<task-notification>\n<summary>Goal check-in: background work still running</summary>\n<system-reminder>Keep going.</system-reminder>\n</task-notification>"
        val items = buildItems(listOf(harness(1, goal)))
        val note = items.single() as Item.Notice
        assertEquals(NoticeKind.TaskNote, note.kind)
        assertEquals("Goal check-in: background work still running", note.from)
        assertTrue(backgroundWork(items).isEmpty())
        // Claude Code's own rows can say only `promptSource: system`: not a person.
        assertEquals(Author.Harness, authorOf(TranscriptEntry(role = "user", promptSource = "system")))
        val sys = buildItems(listOf(TranscriptEntry(offset = 1, uuid = "s", role = "user", promptSource = "system", blocks = listOf(text(notice("task-id" to "bx1", "status" to "killed", "summary" to "Background command \"x\" was stopped"))))))
        assertTrue(sys.none { it is Item.UserText })
        assertEquals(TaskStatus.Killed, backgroundWork(sys).single().status)
    }

    @Test
    fun outputReadWithTaskOutputIsKept() {
        val items = buildItems(
            shellStart + listOf(
                entry("assistant", 5, use("t_out", "TaskOutput", "task_id" to "bsh0001")),
                entry("user", 6, result("t_out", "test 1 ok\ntest 2 ok")),
            ),
        )
        assertEquals("test 1 ok\ntest 2 ok", backgroundWork(items).single().output)
    }
}
