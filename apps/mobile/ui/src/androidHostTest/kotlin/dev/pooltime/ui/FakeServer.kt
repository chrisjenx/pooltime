package dev.pooltime.ui

import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.JsonObject
import app.cash.sqldelight.db.SqlDriver
import app.cash.sqldelight.driver.jdbc.sqlite.JdbcSqliteDriver
import dev.pooltime.core.coreModule
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.notify.Notifier
import dev.pooltime.core.notify.WaitingAlert
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.LastMessage
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.proto.TranscriptPage
import dev.pooltime.core.repo.FleetApiFactory
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.FileCache
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.SecureStore
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteChannel
import io.ktor.utils.io.writeStringUtf8
import kotlinx.coroutines.runBlocking
import org.koin.core.module.Module
import org.koin.dsl.module
import java.util.concurrent.CopyOnWriteArrayList

/**
 * A fleet server inside the test for the whole app ([PooltimeApp]): it streams [snapshot] and each
 * session's [transcripts], and notes what the app sends. Nothing leaves the process.
 */
class FakeServer(@Volatile var snapshot: Snapshot, private val transcripts: Map<String, List<TranscriptEntry>> = emptyMap()) {
    /** The commands that came, as `path body`. */
    val sent = CopyOnWriteArrayList<String>()

    /** Set to refuse every command with this message. */
    @Volatile
    var refusal: String? = null

    /** What the machine says of a command it took. */
    @Volatile
    var note: String? = null

    /** Sessions that take no answer to a dialog from here ([dev.pooltime.core.outbox.Outbox.NOT_AS_SHOWN]). */
    val turnsAway = CopyOnWriteArrayList<String>()

    /** The assistants' lists, as the server sends them, by id. */
    val lists = java.util.concurrent.ConcurrentSkipListMap<String, JsonObject>()

    /** Question [q] of list [id] is no longer asked, as after an answer. */
    fun closes(id: String, q: String) = lists.computeIfPresent(id) { _, l ->
        val asked = l["questions"] as JsonObject
        JsonObject(l + ("rev" to JsonPrimitive(rev(l) + 1)) + ("questions" to JsonObject(asked + (q to JsonObject((asked[q] as JsonObject) + ("open" to JsonPrimitive(false)))))))
    }

    private fun rev(l: JsonObject) = (l["rev"] as JsonPrimitive).content.toLong()

    /** What is missing for an assistant, as `assistants/check` answers. */
    @Volatile
    var checked = "{}"

    /** What was asked there. */
    val checks = CopyOnWriteArrayList<String>()

    /** What a start of an assistant gets, from its body: a status and a body. */
    @Volatile
    var starts: (JsonObject) -> Pair<HttpStatusCode, String> = { HttpStatusCode.NotFound to "{}" }

    /** What saying something to the page of a list, or stopping it, does: the path after the list's id, and the body. */
    @Volatile
    var setsUp: (id: String, path: String, body: JsonObject) -> Unit = { _, _, _ -> }

    /** The sessions the server says are a list's; without one, as an older server. */
    val its = java.util.concurrent.ConcurrentHashMap<String, List<String>>()

    /** What the answer to pausing or turning off waits for, and why its machine couldn't. */
    @Volatile
    var turnGate: kotlinx.coroutines.CompletableDeferred<Unit>? = null

    @Volatile
    var turnWaits: String? = null

    /** List [id] is [l] from now on, at a newer `rev`. */
    fun becomes(id: String, l: JsonObject) {
        lists[id] = JsonObject(l + ("rev" to JsonPrimitive((lists[id]?.let(::rev) ?: 0) + 1)))
    }

    /** What a peek of a session answers, whole (`types::Peek`); else its [lastSaid]. */
    val peeks = java.util.concurrent.ConcurrentHashMap<String, String>()

    /** What sessions said last. */
    val lastSaid = java.util.concurrent.ConcurrentHashMap<String, LastMessage>()

    @Volatile
    var refusalStatus = HttpStatusCode.InternalServerError

    /** The files on its machines, by path. */
    val files = java.util.concurrent.ConcurrentHashMap<String, ByteArray>()

    /** The files asked for: `machine path session`. */
    val filesRead = CopyOnWriteArrayList<String>()

