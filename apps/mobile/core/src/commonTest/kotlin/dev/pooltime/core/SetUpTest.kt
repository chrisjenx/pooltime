package dev.pooltime.core

import dev.pooltime.core.lists.Checked
import dev.pooltime.core.lists.OwnerList
import dev.pooltime.core.lists.SetUpState
import dev.pooltime.core.lists.parseChecked
import dev.pooltime.core.lists.parseHeads
import dev.pooltime.core.lists.parseList
import dev.pooltime.core.lists.plain
import dev.pooltime.core.lists.reason
import dev.pooltime.core.lists.settingUp
import dev.pooltime.core.lists.typedProject
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.ProfileFilter
import dev.pooltime.core.vm.SetUpOffer
import dev.pooltime.core.vm.setUpOffer
import dev.pooltime.core.vm.setUpRepos
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull

/** A list whose assistant is set up, as the server sends it. */
internal object SetUpLists {
    private fun offered(vararg levels: String) = levels.joinToString(",") { """{"level":"$it","name":"$it!","does":"It does $it.","brief":"does $it"}""" }
    const val AREAS = 2
    val areas = """[{"area":"merge","name":"Merging","level":"ask","offered":[${offered("ask", "some", "all")}],"note":"A fix repairs."},
        {"area":"money","name":"Spending money","level":"ask","offered":[${offered("ask", "all")}],"note":null}]"""
    const val STAGES = """[{"name":"building","group":"moving"},{"name":"merge it","group":"yours","area":"merge"},{"name":"merged","group":"done","check":"pr-merged"}]"""
    const val LEVELS = """[{"area":"merge","name":"Merging","level":"some","does":"It does some.","why":"because you merged 14 fixes.","kept":false,"suggests":{"level":"all","does":"It does all."}},
        {"area":"money","name":"Spending money","level":"ask","does":"It does ask.","why":"","kept":false}]"""

    fun page(stages: String = STAGES, levels: String = LEVELS, more: String = "") =
        """{"how":"your last 5 went this way","stages":$stages,"levels":$levels,"from":"12 open issues","found":[{"title":"Coupon","words":"counts once","link":"https://github.com/example/shop/issues/188"}],
            "sessions":[{"id":"s1","name":"coupons","watch":true},{"id":"s2","name":"copy","watch":false,"why":"you wrote in it today"}]$more}"""

    fun text(setup: String, id: String = "shop", rev: Long = 1, running: String = "setting_up", messages: String = "{}", assistant: String? = "$id-1", profile: String = "a") =
        """{"id":"$id","profile":"$profile","project":"example/$id","rev":$rev,"now":1000,"about":{"title":"$id","running":"$running"${assistant?.let { ""","assistant":"$it"""" }.orEmpty()}},
            "areas":$areas,"setup":$setup,"messages":$messages,"questions":{},"requests":{}}"""

    fun ready(page: String = page()) = """{"state":"ready","started_at":5,"page":$page}"""
}

class SetUpTest {
    @Test
    fun aTitleKeepsItsEmojiAndNothingHidden() {
        assertEquals("👩‍💻 at work 🏳️‍🌈", plain(" 👩‍💻 at\nwork 🏳️‍🌈"))
        // Marks that show nothing: a joiner between letters, and tag characters, both halves of each.
        assertEquals("a b c", plain("a\u200Db\uDB40\uDC61c"))
        assertEquals("👩", plain("👩\u200D"))
    }

    private fun page(of: String) = parseList(SetUpLists.text(SetUpLists.ready(of))).setUp!!.page

    @Test
    fun thePageIsReadForWhatItIs() {
        val p = assertNotNull(page(SetUpLists.page()))
        assertEquals(listOf("building" to "", "merge it" to "you, unless “Merging” lets it", "merged" to ""), p.steps.map { it.name to it.beside })
        assertEquals("Checked on GitHub: merged; else a session's word, or yours", p.checked)
        assertEquals(listOf("some" to "all", "ask" to null), p.picks.map { it.level.id to it.suggests?.id })
        assertEquals("you merged 14 fixes", reason(p.picks[0].why))
        assertEquals("#188", p.found.single().number)
        assertEquals(listOf("coupons") to listOf("copy"), p.watches.map { it.name } to p.leaves.map { it.name })
    }

    /** A name can say what it wants: the page says beside it whose step it is, and what is checked. */
    @Test
    fun aStepSaysWhatItsNameHides() {
        fun of(stage: String) = page(SetUpLists.page(stages = "[$stage]"))!!
        assertEquals("passes without you", of("""{"name":"your approval","group":"moving"}""").steps.single().beside)
        assertEquals("", of("""{"name":"your look","group":"yours"}""").steps.single().beside)
        assertEquals("only fix, copy; you, also by what you write", of("""{"name":"look","group":"yours","words":true,"kinds":["fix","copy"]}""").steps.single().beside)
        assertEquals("Nothing is checked on GitHub: it takes a session's word", of("""{"name":"checked on GitHub","group":"done"}""").checked)
        assertEquals("Checked on GitHub: a script of yours", of("""{"name":"live","group":"done","check":"script:x"}""").checked)
    }

