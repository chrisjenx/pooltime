import os, sys, time, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "plugin", "lib"))
from words import Page, asking, question, rows, tidy, width  # noqa: E402


class Words(unittest.TestCase):
    def test_a_question_that_is_only_quoted_is_not_the_one_that_asks(self):
        text = 'Is the tone right? (Two of them: "Sorry. Which shop was it?") The first begins: "Hello."'
        self.assertEqual(text[slice(*asking(text))], "Is the tone right?")
        text = 'May a 13\'5" rig pass (4 m, is it?), as "it fits"?'
        self.assertEqual(text[slice(*asking(text))], text)

    def test_what_it_asks(self):
        for said, asks in (("Merge it? It is small.", "Merge it?"), ("Two ways.\n1. Fast\n2. Slow\n\nWhich one?", "Which one?"), ("Send it, with 4 problems in 1.2?\n\n1. Frozen. Why?\n2. Slow",
                           "Send it, with 4 problems in 1.2?"), ("See https://a.b/c?d=1 first. All right?", "All right?"), ("Say yes.", "Say yes."), ("One\nTwo", ""), ("", "")):
            start, end = asking(said)
            self.assertEqual(said[start:end], asks)

    def test_rows_lose_nothing(self):
        said = tidy("A long address: https://example.com/" + "x" * 90 + " and 日本語 text.\n\n\n\n  - a point within, with more words than fit\n12) twelve\ta tab")
        for wide in (15, 25, 61):
            out = ["".join(t for t, _ in r) for r in rows(said, wide)]
            self.assertTrue(all(width(r) <= wide for r in out), out)
            self.assertEqual("".join("".join(out).split()), "".join(said.split()))
            self.assertNotIn(["", ""], [out[n:n + 2] for n in range(len(out))])

    def test_the_question_on_the_page(self):
        seen = question("Set <these>:\n1. Source: $cart.tag.**\n\nDone?")
        for part in ("&lt;these&gt;", "<span>1.</span><div>Source: $cart.tag.**</div>", "<br>", "<b>Done?</b>"):
            self.assertIn(part, seen)

    def draw(self, text, files=()):
        page = Page({f: (f"{n}.png", f"<figure>{f}</figure>") for n, f in enumerate(files, 1)}.get)
        return page.draw(text), page

    def test_what_was_written(self):
        seen, _ = self.draw("## Built\n**Bold: `$cart.tag.**` and `a|b`** and $cart.tag.** stay, 2 * 3 * 4\n- one\n  - within\n- two\n  goes on\n\n| A | B |\n|---|:-:|\n| `x|y` | <b> |\n\n```\na  <b>\n```\n[t](https://a.b/c_d) [f](/r/x.py)")
        for part in ("<h3>Built</h3>", "<b>Bold: <code>$cart.tag.**</code> and <code>a|b</code></b> and $cart.tag.** stay, 2 * 3 * 4", "<ul><li>one<ul><li>within</li></ul></li><li>two goes on</li></ul>",
                     "<th>A</th><th>B</th>", "<td><code>x|y</code></td><td>&lt;b&gt;</td>", "<pre>a  &lt;b&gt;</pre>", '<a href="https://a.b/c_d">t</a> f'):
            self.assertIn(part, seen)
        self.assertNotIn("---", seen)

    def test_its_marks_are_kept(self):
        seen, _ = self.draw("a) Fast\nb) Slow\n\nThen:\n3. x\n   ```\n   one\n     two\n   ```\n5. y\nA | B\n--|--\n1 | 2\n\nend\n---")
        for part in ("<ol type=a><li value=1>Fast</li><li value=2>Slow", "<li value=3>x", "<pre>one\n  two</pre>", "<li value=5>y", "<td>1</td><td>2</td>", "<p>end</p><hr>"):
            self.assertIn(part, seen)

    def test_no_text_takes_long(self):
        for bad in ("**" + "`a` " * 700, "**a " * 700, "`" * 3000, "[" * 3000, "* a" * 1000, "> " * 1400 + "x", "|-" * 1500, "- " * 1500, "`a" * 1500, "](" * 1500):
            began = time.time()
            self.draw(bad), question(bad), rows(tidy(bad), 61, asking(tidy(bad)))
            self.assertLess(time.time() - began, 2, bad[:20])

    def test_nothing_a_session_writes_becomes_a_script(self):
        for bad in ("<script>x</script>", "[a](javascript:x)", '[a](https://a.b/"onclick="x)', "`<img src=x>`", '# <b onclick="x">'):
            seen, _ = self.draw(bad)
            for part in ("<script", "javascript:", '"onclick', "<img", "<b onclick"):
                self.assertNotIn(part, seen)
            self.assertNotIn("<script", question(bad))

    def test_a_picture_stands_once_where_the_text_names_it(self):
        seen, page = self.draw("**Screens**\n- [One](/r/1.png)\n- [Two](/r/2.png)\n\nLook at [one](/r/1.png) again, and [three](/r/3.png).", ["/r/1.png", "/r/2.png", "/r/3.png", "/r/4.png"])
        self.assertEqual([seen.count(f"<figure>/r/{n}.png") for n in (1, 2, 3, 4)], [1, 1, 1, 0])
        self.assertNotIn("<li>", seen)
        self.assertEqual(page.used, {"/r/1.png", "/r/2.png", "/r/3.png"})


if __name__ == "__main__":
    unittest.main()
