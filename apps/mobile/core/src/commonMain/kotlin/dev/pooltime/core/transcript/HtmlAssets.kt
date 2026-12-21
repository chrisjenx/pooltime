package dev.pooltime.core.transcript

import dev.pooltime.core.util.relativeFileLink
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlin.io.encoding.Base64

/**
 * An HTML mock's own files (stylesheets, images, fonts, scripts it loads by a relative path) put
 * into the page itself, so a sandboxed web view that loads nothing from anywhere shows the page as
 * it was designed. Fetched from the session's machine through [fetch], a few at a time (the
 * fleet's proxy limits requests per second), at most [MAX_ASSETS] of them and [MAX_TOTAL] bytes.
 * Remote URLs are left as they are; the web view blocks them.
 */
object HtmlAssets {
    const val MAX_ASSETS = 40
    const val MAX_ASSET = 5 shl 20
    const val MAX_TOTAL = 12 shl 20
    const val PARALLEL = 3

    data class Result(val html: String, val inlined: Int, val missing: List<String>)

    private val LINK_RE = Regex("""<link\b[^>]*>""", RegexOption.IGNORE_CASE)
    private val SCRIPT_RE = Regex("""<script\b([^>]*)\bsrc\s*=\s*(["'])([^"']+)\2([^>]*)>\s*</script>""", RegexOption.IGNORE_CASE)
    private val SRC_RE = Regex("""(\s(?:src|poster|href|xlink:href)\s*=\s*)(["'])([^"']+)\2""", RegexOption.IGNORE_CASE)
    private val SRCSET_RE = Regex("""(\ssrcset\s*=\s*)(["'])([^"']+)\2""", RegexOption.IGNORE_CASE)
    private val URL_RE = Regex("""url\(\s*(["']?)([^"')]+)\1\s*\)""", RegexOption.IGNORE_CASE)
    private val ATTR_HREF = Regex("""\bhref\s*=\s*(["'])([^"']+)\1""", RegexOption.IGNORE_CASE)
    private val ATTR_REL = Regex("""\brel\s*=\s*(["'])([^"']+)\1""", RegexOption.IGNORE_CASE)
    private val TAG_NAME = Regex("""<(img|source|video|audio|image|use|input|embed|track|iframe)\b""", RegexOption.IGNORE_CASE)

    /** A path relative to the page (not a URL, `data:`, an anchor or protocol-relative). */
    private fun local(ref: String): Boolean {
        val r = ref.trim()
        if (r.isEmpty() || r.startsWith("#") || r.startsWith("//") || r.startsWith("data:", true) || r.startsWith("blob:", true)) return false
        val scheme = r.substringBefore(':', "")
        return scheme.isEmpty() || !scheme.all { it.isLetterOrDigit() || it == '+' || it == '-' || it == '.' } || r.startsWith("file://")
    }

    /** How many folders above the page's own its assets may be (`../assets/logo.svg`). */
    const val MAX_UP = 3

    /** What a page loads from out of its own folder: stylesheets, scripts, pictures, fonts, media. */
    private val OUTSIDE_EXTS = setOf(
        "css", "js", "mjs", "png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "svg", "ico", "heic", "heif",
        "woff", "woff2", "ttf", "otf", "eot", "mp4", "m4v", "mov", "webm", "mp3", "wav", "ogg", "m4a", "aac", "flac",
    )

    /**
     * [ref] (written in the file at [from]) as a path on the machine, only when it lies inside the
     * folder of the [page] (or below), or a folder at most [MAX_UP] above it (a sibling folder of
     * the page's, as a mock in `design/` names `../assets/logo.svg`) at least three deep
     * (`/Users/me/project`, never a home or the root) for a stylesheet, script, picture, font or
     * media file only, through no hidden name below it: a page
     * can't pull in `~/.ssh/id_ed25519`, `/etc/hosts` or a dotfile by naming it, nor anything on
     * the agent's list of secrets ([sensitivePath]). Absolute and `file://` references count only
     * when they point there too. The agent decides the rest (out of the page's folder, only
     * within its git work tree).
     */
    private fun target(page: String, from: String, ref: String): String? {
        val r = ref.trim()
        val p = when {
            r.startsWith("file://") || r.startsWith("/") ->
                relativeFileLink("/x", "." + r.removePrefix("file://").substringBefore('#').substringBefore('?'))
            else -> relativeFileLink(from, r)
        } ?: return null
        val root = page.substringBeforeLast('/', "").split('/')
        if (root.size < 2) return null
        val parts = p.split('/')
        var common = 0
        while (common < root.size && common < parts.size - 1 && root[common] == parts[common]) common++
        // Out of the page's folder, into one at least `/Users/me/project` (["", "Users", "me",
        // "project"]).
        val up = root.size - common
        if (up > MAX_UP || (up > 0 && common < 4)) return null
        val inside = parts.drop(common)
        if (inside.isEmpty() || inside.any { it.isEmpty() || it.startsWith('.') }) return null
        if (up > 0 && p.substringAfterLast('/').substringAfterLast('.', "").lowercase() !in OUTSIDE_EXTS) return null
        return p.takeUnless { sensitivePath(it) }
    }

