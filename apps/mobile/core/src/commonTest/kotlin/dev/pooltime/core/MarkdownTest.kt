package dev.pooltime.core

import dev.pooltime.core.markdown.MdBlock
import dev.pooltime.core.markdown.Span
import dev.pooltime.core.markdown.Tok
import dev.pooltime.core.markdown.highlight
import dev.pooltime.core.markdown.parseInline
import dev.pooltime.core.markdown.parseMarkdown
import dev.pooltime.core.markdown.plainText
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertTrue

class MarkdownTest {
    @Test
    fun blocks() {
        val md = """
            # Title
            Some **bold** and *it* with `code`.
            Second line of the paragraph.

            - one
              - nested
            - [x] done
            1. first
            2) second
            > quoted
            ---
            | a | b |
            |---|---|
            | 1 | 2 |
            ```rust
            fn main() {}
            ```
            ```
            unclosed
        """.trimIndent()
        val b = parseMarkdown(md)
        assertEquals(MdBlock.Heading(1, listOf(Span.Text("Title"))), b[0])
        val p = assertIs<MdBlock.Paragraph>(b[1])
        assertTrue(Span.Bold("bold") in p.text && Span.Italic("it") in p.text && Span.Code("code") in p.text)
        assertTrue((p.text.last() as Span.Text).text.endsWith("Second line of the paragraph."))
        assertEquals(
            listOf(Span.Text("keep "), Span.Bold("the "), Span.Code("next"), Span.Bold(" flag")),
            dev.pooltime.core.markdown.parseInline("keep **the `next` flag**"),
        )
        assertEquals(1, (b[3] as MdBlock.ListItem).depth)
        assertEquals(true, (b[4] as MdBlock.ListItem).checked)
        assertEquals(2, (b[6] as MdBlock.ListItem).number)
        assertIs<MdBlock.Quote>(b[7])
        assertEquals(MdBlock.Rule, b[8])
        assertTrue((b[9] as MdBlock.TableRow).header)
        assertEquals(2, (b[10] as MdBlock.TableRow).cells.size)
        assertEquals(MdBlock.Code("rust", "fn main() {}", true), b[11])
        assertFalse((b[12] as MdBlock.Code).closed, "a fence still streaming")
    }

    @Test
    fun inlineLinksAndEdgeCases() {
        assertEquals(listOf(Span.Text("see "), Span.Link("docs", "https://example.com/d"), Span.Text(".")), parseInline("see [docs](https://example.com/d)."))
        assertEquals(listOf(Span.Text("at "), Span.Link("https://example.com/a", "https://example.com/a"), Span.Text(".")), parseInline("at https://example.com/a."))
        assertEquals(listOf(Span.Text("snake_case_name and 2*3")), parseInline("snake_case_name and 2*3"))
        assertEquals(listOf(Span.Text("lone ` tick")), parseInline("lone ` tick"))
        assertEquals(listOf(Span.Text("a*b")), parseInline("a\\*b"))
    }

    @Test
    fun highlighterCoversTheBasics() {
        val t = highlight("let x = \"hi\"; // note\n42", "rust")
        assertEquals(Tok.Keyword, t.first { it.text == "let" }.kind)
        assertEquals(Tok.Str, t.first { it.text == "\"hi\"" }.kind)
        assertEquals(Tok.Comment, t.first { it.text == "// note" }.kind)
        assertEquals(Tok.Number, t.first { it.text == "42" }.kind)
        assertEquals("let x = \"hi\"; // note\n42", t.joinToString("") { it.text })
        assertEquals("# c\necho \"x", highlight("# c\necho \"x", "sh").joinToString("") { it.text })
    }

    @Test
    fun quoteReplyQuotesEachLineAfterTheDraft() {
        assertEquals("> one\n>\n> two\n\n", dev.pooltime.core.markdown.quoteReply("", "one\n\ntwo\n"))
        assertEquals("hi\n\n> a\n\n", dev.pooltime.core.markdown.quoteReply("hi  \n", "a"))
    }

