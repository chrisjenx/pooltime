package dev.pooltime.core.net

import io.ktor.http.fromHttpToGmtDate
import dev.pooltime.core.outbox.After
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.ShownQuestion
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.ErrorBody
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.proto.JoinResponse
import dev.pooltime.core.proto.LastMessage
import dev.pooltime.core.proto.ListAnswerRequest
import dev.pooltime.core.proto.ListChanged
import dev.pooltime.core.proto.ListMessageRequest
import dev.pooltime.core.proto.MoveRecord
import dev.pooltime.core.proto.MoveRequest
import dev.pooltime.core.proto.MoveStarted
import dev.pooltime.core.proto.PROTOCOL_VERSION
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.proto.Peek
import dev.pooltime.core.proto.PermissionPrompt
import dev.pooltime.core.proto.PromptAnswer
import dev.pooltime.core.proto.PromptList
import dev.pooltime.core.proto.RewindOutcome
import dev.pooltime.core.proto.RewindPoints
import dev.pooltime.core.proto.RewindRequest
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.VERSION_HEADER
import dev.pooltime.core.proto.Weights
import dev.pooltime.core.proto.FileList
import dev.pooltime.core.proto.TranscriptPage
import dev.pooltime.core.proto.TranscriptPush
import dev.pooltime.core.proto.UploadCreate
import dev.pooltime.core.proto.UploadStatus
import io.ktor.client.plugins.onUpload
import io.ktor.http.content.ByteArrayContent
import dev.pooltime.core.proto.TunnelGrant
import dev.pooltime.core.proto.TunnelRequest
import io.ktor.client.plugins.websocket.DefaultClientWebSocketSession
import io.ktor.client.plugins.websocket.WebSockets
import io.ktor.client.plugins.websocket.webSocketSession
import io.ktor.client.statement.readRawBytes
import io.ktor.client.HttpClient
import io.ktor.client.engine.HttpClientEngine
import io.ktor.client.plugins.HttpTimeout
import io.ktor.client.plugins.HttpTimeoutConfig
import io.ktor.client.plugins.timeout
import io.ktor.client.request.HttpRequestBuilder
import io.ktor.client.request.header
import io.ktor.client.request.prepareRequest
import io.ktor.client.request.request
import io.ktor.client.request.setBody
import io.ktor.client.request.url
import io.ktor.client.statement.HttpResponse
import io.ktor.client.statement.bodyAsChannel
import io.ktor.client.statement.bodyAsText
import io.ktor.http.ContentType
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.contentType
import io.ktor.http.decodeURLPart
import io.ktor.http.encodeURLParameter
import io.ktor.http.encodeURLPathPart
import io.ktor.http.isSuccess
import io.ktor.utils.io.readUTF8Line
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * A file from a machine, and where it really is when the agent found it elsewhere than asked. When
 * only another machine had it, [machine] and the [session] there that it was read for. [size] is the
 * whole file's when a part of it was asked for (null: an older agent sent the whole file).
 */
class FetchedFile(val bytes: ByteArray, val at: String?, val machine: String? = null, val session: String? = null, val size: Long? = null)

