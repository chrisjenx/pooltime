# Answer a question on its page in the browser

Issue #714. Status: draft, before its security review.

## What it does

A question that waits for its owner opens as a page in the browser, with its pictures and what was said. There the owner picks an
option or writes, pastes or drops pictures, and presses **Send**. The session that asked gets words and pictures. **Not in it:**
permission prompts and plans (they have rules of their own), a page away from the owner's computer, and a question that a session only
wrote in its text, unless it stands on a list.

## Who serves it

`pooltime view`, on `127.0.0.1` of the owner's computer. It alone has the view token, which is what "the owner pressed" means to the
fleet server; the token never reaches the browser. All pages of one run of the view share one address and port, picked anew each run.
Nothing a session made is served there but pictures: its HTML pages stay on their session's own port, which is another origin.

One page for three kinds of question. What differs is where the view reads the question and how it hands the answer over:

| Question | Read from | The answer goes |
|---|---|---|
| on a built-in list | `GET /lists/{id}` | `POST /lists/{id}/questions/{Q}/answer` with `shown` |
| a session's open dialog | the session's machine (as in #691) | a reply with `dialog`, `answers`, `shown`: into that dialog or nowhere |
| on a session's board: the try-out | `board.json` | where the board names the dialog it stands for: as above, straight to the session that asked. Else a reply to the board's session (`Q29: …`), as the phone app does |

**The try-out needs no change.** Its line "See 2 pictures, and what was said" opens a file that its board names as that question's `page`.
The view knows that and opens its own page in place of the file. Without a live board, or with an older view, the file opens as today.

## How an answer gets there

1. The page sends which version of the question it showed, the option or the words, and the numbers of its pictures. The view compares
   the version with its own copy, and sends on `shown` from **its** copy, never what the page says it showed.
2. The view holds the answer for 5 seconds (10 where it can't be undone), as it does for one given in the terminal. Page and terminal
   both show it, and both can take it back. An answer in either place is one and the same.
3. Pictures come first: the view uploads each to the machine of the session that gets the answer (`POST /sessions/{id}/uploads`, which exists),
   and the words name the file where it landed: `[Image #1: .pooltime-uploads/answer-1.png]`. If one doesn't arrive, no answer goes, and it is tried again.
4. The page says "sent" only once the fleet server or the session took it.

An option with words or pictures added goes to a dialog as the option with a note. A list takes one or the other, so there it goes as words that
begin with the option. That way "Yes, but …" never counts as a plain yes.

## Why only the owner's own press sends

**The page and its address hold nothing that can send.** A browser has to be let in once for each run of the view: the view
shows a code of six digits in the terminal, the owner types it on the page, and gets a key back that this browser keeps for this address.
Every answer and every picture needs the key. Whoever only reads the page, its address, the process list or the browser's history has none.
The code is in no address, file or log. It works once; after 5 wrong tries there is another, and after 3 of those none until the view starts again.

| Who might try | What stops it |
|---|---|
| a web page that guesses the address | a random port, and 128 random bits in the path; a wrong path is a bare 404 |
| a web page that knows it, a form from elsewhere | `Origin` has to be this address to the letter, the key goes in a header of its own, and the body is JSON or a picture. A form can do none of these. No CORS answer is ever given. `Sec-Fetch-Site` has to be `same-origin`: another port of `127.0.0.1` is only `same-site` |
| DNS rebinding | `Host` has to be `127.0.0.1:<port>` |
| a page that shows ours in a frame, to steal a click | `frame-ancestors 'none'`, `Cross-Origin-Opener-Policy: same-origin` |
| a page of a session, on another port | another origin: it can neither read the key nor the page. The key is no cookie, as those go to every port |
| a session or program that reads the page, its address or the history | it has no code and no key |
| script in what a session wrote | everything is text, drawn by pooltime's own code, which makes elements and never HTML. The policy is `default-src 'none'`, one script by its hash, `connect-src 'self'`, trusted types. Pictures go by their first bytes, each with a policy of its own (`sandbox`), as an SVG opened by itself could run script |
| a leftover of an earlier program on the port | the first page clears the browser's storage for it; service workers are refused |
| our own script | only on a real click or key (`isTrusted`), and not within 1.5 seconds after the question came up or changed |

**What stays possible, said openly.** A program that runs as the owner's user can use what that user can: `view.toml`, the browser's own files (where
the key lies until the view ends), or the browser itself by remote control. That is the limit that
[the owner's answers](2026-12-30-owner-answers-design.md) already have. And what stands beside a question is its session's word.

## When something is different by then

| | The page |
|---|---|
| answered elsewhere, taken back, its session gone | says so, with the answer where it is known. What was written stays, to copy |
| asks something else now | shows the new question, and the press has to be made again |
| left open for hours | asks the view every 2 seconds, every 15 while it isn't in front. So it says the above by itself, and sends nothing stale: the fleet server and the session's machine compare once more |
| the view is gone | says so, takes no answer, and keeps words and pictures. A view started later has another address: open the question from it again |
| the session's machine is away | the answer waits in the view, and page and terminal say so |

An open page alone doesn't keep the view from updating itself; one with something typed in the last 10 minutes does. While something is typed, the
fleet server knows that the answer is begun (`begun.rs`), so no assistant closes the question meanwhile.

## Limits

8 pictures of 10 MB each: PNG, JPEG, GIF or WebP, by their first bytes. They lie in the view's memory until they are sent. Logs have the
question's number and what became of it, never words, pictures, code or key.

## Ways not taken

- **A one-time address that lets the browser in without a code.** `open` shows the address in the process list: a program that watches it could be first.
- **A key in a cookie.** Every program that serves a port on `127.0.0.1` would get it.
- **A yes in the terminal for each answer.** Safe, but then one is back in the terminal, which is what this is to save.
- **Touch ID for each answer (a passkey).** The strongest, and too much for each of many questions; not on every computer.
- **The fleet server serves the page.** It would need a sign-in in the browser, and a page that can answer would be reachable from more than this computer.
- **Script in the try-out's own page.** A session would hold what sends as the owner.

## Tests

Refused, with nothing sent on: another `Origin`, `Host` or port, a form, no key, a wrong key, a wrong code five times, the key of an earlier run, a
question that is over, another version than the open one. A session's `<script>`, SVG and link stay harmless. A picture that is none by its bytes. One
answer from page and terminal at once arrives once. And the whole way in a real browser against a real fleet server: pasted picture and words reach the session.
