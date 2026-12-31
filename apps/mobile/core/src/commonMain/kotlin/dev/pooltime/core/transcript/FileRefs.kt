package dev.pooltime.core.transcript

/**
 * File references in transcript text, and how a tapped one becomes a path on the session's machine.
 *
 * A reference is kept as written: absolute (`/Users/me/a.png`), under the remote home (`~/a.png`,
 * which the agent expands) or relative to the session's folder (`docs/mock.html`). [resolveFilePath]
 * turns it into what the phone asks the machine for. The machine's agent decides what may be read.
 */

private val IMAGE_EXT = setOf("png", "jpg", "jpeg", "gif", "webp", "bmp", "heic", "avif")
private val DESIGN_EXT = setOf("pen", "fig", "sketch", "psd", "ai", "xd", "afdesign", "afphoto", "indd", "xcf", "kra", "procreate")
private val VIDEO_EXT = setOf("mp4", "m4v", "mov", "webm", "mkv", "3gp")
private val AUDIO_EXT = setOf("mp3", "m4a", "aac", "wav", "ogg", "oga", "opus", "flac")
private val BINARY_EXT = setOf(
    "zip", "gz", "tgz", "tar", "bz2", "xz", "7z", "rar", "jar", "apk", "aab", "ipa", "dmg", "exe", "so", "dylib", "a", "o",
    "class", "wasm", "bin", "db", "sqlite", "ttf", "otf",
    "woff", "woff2", "ico", "tiff", "tif", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "key", "numbers", "pages", "heif",
)

/**
 * What a linked file is, by extension, for picking a viewer. [Image] covers animated images too
 * (GIF, animated WebP): the viewer animates what the platform's decoder reads as several frames.
 */
enum class FileKind { Image, Svg, Pdf, Markdown, Html, Video, Audio, Design, Binary, Text }

fun fileKind(path: String): FileKind = when (val ext = path.substringAfterLast('/').substringAfterLast('.', "").lowercase()) {
    in IMAGE_EXT -> FileKind.Image
    in VIDEO_EXT -> FileKind.Video
    in AUDIO_EXT -> FileKind.Audio
    "svg" -> FileKind.Svg
    "pdf" -> FileKind.Pdf
    "md", "markdown", "mdx" -> FileKind.Markdown
    "html", "htm", "xhtml" -> FileKind.Html
    in DESIGN_EXT -> FileKind.Design
    in BINARY_EXT -> FileKind.Binary
    else -> FileKind.Text
}

/** An Android app, by its name. */
fun isApk(path: String): Boolean = path.substringAfterLast('/').substringAfterLast('.', "").equals("apk", ignoreCase = true)

const val APK_MIME = "application/vnd.android.package-archive"

/** A MIME type for [path] by extension (for sharing and data: URIs); `application/octet-stream` when unknown. */
fun mimeOf(path: String): String = when (path.substringAfterLast('/').substringAfterLast('.', "").lowercase()) {
    "png" -> "image/png"
    "jpg", "jpeg" -> "image/jpeg"
    "gif" -> "image/gif"
    "webp" -> "image/webp"
    "bmp" -> "image/bmp"
    "avif" -> "image/avif"
    "heic" -> "image/heic"
    "svg" -> "image/svg+xml"
    "ico" -> "image/x-icon"
    "pdf" -> "application/pdf"
    "html", "htm" -> "text/html"
    "xhtml" -> "application/xhtml+xml"
    "css" -> "text/css"
    "js", "mjs" -> "text/javascript"
    "json" -> "application/json"
    "md", "markdown" -> "text/markdown"
    "txt", "log" -> "text/plain"
    "csv" -> "text/csv"
    "xml" -> "application/xml"
    "woff" -> "font/woff"
    "woff2" -> "font/woff2"
    "ttf" -> "font/ttf"
    "otf" -> "font/otf"
    "mp4" -> "video/mp4"
    "m4v" -> "video/x-m4v"
    "mov" -> "video/quicktime"
    "webm" -> "video/webm"
    "mkv" -> "video/x-matroska"
    "3gp" -> "video/3gpp"
    "mp3" -> "audio/mpeg"
    "m4a" -> "audio/mp4"
    "aac" -> "audio/aac"
    "wav" -> "audio/wav"
    "ogg", "oga" -> "audio/ogg"
    "opus" -> "audio/opus"
    "flac" -> "audio/flac"
    "psd" -> "image/vnd.adobe.photoshop"
    "ai" -> "application/postscript"
    "zip" -> "application/zip"
    "apk" -> APK_MIME
    else -> "application/octet-stream"
}

