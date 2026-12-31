"""What a session wrote, laid out as it wrote it: its question as rows for the pane, and question and text as HTML for the page."""
import html, re, textwrap, unicodedata

POINT = re.compile(r"(\s*)([-*•]|\d{1,2}[.)]|[A-Za-z]\))\s+(?=\S)")

FENCE, RULE = r"\s*(```+|~~~+)", r"\s*([-*_])(\s*\1){2,}\s*"


def width(text):
    return sum(0 if unicodedata.combining(c) else 2 if unicodedata.east_asian_width(c) in "WF" else 1 for c in text)


def tidy(text):
    """Its lines, without empty ones at the ends or two in a row."""
    return re.sub(r"\n\s*\n", "\n\n", "\n".join(x.rstrip() for x in str(text or "").expandtabs(4).splitlines())).strip("\n")


def asking(text):
    """Where the sentence that asks stands, (start, end): the last one with a `?`, before one within a point. None that asks: a short text of one line is it."""
    # A question in quotes or brackets is only told of. A quote opens before a word: 13'5" has none.
    plain = re.sub(r"\([^()\n]*\)|(?<![^\s(\[])[\"“][^\"”\n]+[\"”](?!\w)", lambda x: re.sub("[.!?]", "_", x[0]), text)
    found, at = [], 0
    for one in (plain if "?" in plain else text).split("\n"):
        point = POINT.match(one)
        start = point.end() if point else 0
        for end in re.finditer(r"[.!?][\"')\]]*(?=\s|$)", one):
            if "?" in end.group() and end.end() > start:
                found.append((not point, at + start, at + end.end()))
            start = max(start, end.end() + len(one[end.end():]) - len(one[end.end():].lstrip()))
        at += len(one) + 1
    if found:
        return max(found)[1:]
    return (0, 0) if "\n" in text or len(text) > 140 else (0, len(text))