    /** What sessions stand still at, by session id: the `prompts` of the server's answer. */
    val prompts = java.util.concurrent.ConcurrentHashMap<String, String>()

    /** What an answer to a prompt gets: its status and body; null breaks the connection. */
    @Volatile
    var promptReply: Pair<HttpStatusCode, String>? = HttpStatusCode.OK to """{"ok":true}"""

    /** Answers to prompts wait here until it is done. */
    @Volatile
    var promptGate: kotlinx.coroutines.CompletableDeferred<Unit>? = null

    /** As with an old agent: no session has a transcript. */
    @Volatile
    var noTranscripts = false
    private val streams = CopyOnWriteArrayList<ByteChannel>()

    /** Send every open stream [next], as the server does when the fleet changed. */
    fun push(next: Snapshot) {
        snapshot = next
        runBlocking { streams.filter { !it.isClosedForWrite }.forEach { it.event("snapshot", next.json()) } }
    }

    private fun Snapshot.json() = FleetJson.encodeToString(Snapshot.serializer(), this)

    private suspend fun ByteChannel.event(name: String, data: String) {
        writeStringUtf8("event: $name\ndata: $data\n\n")
        flush()
    }

    /** The connection to it is gone, until it is back. */
    @Volatile
    private var down = false

    /** And is back. */
    fun mend() {
        down = false
    }

    fun cut() {
        down = true
        streams.forEach { it.cancel(IllegalStateException("gone")) }
    }

