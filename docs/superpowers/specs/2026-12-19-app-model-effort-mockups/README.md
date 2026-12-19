# Model and effort: space mockups (spike, throwaway)

Mockups for `../2026-12-19-app-model-effort-design.md`, made to check one thing: whether the
model/effort control takes typing space. They are real Compose UI with fake data, rendered by
Robolectric + Roborazzi in
`apps/mobile/ui/src/androidHostTest/kotlin/dev/pooltime/ui/ModelEffortMockupTest.kt`.

## How they were made

- The session screen is a copy of `SessionDetailScreen`'s top bar, the real `TranscriptList`, and a
  copy of `Composer` built from the real `ComposerField` and `ComposerActions`. A test
  (`copyMatchesTheRealComposer`) checks that the copy is as tall as the real `Composer`.
- **Keyboard open** = a grey 300 dp stand-in under the window (270 dp on the small phone), the
  composer focused with a 2-line draft. As in the real app (D52), the top bar goes compact (48 dp,
  no subtitle) while typing.
- There are no system bars (status bar, navigation bar), so absolute heights run about 70 dp more
  than on a phone. The **differences** are what count.
- "Transcript" is the conversation's visible height in dp. "Cost" is that height minus today's at
  the same size and keyboard state.
- Re-run with `./gradlew :ui:testAndroidHostTest --tests '*ModelEffortMockupTest*'
  -Proborazzi.test.record=true`, then
  `python3 -I annotate.py apps/mobile/ui/build/outputs/roborazzi/mockups <this dir>` (needs Pillow).

## Measured cost (transcript height, dp)

| Screen | 412x915 closed | 412x915 keyboard open | 360x640 closed | 360x640 keyboard open |
|---|---|---|---|---|
| Today (baseline) | 767 | 459 | 492 | 214 |
| A: button in composer row | 767 (**+0**) | 459 (**+0**) | 492 (**+0**) | 214 (**+0**) |
| A, switching (note line) | | 439 (**-20, -4.4%**) | | 194 (**-20, -9.3%**) |
| B: top-bar subtitle | 767 (**+0**) | 459 (**+0**, but the model is hidden) | 492 (**+0**) | 214 (**+0**, hidden) |
| B, switching | 767 (**+0**) | (hidden) | | |
| C: tonal chip in composer row | 767 (**+0**) | 459 (**+0**) | 492 (**+0**) | 214 (**+0**) |
| C, switching (inside the chip) | | 459 (**+0**) | | 214 (**+0**) |

The composer row (`+` ... Send) is already 48 dp tall and mostly empty, so a 40 dp TextButton (A)
or a 32 dp chip (C) fits inside it without adding height. At 360 dp the row still has room for `+`,
the mic (only shown when the field is empty), a 180 dp button and Send: 4 + 48 + 48 + 180 + 40 +
8 = 328 dp.

Other screens:

- **Sheet**: 626 dp of 915 (68%), and 592 of 640 on the small phone, where it is capped by the
  top inset and the model list scrolls while Switch stays pinned. It is a modal, so it costs
  nothing when closed.
- **Session list**: the model pill sits in the existing machine/folder/PR row, so rows get no
  taller (+0 dp). On 360 dp, a row with a PR and a model pill shortens the folder text sooner.
- **New session**: the two pickers move Start down by 152 dp (from 736 to 888). On a real 915 dp
  phone, with its system bars, Start then sits below the fold and the form has to be scrolled. It
  already had to be scrolled on 640 dp.

## Images

| File | What |
|---|---|
| `overview.png` | All variants side by side, 412x915, keyboard open (plus B closed and the sheet) |
| `today-{typical,small}-{closed,open}.png` | Baseline: today's session screen |
| `a-{typical,small}-{closed,open}.png` | A: the design as written, `Opus 5.5 · high ▾` TextButton beside `+` |
| `a-{typical,small}-open-pending.png` | A while switching: spinner in the button and the `Switching to Sonnet 5.5 · low…` note line |
| `b-{typical,small}-{closed,open}.png` | B: `Working · Opus 5.5 · high ▾ · laptop · …` in the top-bar subtitle (tap opens the sheet) |
| `b-typical-closed-pending.png` | B while switching: `→ Sonnet 5.5 · low…` in the subtitle |
| `c-{typical,small}-{closed,open}.png` | C: a tonal chip in the composer row |
| `c-{typical,small}-open-pending.png` | C while switching: spinner and the target inside the chip, no note line |
| `sheet-typical.png`, `sheet-small.png`, `sheet-typical-dark.png` | The bottom sheet (Effort segments, model radio list, pinned Switch), drawn in place |
| `list-today.png`, `list-model-pill.png`, `list-model-pill-small.png` | Session list without and with model pills (`Sonnet 5.5`, `gpt-6-sol`, `Haiku 5.5`) |
| `new-session-today.png`, `new-session-pickers.png`, `new-session-pickers-small.png` | New session without and with the Model and Effort pickers |

## Recommendation

Go with **C**: the design's placement, in the composer's slim row, but drawn as a tonal chip, with
the switching and failed states inside the chip instead of a note line under the field. The
composer row is already 48 dp tall and mostly empty, so the control costs **0 dp in every state**,
keyboard open included. It also stays visible while typing, when you are most likely to want it.
A as written also costs 0 dp at rest; its only cost is the 20 dp note line while a switch is
pending (about 9% of the transcript on a small phone with the keyboard up). C drops that line, and
the snackbar already reports the result. B costs no height either, but it hides the model whenever
the keyboard is up, because the compact bar drops the subtitle (D52). It also crowds an
already-full subtitle: on 360 dp the machine and folder are cut to `la…`, and the subtitle is a
small tap target. Keep the list pill (+0 dp) and the sheet as designed. On New session, consider
putting Model and Effort side by side in one row, or behind an "Options" expander, to win back
about 76 dp of the 152 dp they add.