/** The fleet server's HTTP API as a view uses it (`src/fleet/view/client.rs`). */
class FleetApi(
    engine: HttpClientEngine,
    baseUrl: String,
    private val token: String?,
) {
    val baseUrl: String = baseUrl.trimEnd('/')

    internal val http: HttpClient = HttpClient(engine) {
        expectSuccess = false
        // Only the connect timeout is client-wide; each call sets its own request timeout, so a
        // default can never cut the endless live stream.
        install(HttpTimeout) { connectTimeoutMillis = CONNECT_TIMEOUT }
        // Port tunnels: one websocket per TCP connection the phone accepts. The server pings every
        // 20 s; these pings keep a quiet tunnel alive through proxies from this side too.
        install(WebSockets) { pingIntervalMillis = TUNNEL_PING }
    }

    fun close() = http.close()

    private fun HttpRequestBuilder.fleet(method: HttpMethod, path: String) {
        this.method = method
        url("$baseUrl/fleet/v1$path")
        header(VERSION_HEADER, PROTOCOL_VERSION.toString())
        token?.let { header(HttpHeaders.Authorization, "Bearer $it") }
    }

    internal suspend fun <T> call(block: suspend () -> T): T = try {
        block()
    } catch (e: CancellationException) {
        throw e
    } catch (e: ApiError) {
        throw e
    } catch (e: Throwable) {
        throw mapNetworkError(e)
    }

    /** Redeem a join code (no token yet). */
    suspend fun join(code: JoinCode): JoinResponse = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/join")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(FleetJson.encodeToString(JoinRequest.serializer(), JoinRequest(code.code)))
        }
        if (!resp.status.isSuccess()) {
            val msg = errorText(resp)
            throw if (resp.status.value == 403) ApiError.Forbidden("The server refused the join code: $msg") else statusError(resp.status.value, msg)
        }
        decode(resp.bodyAsText(), JoinResponse.serializer())
    }

    suspend fun snapshot(): Snapshot = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/sessions")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), Snapshot.serializer())
    }

    /**
     * The live stream: each `snapshot` event, until the connection ends. The read timeout catches a
     * dead connection (servers send a keepalive comment while idle; older ones simply reconnect).
     * A channel flow: Ktor may run the body on another dispatcher than the collector's.
     */
    fun events(): Flow<Snapshot> = channelFlow {
        call {
            http.prepareRequest {
                fleet(HttpMethod.Get, "/events")
                timeout {
                    requestTimeoutMillis = HttpTimeoutConfig.INFINITE_TIMEOUT_MS
                    socketTimeoutMillis = EVENTS_IDLE_TIMEOUT
                }
            }.execute { resp ->
                checked(resp)
                val ch = resp.bodyAsChannel()
                val parser = SseParser()
                while (true) {
                    val line = ch.readUTF8Line() ?: break
                    for (ev in parser.push(line + "\n")) {
                        if (ev.event == "snapshot") send(decode(ev.data, Snapshot.serializer()))
                    }
                }
            }
        }
    }

    /**
     * A session's live transcript: the newest page (or, with [after], what came since), then each
     * batch as the session writes it. Like [events], ends when the connection does.
     */
    fun transcript(sessionId: String, after: Long? = null): Flow<TranscriptEvent> = channelFlow {
        call {
            http.prepareRequest {
                fleet(HttpMethod.Get, "/sessions/${seg(sessionId)}/transcript" + (after?.let { "?after=$it" } ?: ""))
                timeout {
                    requestTimeoutMillis = HttpTimeoutConfig.INFINITE_TIMEOUT_MS
                    socketTimeoutMillis = EVENTS_IDLE_TIMEOUT
                }
            }.execute { resp ->
                checked(resp)
                val ch = resp.bodyAsChannel()
                val parser = SseParser()
                while (true) {
                    val line = ch.readUTF8Line() ?: break
                    for (ev in parser.push(line + "\n")) {
                        when (ev.event) {
                            "history" -> send(TranscriptEvent.History(decode(ev.data, TranscriptPage.serializer())))
                            "entries" -> send(TranscriptEvent.Entries(decode(ev.data, TranscriptPush.serializer())))
                        }
                    }
                }
            }
        }
    }

    /** Older entries ending at [before], or a subagent's transcript ([agent]). */
    suspend fun transcriptPage(sessionId: String, before: Long? = null, agent: String? = null, limit: Int? = null): TranscriptPage = call {
        val q = listOfNotNull(before?.let { "before=$it" }, agent?.let { "agent=${it.encodeURLParameter()}" }, limit?.let { "limit=$it" })
        val resp = http.request {
            fleet(HttpMethod.Get, "/sessions/${seg(sessionId)}/transcript_page" + (if (q.isEmpty()) "" else "?" + q.joinToString("&")))
            timeout { requestTimeoutMillis = COMMAND_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), TranscriptPage.serializer())
    }

    /** Files in the session's folder whose path contains [query] (for `@` mentions). */
    suspend fun files(sessionId: String, query: String): List<String> = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/sessions/${seg(sessionId)}/files?q=${query.encodeURLParameter()}")
            timeout { requestTimeoutMillis = COMMAND_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), FileList.serializer()).files
    }

    /**
     * A file on [machine] (only under its repos, temp folders and session folders, up to 25 MiB,
     * plus what the transcript of [session], when given, names). A proxy in front of the server may
     * limit requests per second (a page's assets come in a burst): a 429 is retried after its
     * `Retry-After` (at most [FILE_RETRIES] times).
     */
    suspend fun file(machine: String, path: String, session: String = ""): ByteArray = fileAt(machine, path, session).bytes

    /**
     * [file], and where the file really is when the agent found it elsewhere than [path] (a name in
     * the session's folder that the session wrote in another one, or on another machine); older servers never say.
     * With [offset] and [len], only that part of it, and [FetchedFile.size]: APKs, videos and pictures
     * may be larger in parts than whole.
     */
    suspend fun fileAt(machine: String, path: String, session: String = "", offset: Long? = null, len: Long? = null): FetchedFile = call {
        var tries = 0
        var resp: HttpResponse
        val query = "path=${path.encodeURLParameter()}" + (if (session.isEmpty()) "" else "&session=${session.encodeURLParameter()}") +
            (offset?.let { "&offset=$it&len=${len ?: 0}" } ?: "")
        while (true) {
            resp = http.request {
                fleet(HttpMethod.Get, "/files/${seg(machine)}?$query")
                timeout { requestTimeoutMillis = COMMAND_TIMEOUT }
            }
            if (resp.status.value != 429 || tries >= FILE_RETRIES) break
            tries++
            val wait = retryAfterMs(resp.headers[HttpHeaders.RetryAfter], dev.pooltime.core.util.nowMs()) ?: (500L shl tries)
            kotlinx.coroutines.delay(wait)
        }
        val ok = checked(resp)
        fun said(header: String) = ok.headers[header]?.let { runCatching { it.decodeURLPart() }.getOrNull() }?.takeIf { it.isNotBlank() }
        FetchedFile(ok.readRawBytes(), said(FILE_PATH_HEADER), said(FILE_MACHINE_HEADER), said(FILE_SESSION_HEADER), ok.headers[FILE_SIZE_HEADER]?.toLongOrNull())
    }

    suspend fun dispatch(
        repo: String,
        name: String,
        prompt: String,
        machine: String? = null,
        subdir: String? = null,
        images: List<PastedImage> = emptyList(),
        /** The Claude Code profile to start in; null for the machine's default (and older servers). */
        profile: String? = null,
        /** No project: a new folder of the session's own ([repo] empty, no [subdir]). */
        folder: Boolean = false,
        /** The model to start on (`sonnet`); null for the profile's (and older servers). */
        model: String? = null,
        /** The effort to start with (`low`); null for the profile's (and older servers). */
        effort: String? = null,
    ): CommandOutcome = command(
        "/dispatch",
        FleetJson.encodeToString(
            DispatchRequest.serializer(),
            DispatchRequest(repo, subdir.takeUnless { folder }, name, prompt, machine, false, images, profile, folder.takeIf { it }, model, effort),
        ),
        timeoutMs = START_TIMEOUT,
    )

    suspend fun stop(sessionId: String) = command("/sessions/${seg(sessionId)}/stop", null)
    suspend fun remove(sessionId: String) = command("/sessions/${seg(sessionId)}/remove", null)
    suspend fun pin(sessionId: String, pinned: Boolean) =
        command("/sessions/${seg(sessionId)}/pin", buildJsonObject { put("pinned", pinned) }.toString())

    /** Tag the session automated, or untag it (servers with [dev.pooltime.core.proto.ServerCapability.AUTOMATED]). */
    suspend fun setAutomated(sessionId: String, automated: Boolean): CommandOutcome =
        command("/sessions/${seg(sessionId)}/automated", buildJsonObject { put("automated", automated) }.toString())

    /**
     * Dismiss the flag the session shows ([dev.pooltime.core.proto.NeedsYou]), raised at [since]: the
     * server leaves another one that shows by now (older servers dismiss whichever does).
     */
    suspend fun dismissFlag(sessionId: String, since: Long): CommandOutcome =
        command("/sessions/${seg(sessionId)}/needs-you", buildJsonObject {
            put("dismiss", true)
            put("since", since)
        }.toString())

    /** The owner saw the session's news ([dev.pooltime.core.proto.SessionNews]), up to the one told at [at]. */
    suspend fun seeNews(sessionId: String, at: Long): CommandOutcome =
        command("/sessions/${seg(sessionId)}/news", buildJsonObject { put("seen", at) }.toString())

    /**
     * The owner began to answer the question dialog [dialog] of the session here, so no assistant closes it
     * under them. Only the ids go, never what is picked. An older server doesn't know the route.
     */
    suspend fun answerBegun(sessionId: String, dialog: String): Unit = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/dialogs/begun")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(buildJsonObject {
                put("session", sessionId)
                put("dialog", dialog)
            }.toString())
        }
        if (resp.status.value != 404) checked(resp)
    }

    suspend fun rename(sessionId: String, name: String): CommandOutcome {
        require(name.isNotBlank()) { "a session name cannot be empty" }
        return command("/sessions/${seg(sessionId)}/rename", buildJsonObject { put("name", name.trim()) }.toString())
    }

    /**
     * Send [text] as the session's next message. With [sendId], a server and machine that list
     * [dev.pooltime.core.proto.Capability.REPLY_ONCE] deliver it once however often it is sent;
     * [triedMsAgo] says how long ago it was first tried. [dialog] and [answers]: the open question
     * it is for, and the answer to each of its questions ([text] is what older ones go by).
     * [after]: the session's last message, which the one answer is for.
     */
    suspend fun reply(
        sessionId: String,
        text: String,
        images: List<PastedImage> = emptyList(),
        sendId: String? = null,
        triedMsAgo: Long? = null,
        dialog: String? = null,
        answers: List<DialogAnswer>? = null,
        shown: List<ShownQuestion>? = null,
        after: After? = null,
    ): CommandOutcome {
        require(text.isNotBlank()) { "a reply cannot be empty" }
        return command(
            "/sessions/${seg(sessionId)}/reply",
            FleetJson.encodeToString(ReplyRequest.serializer(), ReplyRequest(text, images, sendId, triedMsAgo, dialog, answers, shown, after)),
        )
    }

    /** The session's last message, whole, as its machine has it now; null when that isn't known. */
    suspend fun lastMessage(sessionId: String): LastMessage? = command("/sessions/${seg(sessionId)}/peek", """{"tools":1}""", PEEK_TIMEOUT).result.peek?.last

    /** What the session shows now, with what it showed and its plan; null when that isn't known. */
    suspend fun peek(sessionId: String): Peek? = command("/sessions/${seg(sessionId)}/peek", """{"tools":1,"shown":true}""", PEEK_TIMEOUT).result.peek

    /**
     * The permission prompts of the session that can be answered from here, the oldest first. No error
     * of this says anything of what they ask.
     */
    suspend fun prompts(sessionId: String): List<PermissionPrompt> = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/sessions/${seg(sessionId)}/prompt")
            timeout { requestTimeoutMillis = PROMPT_TIMEOUT }
        }
        decodeQuietly(checked(resp).bodyAsText(), PromptList.serializer()).prompts
    }

    /**
     * Allow or deny (with [words], if any) exactly the prompt [id] with this [digest]. Returns only
     * once the session took it; sent at most once, and when it fails without an answer the session
     * may have it all the same. It isn't tried for long where there is no connection: it must not
     * arrive when its owner has put the phone away.
     */
    suspend fun answerPrompt(sessionId: String, id: String, digest: String, allow: Boolean, words: String? = null) = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/sessions/${seg(sessionId)}/prompt")
            timeout {
                requestTimeoutMillis = COMMAND_TIMEOUT
                connectTimeoutMillis = PROMPT_CONNECT_TIMEOUT
            }
            contentType(ContentType.Application.Json)
            setBody(FleetJson.encodeToString(PromptAnswer.serializer(), PromptAnswer(id, digest, if (allow) "allow" else "deny", words.takeIf { !allow })))
        }
        // Anything but a plain yes is no yes.
        if (!decodeQuietly(checked(resp).bodyAsText(), PromptTaken.serializer()).ok) throw ApiError.DecodeQuietly()
    }

    /** The assistants' lists there are, as JSON ([dev.pooltime.core.lists.parseHeads]). No error of these says what is on one. */
    suspend fun lists(): String = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/lists")
            timeout { requestTimeoutMillis = LIST_TIMEOUT }
        }
        checked(resp).bodyAsText()
    }

    /** All of list [id], as JSON ([dev.pooltime.core.lists.parseList]). */
    suspend fun list(id: String): String = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/lists/${seg(id)}")
            timeout { requestTimeoutMillis = LIST_TIMEOUT }
        }
        checked(resp).bodyAsText()
    }

    /**
     * Answer [question] of list [id] with option [picked] (from 1) or [words]. [shown] is what its owner
     * had before them: refused (409) when the question isn't just that. The list's `rev` with it.
     */
    suspend fun answerQuestion(id: String, question: String, shown: JsonObject, picked: Int?, words: String?): Long =
        onList(id, "/questions/${seg(question)}/answer", ListAnswerRequest(shown, picked, words), ListAnswerRequest.serializer())

    /** Say [text] to the assistant of list [id], perhaps [about] one of its requests (`R12`); with the same [sendId] it is there once however often it is sent. */
    suspend fun tellAssistant(id: String, text: String, sendId: String, about: String? = null): Long =
        onList(id, "/messages", ListMessageRequest(text, sendId, about), ListMessageRequest.serializer())

    /** What starting an assistant would do and what is missing for it ([dev.pooltime.core.lists.parseChecked]). It starts and changes nothing. */
    suspend fun checkAssistant(body: JsonObject): String = post("/assistants/check", body, COMMAND_TIMEOUT)

    /** Start an assistant; the server answers once its session is there. That goes on when this call doesn't. */
    suspend fun startAssistant(body: JsonObject): String = post("/assistants", body, START_TIMEOUT)

    /** Something its owner does to the assistant of list [id]: `/setup/approve`, `/setup/wrong`, or what it is turned to. */
    suspend fun setUp(id: String, path: String, body: JsonObject): String = post("/lists/${seg(id)}$path", body, COMMAND_TIMEOUT)

    private suspend fun post(path: String, body: JsonObject, timeoutMs: Long): String = call {
        val resp = http.request {
            fleet(HttpMethod.Post, path)
            timeout {
                requestTimeoutMillis = timeoutMs
                if (timeoutMs > COMMAND_TIMEOUT) socketTimeoutMillis = timeoutMs
            }
            contentType(ContentType.Application.Json)
            setBody(body.toString())
        }
        checked(resp).bodyAsText()
    }

    private suspend fun <T> onList(id: String, path: String, body: T, s: kotlinx.serialization.KSerializer<T>): Long = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/lists/${seg(id)}$path")
            timeout { requestTimeoutMillis = LIST_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(FleetJson.encodeToString(s, body))
        }
        decodeQuietly(checked(resp).bodyAsText(), ListChanged.serializer()).rev
    }

    /**
     * Change the session's model and/or effort ([model] `sonnet`, [effort] `low`; null keeps one,
     * `default` goes back to the profile's). The answer's `result.modelChange` says when it applies
     * ([dev.pooltime.core.proto.ModelChange]); a refusal or failure is an [ApiError.Server] with the
     * agent's text.
     */
    suspend fun setModel(sessionId: String, model: String?, effort: String?): CommandOutcome {
        require(model != null || effort != null) { "a model change needs a model or an effort" }
        return command(
            "/sessions/${seg(sessionId)}/model",
            buildJsonObject {
                put("model", model)
                put("effort", effort)
            }.toString(),
        )
    }

    /** The prompts the session can be rewound to, and whether its machine can rewind at all. */
    suspend fun rewindPoints(sessionId: String): RewindPoints = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/sessions/${seg(sessionId)}/rewind-points")
            timeout { requestTimeoutMillis = COMMAND_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), RewindPoints.serializer())
    }

    /**
     * Rewind the session (or, with `dryRun`, say what would change). A real rewind stops the
     * session, restores and cuts, and starts it again: the server waits up to about 9 minutes for it,
     * so this waits [REWIND_TIMEOUT]. A refusal or failure is an [ApiError.Server] with the agent's text.
     */
    suspend fun rewind(sessionId: String, req: RewindRequest): RewindOutcome {
        val out = command(
            "/sessions/${seg(sessionId)}/rewind",
            FleetJson.encodeToString(RewindRequest.serializer(), req),
            timeoutMs = if (req.dryRun) COMMAND_TIMEOUT else REWIND_TIMEOUT,
        )
        return out.result.rewind ?: throw ApiError.Server(200, "${out.machine}: the agent sent no rewind result")
    }

    /**
     * Move the session to another machine ([to]: a machine's name, `@remote` or `@local`). The server
     * answers at once with the move's id; the move itself shows in the session's `moving`. A refusal
     * (offline, already there, can't take it) is an [ApiError.Server] saying why.
     */
    suspend fun move(sessionId: String, to: String, force: Boolean = false): MoveStarted {
        require(to.isNotBlank()) { "a move needs a machine to go to" }
        return moveCall(sessionId, MoveRequest(to.trim(), force))
    }

    private suspend fun moveCall(sessionId: String, req: MoveRequest): MoveStarted = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/sessions/${seg(sessionId)}/move")
            timeout { requestTimeoutMillis = COMMAND_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(FleetJson.encodeToString(MoveRequest.serializer(), req))
        }
        decode(checked(resp).bodyAsText(), MoveStarted.serializer())
    }

    /** Give the move up while it can be (the session stays where it was); refused once committed. */
    suspend fun abortMove(moveId: String): MoveRecord = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/moves/${seg(moveId)}/abort")
            timeout { requestTimeoutMillis = COMMAND_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), MoveRecord.serializer())
    }

    /** A command the server hands to an agent; a failed agent result becomes an [ApiError.Server]. */
    private suspend fun command(path: String, body: String?, timeoutMs: Long = COMMAND_TIMEOUT): CommandOutcome = call {
        val resp = http.request {
            fleet(HttpMethod.Post, path)
            timeout {
                requestTimeoutMillis = timeoutMs
                // The answer comes in one piece after minutes of silence: no idle cut-off before it
                // (iOS would otherwise give up after a minute).
                if (timeoutMs > COMMAND_TIMEOUT) socketTimeoutMillis = timeoutMs
            }
            if (body != null) {
                contentType(ContentType.Application.Json)
                setBody(body)
            }
        }
        val out = decode(checked(resp).bodyAsText(), CommandOutcome.serializer())
        if (!out.result.ok) {
            throw ApiError.Server(200, "${out.machine}: ${out.result.error ?: "the command failed"}")
        }
        out
    }

    /**
     * Start uploading a file to the session's folder on its machine (`docs/fleet.md`, Uploads): the
     * server answers with the upload's id, its chunk size, and which chunks it has (none yet).
     */
    suspend fun createUpload(sessionId: String, name: String, size: Long, sha256: String, mime: String): UploadStatus = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/sessions/${seg(sessionId)}/uploads")
            timeout { requestTimeoutMillis = UPLOAD_CALL_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(FleetJson.encodeToString(UploadCreate.serializer(), UploadCreate(name, size, sha256, mime)))
        }
        decode(checked(resp).bodyAsText(), UploadStatus.serializer())
    }

    /**
     * One chunk of an upload, as raw bytes (sending one again is fine). A proxy in front may cut any
     * request after a minute, so only an idle connection is given up on here, not a slow one.
     */
    suspend fun putUploadChunk(uploadId: String, index: Int, bytes: ByteArray, onSent: ((Long) -> Unit)? = null): Unit = call {
        val resp = http.request {
            fleet(HttpMethod.Put, "/uploads/${seg(uploadId)}/chunks/$index")
            timeout {
                requestTimeoutMillis = CHUNK_TIMEOUT
                socketTimeoutMillis = CHUNK_IDLE_TIMEOUT
            }
            if (onSent != null) onUpload { sent, _ -> onSent(sent) }
            setBody(ByteArrayContent(bytes, ContentType.Application.OctetStream))
        }
        checked(resp)
        Unit
    }

    /** Which chunks the server has (for a resume), and where the upload stands. */
    suspend fun uploadStatus(uploadId: String): UploadStatus = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/uploads/${seg(uploadId)}")
            timeout { requestTimeoutMillis = UPLOAD_CALL_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), UploadStatus.serializer())
    }

    /**
     * Every chunk is in: the server checks the whole file and has the machine fetch it. The answer is
     * [UploadState.Done] with the file's path, or (202) [UploadState.Fetching] while the machine is
     * still at it: call again.
     */
    suspend fun finishUpload(uploadId: String): UploadStatus = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/uploads/${seg(uploadId)}/finish")
            timeout { requestTimeoutMillis = UPLOAD_FINISH_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), UploadStatus.serializer())
    }

    /** Cancel an upload: the server drops what it has. */
    suspend fun deleteUpload(uploadId: String): Unit = call {
        val resp = http.request {
            fleet(HttpMethod.Delete, "/uploads/${seg(uploadId)}")
            timeout { requestTimeoutMillis = UPLOAD_CALL_TIMEOUT }
        }
        checked(resp)
        Unit
    }

    /** A grant for one tunnel to [port] on [machine] (`POST /fleet/v1/tunnels`). */
    suspend fun tunnelGrant(machine: String, port: Int, sessionId: String?, anyPort: Boolean): TunnelGrant = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/tunnels")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(FleetJson.encodeToString(TunnelRequest.serializer(), TunnelRequest(machine, port, sessionId, anyPort)))
        }
        decode(checked(resp).bodyAsText(), TunnelGrant.serializer())
    }

    /** The view's websocket of tunnel [id]: binary frames are the TCP bytes, both ways. */
    suspend fun tunnelSocket(id: String): DefaultClientWebSocketSession = call {
        http.webSocketSession {
            method = HttpMethod.Get
            url(wsUrl("$baseUrl/fleet/v1/tunnels/${seg(id)}/view"))
            header(VERSION_HEADER, PROTOCOL_VERSION.toString())
            token?.let { header(HttpHeaders.Authorization, "Bearer $it") }
        }
    }

    /** `GET /fleet/v1/weights`: every project's weight, what it is seen to cost, and suggestions. */
    suspend fun weights(): Weights = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/weights")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), Weights.serializer())
    }

    /**
     * `POST /fleet/v1/weights` (admin tokens): set [project]'s weight to a class (`heavy`, `medium`,
     * `light`), or with null clear it back to medium. Answers the whole list as it is now.
     */
    suspend fun setWeight(project: String, weightClass: String?): Weights =
        postWeight(project, weightClass?.let { JsonPrimitive(it) } ?: JsonNull)

    /** As above, with a number (1 light … 3 heavy). */
    suspend fun setWeight(project: String, weight: Double): Weights = postWeight(project, JsonPrimitive(weight))

    private suspend fun postWeight(project: String, weight: JsonElement): Weights {
        require(project.isNotBlank()) { "a project cannot be empty" }
        return postWeightBody(project, weight)
    }

    private suspend fun postWeightBody(project: String, weight: JsonElement): Weights = call {
        val body = buildJsonObject {
            put("project", project)
            put("weight", weight)
        }.toString()
        val resp = http.request {
            fleet(HttpMethod.Post, "/weights")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(body)
        }
        decode(checked(resp).bodyAsText(), Weights.serializer())
    }

    /** The app that belongs to the server's release; null from a server that offers none. */
    suspend fun appOffer(): dev.pooltime.core.update.AppAnswer? = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/app")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
        }
        // One from before it handed out apps.
        if (resp.status.value == 404) return@call null
        decode(checked(resp).bodyAsText(), dev.pooltime.core.update.AppAnswer.serializer())
    }

    /** At most [len] bytes of the app of [version] from [offset], with its whole size. */
    suspend fun appPart(version: String, offset: Long, len: Long): FetchedFile = call {
        val ok = checked(
            http.request {
                fleet(HttpMethod.Get, "/app/${seg(version)}?offset=$offset&len=$len")
                timeout { requestTimeoutMillis = COMMAND_TIMEOUT }
            },
        )
        FetchedFile(ok.readRawBytes(), at = null, size = ok.headers[FILE_SIZE_HEADER]?.toLongOrNull())
    }

    /** `GET /fleet/v1/push`: whether the server sends pushes, and Android's Firebase identifiers. */
    suspend fun pushConfig(): dev.pooltime.core.push.PushConfig = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/push")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
        }
        decode(checked(resp).bodyAsText(), dev.pooltime.core.push.PushConfig.serializer())
    }

    /**
     * Register this device's push token for this view (stored even while push is off on the server),
     * with what it wants to be notified of. The settings as the server kept them (it echoes them
     * back), or null: a server from before notification settings ignores them and answers without.
     */
    suspend fun pushRegister(
        token: String,
        platform: String,
        prefs: dev.pooltime.core.repo.NotificationPrefs? = null,
        caps: dev.pooltime.core.push.PushCaps? = null,
    ): JsonObject? = call {
        val body = kotlinx.serialization.json.buildJsonObject {
            put("token", kotlinx.serialization.json.JsonPrimitive(token))
            put("platform", kotlinx.serialization.json.JsonPrimitive(platform))
            prefs?.let { put("prefs", dev.pooltime.core.push.pushPrefsJson(it, caps)) }
        }.toString()
        val resp = http.request {
            fleet(HttpMethod.Post, "/push/register")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(body)
        }
        val text = checked(resp).bodyAsText()
        echoedPrefs(text)
    }

    /**
     * `POST /fleet/v1/push/prefs`: this device's notification settings; 404 when the server has no
     * such device. The settings as the server kept them (null when it answered without).
     */
    suspend fun pushPrefs(token: String, prefs: dev.pooltime.core.repo.NotificationPrefs, caps: dev.pooltime.core.push.PushCaps? = null): JsonObject? = call {
        val body = kotlinx.serialization.json.buildJsonObject {
            put("token", kotlinx.serialization.json.JsonPrimitive(token))
            put("prefs", dev.pooltime.core.push.pushPrefsJson(prefs, caps))
        }.toString()
        val resp = http.request {
            fleet(HttpMethod.Post, "/push/prefs")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(body)
        }
        echoedPrefs(checked(resp).bodyAsText())
    }

    /** The `prefs` object of a push answer, or null (absent, null, or not JSON). */
    private fun echoedPrefs(text: String): JsonObject? = runCatching {
        (FleetJson.parseToJsonElement(text) as? JsonObject)?.get("prefs") as? JsonObject
    }.getOrNull()

    /** The app is open on its screen, or ([open] false) was just left. Only to servers with [dev.pooltime.core.proto.ServerCapability.APP_PRESENCE]. */
    suspend fun inUse(id: String, open: Boolean): Unit = call {
        val resp = http.request {
            fleet(HttpMethod.Post, "/presence")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(buildJsonObject {
                put("focused", open)
                put("idle_ms", 0)
                put("view", id)
                put("app", true)
            }.toString())
        }
        checked(resp)
    }

    suspend fun pushUnregister(token: String): Unit = call {
        val body = kotlinx.serialization.json.buildJsonObject { put("token", kotlinx.serialization.json.JsonPrimitive(token)) }.toString()
        val resp = http.request {
            fleet(HttpMethod.Post, "/push/unregister")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
            contentType(ContentType.Application.Json)
            setBody(body)
        }
        checked(resp)
        Unit
    }

    /** A pool call through `/fleet/v1/pool/…` (admin tokens; the server must run inside a pool). */
    suspend fun poolGet(path: String): String = call {
        val resp = http.request {
            fleet(HttpMethod.Get, "/pool/${path.trimStart('/')}")
            timeout { requestTimeoutMillis = SNAPSHOT_TIMEOUT }
        }
        checkedPool(resp).bodyAsText()
    }

    /** Opens a streaming pool POST (chat) and hands the response to [block]. */
    suspend fun <T> poolStream(path: String, body: String, headers: Map<String, String>, block: suspend (HttpResponse) -> T): T = call {
        http.prepareRequest {
            fleet(HttpMethod.Post, "/pool/${path.trimStart('/')}")
            headers.forEach { (k, v) -> header(k, v) }
            contentType(ContentType.Application.Json)
            setBody(body)
            timeout {
                requestTimeoutMillis = HttpTimeoutConfig.INFINITE_TIMEOUT_MS
                socketTimeoutMillis = STREAM_IDLE_TIMEOUT
            }
        }.execute { resp -> block(checkedPool(resp)) }
    }

    private suspend fun checkedPool(resp: HttpResponse): HttpResponse {
        if (resp.status.isSuccess()) return resp
        val msg = errorText(resp)
        if (resp.status.value == 404 && msg.contains("does not run inside a pool")) throw ApiError.NoPool(msg)
        throw statusError(resp.status.value, msg)
    }

    private suspend fun checked(resp: HttpResponse): HttpResponse {
        if (resp.status.isSuccess()) return resp
        throw statusError(resp.status.value, errorText(resp), errorCode(resp), own = errorBody(resp)?.error != null)
    }

    companion object {
        const val CONNECT_TIMEOUT = 10_000L
        const val COMMAND_TIMEOUT = 75_000L
        /**
         * A new session: the machine picked may clone the repo first. Longer than the server's
         * `CLONE_WAIT` (5 minutes), so its answer comes first.
         */
        const val START_TIMEOUT = 310_000L
        /**
         * A real rewind. Tied to the server's `claude::rewind::ANSWER_WAIT` (the agent's budget plus a
         * minute, about 8.7 minutes): longer than that, so the server's answer (or its timeout) comes
         * first. A dry run waits like any command (the server's `command_wait`, 60 s).
         */
        const val REWIND_TIMEOUT = 10 * 60_000L
        const val SNAPSHOT_TIMEOUT = 15_000L
        const val LIST_TIMEOUT = 15_000L

        /** Its owner waits for it before they answer. */
        const val PEEK_TIMEOUT = 10_000L

        /** What a session asks is read on its machine: longer than an answer from the server itself. */
        const val PROMPT_TIMEOUT = 30_000L
        const val PROMPT_CONNECT_TIMEOUT = 5_000L
        const val EVENTS_IDLE_TIMEOUT = 45_000L
        const val STREAM_IDLE_TIMEOUT = 120_000L
        const val FILE_RETRIES = 3
        /** On a file, where the agent really found it when not where asked (percent-encoded). */
        const val FILE_PATH_HEADER = "x-pooltime-path"

        /** On a file, the machine it came from when the one asked doesn't have it (percent-encoded). */
        const val FILE_MACHINE_HEADER = "x-pooltime-machine"
        const val FILE_SESSION_HEADER = "x-pooltime-session"

        /** On a part of a file, the whole file's size. */
        const val FILE_SIZE_HEADER = "x-pooltime-size"
        const val TUNNEL_PING = 20_000L

        /** The websocket URL of an `https://` (or `http://`) one. */
        internal fun wsUrl(url: String): String = when {
            url.startsWith("https://") -> "wss://" + url.removePrefix("https://")
            url.startsWith("http://") -> "ws://" + url.removePrefix("http://")
            else -> url
        }

        /** Upload calls other than chunks and finish: well under a proxy's one-minute cut. */
        const val UPLOAD_CALL_TIMEOUT = 30_000L

        /** The server waits about 20 s for the machine before it answers "still fetching". */
        const val UPLOAD_FINISH_TIMEOUT = 50_000L

        /**
         * A 4 MiB chunk on a slow uplink: the whole request may take minutes (a proxy may cut it at one,
         * and the chunk is simply sent again), but a connection silent this long is given up on.
         */
        const val CHUNK_TIMEOUT = 5 * 60_000L
        const val CHUNK_IDLE_TIMEOUT = 30_000L

        /** The longest `Retry-After` honoured; a longer one is waited this long. */
        const val MAX_RETRY_AFTER_MS = 60_000L

        /**
         * A `Retry-After` value as milliseconds to wait from [now]: seconds, or an HTTP date;
         * between 1 s and [MAX_RETRY_AFTER_MS]. Null when absent or unreadable.
         */
        internal fun retryAfterMs(value: String?, now: Long): Long? {
            val v = value?.trim()?.takeIf { it.isNotEmpty() } ?: return null
            val ms = v.toLongOrNull()?.times(1000)
                ?: runCatching { v.fromHttpToGmtDate().timestamp - now }.getOrNull()
                ?: return null
            return ms.coerceIn(1_000, MAX_RETRY_AFTER_MS)
        }

        internal fun seg(s: String): String = s.encodeURLPathPart()

        internal suspend fun errorText(resp: HttpResponse): String {
            val text = runCatching { resp.bodyAsText() }.getOrDefault("")
            val parsed = runCatching { FleetJson.decodeFromString(ErrorBody.serializer(), text).error }.getOrNull()
            // Anthropic-shaped errors from the pool: {"type":"error","error":{"type":..,"message":..}}
            val anthropic = runCatching {
                (Json.parseToJsonElement(text) as JsonObject)["error"]?.let { e ->
                    (e as? JsonObject)?.get("message")?.toString()?.trim('"')
                }
            }.getOrNull()
            // A proxy's error page is no text to read.
            if (parsed == null && anthropic == null && text.trimStart().startsWith("<")) return "an error page came instead of an answer (HTTP ${resp.status.value})"
            return parsed ?: anthropic ?: text.take(200).ifBlank { "HTTP ${resp.status.value}" }
        }

        /** The error's `code`, which stays the same whatever its text says. */
        private suspend fun errorCode(resp: HttpResponse): String? = errorBody(resp)?.code

        private suspend fun errorBody(resp: HttpResponse): ErrorBody? =
            runCatching { FleetJson.decodeFromString(ErrorBody.serializer(), resp.bodyAsText()) }.getOrNull()

        internal fun statusError(status: Int, msg: String, code: String? = null, own: Boolean = true): ApiError = when (status) {
            401 -> ApiError.Unauthorized(msg)
            403 -> ApiError.Forbidden(msg)
            426 -> ApiError.VersionMismatch(msg)
            else -> ApiError.Server(status, msg, code, own)
        }

        internal fun <T> decode(text: String, s: kotlinx.serialization.KSerializer<T>): T = try {
            FleetJson.decodeFromString(s, text)
        } catch (e: Exception) {
            throw ApiError.Decode(e)
        }

        private fun <T> decodeQuietly(text: String, s: kotlinx.serialization.KSerializer<T>): T = try {
            FleetJson.decodeFromString(s, text)
        } catch (_: Exception) {
            throw ApiError.DecodeQuietly()
        }

        fun mapNetworkError(e: Throwable): ApiError {
            platformNetworkError(e)?.let { return it }
            if (e.causes().any { it is PinMismatchException }) return ApiError.CertificateMismatch(e)
            // Timeouts (HttpRequestTimeoutException, ConnectTimeoutException, SocketTimeoutException)
            // and every other I/O failure read as "not reachable".
            return ApiError.Unreachable(e)
        }
    }
}

