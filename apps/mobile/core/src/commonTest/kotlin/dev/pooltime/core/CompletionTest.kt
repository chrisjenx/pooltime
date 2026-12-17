package dev.pooltime.core

import dev.pooltime.core.proto.CommandInfo
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.ProfileInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.proto.Resources
import dev.pooltime.core.proto.WorktreeInfo
import dev.pooltime.core.transcript.SuggestionKind
import dev.pooltime.core.transcript.apply
import dev.pooltime.core.transcript.builtinCommands
import dev.pooltime.core.transcript.mentionSuggestions
import dev.pooltime.core.transcript.sessionCommands
import dev.pooltime.core.transcript.sessionRepo
import dev.pooltime.core.transcript.slashSuggestions
import dev.pooltime.core.transcript.triggerAt
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class CompletionTest {
    @Test
    fun triggersAreTheWordAtTheCursor() {
        assertEquals('/', triggerAt("/rev", 4)!!.char)
        assertEquals("rev", triggerAt("/rev", 4)!!.query)
        assertNull(triggerAt("please /rev", 11), "commands only at the start")
        val at = triggerAt("look at @src/ma now", 15)!!
        assertEquals('@', at.char)
        assertEquals("src/ma", at.query)
        assertEquals(8 to 15, at.start to at.end)
        assertNull(triggerAt("plain text", 5))
        assertNull(triggerAt("hello ", 6))
    }

    @Test
    fun slashListsTheMachinesCommandsThenBuiltinsPrefixFirst() {
        assertTrue(builtinCommands.any { it.name == "add-dir" }, "built-ins are embedded")
        val mine = listOf(CommandInfo("review-pr", "command", "Review a PR"), CommandInfo("release", "skill", "Cut a release"))
        val got = slashSuggestions("re", mine, builtins = listOf(CommandInfo("resume", "command", ""), CommandInfo("pre", "command", "")))
        assertEquals(listOf("/review-pr", "/release", "/resume", "/pre"), got.map { it.label })
        assertEquals(SuggestionKind.Skill, got[1].kind)
    }

    @Test
    fun mentionsAndApplyingASuggestion() {
        val got = mentionSuggestions("ap", listOf("src/app.rs"), listOf("mini-1"), listOf("app", "tools"))
        assertEquals(listOf("src/app.rs", "app"), got.map { it.label })
        val t = triggerAt("open @ap please", 8)!!
        val (text, cursor) = apply("open @ap please", t, got[0])
        assertEquals("open @src/app.rs please", text)
        assertEquals(17, cursor)
    }

    @Test
    fun slashListsEveryCommandNotTheFirstForty() {
        val mine = (1..30).map { CommandInfo("mine-$it", "skill", "") }
        val got = slashSuggestions("", mine)
        assertEquals(mine.size + builtinCommands.size, got.size, "all of them, as Claude Code's menu scrolls")
        assertTrue(got.size > 40)
    }

    private fun cmd(name: String, repo: String? = null) = CommandInfo(name, "command", "", repo)

    private val machine = MachineInfo(
        name = "m",
        repos = listOf(Repo("app", "/r/app"), Repo("web", "/r/web")),
        resources = Resources(
            commands = listOf(cmd("default-only"), cmd("deploy", "app")),
            worktrees = listOf(WorktreeInfo(repo = "web", path = "/wt/web-fix")),
        ),
        profiles = listOf(
            ProfileInfo(id = "default", default = true, commands = listOf(cmd("default-only"), cmd("deploy", "app"))),
            ProfileInfo(id = "work", commands = listOf(cmd("tidy"), cmd("deploy", "app"), cmd("serve", "web"))),
        ),
    )

    @Test
    fun theSessionsRepoIsFoundFromItsFolderOrWorktree() {
        assertEquals("app", sessionRepo(machine, FleetSession(cwd = "/r/app")))
        assertEquals("app", sessionRepo(machine, FleetSession(cwd = "/r/app/.claude/worktrees/x/src")), "a worktree inside the repo, a subfolder")
        assertEquals("web", sessionRepo(machine, FleetSession(projectDir = "/wt/web-fix")), "a worktree elsewhere")
        assertNull(sessionRepo(machine, FleetSession(cwd = "/r/application")))
    }

    @Test
    fun aSessionGetsItsProfilesCommandsAndOnlyItsRepos() {
        val work = sessionCommands(machine, FleetSession(cwd = "/r/app", profile = "work")).map { it.name }
        assertEquals(listOf("deploy", "tidy"), work, "the work profile's, its repo's first, not web's")
        val inWeb = sessionCommands(machine, FleetSession(cwd = "/wt/web-fix/src", profile = "work")).map { it.name }
        assertEquals(listOf("serve", "tidy"), inWeb)
        val old = sessionCommands(machine.copy(profiles = emptyList()), FleetSession(cwd = "/r/app")).map { it.name }
        assertEquals(listOf("deploy", "default-only"), old, "an agent before profiles: the machine's list")
        assertEquals(listOf("default-only"), sessionCommands(machine, FleetSession(cwd = "/tmp", profile = "nope")).map { it.name })
        assertTrue(sessionCommands(null, null).isEmpty())
    }
}
