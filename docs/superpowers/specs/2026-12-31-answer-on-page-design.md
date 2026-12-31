# Answer a question on its page in the browser

Issue #714. Status: changed by its first security review.

## What it does

A question that waits for its owner opens as a page in the browser, with its pictures and what was said. There the owner picks an
option or writes, pastes or drops pictures, and presses **Send**. The session that asked gets words and pictures.

**Not on the page:** permission prompts and plans; what can't be undone (it says to answer that in `pooltime view`); a question a session
only wrote in its text, unless it stands on a list.

## Who serves it

`pooltime view`, on `127.0.0.1` of the owner's computer, at a port picked anew for each run. It sends the answer with its view token, which is what
"the owner pressed" means to the fleet server; the browser never gets that. A task of its own does it, so it works while a session is open in the view too.

One page, one way to send, three places a question can come from:

| Question | Read from | The answer goes |
|---|---|---|
| on a built-in list | `GET /lists/{id}` | `POST /lists/{id}/questions/{Q}/answer` with `shown` |
| a session's open dialog | the session's machine (#691) | a reply with `dialog`, `answers` and `shown`: into that dialog or nowhere |
| on a session's board (the try-out) | `board.json` | where the board names the dialog of a session in its profile: as above, straight to the session that asked. Else a message to the board's session |

**It opens** by a key on the question in `pooltime view`, and by a click on the try-out's line "See 2 pictures, and what was said": its board names that
file as the question's `page`, so the view opens its own page instead. The try-out needs no change. With its assistant on the view's own computer that
click is Claude Code's and opens the file as today; the key works there too.

## How an answer gets there

1. The page sends the version of the question it showed, and the option or words. The view sends on `shown` from what **it** drew, and the server or
   the session's machine compares that with what is asked now. A question that changed is shown anew and needs a new press.
2. It is held for 5 seconds, with **Take back** on the page. Closing the view sends it at once, as with answers given in the terminal.
3. Then the pictures go to the machine of the session that gets the answer (`POST /sessions/{id}/uploads`, which exists), under names the view makes, and the words
   say where each landed: `[Image #1: .pooltime-uploads/answer-1.png]`. If one doesn't arrive, no answer goes, and all is tried again.
4. The page says "sent" once the fleet server or the session took it.

An option with words or pictures added goes everywhere as words that begin with the option: "Yes, but …" never counts as a plain yes.

**A message to the board's session is made by the view** from what the owner saw: `Q29: `, the option or their words, and the question in quotes. Never the
board's `send` or `own_words`, which could say something else. Which way an answer goes is settled when the page opens, and one that a dialog refuses never becomes a message.

## Why only the owner's own press sends

**The address shows nothing and can do nothing.** Behind it is an empty page. What it shows and sends takes a key that only the page the view opened has:

1. The owner's key press or click in the view writes a file only their user can read, in pooltime's own folder (`~/.pooltime/fleet`, which sessions are denied), and opens that. The process list shows its name only.
2. The file sends the browser on with a ticket that works once, within a minute. The page trades it for its key, and the file is deleted.
3. The key is kept in that page's memory: not in the address, a cookie or the browser's storage. It is good for that one question. After a reload one opens the question again.
4. If a ticket comes twice, somebody else had it: the key made from it ends, what it sent is taken back if it still can be, and page and view say so.

| Who might try | What stops it |
|---|---|
| a web page that guesses or knows the address, a form from elsewhere | it has no key. Besides, `Origin` and `Host` have to be this address to the letter and `Sec-Fetch-Site` `same-origin`; the key goes in a header of its own, which no form can set; no other origin is ever allowed |
| DNS rebinding | `Host` |
| a session's page on another port of `127.0.0.1` | another origin; the key is no cookie, as those go to every port |
| a page that steals a click (in a frame, or in a window under the pointer) | no frames; a page that somebody else opened has no key; and no press counts within 1.5 seconds after the page came up, came to the front, or changed |
| a session or program that reads the page, its address, the history or the process list | nothing there is of use |
| script in what a session wrote | it is drawn as text, by code that makes no HTML of it. The policy allows one script and one style by their hash, pictures only from the page itself, nothing else. An SVG is only ever shown as an image, where it runs nothing |
| our own script | sends only on a real click or key (`isTrusted`) |

**What a session wrote is set apart** in a frame of its own with the session's name, machine and project as the fleet knows them, not as a board says. Characters
that don't show or turn text around are made visible. Links are `http(s)` only, shown whole, and don't tell where they were clicked.

**What stays possible, said openly.** A program that runs as the owner's user can do what that user can: read `view.toml` or the ticket's file, or work their
browser by remote control. That is the limit [the owner's answers](2026-12-30-owner-answers-design.md) already have; what can't be undone therefore stays in the terminal.
A program whose page once ran in the owner's browser on the very port the view picks later could have left a worker there. Workers are told to go and storage is cleared on every load, but one that is
there answers first: about 1 in 40,000 for each port it took.

## When something is different by then

| | The page says |
|---|---|
| answered elsewhere, taken back, its session gone | that it is over, with the answer where it is known. What was written stays, to copy |
| left open for hours | the same: it asks the view every 2 seconds. Nothing stale can be sent, as it is compared once more |
| the view is gone | that it was closed. It asks no more, since another program could have the port by then. Words and pictures stay |
| the session's machine is away | that the answer waits in `pooltime view` |

Answered on the page and in the terminal at once, both are the owner's: a dialog takes the first, a list the later one, as today. The view doesn't update itself while an answer or
a picture is on its way, or something was written in the last 10 minutes. While something is written, no assistant closes the dialog (`begun.rs`).

## Limits

8 pictures of 10 MB each, PNG, JPEG, GIF or WebP by their first bytes. They lie in the session's folder, as those from the phone do. A dialog with several questions is one page
and one press, with an answer to each. One with previews is answered in its session. Logs have what became of an answer, never words, pictures, ticket or key.

## Ways not taken

- **A code from the terminal, typed on the page.** Any page can ask for a code; one typed into the wrong page lets that in.
- **The ticket in the address `open` is given.** It stands in the process list: a program that watches it could be first.
- **A key in a cookie or the browser's storage.** Every port of `127.0.0.1` gets the one; a window that another page opened has the other.
- **A yes in the terminal, or Touch ID, for each answer.** Safe, but it is what this is to save.
- **The fleet server serves the page.** A sign-in in the browser, and a page that can answer in reach of more than this computer.
- **Script in the try-out's own page.** A session would hold what sends as the owner.

## Tests

Refused, with nothing sent on: another `Origin`, `Host` or port, a form, no key, another question's key, a ticket used twice or too late, a question that is over, another version than the open one,
one that can't be undone. A board whose `send` says something else. A session's `<script>`, SVG and link stay harmless. A picture that is none by its bytes. And the whole way in a real browser against a
real fleet server: a pasted picture and words reach the session that asked.
