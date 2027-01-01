# Answer a question on its page in the browser

Issue #714. Status: changed by three rounds of security review, and cleared by it. Since then an answer goes at once: the 5 seconds in which it
was held are gone ("How an answer gets there", 2).

## What it does

A question that waits for its owner opens as a page in the browser, with its pictures and what was said. There the owner picks an
option or writes, pastes or drops pictures, and presses **Send**. The session that asked gets words and pictures.

**Not on the page:** permission prompts and plans; a list's question that is marked as one that can't be undone (the page says to answer it in
`pooltime view`); a question a session only wrote in its text, unless it stands on a list.

## Who serves it

`pooltime view`, on the owner's computer. The page is a **file** it writes and opens; the file asks the view for the question and hands it the answer, at a port of
`127.0.0.1` picked anew for each run. No page is served there. The view sends the answer with its view token, which is what "the owner pressed" means to the fleet
server; the browser never gets that. A task of its own does it, so it works while a session is open in the view too.

One page, one way to send, three places a question can come from:

| Question | Read from | The answer goes |
|---|---|---|
| on a built-in list | `GET /lists/{id}` | `POST /lists/{id}/questions/{Q}/answer` with `shown` |
| a session's open dialog | the session's machine (#691) | a reply with `dialog`, `answers` and `shown`: into that dialog or nowhere |
| on a session's board (the try-out) | `board.json` | where the board names the dialog of a session in its profile: as above, straight to the session that asked. Else a message to the board's session |

**It opens** by `Ctrl+P` on the question in `pooltime view`, and by a click on the try-out's line "See 2 pictures, and what was said": its board names that
file as the question's `page`, so the view opens its own page instead. The try-out needs no change. The terminal's own Cmd-click opens the file as today. With its assistant on the view's own computer that
click is Claude Code's and opens the file as today; the key works there too.

## How an answer gets there

1. The page sends the version of the question it showed, and the option or words. The view sends on `shown` from what **it** drew, and the server or
   the session's machine compares that with what is asked now. For a message to a board's session the view reads the board again right before. A question that changed is shown anew and needs a new press.
2. It goes at once. Choosing and **Send** are two presses already, and the owner waited for the 5 seconds in which it was held to be taken back. From the press on
   a list's page that is open in the view shows the question as answered, and takes no other answer to it. A list's answer can be changed until it is read: the version of a question has the answer that is there, so a press
   replaces only the one that the page showed, as far as the view can tell: it compares right before it sends, and the server takes the later of two. An answer that is tried again, because nothing was heard of it, first
   looks whether it or a later one is there by now. While it can't be handed over it can be taken back, on the page or in the view; once it may have arrived it can't.
3. Then the pictures go to the machine of the session that gets the answer (`POST /sessions/{id}/uploads`, which exists), under names the view makes, and the words
   say where each landed: `[Image #1: .pooltime-uploads/answer-1.png]`. If one doesn't arrive, no answer goes, and all is tried again.
4. The page says "sent" once the fleet server or the session took it.

An option with words or pictures added goes everywhere as words that begin with the option: "Yes, but …" never counts as a plain yes. Where a dialog's question takes several, the picks stay picks and the words stand beside them.

**A message to the board's session is made by the view** from what the owner saw: `Q29: `, the option or their words, and `(To the question: “…”)`. Its pictures go in the message itself. The number has to be
letters and digits, at most 16; a question with another can't be answered here. Never the
board's `send` or `own_words`, which could say something else. An answer goes the way that the question had when Send was pressed: where that changes the question is shown anew, and one that a dialog refuses never becomes a message.

## Why only the owner's own press sends

**Only the file has the key.** Its name says nothing, and at the port there is nothing to see: every call needs the key, which is 256 random bits.

1. The owner's key press or click in the view writes the page as a file only their user can read, in pooltime's own folder, under a name that sessions are denied to read
   (`~/.pooltime/fleet/.page.tmp-….html`), and opens it. The process list and the browser's history show that name.
2. The key in it is good for that one question and one page. When a second page comes with it, two had the file: the key ends, and page and view say so. The view takes no answer within 1.5 seconds after the first page came up, which gives the second one a moment to end the key. That is no more than a moment, and none for a browser that only starts then: the first page deletes the file, so it finds none.
   An answer that the first page has sent by the time the key ends may be out, and view and page say so; nothing else that was on its way with the key counts.
3. The file is deleted once the page is up. Where none comes up within a minute, the key ends and the file goes too; a view that ends deletes those that didn't come up, and one that starts those that another left behind more than 5 minutes ago.
   The key is never in an address, a cookie or the browser's storage. After a reload the question is opened again from the view; the page warns before it is left with something written.
4. The page asks for nothing and shows nothing when it is in a frame or was opened by another page. At the port, a browser's question before the call (`OPTIONS`), which can't carry the key,
   is told only that a file may send this one header.

| Who might try | What stops it |
|---|---|
| a web page that guesses or knows the port, a form from elsewhere | it has no key, which goes in a header that no form can set. `Origin` has to be `null`, as a file's is; a website has its own name there, except in a sandboxed frame, which can tell that a view has the port and no more. The key is asked for before anything of a call is read |
| DNS rebinding | `Host` has to be `127.0.0.1:<port>`; and it has no key |
| a session's page on another port of `127.0.0.1` | the same; the key is no cookie, as those go to every port |
| a page that steals a click (in a frame, or in a window under the pointer) | no website can frame or open a file, and a session's own file that does finds an empty page (4). And no press counts within 1.5 seconds after the page came up, came to the front, or changed |
| a session or program that reads the page, its address, the history or the process list | a name of a file that is gone |
| a program that had the port before | nothing: no page comes from the port, so nothing it left in the browser is used |
| script in what a session wrote | it is drawn as text, by code that makes no HTML of it. The policy allows one script and one style by their hash, pictures only as the page made them, nothing else. An SVG is only ever shown as an image, where it runs nothing |
| our own script | sends only on a real click or key (`isTrusted`) |

**What a session wrote is set apart** in a frame of its own with the session's name, machine and project as the fleet knows them, not as a board says. Characters
that don't show or turn text around are made visible. Links are `http(s)` only, shown whole, and don't tell where they were clicked. What can't be drawn as what it says is left as it stands, so nothing is dropped. Where a board stands for another session's dialog, the text and the suggestion have the name of the board's session.

**What stays possible, said openly.** A picture is what it was when the page drew it: a session can write another one into the same file after that. A program that runs as the owner's user can do what that user can: read `view.toml` or the page's file, or work their
browser by remote control. That is the limit [the owner's answers](2026-12-30-owner-answers-design.md) already have. Only a list's question can say that it can't be undone, and stays in the
terminal for it. A dialog and a board have no such mark, so a merge or a delete that a session asks about is answered on the page like anything else.

## Going on to the next question (added 2027-01-01)

A page opened from an assistant's page goes on to what else waits under *Needs you* there (`ask_page/stack.rs`). The
owner approved the screens and this behaviour.

The key is then good for more than one question, which is the change for "Why only the owner's own press sends": one
page can answer all that waits on that assistant's page. It stays as narrow as this:

- Only the view picks the next question, from what its own page has under *Needs you*. A call names no question, only a
  *step*: one that the page was already shown.
- An answer and its pictures name their step, and are taken only for the one on the screen. Each step has its own
  version, read and compare, as a page of one question does.
- A move names the step it was pressed on, so two presses move once. The view takes no answer for 1.5 seconds after a
  question came up.
- A second page with the key ends every step.

A question left for an earlier answer comes back before anything new. A board's questions are named at the end, not
shown in turn.

A page opened from a session, by `Ctrl+P` there or by a click on a board, has its one question as before.

While a session is open in the view, the view says nothing more to the page. The page goes by what was answered there
for 5 seconds, then reads the question itself: an answer of the view's that has not arrived by then shows as open
again.

## When something is different by then

| | The page says |
|---|---|
| answered elsewhere, taken back, its session gone | that it is over, with the answer where it is known (a list; of a dialog only that it isn't asked any more). What was written stays, to copy |
| answered in `pooltime view` | that at once, with the answer, also while it is on its way from there. Taken back there, it is open again |
| left open for hours | the same: the view tells it what is new, and reads the question every 2 seconds. Nothing stale can be sent, as it is compared once more |
| the view is gone | that it can't send any more, or, with an answer on its way, that this may not have arrived. It asks no more, since another program could have the port by then. Words and pictures stay |
| the session's machine is away | that the answer waits, and for what. The page of a list that is open in `pooltime view` says it too, and takes it back also when the page in the browser is closed |

Answered on the page and in the terminal at the same moment, both are the owner's: a dialog takes the first, a list the later one, as today. The view doesn't update itself while an answer or
a picture is on its way, or something was written in the last 10 minutes. While something is written, no assistant closes the dialog (`begun.rs`).

## Limits

8 pictures of 10 MB each and 40 MB together, PNG, JPEG, GIF or WebP by their first bytes. They lie in the session's folder, as those from the phone do. A dialog with several questions is one page
and one press, with an answer to each. One with previews is answered in its session. Nothing of an answer is logged.

## Ways not taken

- **A code from the terminal, typed on the page.** Any page can ask for a code; one typed into the wrong page lets that in.
- **A page served at an address, with a ticket that works once.** The address stands in the process list and the history, and a worker that a program left on that port could answer in the page's place.
- **A key in a cookie or the browser's storage.** Every port of `127.0.0.1` gets the one; every page of that address has the other.
- **A yes in the terminal, or Touch ID, for each answer.** Safe, but it is what this is to save.
- **The fleet server serves the page.** A sign-in in the browser, and a page that can answer in reach of more than this computer.
- **Script in the try-out's own page.** A session would hold what sends as the owner.

## Tests

Refused, with nothing sent on: another step's answer, another `Origin` or `Host`, a form, no key, another question's key, a second page with the same key, a page in a frame, a key nobody used for a minute, a question that is over, another version than the open one,
one that can't be undone. A board whose `send` or number says something else. A session's `<script>`, SVG and link stay harmless. A picture that is none by its bytes. And the whole way in a real browser against a
real fleet server: a pasted picture and words reach the session that asked.