    @Test
    fun imagesBecomeLinksToTheImage() {
        assertEquals(
            listOf(Span.Text("See "), Span.Link("Image: Login screen", "docs/login.png"), Span.Text(" and "), Span.Link("Image: b.png", "x/b.png")),
            parseInline("See ![Login screen](docs/login.png) and ![](x/b.png)"),
        )
        assertEquals(listOf(Span.Text("Wow! [not a link")), parseInline("Wow! [not a link"))
    }

    /** Its end was taken for a start, and the rest of the message became code. */
    @Test
    fun aFenceMaySayMoreThanTheLanguage() {
        val blocks = parseMarkdown("```ts title=\"a b.ts\"\nlet a = 1;\n```\nafter\n```py {1,3}\nx\n```")
        assertEquals(listOf(MdBlock.Code("ts", "let a = 1;", true), MdBlock.Paragraph(listOf(Span.Text("after"))), MdBlock.Code("py", "x", true)), blocks)
        assertEquals(listOf(MdBlock.Paragraph(listOf(Span.Code("npm test"), Span.Text(" runs them")))), parseMarkdown("```npm test``` runs them"))
    }

    @Test
    fun aBarInATablesCellIsNoBorder() {
        val row = parseMarkdown("| `a \\| b` | x \\| y |\n|---|---|\n| 1 | 2 |").first() as MdBlock.TableRow
        assertEquals(listOf(listOf(Span.Code("a | b")), listOf(Span.Text("x | y"))), row.cells)
    }

    @Test
    fun codeMayHaveBackticksAndAnAddressBrackets() {
        assertEquals(listOf(Span.Text("use "), Span.Code("a `b` c"), Span.Text(" here")), parseInline("use `` a `b` c `` here"))
        assertEquals(listOf(Span.Text("``` lone")), parseInline("``` lone"))
        assertEquals(listOf(Span.Link("the page", "app/(shop)/page.tsx"), Span.Text(" (new)")), parseInline("[the page](app/(shop)/page.tsx) (new)"))
        // It takes nothing of the sentence after it.
        assertEquals(listOf(Span.Link("x", "https://e.com/a(b"), Span.Text(" and more)")), parseInline("[x](https://e.com/a(b) and more)"))
        assertEquals(listOf(Span.Link("a", "b("), Span.Text(" c")), parseInline("[a](b() c"))
    }

    /** Each showed its marks. */
    @Test
    fun struckTextAddressesAndEntitiesReadAsMeant() {
        assertEquals(listOf(Span.Struck(listOf(Span.Text("the old "), Span.Code("way"))), Span.Text(" the new")), parseInline("~~the old `way`~~ the new"))
        assertEquals(listOf(Span.Text("about ~~ 5 ~~ or ~6")), parseInline("about ~~ 5 ~~ or ~6"))
        assertEquals(listOf(Span.Text("see "), Span.Link("https://example.com/a", "https://example.com/a"), Span.Text(".")), parseInline("see <https://example.com/a>."))
        assertEquals(listOf(Span.Text("a & b <c> \"d\" &copy; "), Span.Code("&amp;")), parseInline("a &amp; b &lt;c&gt; &quot;d&quot; &copy; `&amp;`"))
        assertEquals(listOf(MdBlock.Quote(listOf(Span.Text("one"))), MdBlock.Quote(listOf(Span.Text("two")))), parseMarkdown("> one\n> > two"))
        assertEquals("the old way", plainText(parseInline("~~the old `way`~~")))
        assertEquals(listOf(Span.Text("HEAD~~..main~~")), parseInline("HEAD~~..main~~"))
        assertEquals(listOf(Span.Text("~~x")), parseInline("\\~\\~x"))
        assertEquals(listOf(Span.Italic("R&D"), Span.Text(" "), Span.Link("a & b", "https://e.com/?a=1&b=2")), parseInline("*R&amp;D* [a &amp; b](https://e.com/?a=1&amp;b=2)"))
        assertEquals(listOf(MdBlock.Quote(listOf(Span.Text(">50% of users")))), parseMarkdown("> >50% of users"))
        assertEquals(listOf(MdBlock.Quote(listOf(Span.Text("2027 was fine")))), parseMarkdown("> > 2027 was fine"))
        assertEquals(listOf(MdBlock.Quote(emptyList())), parseMarkdown(">".repeat(20_000)))
        assertEquals(listOf(Span.Text("<tag>")), parseInline("\\<tag\\>"))
    }
}
