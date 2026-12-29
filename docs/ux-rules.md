# UI rules for pooltime

For the terminal view, the phone app and the Assistant. Read them **before designing** a visible change, and check the
built result against them before it merges (AGENTS.md, "UI changes").

They come from user feedback on pooltime itself. "Evidence" counts separate pieces of feedback, and how many came after
the change had shipped. The strongest rules come first: feedback after shipping counts double. A low count means the
evidence is thin, not that the rule matters less. New feedback changes this file: update the rule it touches, or add one.

The owner checks UI work themselves until reviews with no feedback have become the norm; these rules are there to get to
that point, not to replace the look. (One exception: AGENTS.md, "UI changes", step 5.) "User" below is whoever uses the
screen.

"Automatic test" says whether a machine can check the rule. "Partly" means a person still has to look.

## Always

These three hold for every screen.

- **Say each fact once.** No repeats, no text that explains the obvious, no boxes inside boxes. Check: cross out every
  line and mark that another one already says; nothing should be left to cross out.
- **A rebuild keeps everything the old one did**, unless the owner agreed to drop it. Check: list what the old screen
  showed and could do, and find each on the new one.
- **Don't ask what the product can know.** Fill in the likely answer and cut the step. Check: for every question or
  field, say why the product couldn't work it out.

## Rules

1. **Anything a session mentions opens where the user is: files, images, video and pages, with everything they load.**
   - Check: Recording: on a phone, tap one link of each kind from a session on another machine, including a long path split over two lines.
   - Evidence: 16 (14 after shipping)
   - Automatic test: Yes. Serve one of each kind from a test machine and assert it opens with its assets.

2. **The terminal view answers to the same keys and gestures as the tool it wraps, including new line, quit, rename, reorder and line editing.**
   - Check: Recording: go through the wrapped tool's list of keys, one by one, in both.
   - Evidence: 20 (3 after shipping); the assistant's decisions work as Claude Code's question dialog
   - Automatic test: Yes. A table of keys and expected results, run against every input and list.

3. **Never show machine text: no raw tags, control codes or broken characters, and long system messages fold to one row.**
   - Check: Screenshot of a transcript with a notification, a command, a compaction and a tool run; look for angle brackets and stray characters.
   - Evidence: 12 (8 after shipping)
   - Automatic test: Yes. Render recorded transcripts and terminal streams, then assert no tags or control codes remain.

4. **Do not ask the user for anything the system can do itself: a second sign-in, a password, a copied key, a setup step.**
   - Check: Recording of the task on a fresh machine; count every prompt and manual step.
   - Evidence: 12 (7 after shipping)
   - Automatic test: Partly. Fail a test when a background path can raise a prompt; the step count needs a person.

5. **A problem is prevented before the user commits or explained in plain words with the next step, so nothing fails silently or loads forever.**
   - Check: Screenshot of each refused or failed action: missing project, busy machine, slow file, no arguments.
   - Evidence: 10 (8 after shipping)
   - Automatic test: Yes. Force each failure and assert a message, a way on and an end to loading.

6. **One message or session appears once, in one state: in the composer while it sends, then only in the transcript.**
   - Check: Recording of sending text with an image and of starting a session; count the copies in every frame.
   - Evidence: 9 (8 after shipping)
   - Automatic test: Yes. Assert one copy at each step: sending, queued, delivered.

7. **Opening, leaving and creating a session feels instant, with no blank frame, flicker or bare terminal in between.**
   - Check: Recording beside the wrapped tool doing the same thing; step through the frames.
   - Evidence: 11 (5 after shipping)
   - Automatic test: Partly. Test the time to first frame and that no frame is blank; smoothness needs a person.

8. **Status is true: background work counts as working, a scheduled session is not waiting for the user, and an answered one stops asking.**
   - Check: Screenshot of the list beside what each session is really doing at that moment.
   - Evidence: 9 (6 after shipping)
   - Automatic test: Yes. One recorded session log per state, with the expected label.

9. **The user keeps their place: selection follows the item, a new item is selected, and Back goes one step and never leaves the app.**
   - Check: Two screenshots, before and after returning, pinning, deleting or creating: the same or nearest row is selected.
   - Evidence: 11 (2 after shipping)
   - Automatic test: Yes. Assert the selection and the screen after each action.

10. **Text fields are roomy and behave normally: they wrap, show a cursor, insert at it, and open the keyboard only when tapped.**
    - Check: Screenshot with a three-line message and an image tag in the middle.
    - Evidence: 7 (4 after shipping)
    - Automatic test: Yes. Assert wrapping, the cursor, the insert position and that the keyboard stays closed until a tap; compare the field's width with a stored picture.

11. **Show only what belongs to the open session, project or profile, and keep out internal workers, unrelated ports and rarely used switches.**
    - Check: Screenshot: name what each row or chip has to do with what is open. No answer means it goes.
    - Evidence: 5 (4 after shipping)
    - Automatic test: Partly. Test that internal workers and other profiles never appear; relevance needs a person.