/**
 * What [bytes] are by their first bytes, for a file whose extension says nothing (`recording`,
 * `capture.dat`): an image, a PDF, or a video or audio container, with the extension to give a copy
 * (players pick a format by it); null when unknown.
 */
fun sniffKind(bytes: ByteArray): Pair<FileKind, String>? {
    fun at(i: Int, sig: String) = bytes.size >= i + sig.length && sig.indices.all { bytes[i + it] == sig[it].code.toByte() }
    fun u(i: Int) = if (i < bytes.size) bytes[i].toInt() and 0xff else -1
    return when {
        u(0) == 0x89 && at(1, "PNG") -> FileKind.Image to "png"
        u(0) == 0xFF && u(1) == 0xD8 && u(2) == 0xFF -> FileKind.Image to "jpg"
        at(0, "GIF87a") || at(0, "GIF89a") -> FileKind.Image to "gif"
        at(0, "RIFF") && at(8, "WEBP") -> FileKind.Image to "webp"
        at(0, "%PDF-") -> FileKind.Pdf to "pdf"
        at(4, "ftyp") -> when {
            at(8, "M4A ") || at(8, "M4B ") -> FileKind.Audio to "m4a"
            at(8, "qt  ") -> FileKind.Video to "mov"
            at(8, "avif") || at(8, "avis") -> FileKind.Image to "avif"
            at(8, "heic") || at(8, "heix") || at(8, "mif1") -> FileKind.Image to "heic"
            else -> FileKind.Video to "mp4"
        }
        u(0) == 0x1A && u(1) == 0x45 && u(2) == 0xDF && u(3) == 0xA3 -> FileKind.Video to "webm"
        at(0, "RIFF") && at(8, "WAVE") -> FileKind.Audio to "wav"
        at(0, "OggS") -> FileKind.Audio to "ogg"
        at(0, "fLaC") -> FileKind.Audio to "flac"
        at(0, "ID3") || (u(0) == 0xFF && u(1) >= 0xE0 && (u(1) and 0x06) != 0) -> FileKind.Audio to "mp3"
        else -> null
    }
}

/** The extension a played copy of [path] gets: its own when it is a known video or audio one. */
fun mediaExt(path: String): String? =
    path.substringAfterLast('/').substringAfterLast('.', "").lowercase().takeIf { it in VIDEO_EXT || it in AUDIO_EXT }

/** What a design file is, for the viewer's card. */
fun designKindLabel(path: String): String = when (path.substringAfterLast('.', "").lowercase()) {
    "pen" -> "Pencil design"
    "fig" -> "Figma file"
    "sketch" -> "Sketch document"
    "psd" -> "Photoshop document"
    "ai" -> "Illustrator document"
    "xd" -> "Adobe XD document"
    "afdesign" -> "Affinity Designer document"
    "afphoto" -> "Affinity Photo document"
    "indd" -> "InDesign document"
    "xcf" -> "GIMP image"
    "kra" -> "Krita document"
    "procreate" -> "Procreate document"
    else -> "Design file"
}

/** Whether [bytes] look like text (UTF-8 without NULs in the first 8 KiB). */
fun looksLikeText(bytes: ByteArray): Boolean {
    val n = minOf(bytes.size, 8192)
    for (i in 0 until n) if (bytes[i] == 0.toByte()) return false
    return runCatching { bytes.copyOf(n).decodeToString(throwOnInvalidSequence = true) }.isSuccess ||
        // A multi-byte character cut at the 8 KiB mark is still text.
        runCatching { bytes.copyOf((n - 3).coerceAtLeast(0)).decodeToString(throwOnInvalidSequence = true) }.isSuccess
}

// A path segment: word characters, `.@+-`, `%20` and a shell-escaped space (`\ `). Written as runs
// of plain characters (a possessive-free loop the JVM matches without recursing per character): a
// per-character alternation overflowed the stack on long base64 runs.
private const val SEG = """[\w.@+\-]+(?:(?:%20|\\ )[\w.@+\-]*)*"""

/**
 * Longer whitespace-separated tokens are never paths worth linking (base64, minified code). The
 * folder loop `(?:SEG/)*` still recurses once per folder, so this stays well inside a 512 KiB
 * thread stack (iOS secondary threads) even for `a/a/a/…`.
 */
internal const val MAX_TOKEN = 512
// An extension: 1 to 8 letters and digits, at least one a letter (not `1/2.5`).
private const val EXT = """\.(?=[A-Za-z0-9]{0,7}[A-Za-z])[A-Za-z0-9]{1,8}"""

