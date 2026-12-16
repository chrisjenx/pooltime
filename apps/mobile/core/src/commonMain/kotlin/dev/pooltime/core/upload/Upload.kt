package dev.pooltime.core.upload

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.drafts.insertOnOwnLine
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.UploadState
import dev.pooltime.core.proto.UploadStatus
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Files (videos, say) uploaded from the phone to a session's folder on its machine, for Claude to
 * use with its tools (`docs/fleet.md`, Uploads). The file is read twice as a stream, never held in
 * memory: once to hash it, once to send it in the server's chunks. A dropped connection resumes
 * with the chunks the server lacks; the finished upload's path goes in the composer as a line.
 */

/** The largest file uploaded: 100 MiB (the server and the machine refuse more too). */
const val MAX_UPLOAD_BYTES: Long = 100L * 1024 * 1024

/** A file's bytes, read in order (blocking: called off the main thread). */
interface ByteReader {
    /** Up to [len] bytes into [buf] at [off]; -1 at the end. */
    fun read(buf: ByteArray, off: Int, len: Int): Int

    /** Skip up to [n] bytes; how many were skipped (0 at the end). */
    fun skip(n: Long): Long {
        val buf = ByteArray(minOf(n, 64L * 1024).toInt().coerceAtLeast(1))
        var left = n
        while (left > 0) {
            val r = read(buf, 0, minOf(left, buf.size.toLong()).toInt())
            if (r < 0) break
            left -= r
        }
        return n - left
    }

    fun close()
}

/** A file picked or shared on the device. Each [open] reads it from the start. */
interface UploadSource {
    val name: String
    val mime: String

    /** As the system says, when it does. */
    val size: Long?
    fun open(): ByteReader
}

/** An upload that can't go on (too big, refused, expired): [message] says why. */
class UploadFailed(message: String) : Exception(message)

enum class UploadPhase { Hashing, Uploading, Waiting, Finishing, Failed }

/** The composer's upload chip. [fraction]: sent so far (0..1) when known. */
data class UploadUi(
    val name: String,
    val phase: UploadPhase,
    val fraction: Float? = null,
    val error: String? = null,
    /** More files waiting after this one. */
    val queued: Int = 0,
)

/** Whether a view may upload to sessions on [machine]: the machine and the server both take uploads. */
fun canUpload(machine: MachineInfo?, snapshot: Snapshot?): Boolean =
    machine != null && Capability.UPLOADS in machine.capabilities && snapshot != null && Capability.UPLOADS in snapshot.serverCapabilities

/** The sessions a shared file can go to: those whose machine takes uploads (with the server). */
fun uploadTargets(snapshot: Snapshot?): List<dev.pooltime.core.proto.FleetSession> {
    val snap = snapshot ?: return emptyList()
    return snap.sessions.filter { s -> canUpload(snap.machines.firstOrNull { it.name == s.machine }, snap) }
}

/** The line a finished upload puts in the composer: `Uploaded <path> (<mime>, <size>)`. */
fun uploadedLine(path: String, mime: String, size: Long): String =
    "Uploaded $path (${mime.ifBlank { DEFAULT_MIME }}, ${sizeLabel(size)})"

/** Decimal units with one decimal: `512 bytes`, `4.2 KB`, `42.1 MB`. */
fun sizeLabel(bytes: Long): String {
    fun tenths(unit: Long) = (bytes * 10 + unit / 2) / unit
    return when {
        bytes < 1000 -> if (bytes == 1L) "1 byte" else "$bytes bytes"
        tenths(1000) < 10_000 -> tenths(1000).let { "${it / 10}.${it % 10} KB" }
        else -> tenths(1_000_000).let { "${it / 10}.${it % 10} MB" }
    }
}

const val DEFAULT_MIME = "application/octet-stream"