    private val engine = MockEngine { req ->
        if (down) error("no way there")
        val path = req.url.encodedPath
        val json = headersOf(HttpHeaders.ContentType, "application/json")
        val stream = headersOf(HttpHeaders.ContentType, "text/event-stream")
        when {
            path.endsWith("/events") -> respond(ByteChannel().also { streams += it; it.event("snapshot", snapshot.json()) }, HttpStatusCode.OK, stream)
            path.endsWith("/transcript") && !noTranscripts -> {
                val page = TranscriptPage(transcripts[path.split('/').let { it[it.size - 2] }].orEmpty(), after = 1)
                respond(ByteChannel().also { it.event("history", FleetJson.encodeToString(TranscriptPage.serializer(), page)) }, HttpStatusCode.OK, stream)
            }
            path.endsWith("/sessions") -> respond(snapshot.json(), HttpStatusCode.OK, json)
            path.endsWith("/fleet/v1/lists") -> respond(lists.entries.joinToString(",", "{\"lists\":[", "]}") { (id, l) -> "{\"id\":\"$id\",\"rev\":${rev(l)}${l["setup"]?.let { s -> ",\"setup\":{\"state\":${(s as JsonObject)["state"]}}" }.orEmpty()}${its[id]?.takeIf { (l["about"] as? JsonObject)?.get("running")?.toString() != "\"off\"" }?.let { s -> s.joinToString(",", ",\"sessions\":[", "]") { "\"$it\"" } }.orEmpty()}}" }, HttpStatusCode.OK, json)
            "/fleet/v1/lists/" in path && req.method == HttpMethod.Get -> lists[path.substringAfterLast('/')]?.let { respond(it.toString(), HttpStatusCode.OK, json) } ?: respond("{}", HttpStatusCode.NotFound, json)
            path.endsWith("/assistants/check") -> respond(checked.also { checks += (req.body as io.ktor.http.content.TextContent).text }, HttpStatusCode.OK, json)
            path.endsWith("/fleet/v1/assistants") -> {
                val body = (req.body as io.ktor.http.content.TextContent).text
                sent += "/assistants $body"
                val (status, text) = starts(FleetJson.parseToJsonElement(body) as JsonObject)
                respond(text, status, json)
            }
            "/setup/" in path || "/fleet/v1/lists/" in path && '/' !in path.substringAfter("/lists/") -> {
                val body = (req.body as io.ktor.http.content.TextContent).text
                sent += path.substringAfter("/fleet/v1") + " " + body
                val id = path.substringAfter("/lists/").substringBefore('/')
                refusal?.let { respond("{\"error\":\"$it\"}", refusalStatus, json) } ?: run {
                    setsUp(id, path.substringAfter("/lists/$id"), FleetJson.parseToJsonElement(body) as JsonObject)
                    turnGate?.await()
                    respond("{\"rev\":${lists[id]?.let(::rev) ?: 99}${turnWaits?.let { ",\"waits\":\"$it\"" }.orEmpty()}}", HttpStatusCode.OK, json)
                }
            }
            "/fleet/v1/lists/" in path -> {
                sent += path.substringAfter("/fleet/v1") + " " + (req.body as io.ktor.http.content.TextContent).text
                val parts = path.substringAfter("/lists/").split('/')
                val about = FleetJson.parseToJsonElement((req.body as io.ktor.http.content.TextContent).text).let { (it as JsonObject)["about"] as? JsonPrimitive }
                // As the real one reads it.
                if (about != null && !(about.isString && Regex("R[0-9]+").matches(about.content))) respond("{\"error\":\"no such request\"}", HttpStatusCode.UnprocessableEntity, json)
                else refusal?.let { respond("{\"error\":\"$it\"}", refusalStatus, json) } ?: run {
                    if (parts[1] == "questions") closes(parts[0], parts[2])
                    respond("{\"rev\":${rev(lists.getValue(parts[0]))}}", HttpStatusCode.OK, json)
                }
            }
            "/files/" in path -> files[req.url.parameters["path"].also { filesRead += "${path.substringAfter("/files/")} $it ${req.url.parameters["session"]}" }]?.let { respond(it, HttpStatusCode.OK) }
                ?: respond("""{"error":"no such file"}""", HttpStatusCode.NotFound, json)
            path.endsWith("/prompt") && req.method == HttpMethod.Get ->
                respond("""{"prompts":[${prompts[path.split('/').let { it[it.size - 2] }].orEmpty()}]}""", HttpStatusCode.OK, json)
            path.endsWith("/prompt") -> {
                sent += path.substringAfter("/fleet/v1") + " " + (req.body as io.ktor.http.content.TextContent).text
                promptGate?.await()
                val (status, text) = promptReply ?: error("the connection broke")
                respond(text, status, json)
            }
            path.endsWith("/peek") -> {
                val id = path.split('/').let { it[it.size - 2] }
                val last = lastSaid[id]?.let { FleetJson.encodeToString(LastMessage.serializer(), it) }
                respond("""{"machine":"mini-1","result":{"ok":true,"peek":${peeks[id] ?: """{"last":$last}"""}}}""", HttpStatusCode.OK, json)
            }
            req.method == HttpMethod.Post && "/sessions/" in path -> {
                sent += path.substringAfter("/fleet/v1") + " " + (req.body as io.ktor.http.content.TextContent).text
                if (turnsAway.any { "/sessions/$it/reply" in path }) respond("""{"error":"it asks something else","code":"not_as_shown"}""", HttpStatusCode.Conflict, json)
                else refusal?.let { respond("""{"error":"$it"}""", refusalStatus, json) }
                    ?: respond("""{"machine":"mini-1","result":{"ok":true${note?.let { ""","error":"$it"""" }.orEmpty()}}}""", HttpStatusCode.OK, json)
            }
            else -> respond("""{"error":"not here"}""", HttpStatusCode.NotFound, json)
        }
    }

    /** The app's own bindings, joined to this server, over memory. */
    fun modules(theme: ThemeMode = ThemeMode.Light): List<Module> {
        val store = MemoryStore()
        CredentialStore(store).save(Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin"))
        dev.pooltime.core.repo.SettingsRepository(dev.pooltime.core.store.Preferences(store)).run {
            setTheme(theme)
            setHaptics(false)
        }
        return listOf(
            coreModule,
            module {
                single<SecureStore> { store }
                single<FileCache> { MemoryFileCache() }
                single<Notifier> { Quiet }
                single<SqlDriver> { JdbcSqliteDriver(JdbcSqliteDriver.IN_MEMORY).also { PooltimeDb.Schema.create(it) } }
                single<FleetApiFactory> { FleetApiFactory { s, _, t -> FleetApi(engine, s, t) } }
            },
        )
    }

    private object Quiet : Notifier {
        override fun waiting(alert: WaitingAlert) {}
        override fun clear(sessionId: String) {}
        override fun clearAllBut(waiting: Set<String>) {}
        override fun clearFinished() {}
    }
}
