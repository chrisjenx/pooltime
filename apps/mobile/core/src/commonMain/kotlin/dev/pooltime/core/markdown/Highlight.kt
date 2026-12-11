package dev.pooltime.core.markdown

/** Token kinds a code view colours. */
enum class Tok { Plain, Keyword, Str, Comment, Number }

data class Token(val kind: Tok, val text: String)

private val KEYWORDS = setOf(
    "fn", "let", "mut", "pub", "impl", "struct", "enum", "trait", "use", "mod", "match", "if", "else", "for", "while",
    "loop", "return", "async", "await", "const", "static", "type", "where", "self", "Self", "true", "false", "null",
    "fun", "val", "var", "class", "object", "interface", "import", "package", "when", "is", "in", "def", "from",
    "function", "export", "default", "new", "this", "try", "catch", "finally", "throw", "switch", "case", "break",
    "continue", "public", "private", "protected", "internal", "override", "None", "True", "False", "elif", "with",
    "as", "not", "and", "or", "lambda", "yield", "func", "go", "defer", "package", "do", "then", "fi", "echo",
)

/**
 * A language-agnostic highlighter: strings, `//` `#` `--` and block comments, numbers and common
 * keywords. Good enough to make code readable on a phone; it never fails on odd input.
 */
fun highlight(code: String, lang: String = ""): List<Token> {
    val hashComments = lang.lowercase() in setOf("", "sh", "bash", "zsh", "shell", "py", "python", "rb", "ruby", "toml", "yaml", "yml")
    val out = ArrayList<Token>()
    val plain = StringBuilder()
    fun emit(kind: Tok, text: String) {
        if (plain.isNotEmpty()) { out += Token(Tok.Plain, plain.toString()); plain.clear() }
        out += Token(kind, text)
    }
    var i = 0
    while (i < code.length) {
        val c = code[i]
        when {
            code.startsWith("//", i) || code.startsWith("--", i) && lang.lowercase() in setOf("sql", "lua") ||
                c == '#' && hashComments && (i == 0 || code[i - 1].isWhitespace()) -> {
                val end = code.indexOf('\n', i).let { if (it < 0) code.length else it }
                emit(Tok.Comment, code.substring(i, end)); i = end
            }
            code.startsWith("/*", i) -> {
                val end = code.indexOf("*/", i + 2).let { if (it < 0) code.length else it + 2 }
                emit(Tok.Comment, code.substring(i, end)); i = end
            }
            c == '"' || c == '\'' || c == '`' -> {
                var j = i + 1
                while (j < code.length && code[j] != c && code[j] != '\n') j += if (code[j] == '\\') 2 else 1
                val end = (j + 1).coerceAtMost(code.length)
                emit(Tok.Str, code.substring(i, end)); i = end
            }
            c.isDigit() && (i == 0 || !code[i - 1].isLetterOrDigit() && code[i - 1] != '_') -> {
                var j = i
                while (j < code.length && (code[j].isLetterOrDigit() || code[j] == '.' || code[j] == '_')) j++
                emit(Tok.Number, code.substring(i, j)); i = j
            }
            c.isLetter() || c == '_' -> {
                var j = i
                while (j < code.length && (code[j].isLetterOrDigit() || code[j] == '_')) j++
                val w = code.substring(i, j)
                if (w in KEYWORDS) emit(Tok.Keyword, w) else plain.append(w)
                i = j
            }
            else -> { plain.append(c); i++ }
        }
    }
    if (plain.isNotEmpty()) out += Token(Tok.Plain, plain.toString())
    return out
}