/** The hash and length of [source], refusing it (before reading further) once it passes [max]. */
internal fun hashOf(source: UploadSource, max: Long): Pair<String, Long> {
    val h = Sha256()
    val buf = ByteArray(64 * 1024)
    var size = 0L
    val r = source.open()
    try {
        while (true) {
            val n = r.read(buf, 0, buf.size)
            if (n < 0) break
            size += n
            if (size > max) throw UploadFailed(tooBig(source.name, null, max))
            h.update(buf, 0, n)
        }
    } finally {
        r.close()
    }
    return h.hex() to size
}

private fun tooBig(name: String, size: Long?, max: Long) =
    "$name is ${if (size != null) sizeLabel(size) else "over ${sizeLabel(max)}"}: files over ${max / (1024 * 1024)} MiB can't be uploaded."

/** Where an upload goes from here: the open session screen's composer, or the session's draft. */
fun interface UploadComposer {
    /** Put [line] in on a line of its own at the cursor. */
    fun insert(line: String)
}

/**
 * One session's uploads, for the app's lifetime (in [Uploads]): leaving the screen (or the app)
 * neither stops an upload nor loses its line. One file goes at a time; more wait their turn.
 */
class SessionUploads(
    val sessionId: String,
    private val scope: CoroutineScope,
    private val api: suspend () -> FleetApi?,
    private val drafts: DraftStore? = null,
    private val main: CoroutineDispatcher = Dispatchers.Main,
    private val io: CoroutineDispatcher = Dispatchers.Default,
    private val max: Long = MAX_UPLOAD_BYTES,
    private val sleep: suspend (Long) -> Unit = { delay(it) },
    /** Show a chunk's progress while it goes, not only once it is in (off in tests: it runs on its own threads). */
    private val liveProgress: Boolean = true,
) {
    private val _ui = MutableStateFlow<UploadUi?>(null)
    val ui: StateFlow<UploadUi?> = _ui.asStateFlow()

    /** The open session screen's composer; null when the screen is gone (the draft is used). */
    var composer: UploadComposer? = null

    private val queue = ArrayDeque<UploadSource>()
    private var job: Job? = null
    private var uploadId: String? = null

    private val draft: UploadComposer? = drafts?.let { d ->
        UploadComposer { line ->
            val key = DraftKeys.session(sessionId)
            val cur = d.load(key)
            val put = insertOnOwnLine(cur.text, cur.selStart, cur.selEnd, line)
            d.update(key, Draft(put.text, cur.images, put.cursor, put.cursor))
            d.flush()
        }
    }

    /** Upload [source] (after the one going now, if any). */
    fun start(source: UploadSource) {
        queue.addLast(source)
        if (job?.isActive == true || _ui.value?.phase == UploadPhase.Failed) {
            _ui.value = _ui.value?.copy(queued = queue.size)
            return
        }
        next()
    }

    /** Stop the upload (and drop the waiting ones); the server is told to drop what it has. */
    fun cancel() {
        job?.cancel()
        job = null
        queue.clear()
        _ui.value = null
        val id = uploadId ?: return
        uploadId = null
        scope.launch(NonCancellable) { runCatching { api()?.deleteUpload(id) } }
    }

    /** Hide a failed upload's error; the next file waiting (if any) starts. */
    fun dismiss() {
        if (_ui.value?.phase != UploadPhase.Failed) return
        _ui.value = null
        next()
    }

    private fun next() {
        val source = queue.removeFirstOrNull() ?: return
        _ui.value = UploadUi(source.name, UploadPhase.Hashing, queued = queue.size)
        job = scope.launch {
            try {
                val (path, size) = run(source)
                uploadId = null
                val line = uploadedLine(path, source.mime, size)
                withContext(main) { (composer ?: draft)?.insert(line) }
                _ui.value = null
                next()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val id = uploadId
                uploadId = null
                // A refused upload is dropped on the server too (an expired one is gone already).
                if (id != null) runCatching { api()?.deleteUpload(id) }
                _ui.value = UploadUi(source.name, UploadPhase.Failed, error = e.message ?: "The upload failed.", queued = queue.size)
            }
        }
    }

    private fun show(phase: UploadPhase, fraction: Float?) {
        _ui.value = _ui.value?.copy(phase = phase, fraction = fraction)
    }

    private suspend fun client(): FleetApi = api() ?: throw UploadFailed("Not joined to a fleet.")

    /** The upload, start to end: the file's path on the machine, and its size. */
    private suspend fun run(source: UploadSource): Pair<String, Long> {
        source.size?.let { if (it > max) throw UploadFailed(tooBig(source.name, it, max)) }
        val (sha, size) = withContext(io) { hashOf(source, max) }
        if (size == 0L) throw UploadFailed("${source.name} is empty.")
        val backoff = Backoff(sleep) { show(UploadPhase.Waiting, _ui.value?.fraction) }
        var status = backoff.retrying { client().createUpload(sessionId, source.name, size, sha, source.mime.ifBlank { DEFAULT_MIME }) }
        uploadId = status.uploadId
        val id = status.uploadId
        var refusedFinishes = 0
        while (true) {
            val missing = (0 until status.chunks).filter { it !in status.received }
            if (missing.isNotEmpty()) {
                val sent = try {
                    send(status, missing, source, size, backoff)
                    true
                } catch (e: ApiError) {
                    if (e is ApiError.Server && e.status == 409) true // finished already: finish says how it went
                    else if (retryable(e, finish = false)) false
                    else throw UploadFailed(explain(e, created = true))
                }
                if (!sent) {
                    backoff.pause()
                    status = backoff.retrying { client().uploadStatus(id) }
                    continue
                }
            }
            show(UploadPhase.Finishing, 1f)
            val out = try {
                client().finishUpload(id)
            } catch (e: ApiError) {
                when {
                    // Chunks missing after all: send them.
                    e is ApiError.Server && e.status == 409 && ++refusedFinishes <= 3 -> {
                        status = backoff.retrying { client().uploadStatus(id) }
                        continue
                    }
                    retryable(e, finish = true) -> {
                        backoff.pause()
                        status = backoff.retrying { client().uploadStatus(id) }
                        continue
                    }
                    else -> throw UploadFailed(explain(e, created = true))
                }
            }
            when (out.state) {
                UploadState.Done -> return (out.path ?: throw UploadFailed("The server did not say where the file went.")) to size
                UploadState.Failed -> throw UploadFailed("The machine couldn't save the file: ${out.error ?: "no reason given"}")
                // Still fetching (the server waited a while): ask again.
                UploadState.Fetching -> status = out.copy(received = (0 until out.chunks).toList())
                // Not taken after all: send what it lacks, without hammering it.
                else -> {
                    if (++refusedFinishes > 3) throw UploadFailed("The server would not finish the upload.")
                    backoff.pause()
                    status = out
                }
            }
        }
    }

    /** Send [missing] chunks in order, reading [source] from the start and skipping the others. */
    private suspend fun send(status: UploadStatus, missing: List<Int>, source: UploadSource, size: Long, backoff: Backoff) {
        val chunk = status.chunkSize
        if (chunk <= 0 || chunk > Int.MAX_VALUE) throw UploadFailed("The server sent a bad chunk size.")
        fun lenOf(i: Int): Int = minOf(chunk, size - i * chunk).toInt()
        val todo = missing.toSet()
        var have = (0 until status.chunks).filter { it !in todo }.sumOf { lenOf(it).toLong() }
        show(UploadPhase.Uploading, have.toFloat() / size)
        val reader = withContext(io) { source.open() }
        try {
            val buf = ByteArray(chunk.toInt())
            var at = 0L
            for (i in missing) {
                val start = i * chunk
                if (start > at) {
                    val skipped = withContext(io) { skipFully(reader, start - at) }
                    if (skipped < start - at) throw UploadFailed("${source.name} changed while it was being uploaded.")
                    at = start
                }
                val len = lenOf(i)
                val got = withContext(io) { readFully(reader, buf, len) }
                if (got < len) throw UploadFailed("${source.name} changed while it was being uploaded.")
                at += len
                val bytes = if (len == buf.size) buf else buf.copyOf(len)
                val base = have
                val onSent: ((Long) -> Unit)? = if (liveProgress) { sent -> show(UploadPhase.Uploading, (base + sent).toFloat() / size) } else null
                client().putUploadChunk(status.uploadId, i, bytes, onSent)
                have += len
                backoff.reset()
                show(UploadPhase.Uploading, have.toFloat() / size)
            }
        } finally {
            withContext(NonCancellable + io) { runCatching { reader.close() } }
        }
    }

    private fun readFully(r: ByteReader, buf: ByteArray, len: Int): Int {
        var off = 0
        while (off < len) {
            val n = r.read(buf, off, len - off)
            if (n < 0) break
            off += n
        }
        return off
    }

    private fun skipFully(r: ByteReader, n: Long): Long {
        var left = n
        while (left > 0) {
            val s = r.skip(left)
            if (s <= 0) {
                // Some streams skip nothing while data is left: read it instead.
                val one = ByteArray(1)
                if (r.read(one, 0, 1) < 0) break
                left -= 1
            } else {
                left -= s
            }
        }
        return n - left
    }
}

