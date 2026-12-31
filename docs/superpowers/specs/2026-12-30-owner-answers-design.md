# The owner's answer goes straight to the session that asked

Issue #509, part 1 of assistant sessions (#434, #435). Also #653. Status: reviewed for security twice and changed by it. The dialogs come first; the
part for questions in a session's text is a pull request of its own.

## Why

A session's question stands on another session's [board](../../fleet.md#a-sessions-board). The owner answers it there. Today
that answer is a message to the *board's* session (`Q29: 1`), and that session passes it on. So it waits while that session is
busy, is lost to the asker while it is down, and where no dialog is open it arrives as another session's message, which Claude
Code rightly doesn't take for the user's approval: the owner is asked twice.

**Goal:** the press reaches the asking session from pooltime, as the owner's, also while the board's session is busy or down, and
the asker doesn't ask again. **Not a goal:** a new screen, the list itself, answers given by an assistant.

## Who may send as the owner

| Holder | Credential | Direct answers (`shown`, below) |
|---|---|---|
| `pooltime view`, the phone app | a view or admin token, from a join code | yes: this is what "the owner pressed" means |
| pooltime's own plugins (Slack) | a view token the server makes for itself | no, refused; they reply as before |
| a machine's agent, and every session through its MCP tools | a machine token | no, refused |
| a session's own files (its board) | none | no: a board only says what to show, and which dialog it is about |

pooltime can't see a finger. "The owner's press" is a request with a view token, sent by a program that only sends on a key or a
tap. The limits, said openly:

1. **`fleet_answer` stays**: with a machine token a session passes on what it says the owner chose, and the server can't check that.
   So "no session may pass its words off as the owner's" holds for the new way, and not yet for pooltime as a whole. It goes, or gets
   a check, once no list needs it (own issue, with its optional `from`).
2. **The same user on the same computer.** What runs as the owner's user can use what that user can: `view.toml`, the screen of
   `pooltime view`, Claude Code's own control socket, on the server's host `pooltime server add-view`. The guard rules and denied reads
   keep sessions from the first; the system doesn't. New: `pooltime view reply` refuses inside a Claude Code session (`CLAUDECODE`).
   That guards against drift and is easily got round on purpose.
3. **A list drawn inside a session** (the try-out's pane) can't prove a press, for the same reason. Its answers go on through its
   session, until the list has its page in `pooltime view`, which takes the press itself.
4. **What stands beside the question** (the board's detail, pictures, pick and reason) is its session's word. "Proceed?" can be the
   asker's exact question and the detail beside it still mislead. The dialog's header isn't on a board, so it isn't shown either.

So this part is for answers given in the app, on any board, and is there for `pooltime view` once that shows boards.

## A question in a dialog

The app has the board's file with its `covers`, which name `{session, dialog}`. For a question with `from.session = S`, where exactly
one `covers` entry of S names a dialog D, the app sends the answer as a reply **to S**, not to the board's session:

```json
POST /fleet/v1/sessions/S/reply
{"text": "Yes", "send_id": "…", "dialog": "toolu_…",
 "answers": [{"question": "Merge #12?", "picked": ["Yes"]}],
 "shown": [{"question": "Merge #12?", "options": [{"label": "Yes", "description": "…"}, {"label": "No"}]}]}
```

`shown` is new: the words the owner had before them, **kept at the tap** together with S and D (a "send again" takes them anew),
never masked or shortened. The answer names the label, never the board's `send` or `own_words`.

**The server** takes `shown` from a joined view or admin only, needs `dialog`, `answers` and `send_id`, and asks S's machine with
`Command::Answer`, which now carries `shown`. This is a branch of its own that has no way to `Command::Reply`. A machine without the
capability `shown_answers` isn't asked. It ignores `text`.

**The agent decides**, on **every** try, against the unmasked questions of the hook that gets the answer, under the lock that takes it:

- D is open, and has exactly the questions shown: number, order, texts, labels and descriptions, one or several to pick. A text is the
  same when it is the dialog's own, or the dialog's masked copy where `•••` was there to see (the app says that a part is hidden; two
  options that look alike so are refused). An option with a preview, and any character that doesn't show or turns the text around,
  counts as different. `multi_select` left out means one to pick, as on a board.
- Every question has an answer: a dialog closes with its first one.
- Then by the hook beside the dialog, and by nothing else. The one text that a dialog of one question takes without a hook can end up
  as a message when something else answers first, so without a hook nothing goes.
- Only two things skip the comparison: its own note that this `send_id` was delivered, to this S and D, and D closed in the transcript,
  where it says whether this answer is what closed it. A transcript it can't read is not a closed dialog. After a try that may have
  arrived, "no hook" is only an answer once D is seen open; until then nobody knows (`504`).

| Refusal (nothing was delivered) | Code | The app |
|---|---|---|
| other words, a question without an answer, no hook, an older machine | `409 not_as_shown` | sends it through the board's session, as today, and says so |
| D is over / was answered first | `moved_on` / `answered_first` | says so |
| machine away, moving | `try_again` | keeps it, tries again |
| unknown whether it arrived | `504` | tries again, same `send_id`; no other way until the agent has said that nothing arrived |

Sent another way, the answer is another message with a `send_id` of its own.

**Why the words are compared.** The board's text is written by a session. Without the check it could show "Fix the typo?" for a
dialog that asks "Delete the branch?". Masking both sides before comparing would leave a gap: two texts that differ only in what is
masked look the same.

**Several questions in one dialog.** The app keeps each answer (on the phone's disk, and says so) until all of that dialog's questions
on the board have one, then sends one reply. When the board says that one was answered elsewhere (`kept`), all go through its session.

**When it goes.** As now 5 s after the tap, while it can be taken back. The board needn't be live nor its machine up: the app goes by the
last board it read, from its cache too, and only a newer one that no longer asks it stops the answer.

**After it.** `ok` means that S's transcript shows the answer taken. The app marks the question answered, known by S and D and not by
the board's number for it, and doesn't ask it again though the board lists it until its session comes round.

**Profiles.** The app takes the direct way only when S is known to be in the board's profile, as `covers` do. The server can't: a view token is
for all of the owner's profiles.

**Older servers** ignore `shown` and could fall back to a message. So the app needs the server capability `reply_as_shown` and the
machine's `shown_answers`; without both it does what it does today.

## A question in a session's text

Where S asked without a dialog, pooltime can only deliver the press as the owner's **own next message** to S. The owner agreed to that on
30 December, within these limits: only words they typed or a choice that S itself wrote; only while that question is still the last
thing S said; and they see the whole message before it goes.

**What they see.** The app looks at S (`peek`), which now also tells S's last message with its id (the `uuid` of its row, on the live
branch of the transcript). From it the app, not the board, takes the line that asks. Quotes, code and addresses are skipped, and with
more than one asking line, or none, the answer goes through the board's session as today. A tap on a choice, or Send on typed words,
sends nothing yet: it shows S's whole last message and under it the finished one, with **Send** and **Back**. Two taps, and nobody
answers a question of S's that they haven't seen, whatever the board made of it.

```
You asked: “Shall I merge #12?”

Yes
```

**Which answers go.** Words they typed. A choice that is a whole line or list item of S's message. And a choice that says just `Yes` or
`No` and has no description: that is no wording of the board's. Every other choice goes through the board's session as today, and the
app says so. Only when exactly one open question of the board points at S's text, and S is known to be in the board's profile.

**What is sent.** The reply to S has `after: {id, line}` in place of `dialog`, and `answers` with one entry, `picked` or `words`. The same
tokens may send it as `shown` (no plugin's, no machine's), on a branch of its own. Capabilities: `reply_after` on the server and on the
machine.

**The agent checks**, on every try and before each write to Claude Code's service:

- S runs and is idle; what can't be told counts as no. No dialog or permission prompt is open. Never queued, and a stopped session is
  not started for it.
- S's last message is the one with this id, and nothing came in after it, from whomever: no message of the owner or of another
  session, no schedule, nothing queued.
- `line` is a whole line of that message, there once, at most 300 characters. Refused in it: quotation marks of any kind, a masked part,
  control and line-separating characters and those that don't show or turn the text around, a word that starts with `@` (also behind a
  bracket or quote), a tag, `[Image`.
- The answer is no slash command and has none of the last three either. A `picked` one is a whole line or list item of the message, or
  `Yes` or `No`.

Then it puts the message together itself. It takes one answer for each message of S: the lock and the note are by S and that id, not by
`send_id` alone, so of two views the second hears `answered_first`. On a repeat it first looks whether the message has arrived, and
only then checks again: `moved_on` is said only when nothing arrived.

**What is left.** Between the last look and the write lies one request to Claude Code's service. S could start a turn in it, and the
message names its question; or a permission prompt could open, which the words might reach, as with any reply today. A rewind inside
Claude Code that writes no row leaves no trace: an answer could then reach a conversation that no longer has the question, and the
quoted line says what it was for. A session whose
process ended, as Claude Code does after an hour, takes no such message: that answer goes through the board's session.

## #653: a dialog with a masked part

The caller of `fleet_answer` reads the dialog in the transcript, unmasked, and the server compares that with its masked copy. Fix: the
server masks a name that fits nothing and compares again, to see which one is meant, and passes the caller's own words on. The agent
takes a question or label by its real words first, else by its masked ones with a `•••` in them, and only where one fits. One that differs in the hidden part fits neither, and is refused.
The masking itself stays eager.

## Logs

Session, outcome and who (the view's name). Never a question, an answer or a quote.

## Tests

- Through the real router, with fake agents: the board's session is offline / busy, the answer reaches S's dialog as an `Answer`, and
  nothing goes to the board's session. The agent's side with the real hook: the dialog closes with it, and nothing is open after.
- A machine token, a plugin's token, another dialog, each way of differing words (also only in a masked part), a missing question, the
  same on a repeat: refused, and nothing sent.
- App: goes to S, also with the board's session down; the board's session on `not_as_shown`; waits for all of a dialog's questions;
  words kept at the tap; not asked again though the board still lists it.

## Approaches looked at

- **The server delivers from the board** (`answer Q29 on board B`): one place for all views, but it has to read B's file, which is gone
  with B's machine, and a reply would have two possible places to land, so "once" needs a new record. Not taken.
- **The board's session gets a one-time ticket to answer as the owner**: a session would hold the owner's power. No.
- **The app replies to the asker, its machine checks what was shown** (taken): the existing "once", hook and refusals stay as they are.
