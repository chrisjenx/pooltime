# Assistant: the approved web and phone layout

The server-side Assistant this was designed for was removed
([#482](https://github.com/chrisjenx/pooltime/issues/482)). The owner keeps the approved web and phone design: this
layout and its clickable prototype. The rest of the design is in git history.

**Session screen**: the app's current full session screen stays as it is for viewing and controlling a session
(owner decision). The assistant only adds two things to it: messages it sent on the owner's behalf are labelled,
and a Take over / Hand back switch.

**Layout** (clickable prototype: `docs/superpowers/specs/assets/2026-12-15-assistant-prototype.html`, placeholder data; v8,
after the owner's notes, a role-played usability review and a cleanliness pass).

*Owner decisions:* **everything lives under its session.** Questions, mid-thread asks, drafts waiting for OK, mocks
waiting for comments, drift checks, guesses and spotted ideas all sit inside the session they came from, because the
owner answers by opening that session and reading a little history for context, so the parts belong in one place.
Tabs: **Today · Projects · Ideas · Activity · More** (More holds Rules, Chat, Pool and the assistant's settings).
The goal is a calm, clear structure that never overloads: what needs the owner is unmistakable, and everything else
recedes.

- **Today** is a headline ("Four sessions need you"), one line on what was handled since the owner last looked, and
  a short list of sessions that need them: one line per session saying what it needs and its urgency once
  ("Needed in about 20 min", "Draft waiting for your OK"). Below that, a quieter "To check when you have a minute"
  list (deletes data, off plan, new rule, guess), also one row per session. "N sessions working" and "N ideas
  spotted" are collapsed lines. No inline actions on Today; clicking a row opens its session with the item in focus.
- **The session view is where the owner acts.** Top: what it needs (the question with suggested answers and Snooze;
  a draft to edit and send; a held deploy with the risky line; drift choices; a guess to confirm), with "if you
  don't answer" and "why it came to you" as two quiet lines. Then recent history with the ask highlighted, then
  its mock (latest version and open comments, opening full-width to annotate) and ideas it mentioned. A composer is
  pinned at the bottom with Take over, Stop, Rewind and Files. On desktop it opens as a right-hand pane beside the
  list; on the phone it's full screen with Back. This is the assistant's layer over the existing session screen,
  which stays available unchanged for the full transcript.
- **Projects** list their sessions, needs-you first, with the project's goal and plan progress.
- **Ideas** show which session each came from and link there; Build it / Just note it when typing one.
- **Activity** has timestamps and day headers, links every action to its rule, and shows corrections with the rule
  before and after. Rule changes the assistant makes itself are logged here.
- **Visual and copy:** neutral greys; one amber accent for "needs you"; red only for real risk (e.g. deleting
  data); no decorative pills, borders or icons; hierarchy from type and spacing; short first-person copy ("I
  handled 7 things since you last looked at 23:40").
- **Deploys** that delete data, run irreversible migrations or change something public are held even when the
  merge was covered by a standing rule, and a held deploy counts as **needs you** (shown with a red "Deletes data"),
  not as something to check later.
- **Nothing that needs action can be missed, nothing else clutters** (quality pass, prototype v8): "To check" lists
  one row per item even when its session also needs the owner; snoozed questions stay visible as a collapsed line
  with "bring it back now" (and warn if the snooze passes the question's deadline); every action updates its thread,
  session line, history and Activity together and can be undone; Activity entries that are still open say so and
  link to their session; "lost track" is shown in plain bold, not red, because red means real risk.
- The session view runs: needs you → recent history → to check → mock → threads (done collapsed), so the context
  for an answer is right under the question.

**No brief** (owner decision): Today itself is the catch-up, since it shows what needs the owner and the live
state of everything else.