12. **The first screen leads with what needs the user, never hides live sessions behind "more", and keeps the rest one quiet step away.**
    - Check: Screenshot with many sessions: everything in the top half is either waiting for the user or running.
    - Evidence: 8 (1 after shipping)
    - Automatic test: Partly. Test the group order and that live rows never fold; focus needs a person.

13. **Text, answers and edits in progress survive an error, a switch of session or app, and an update from elsewhere.**
    - Check: Recording: type, leave, come back; type, make it fail; type a name while it changes on another device.
    - Evidence: 4 (4 after shipping)
    - Automatic test: Yes. Assert the text is still there after each.

14. **A question shows in full with real choices and readable formatting, takes the composer's place, and leaves the conversation in view.**
    - Check: Screenshot with a long question, four choices and the keyboard open.
    - Evidence: 5 (5 after shipping); a decision in the assistant is the question dialog, with what it asks above it
    - Automatic test: Yes. Assert each choice can be picked, text typed elsewhere is never taken as the answer, and part of the transcript stays visible.

15. **Notify once, on one channel, only when the user must act, and never about the session already on screen.**
    - Check: Screenshot of every device after one event, with the app open and closed.
    - Evidence: 4 (4 after shipping)
    - Automatic test: Yes. Count messages per event for each mix of channels and app state.

16. **Every input offers the same completions for mentions, commands and files, wherever the cursor is.**
    - Check: Screenshot of the suggestions in each input, at the start and in the middle of the text.
    - Evidence: 5 (3 after shipping)
    - Automatic test: Yes. Run the same completion test on every input.

17. **Clicks, taps and gestures work the first time, do exactly one thing, and leave text selectable.**
    - Check: Recording: click a row in an unfocused window, drag to select text, swipe once.
    - Evidence: 6 (2 after shipping)
    - Automatic test: Yes. Send the events and assert one result each.

18. **Colour carries one meaning: status colours match the wrapped tool, and a user's own session or project colour is easy to see.**
    - Check: Screenshot of the list from arm's length: sort the sessions by colour.
    - Evidence: 6 (2 after shipping)
    - Automatic test: Partly. Test the colour of each state; visibility needs a person.

19. **Titles, code and content are readable: titles are not cut to a few words, code scrolls instead of wrapping, nothing is clipped at an edge.**
    - Check: Screenshots with a long title and a long code line, at normal and double text size.
    - Evidence: 3 (3 after shipping)
    - Automatic test: Yes. Stored pictures at both text sizes, plus a check for clipped text.

20. **Layouts use the space they have: phone, unfolded and wide screens each get their own, and navigation never narrows the content.**
    - Check: Screenshots of the same session on a phone, unfolded and on a tablet.
    - Evidence: 3 (3 after shipping)
    - Automatic test: Yes. Stored pictures at each size.

21. **A reply reaches a sleeping session and wakes it, and the screen shows at once that it was accepted.**
    - Check: Recording: reply to a sleeping session; something changes within a second.
    - Evidence: 4 (2 after shipping)
    - Automatic test: Yes. Send to a stopped session and assert it wakes and the reply shows straight away.

22. **Say what an action will affect before it runs: which machine, project, account and model.**
    - Check: Screenshot of the prompt before sending: the target is next to where you type.
    - Evidence: 4 (2 after shipping)
    - Automatic test: Partly. Test that the target is shown and correct; clear wording needs a person.

23. **Running work is visible, background work included, with a live sign and a way to see what is running.**
    - Check: Recording of a session with one background job and no text output.
    - Evidence: 3 (2 after shipping)
    - Automatic test: Partly. Test that the sign and the list appear; whether it reads as alive needs a person.

24. **Leaving a view never stops the work in it, and stopping or deleting is never a single swipe.**
    - Check: Recording: leave a running session, then check it is still running.
    - Evidence: 3 (3 after shipping). The owner on the Assistant's answers, from daily use: two keys are fine, three are
      too much, and `enter` is expected to send. A tick, `enter` and 5 seconds to take it back meet this rule: no y/n
      on top, and what sending does is said before and while it is held.
    - Automatic test: Yes. Assert the work continues after leaving, and that no single gesture ends a session.

25. **A dropped connection stays in place: sessions remain listed as offline and an open one reconnects by itself.**
    - Check: Recording: cut the network for ten seconds with a session open.
    - Evidence: 2 (2 after shipping)
    - Automatic test: Yes. Drop the connection in a test and assert the same screen, then a reconnect.

26. **A question brings what it is about: what happens today, why it is asked, and a link that opens to every picture or file it names.**
    - Check: Screenshot the question alone, with no earlier messages; open each link from a phone.
    - Evidence: 1 (the owner's own rule)
    - Automatic test: Partly. Test that each link in a question opens; enough context needs a person.

## An example

A made-up change: a "Pause" button for a running session.

- Rule 8: the list says "Paused" within a second, on every device.
- Rule 17: one tap pauses once.
- Rule 24: no swipe pauses it.
- Rule 22: the button's screen names the session and its machine.
- Rule 5: if the machine is offline, the button says so and offers to try again.