/** `file://` + absolute, absolute, `~/…`, `./…` or `../…`, or a relative path with a folder. */
private val PATH_RE = Regex(
    """(?:file://)?(?:/(?:$SEG/)*$SEG$EXT|~/(?:$SEG/)*$SEG$EXT|(?:\.{1,2}/)+(?:$SEG/)*$SEG$EXT|$SEG/(?:$SEG/)*$SEG$EXT)""",
)

/** A whole quoted path (it may hold spaces): `"/Users/me/My Designs/a.pen"`. */
private val QUOTED_RE = Regex("""(["'`])((?:file://)?(?:/|~/|\.{1,2}/)[^"'`\n]{0,1024}?$EXT)\1""")

/** A bare file name a code span may name: `index.html` (the extension must be a known file type). */
private val BARE_RE = Regex("""[\w@+\-][\w.@+\-]*$EXT""")

private val BARE_EXT = IMAGE_EXT + DESIGN_EXT + VIDEO_EXT + AUDIO_EXT + setOf(
    "svg", "pdf", "md", "markdown", "html", "htm", "txt", "log", "json", "jsonl", "yaml", "yml", "toml", "csv", "xml",
    "rs", "kt", "kts", "java", "swift", "ts", "tsx", "js", "jsx", "mjs", "py", "rb", "go", "c", "h", "cpp", "hpp", "cs",
    "css", "scss", "sh", "zsh", "sql", "gradle", "lock", "env", "ini", "conf", "cfg", "proto", "graphql", "vue", "svelte",
)

private fun clean(p: String): String = p.removePrefix("file://").replace("%20", " ").replace("\\ ", " ")

/** Characters that may not come right before a path (it would be part of a URL, a word or a longer path). */
private fun badBefore(c: Char): Boolean = c.isLetterOrDigit() || c == '/' || c == ':' || c == '.' || c == '@' || c == '~' || c == '-' || c == '_' || c == '\\'

/**
 * File references in [text], as ranges and paths (as written, cleaned of `file://`, `%20` and `\ `):
 * absolute paths, `file://` links, `~/` paths, `./` and `../` paths, and relative paths with a folder
 * (`src/auth/redirect.ts`); quoted paths may hold spaces. URLs (`https://host/a.png`) are not paths.
 */
fun fileLinks(text: String): List<Pair<IntRange, String>> {
    if ('/' !in text) return emptyList()
    val out = ArrayList<Pair<IntRange, String>>()
    for (m in QUOTED_RE.findAll(text)) {
        val g = m.groups[2]!!
        out += g.range to clean(g.value)
    }
    // Path patterns run on one token at a time, and never on a long one: the regex engine recurses
    // per repetition, and a long run of `a/a/a/…` or base64 would overflow a thread's stack.
    for (tok in tokens(text)) {
        if (tok.last - tok.first + 1 > MAX_TOKEN || '/' !in text.subSequence(tok.first, tok.last + 1)) continue
        for (m in PATH_RE.findAll(text.subSequence(tok.first, tok.last + 1))) {
            val range = (m.range.first + tok.first)..(m.range.last + tok.first)
            if (out.any { range.first <= it.first.last && it.first.first <= range.last }) continue
            val before = if (range.first > 0) text[range.first - 1] else ' '
            if (badBefore(before)) continue
            // A relative path right after a scheme-less host (`example.com/a.html`) is still a path;
            // one inside a URL was ruled out above by the `/` or `.` before it.
            out += range to clean(m.value)
        }
    }
    return out.sortedBy { it.first.first }
}

/** Whitespace-separated tokens of [text] (a shell-escaped space `\ ` does not separate). */
private fun tokens(text: CharSequence): Sequence<IntRange> = sequence {
    var start = -1
    for (i in text.indices) {
        val sep = text[i].isWhitespace() && !(text[i] == ' ' && i > 0 && text[i - 1] == '\\')
        if (sep) {
            if (start >= 0) yield(start until i)
            start = -1
        } else if (start < 0) {
            start = i
        }
    }
    if (start >= 0) yield(start until text.length)
}

/** The path a whole code span names (`src/a.rs`, `/tmp/x y.png`, `index.html`), or null. */
fun codeSpanPath(code: String): String? {
    val t = code.trim()
    if (t.isEmpty() || t.length > 1024 || '\n' in t) return null
    // A whole path, spaces allowed (a code span is one token).
    if (Regex("""(?:file://)?(?:/|~/|\.{1,2}/)[^\n]*$EXT""").matches(t)) return clean(t)
    fileLinks(t).singleOrNull()?.takeIf { it.first == t.indices }?.let { return it.second }
    if (BARE_RE.matches(t) && t.substringAfterLast('.').lowercase() in BARE_EXT && !t.startsWith('.')) return t
    return null
}