    /** What this app can't show for what it is takes no yes. */
    @Test
    fun aPageWithSomethingUnknownIsNone() {
        val unknown = listOf(
            SetUpLists.page(more = ""","trusts":true"""),
            SetUpLists.page(stages = """[{"name":"x","group":"moving","runs":"rm"}]"""),
            SetUpLists.page(stages = """[{"name":"x","group":"soon"}]"""),
            // What it knows, but not as it knows it.
            SetUpLists.page(stages = """[{"name":"x","group":"moving","check":{"script":"x"}}]"""),
            SetUpLists.page(stages = """[{"name":"x","group":"yours","kinds":{"not":["fix"]}}]"""),
            SetUpLists.page(levels = SetUpLists.LEVELS.replace("\"does\":\"It does all.\"}", "\"does\":\"It does all.\",\"at_once\":true}")),
            SetUpLists.page(stages = """[{"name":"x","group":"yours","area":"moon"}]"""),
            SetUpLists.page(levels = SetUpLists.LEVELS.replace("\"kept\":false}", "\"kept\":false,\"limit\":5}")),
            // Other words than those the level has.
            SetUpLists.page(levels = SetUpLists.LEVELS.replace("It does some.", "It asks.")),
            // An area is missing.
            SetUpLists.page(levels = SetUpLists.LEVELS.substringBefore(",\n") + "]"),
        )
        for (p in unknown) assertNull(page(p), p)
        assertEquals(SetUpState.Ready, parseList(SetUpLists.text("""{"state":"soon"}""")).setUp!!.state)
    }

    private fun row(setup: String, assistant: String? = "shop-1") = settingUp(listOf(parseList(SetUpLists.text(setup, assistant = assistant))), null).single()

    @Test
    fun aRowSaysHowFarItIs() {
        assertEquals("Reading, then one page to approve" to false, row("""{"state":"reading"}""").run { line to heeds })
        assertEquals("Starting", row("""{"state":"reading"}""", assistant = null).line)
        assertEquals("Waits: its machine is offline" to true, row("""{"state":"reading","why":"its machine is offline"}""").run { line to heeds })
        assertEquals("Ready: one page for you to approve" to true, row(SetUpLists.ready()).run { line to heeds })
        assertEquals("No page: its session is gone" to true, row("""{"state":"failed","why":"its session is gone"}""").run { line to heeds })
        assertEquals(emptyList(), settingUp(listOf(parseList(SetUpLists.text("""{"state":"approved"}""", running = "on"))), null))
        assertEquals("failed it took long", parseHeads("""{"lists":[{"id":"a","rev":1,"setup":{"state":"failed","why":"it took long"}}]}""").single().setUp)
    }

    private val trust = """{"what":"trust","stops":false,"says":"Claude Code on mini doesn't trust the folder ~/git/shop yet."}"""
    private val plugin = """{"what":"plugin","stops":false,"says":"Starting also adds the plugin."}"""
    private fun checked(missing: String, prepare: String?): Checked =
        parseChecked("""{"project":"example/shop","profile":"a","machine":"mini","says":"online","has":true,"missing":[$missing]${prepare?.let { ""","prepare":$it""" }.orEmpty()}}""")

    /** A start is offered only with all of what it does first on the screen. */
    @Test
    fun aStartThatDoesSomethingUnsaidIsNotOffered() {
        assertNull(checked("$trust,$plugin", """{"trust":"~/git/shop","plugin":true}""").stop)
        assertNull(checked("", null).stop)
        val not = listOf(
            checked(trust, null), checked("", """{"trust":"~/git/shop"}"""), checked(trust, """{"trust":"~/git"}"""), checked(trust, """{"trust":7}"""),
            checked(trust, """{"trust":"~/git/shop","plugin":true}"""), checked(plugin, """{"plugin":false}"""), checked("", """{"runs":"x"}"""), checked("", """"all""""),
        )
        for (c in not) assertEquals("newer", c.stop?.what, c.toString())
        // A folder with something in its name that can't be seen shows as another.
        assertEquals("newer", checked(trust.replace("git/shop", "git/sh\u200Bop"), """{"trust":"~/git/sh\u200Bop"}""").stop?.what)
        // What nobody knows stops as well.
        assertEquals("moon", checked("""{"what":"moon","says":"?"}""", null).stop?.what)
    }

    @Test
    fun aRepositoryIsTypedOrPasted() {
        for (t in listOf("Example/Shop", " https://github.com/example/shop/issues/7 ", "git@github.com:example/shop.git")) assertEquals("example/shop", typedProject(t), t)
        for (t in listOf("shop", "a/b/c", "https://gitlab.com/a/b", "a/..", "-a/b")) assertNull(typedProject(t), t)
    }

    private fun session(project: String, at: Long, automated: Boolean = false, profile: String = "a") =
        FleetSession(sessionId = "$project$at", project = project, createdAt = at, profile = profile, automated = if (automated) Automated() else null)

    private fun list(id: String, running: String = "on", profile: String = "a"): OwnerList = parseList(SetUpLists.text("""{"state":"approved"}""", id, running = running, profile = profile))

    @Test
    fun theRepositoryWorkedInLastIsOffered() {
        val snap = Snapshot(
            machines = listOf(MachineInfo(name = "mini", repos = listOf(Repo("old", project = "example/old"), Repo("local")))),
            sessions = listOf(session("example/shop", 5), session("Example/Blog", 9), session("example/bot", 99, automated = true), session("", 100), session("example/work", 200, profile = "b")),
            serverCapabilities = listOf(ServerCapability.ASSISTANT_CHECK),
        )
        val mine = ProfileFilter.Only("a")
        assertEquals(listOf("example/blog", "example/shop", "example/bot", "example/old"), setUpRepos(snap, emptyList(), mine).map { it.project })
        assertEquals(SetUpOffer("example/blog", another = false), setUpOffer(snap, emptyList(), mine))
        assertEquals(SetUpOffer("example/shop", another = true), setUpOffer(snap, listOf(list("blog")), mine))
        // One that was turned off, and another profile's, count as none.
        assertEquals(SetUpOffer("example/blog", another = false), setUpOffer(snap, listOf(list("blog", "off"), list("blog", profile = "b")), mine))
        assertNull(setUpOffer(snap.copy(serverCapabilities = emptyList()), emptyList(), mine))
    }
}