@Serializable
internal class PromptTaken(val ok: Boolean = false)

@Serializable
internal data class JoinRequest(val code: String)

@Serializable
internal data class DispatchRequest(
    val repo: String,
    val subdir: String?,
    val name: String,
    val prompt: String,
    val machine: String?,
    val attach: Boolean,
    val images: List<PastedImage>,
    /** Left out when null (explicitNulls = false): older servers never see it. */
    val profile: String? = null,
    /** True for a session with no project; left out otherwise. */
    val folder: Boolean? = null,
    /** Left out when null: the profile's model. */
    val model: String? = null,
    /** Left out when null: the profile's effort. */
    val effort: String? = null,
)

@Serializable
internal data class ReplyRequest(
    val text: String,
    val images: List<PastedImage>,
    // Left out when null; older servers ignore them.
    @SerialName("send_id") val sendId: String? = null,
    @SerialName("tried_ms_ago") val triedMsAgo: Long? = null,
    val dialog: String? = null,
    val answers: List<DialogAnswer>? = null,
    val shown: List<ShownQuestion>? = null,
    val after: After? = null,
)

sealed interface TranscriptEvent {
    data class History(val page: TranscriptPage) : TranscriptEvent
    data class Entries(val push: TranscriptPush) : TranscriptEvent
}
