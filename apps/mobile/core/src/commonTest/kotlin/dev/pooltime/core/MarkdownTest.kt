package dev.pooltime.core

import dev.pooltime.core.markdown.MdBlock
import dev.pooltime.core.markdown.Span
import dev.pooltime.core.markdown.Tok
import dev.pooltime.core.markdown.highlight
import dev.pooltime.core.markdown.parseInline
import dev.pooltime.core.markdown.parseMarkdown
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
}
