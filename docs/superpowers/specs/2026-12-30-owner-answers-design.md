# The owner's answer goes straight to the session that asked

Issue #509, part 1 of assistant sessions (#434, #435). Also #653. Status: for security review; the part marked
**owner's decision** is not built before their yes.

## Why

A session's question stands on another session's [board](../../fleet.md#a-sessions-board). The owner answers it there. Today
that answer is a message to the *board's* session (`Q29: 1`), and that session passes it on. So it waits while that session is
busy, is lost to the asker while it is down, and where no dialog is open it arrives as another session's message, which Claude
Code rightly doesn't take for the user's approval: the owner is asked twice.

**Goal:** the press reaches the asking session from pooltime, as the owner's, also while the board's session is busy or down, and
the asker doesn't ask again. **Not a goal:** a new screen, the list itself, answers given by an assistant.

## Who is who

| Holder | Credential | May send as the owner |
|---|---|---|
| `pooltime view`, the phone app | a view or admin token, from a join code the owner made | yes: this is what "the owner pressed" means |
| a machine's agent, and every session through its MCP tools | a machine token | never |
| a session's own files (its board) | none | never: a board only says what to show and which dialog it is about |

pooltime can't see a finger. "The owner's press" is a request with a view token, sent by a program that only sends on a key or a
tap. Three limits, said openly:

1. **The same user on the same computer.** A session on a computer that joined as a view runs as the user who owns
   `view.toml`. The guard rules and denied reads keep sessions from it; the system doesn't. This is so today for every reply.
   What changes: `pooltime view reply` refuses to run inside a Claude Code session (`CLAUDECODE` in its environment), which
   closes the one way that needs no token to be read. A guard against drift, not a wall.
2. **`fleet_answer` stays**, with a machine token: a session passes on what the owner chose. The server can't check that, and says
   so. Nothing new is built on it. It goes, or gets a check, once no list needs it (own issue).
3. **A list drawn inside a session** (the try-out's pane) can't prove a press: its program and the model's shell are the same
   user. Its answers go on through its session. A press there can count only once `pooltime view` itself takes it (part 6 of #435).

So this part is for answers given in the app, on any board, and is there for `pooltime view` once that shows boards.

## A question in a dialog

The app has the board and its `covers`, which name `{session, dialog}`. For a question `from.session = S` where exactly one
`covers` entry of S names a dialog D, the app sends the answer as a reply **to S**, not to the board's session:

```json
POST /fleet/v1/sessions/S/reply
{"text": "Yes", "send_id": "…", "dialog": "toolu_…",
 "answers": [{"question": "Merge #12?", "picked": ["Yes"]}],
 "shown": [{"question": "Merge #12?", "options": [{"label": "Yes", "description": "…"}, {"label": "No"}]}]}
```

`shown` is new: what the owner had before them. With it the server is strict:

1. View token, or `403`. Protocol, holder, `send_id` as for any reply.
2. It looks at S (`Peek`, quietly). The open dialog has to be D. Its questions have to be exactly `shown`: the same number, order,
   texts, labels and descriptions, both sides masked and shortened alike. An option with a preview counts as different: the board
   has none to show.
3. Every question needs an answer: a dialog closes with its first one.
4. Then the answers go by the hook beside the dialog, as today. With no hook, a dialog of one question takes its one text, for D
   only. Never as a message, whatever fails.

| Refusal (nothing was delivered) | Code | The app |
|---|---|---|
| other words, more questions than answered, no hook for several, an answer that doesn't fit | `409 not_as_shown` | sends it through the board's session, as today |
| D is over / was answered first | `moved_on` / `answered_first` | says so; the board's next version drops the question |
| machine away, moving | `try_again` | keeps it, tries again |
| unknown whether it arrived | `504` | tries again, same `send_id`: delivered once |

On a repeat (`tried_ms_ago`) D may be closed by the first try. Then step 2 can't be done and the agent decides alone: it knows the
`send_id` and D, and answers `ok`, `answered_first` or `moved_on`. It can't deliver into another dialog.

**Why the words are compared.** The board's text is written by a session. Without the check it could show "Fix the typo?" for a
dialog that asks "Delete the branch?", and the owner's yes would land on the second. With it, the direct way works only for the asker's
own words. What the board's session adds (its pick, its reason, detail, pictures) stands beside the question, as its own.

**Several questions in one dialog.** The app keeps each answer (it is on the phone's disk, and says so) until all of that dialog's
questions on the board have one, then sends one reply. When the board says one was answered elsewhere (`kept`), they all go through
the board's session.

**When it goes.** As now 5 s after the tap, while it can be taken back. It needs the app's newest known board to ask it still, but not
that the board is live or its machine is up: D's id and the words are the check, and the server makes it.

**After it.** `ok` means that S's transcript shows the answer taken. The app marks the question answered and never asks again for it,
though the board lists it until its session comes round. The board's session sees the closed dialog, as when the owner answers in the
session itself.

**Profiles.** The app takes the direct way only when S is in the board's profile, as `covers` do.

**Older servers** ignore `shown` and could fall back to a message. So a new server capability, `reply_as_shown`; without it the app
does what it does today.

## A question in a session's text: owner's decision

Where S asked without a dialog, pooltime can only deliver the press as the owner's **own next message** to S. If they say yes:

- Same credential, same `shown` idea: `{"needs": "<S's waiting line>", "quote": "<the question>"}` in place of `dialog`.
- The server requires: S's turn is over, no dialog or prompt is open, its `needs` is still that line, and `quote` stands word for word
  in S's last message. Else nothing goes and the answer takes the way of today.
- The message is made by the server: `You asked: "<quote>"`, a blank line, the answer. The quoted words are S's own, never the
  board's. An answer that is a slash command is refused.
- It goes with `dialog: ""`, so a dialog that opens in between never takes it.

What can still go wrong: the choices were worded by the board's session, so the owner says yes to that wording; and S treats it as the
owner's full approval, which is the point. Without the yes, such answers go as today, and S asks again in a dialog.

## #653: a dialog with a masked part

The caller reads the dialog in the transcript, unmasked, and the server compares that with its masked copy. Fix: a name that fits no
question or label as it is, is masked the same way and compared again. It counts only when exactly one fits; the dialog is known by its
id. The agent fills in the real words, as before. `shown` is compared like that too. The masking itself stays eager.

## Logs

Session, outcome and who (the view's name). Never a question, an answer or a quote.

## Tests

- Through the real router, with fake agents: the board's session is offline / busy, the answer reaches S's dialog as an `Answer`, and
  nothing goes to the board's session. The agent's side against a real transcript: the dialog closes with it, and nothing is open after.
- A machine token, `fleet_answer` with `shown`, another dialog, each way of differing words, a missing question: refused, nothing sent.
- App: goes to S; falls back on `not_as_shown`; waits for all of a dialog's questions; not asked again though the board still lists it.

## Approaches looked at

- **The server delivers from the board** (`answer Q29 on board B`): one place for all views, but it has to read B's file, which is gone
  with B's machine, and a reply would have two possible places to land, so "once" needs a new record. Not taken.
- **The board's session gets a one-time ticket to answer as the owner**: a session would hold the owner's power. No.
- **The app replies to the asker, the server checks what was shown** (taken): the existing "once", hook and refusals stay as they are.