/** Waits after a failure, 1 s doubling up to 30 s; reset once something goes through. */
private class Backoff(private val sleep: suspend (Long) -> Unit, private val waiting: () -> Unit) {
    private var wait = FIRST_WAIT

    fun reset() {
        wait = FIRST_WAIT
    }

    suspend fun pause() {
        waiting()
        sleep(wait)
        wait = minOf(wait * 2, MAX_WAIT)
    }

    /** [call] until it succeeds or fails for good (a refusal, as [UploadFailed]). */
    suspend fun <T> retrying(call: suspend () -> T): T {
        while (true) {
            try {
                return call().also { reset() }
            } catch (e: ApiError) {
                if (!retryable(e, finish = false)) throw UploadFailed(explain(e, created = false))
            }
            pause()
        }
    }

    companion object {
        const val FIRST_WAIT = 1_000L
        const val MAX_WAIT = 30_000L
    }
}

/**
 * A failure worth waiting out: no connection, a timeout, a proxy's rate limit or gateway error.
 * A 502 from finishing is the machine's own failure, not the network's.
 */
internal fun retryable(e: ApiError, finish: Boolean): Boolean = when (e) {
    is ApiError.Unreachable -> true
    is ApiError.Server -> e.status == 408 || e.status == 429 || e.status == 500 || e.status == 503 || e.status == 504 || (e.status == 502 && !finish)
    else -> false
}