def rows(text, columns, bold=(0, 0)):
    """The text as rows of (words, bold), line for line as it was written; what goes on hangs under the words of its point. Nothing is cut."""
    out, at = [], 0
    for one in text.split("\n"):
        point = POINT.match(one)
        lead = min(len(one) - len(one.lstrip()), 6)
        hang = min(lead + (len(point.group(2)) + 1 if point else 0), columns // 3)
        row, used, first = [" " * min(lead, hang)] if one.strip() else [], min(lead, hang), True
        row = [(row[0], False)] if row else []
        for word in re.finditer(r"\S+", one):
            heavy, rest = bold[0] <= at + word.start() < bold[1], word.group()
            gap = 0 if first else 1
            if not first and used + gap + width(rest) > columns and used > hang:
                out.append(row)
                row, used, gap = [(" " * hang, False)], hang, 0
            while used + gap + width(rest) > columns:  # longer than a row, as an address is: over several
                n = 1
                while n < len(rest) and used + gap + width(rest[:n + 1]) <= columns:
                    n += 1
                out.append([*row, (" " * gap, False), (rest[:n], heavy)])
                rest, row, used, gap = rest[n:], [(" " * hang, False)], hang, 0
            if row and row[-1][1] == heavy:
                row[-1] = (row[-1][0] + " " * gap + rest, heavy)
            else:
                row += [(" " * gap, False), (rest, heavy)]
            used, first = used + gap + width(rest), False
        out.append([x for x in row if x[0]])
        at += len(one) + 1
    return out


def web(text):
    """Escaped, with its web addresses as links."""
    out, at = [], 0
    for x in re.finditer(r"https?://[^\s<>\"'`]*[^\s<>\"'`.,;:!?)\]*]", text):
        out += [html.escape(text[at:x.start()]), f'<a href="{html.escape(x.group())}">{html.escape(x.group())}</a>']
        at = x.end()
    return "".join(out) + html.escape(text[at:])


def question(text):
    """The question for the page: its own lines and points, the sentence that asks in bold, no other mark read as one."""
    text, out, at = tidy(text), [], 0
    start, end = asking(text)
    for one in text.split("\n"):
        point = POINT.match(one)
        begin = point.end() if point else 0
        a, b = (min(len(one), max(begin, x - at)) for x in (start, end))
        words = web(one[begin:a]) + (f"<b>{web(one[a:b])}</b>" if b > a else "") + web(one[b:])
        if point:
            out.append(f"<div class=point style='margin-left:{min(len(point.group(1)), 6) / 2}em'><span>{html.escape(point.group(2))}</span><div>{words}</div></div>")
        else:
            out.append(f"<div>{words}</div>" if one.strip() else "<br>")
        at += len(one) + 1
    return "".join(out)


class Page:
    """What a session wrote, from its Markdown. `picture(path)` gives (its address, the figure) for a file that is on the page, once each."""

    def __init__(self, picture):
        self.picture, self.used, self.waiting = picture, set(), []

    def inline(self, text):
        out, at = [], 0
        for x in re.finditer(r"(`+)(.+?)(?<!`)\1(?!`)|!?\[([^\]]+)\]\(<?([^)>\n]+?)>?(?:\s+\"[^\"]*\")?\)|\*\*(?=\S)((?:`[^`]*`|[^`])+?)(?<=\S)\*\*|(?<![\w*])\*(?=[^\s*])([^*]+?)(?<=[^\s*])\*(?![\w*])", text):
            out.append(web(text[at:x.start()]))
            at = x.end()
            if x[1]:
                out.append(f"<code>{html.escape(x[2].strip())}</code>")
            elif x[3]:
                out.append(self.link(x[3], x[4]))
            else:
                out.append(f"<b>{self.inline(x[5])}</b>" if x[5] else f"<i>{self.inline(x[6])}</i>")
        return "".join(out) + web(text[at:])

    def link(self, words, to):
        to = re.sub("^file://", "", to)
        found = self.picture(to)
        if found:
            if to not in self.used:
                self.used.add(to)
                self.waiting.append(found[1])
            return f'<a href="{html.escape(found[0])}">{self.inline(words)}</a>' if found[0] else self.inline(words)
        return f'<a href="{html.escape(to)}">{html.escape(words)}</a>' if re.match(r"https?://", to) else self.inline(words)

    def figures(self):
        out, self.waiting = self.waiting, []
        return f"<div class=pics>{''.join(out)}</div>" if out else ""

    def listed(self, items):
        """[(indent, mark, text)] as nested lists. One that only names pictures is those pictures."""
        if all((x := re.fullmatch(r"!?\[[^\]]+\]\(<?([^)>\n]+?)>?\)", t.strip())) and x[1] not in self.used and self.picture(re.sub("^file://", "", x[1])) for _, _, t in items):
            for _, _, t in items:
                self.inline(t)
            return self.figures()
        out, open_ = [], []
        for indent, mark, text in items:
            while len(open_) > 1 and indent < open_[-1][0]:
                out.append(f"</li></{open_.pop()[1]}>")
            if not open_ or indent > open_[-1][0] + 1:
                kind = "ol" if mark[0].isalnum() else "ul"
                out.append(f"<{kind}{'' if not mark[0].isalpha() else ' type=A' if mark[0].isupper() else ' type=a'}>")
                open_.append((indent, kind))
            else:
                out.append("</li>")
            value = f" value={int(mark[:-1]) if mark[0].isdigit() else ord(mark[0].lower()) - 96}" if mark[0].isalnum() else ""  # as it wrote it: the question may name it
            out.append(f"<li{value}>{self.inline(text)}")
        return "".join(out) + "".join(f"</li></{k}>" for _, k in reversed(open_)) + self.figures()

    @staticmethod
    def cells(row):
        row = re.sub(r"^\||(?<!\\)\|$", "", row.strip())
        return [x.strip().replace("\\|", "|") for x in re.split(r"(?<!\\)\|(?=(?:[^`]*`[^`]*`)*[^`]*$)", row)]

    def table(self, lines):
        head, *body = [self.cells(x) for n, x in enumerate(lines) if n != 1]
        row = lambda cells, tag: "<tr>" + "".join(f"<{tag}>{self.inline(x)}</{tag}>" for x in (cells + [""] * len(head))[:max(len(head), len(cells))]) + "</tr>"  # noqa: E731
        return f"<div class=table><table>{row(head, 'th')}{''.join(row(x, 'td') for x in body)}</table></div>" + self.figures()

    @staticmethod
    def heads(lines, n):
        """Whether a table starts there."""
        return "|" in lines[n] and n + 1 < len(lines) and "|" in lines[n + 1] and re.fullmatch(r"[\s|:-]*-[\s|:-]*", lines[n + 1])

    def draw(self, text):
        lines, out, n = tidy(text).split("\n"), [], 0
        while n < len(lines):
            one, start = lines[n], n
            if not one.strip():
                n += 1
            elif fence := re.match(FENCE, one):
                n += 1
                while n < len(lines) and not lines[n].strip().startswith(fence[1]):
                    n += 1
                inner = "\n".join(lines[start + 1:n])
                out.append(f"<pre>{html.escape(textwrap.dedent(inner))}</pre>")
                n += 1
            elif title := re.match(r"#{1,6}\s+(.+?)\s*#*$", one):
                out.append(f"<h3>{self.inline(title[1])}</h3>" + self.figures())
                n += 1
            elif re.fullmatch(RULE, one):
                out.append("<hr>")
                n += 1
            elif self.heads(lines, n):
                while n < len(lines) and "|" in lines[n]:
                    n += 1
                out.append(self.table(lines[start:n]))
            elif POINT.match(one):
                items = []
                while n < len(lines):
                    point = POINT.match(lines[n])
                    if point:
                        items.append((len(point[1]), point[2], lines[n][point.end():]))
                    elif items and lines[n].startswith("  ") and lines[n].strip() and not re.match(FENCE, lines[n]):  # goes on under its point
                        items[-1] = (*items[-1][:2], items[-1][2] + " " + lines[n].strip())
                    elif not (not lines[n].strip() and n + 1 < len(lines) and POINT.match(lines[n + 1])):
                        break
                    n += 1
                out.append(self.listed(items))
            elif one.lstrip().startswith(">"):
                while n < len(lines) and lines[n].lstrip().startswith(">"):
                    n += 1
                out.append(f"<blockquote>{self.draw(chr(10).join(re.sub(r'^( *> ?)+', '', x) for x in lines[start:n]))}</blockquote>")
            else:
                n += 1
                while n < len(lines) and lines[n].strip() and not POINT.match(lines[n]) and not re.match(r"\s*(#{1,6}\s|```|~~~|>|\|)", lines[n]) and not re.fullmatch(RULE, lines[n]) and not self.heads(lines, n):
                    n += 1
                out.append(f"<p>{'<br>'.join(self.inline(x) for x in lines[start:n])}</p>" + self.figures())
        return "".join(out)