    /** A URL scheme (`data:`, `https:`) anywhere in a value. */
    private val SCHEME_RE = Regex("""(?:^|[\s,])[a-zA-Z][a-zA-Z0-9+.-]*:""")

    /**
     * The URLs of a `srcset` (`a.png 1x, b.png 2x`), each with what follows it; none for a value
     * with a scheme in it (a `data:` URL holds commas of its own), which is left as it is.
     */
    private fun srcsetParts(v: String): List<Pair<String, String>> =
        if (SCHEME_RE.containsMatchIn(v)) emptyList() else v.split(',').mapNotNull { part ->
            val t = part.trim()
            if (t.isEmpty()) null else t.substringBefore(' ') to t.substringAfter(' ', "")
        }

    private fun dataUri(path: String, bytes: ByteArray) = "data:" + mimeOf(path) + ";base64," + Base64.encode(bytes)

    /**
     * [html] (the page at [path]) with its local assets inlined. [scripts]: local scripts are
     * inlined too (they only run when the viewer allows scripts).
     */
    suspend fun inline(html: String, path: String, scripts: Boolean, fetch: suspend (String) -> ByteArray?): Result = coroutineScope {
        // What the page refers to, resolved to paths on the machine.
        val refs = LinkedHashSet<String>()
        fun want(ref: String) {
            if (refs.size < MAX_ASSETS && local(ref)) target(path, path, ref)?.let { refs += it }
        }
        for (m in LINK_RE.findAll(html)) {
            val rel = ATTR_REL.find(m.value)?.groupValues?.get(2)?.lowercase().orEmpty()
            if ("stylesheet" in rel || "icon" in rel || "preload" in rel) ATTR_HREF.find(m.value)?.let { want(it.groupValues[2]) }
        }
        if (scripts) for (m in SCRIPT_RE.findAll(html)) want(m.groupValues[3])
        for (m in SRC_RE.findAll(html)) {
            // Scripts are SCRIPT_RE's (and only wanted when they may run).
            if (html.regionMatches(html.lastIndexOf('<', m.range.first).coerceAtLeast(0), "<script", 0, 7, ignoreCase = true)) continue
            // `href` only on asset tags (`<image href>`, `<use xlink:href>`), never on `<a>`.
            val attr = m.groupValues[1].trim().lowercase()
            if (attr.startsWith("href") || attr.startsWith("xlink")) {
                val tagStart = html.lastIndexOf('<', m.range.first)
                if (tagStart < 0 || TAG_NAME.matchAt(html, tagStart) == null) continue
            }
            want(m.groupValues[3])
        }
        for (m in SRCSET_RE.findAll(html)) srcsetParts(m.groupValues[3]).forEach { want(it.first) }
        for (m in URL_RE.findAll(html)) want(m.groupValues[2])
        val gate = Semaphore(PARALLEL)
        var total = 0
        val fetched = refs.map { p -> p to async { gate.withPermit { runCatching { fetch(p) }.getOrNull() } } }
            .associate { (p, d) -> p to d.await()?.takeIf { it.size <= MAX_ASSET } }
            .filterValues { b -> b != null && (total + b.size <= MAX_TOTAL).also { if (it) total += b.size } }
            .mapValues { it.value!! }
        // Stylesheets bring their own `url(...)`s (fonts, backgrounds), relative to the stylesheet.
        val cssRefs = LinkedHashMap<String, String>()
        for ((p, bytes) in fetched) {
            if (!p.endsWith(".css", ignoreCase = true)) continue
            for (m in URL_RE.findAll(bytes.decodeToString())) {
                val ref = m.groupValues[2]
                if (local(ref) && cssRefs.size + fetched.size < MAX_ASSETS) target(path, p, ref)?.let { cssRefs[it] = it }
            }
        }
        val more = cssRefs.keys.filter { it !in fetched }
            .map { p -> p to async { gate.withPermit { runCatching { fetch(p) }.getOrNull() } } }
            .associate { (p, d) -> p to d.await()?.takeIf { it.size <= MAX_ASSET } }
            .filterValues { b -> b != null && (total + b.size <= MAX_TOTAL).also { if (it) total += b.size } }
            .mapValues { it.value!! }
        val all = fetched + more

        fun cssInlined(cssPath: String, css: String): String = URL_RE.replace(css) { m ->
            val ref = m.groupValues[2]
            val p = if (local(ref)) target(path, cssPath, ref) else null
            val b = p?.let { all[it] }
            if (p != null && b != null) "url(\"${dataUri(p, b)}\")" else m.value
        }

        var out = LINK_RE.replace(html) { m ->
            val rel = ATTR_REL.find(m.value)?.groupValues?.get(2)?.lowercase().orEmpty()
            val href = ATTR_HREF.find(m.value)?.groupValues?.get(2) ?: return@replace m.value
            val p = if (local(href)) target(path, path, href) else null
            val b = p?.let { all[it] } ?: return@replace m.value
            when {
                "stylesheet" in rel -> "<style>/* ${p.substringAfterLast('/')} */\n" + cssInlined(p, b.decodeToString()).replace("</style", "<\\/style") + "\n</style>"
                else -> m.value.replace(href, dataUri(p, b))
            }
        }
        if (scripts) {
            out = SCRIPT_RE.replace(out) { m ->
                val p = if (local(m.groupValues[3])) target(path, path, m.groupValues[3]) else null
                val b = p?.let { all[it] } ?: return@replace m.value
                val attrs = (m.groupValues[1] + m.groupValues[4]).trim()
                "<script" + (if (attrs.isEmpty()) "" else " $attrs") + ">" + b.decodeToString().replace("</script", "<\\/script") + "</script>"
            }
        }
        out = SRC_RE.replace(out) { m ->
            val attr = m.groupValues[1].trim().lowercase()
            if (attr.startsWith("href") || attr.startsWith("xlink")) {
                val tagStart = out.lastIndexOf('<', m.range.first)
                if (tagStart < 0 || TAG_NAME.matchAt(out, tagStart) == null) return@replace m.value
            }
            val ref = m.groupValues[3]
            val p = if (local(ref)) target(path, path, ref) else null
            val b = p?.let { all[it] }
            if (p == null || b == null || p.endsWith(".css", true) || p.endsWith(".js", true)) m.value
            else m.groupValues[1] + m.groupValues[2] + dataUri(p, b) + m.groupValues[2]
        }
        out = SRCSET_RE.replace(out) { m ->
            var inlined = false
            val parts = srcsetParts(m.groupValues[3]).map { (ref, rest) ->
                val p = if (local(ref)) target(path, path, ref) else null
                val b = p?.let { all[it] }
                val url = if (p != null && b != null) dataUri(p, b).also { inlined = true } else ref
                if (rest.isEmpty()) url else "$url $rest"
            }
            // Nothing to inline: as it was.
            if (!inlined) m.value
            else m.groupValues[1] + m.groupValues[2] + parts.joinToString(", ") + m.groupValues[2]
        }
        out = cssInlined(path, out)
        Result(out, all.size, refs.filter { it !in all })
    }
}

/** An event handler attribute in a tag (`onclick=`, `onload =`), at most a few KiB into the tag. */
private val HANDLER_RE = Regex("""<[a-zA-Z][^<>]{0,4096}?\son[a-zA-Z]{3,24}\s*=""")

/** A `javascript:` link target. */
private val JS_LINK_RE = Regex("""\b(?:href|src|action)\s*=\s*["']?\s*javascript:""", RegexOption.IGNORE_CASE)

/**
 * Whether the page [html] needs scripts to work: a `<script>` element, an event handler attribute
 * (`onclick=`) or a `javascript:` link. Scripts are off by default, so such a page may show little
 * or nothing until they are switched on.
 */
fun pageUsesScripts(html: String): Boolean =
    html.contains("<script", ignoreCase = true) || HANDLER_RE.containsMatchIn(html) || JS_LINK_RE.containsMatchIn(html)