/** A refusal in words for the chip. [created]: the upload exists (a 404 means it expired). */
internal fun explain(e: ApiError, created: Boolean): String {
    val detail = e.message.orEmpty()
    return when {
        e !is ApiError.Server -> detail
        e.status == 413 -> "The file is too big for the server (files over 100 MiB can't be uploaded)."
        e.status == 507 -> "The fleet server's upload space is full: try again later."
        e.status == 409 && !created -> "This session's machine can't take uploads (update pooltime there). $detail".trim()
        e.status == 404 && created -> "The upload expired on the server: try again."
        e.status == 404 -> "No online machine has this session."
        e.status == 403 -> "This upload belongs to another device."
        e.status == 422 -> "The file arrived damaged (its checksum didn't match): try again."
        e.status == 502 -> "The machine couldn't save the file: $detail"
        else -> detail.ifBlank { "The upload failed (HTTP ${e.status})." }
    }
}

/** Every session's [SessionUploads], for the app's lifetime. */
class Uploads(
    private val scope: CoroutineScope,
    private val api: suspend () -> FleetApi?,
    private val drafts: DraftStore? = null,
    private val main: CoroutineDispatcher = Dispatchers.Main,
    private val io: CoroutineDispatcher = Dispatchers.Default,
    private val max: Long = MAX_UPLOAD_BYTES,
    private val sleep: suspend (Long) -> Unit = { delay(it) },
    private val liveProgress: Boolean = true,
) {
    private val bySession = HashMap<String, SessionUploads>()

    fun of(sessionId: String): SessionUploads =
        bySession.getOrPut(sessionId) { SessionUploads(sessionId, scope, api, drafts, main, io, max, sleep, liveProgress) }
}