/**
 * A markdown link's target as a file reference, or null when it is a web (or other scheme) link
 * or an anchor: `/abs`, `file:///abs`, `~/x`, `./x`, `../x`, `docs/x.md`, `x.md` (relative).
 */
fun linkTargetPath(url: String): String? {
    val u = url.trim().removePrefix("<").removeSuffix(">")
    if (u.isEmpty() || u.startsWith("#")) return null
    if (u.startsWith("file://")) return clean(u).substringBefore('#').ifEmpty { null }
    val scheme = u.substringBefore(':', "")
    if (scheme.isNotEmpty() && scheme.all { it.isLetterOrDigit() || it == '+' || it == '-' || it == '.' } && !u.startsWith("/")) return null
    return clean(u.substringBefore('#').substringBefore('?')).ifEmpty { null }
}

/**
 * [ref] as the path to ask the machine for: absolute paths as they are (`.` and `..` folded), `~/…`
 * kept for the agent to expand, and relative ones joined to [cwd] (the session's folder); null for a
 * relative reference without a folder to resolve it against.
 */
fun resolveFilePath(ref: String, cwd: String?): String? {
    val r = clean(ref.trim())
    if (r.isEmpty()) return null
    val base = when {
        r.startsWith("/") -> ""
        r == "~" || r.startsWith("~/") -> "~"
        else -> cwd?.trimEnd('/')?.takeIf { it.startsWith("/") || it.startsWith("~") } ?: return null
    }
    val rest = when {
        r.startsWith("/") -> r
        base == "~" -> r.removePrefix("~")
        else -> "$base/$r"
    }
    val parts = ArrayList<String>()
    for (seg in rest.split('/')) {
        when (seg) {
            "", "." -> {}
            ".." -> if (parts.isNotEmpty() && parts.last() != "~") parts.removeAt(parts.size - 1)
            else -> parts += seg
        }
    }
    if (base == "~" || (parts.firstOrNull() == "~")) {
        val tail = parts.dropWhile { it == "~" }
        return "~/" + tail.joinToString("/")
    }
    return "/" + parts.joinToString("/")
}

private val SENSITIVE_DIRS_LOWER = setOf(".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", "keychains")
private val SENSITIVE_BUNDLES = listOf(".agilekeychain", ".opvault")
private val SENSITIVE_NAMES = setOf(
    ".netrc", ".git-credentials", ".npmrc", ".pypirc", ".env", ".envrc", ".dev.vars", ".pgpass",
    "logins.json", "key4.db", "login data", "cookies", "cookies.sqlite",
)
private val SENSITIVE_EXT = setOf("pem", "key", "p12", "pfx", "p8", "kdbx", "1pux", "ovpn", "ppk", "asc", "gpg")
private val HARMLESS_SUFFIX = listOf(".example", ".sample", ".template")

/**
 * Whether [path] names a secret the fleet agent refuses to serve (keys, credentials, `.env`
 * files, `.git/config`): the same list as the agent's, so the app never even asks for one.
 */
fun sensitivePath(path: String): Boolean {
    // Case-insensitive, as the agent (macOS file names are).
    val parts = path.split('/').filter { it.isNotEmpty() }.map { it.lowercase() }
    if (parts.any { p -> p in SENSITIVE_DIRS_LOWER || SENSITIVE_BUNDLES.any { p.endsWith(it) } }) return true
    val name = parts.lastOrNull() ?: return false
    // `config` in any `.git` folder (submodules too).
    if (name == "config" && ".git" in parts.dropLast(1)) return true
    // Keys never count as examples.
    if (name.substringAfterLast('.', "") in SENSITIVE_EXT || name.startsWith("id_rsa") || name.startsWith("id_ed25519") ||
        name.startsWith("id_ecdsa") || ".keychain" in name
    ) return true
    // Environment and Terraform state files, shell histories, cloud credentials.
    if (name.endsWith(".env") || ".tfstate" in name || name.endsWith(".tfvars") || name.endsWith("_history")) return true
    if (name.endsWith(".json") && (name.startsWith("credentials") || "service-account" in name || "firebase-adminsdk" in name)) return true
    // Password managers' exports.
    val csv = name.endsWith(".csv")
    if ("bitwarden" in name && "export" in name) return true
    if (csv && ("passwords" in name || "lastpass" in name || "1password" in name)) return true
    if ("keepass" in name && (csv || name.endsWith(".xml"))) return true
    if (HARMLESS_SUFFIX.any { name.endsWith(it) }) return false
    return name in SENSITIVE_NAMES || name.startsWith(".env.")
}
