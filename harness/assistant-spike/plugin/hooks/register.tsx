import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register, RenderSurface } from 'claude-code'

import type { Line, Press, Shown } from '../types'

const PANE = 'list'
const nothing: Shown = { lines: [], columns: 78, rows: 0, opened: [], marked: '' }
const shown = atom({ plugin: 'crew', key: 'shown' } as const, nothing, { shape: 'shown-3' })

let mine = false // whether this session has a list

// An answer goes out at one press only while the owner is using the list. A press out of nowhere (Enter once too often as the session
// opens, a click that was to bring the window forward) lands on the first option too: it only marks it, and the next one answers.
const IN_USE = 30_000
const MARKED = 10_000
const SETTLED = 1_500 // nobody has read what stands there for less than this: a press on it only marks
const TWICE = 350 // two presses closer than this are one: a double click, a key held down
let used = 0
let sent = 0
let focused = false
let marked = { answer: '', at: 0 }
// Answers on their way, by their question. On a busy machine that takes many seconds, and until the list is drawn anew their rows still stand
// there: they say so, and take no second press. One that never gets there is let go of after a while.
const ON_ITS_WAY = 60_000
const going = new Map<string, { answer: string; at: number }>()
const onTheirWay = () => {
  for (const [q, x] of going) if (Date.now() - x.at > ON_ITS_WAY) going.delete(q)
  return [...going.values()].map(x => x.answer)
}
let changed = 0 // when what can be pressed was last another
let ring = '' // the choice they are at
let room = 0 // the rows the pane has now
let entered = 0 // when Enter was last pressed
let folded = 0 // when a press last opened or closed something
let asked = 0 // how often the list was asked for
let drawn = 0 // which of those is the one shown

const keyOf = (x: Press) => (x.turn ?? x.open ?? (x.close && `close:${x.close}`) ?? (x.copy && `copy:${x.of}:${x.copy}`) ?? x.answer ?? x.fill ?? x.submit)!

const reach = (lines: Line[]) => {
  const presses = lines.flatMap(l => (l.press && !l.press.link && !l.press.mouse ? [l.press] : []))
  const keyed = presses.filter(x => x.key)
  // the ring starts on the first answer of the question that is open
  const first = keyed.find(x => x.answer) ?? keyed[0] ?? presses.find(x => x.here) ?? presses.find(x => x.submit) ?? presses[0]
  const end = lines.findIndex(l => l.press && l.press === keyed[keyed.length - 1])
  const last = keyed.length ? lines.slice(end).find(l => l.press?.close)?.press ?? keyed[keyed.length - 1] : undefined // how to close it is in view too
  return { stops: presses.map(keyOf), first: first && keyOf(first), last: last && keyOf(last) }
}

// Esc closes the open question they are at, else the one that has the keys, else the last one open. At the prompt too: one that opened by itself
// never had the keys, nor has one they clicked. There a draft for the chat keeps esc what it is; their own words for a question belong to that
// question. While a turn runs it closes first and stops the turn at the next press: a turn stopped by mistake is lost, a question closed is not.
const open = (lines: Line[]) => lines.flatMap(l => (l.shut ? [l.shut] : []))
const about = (key = '') => /^(?:held:|whole:|close:|copy:)*(Q\d+)(?=$|:)/.exec(key)?.[1]
const OWN = /^(Q\d+): ?/
export const toShut = (lines: Line[], at: string, draft = '') => {
  const all = open(lines)
  const of = (q?: string) => q && all.find(x => about(x) === q)
  if (draft) return of(OWN.exec(draft)?.[1]) || undefined
  return of(about(at)) || of(about(reach(lines).first)) || all[all.length - 1]
}

const see = ($: EngineInterface, to: 'start' | 'end' | { key: string }, block?: 'start') => $.ui.scroll({ to, in: PANE, block }).catch(() => {})
const topOf = (line?: Line) => line && (line.press ? keyOf(line.press) : `top-${line.top}`)
const move = async ($: EngineInterface, key: string) => {
  ring = key
  await $.ui.focus({ requestId: PANE, key }).catch(() => {})
  $.clock.after(120, () => {
    if (focused && ring === key) void $.ui.focus({ requestId: PANE, key }).catch(() => {}) // the drawing that was on its way may have shifted it
  })
}

// They came in, opened a question or answered one: the ring goes to the first choice of the one that is open now, with all of its choices
// in view, and the start of its text too where both have room.
const toStart = async ($: EngineInterface) => {
  if (room && room !== (await read($, shown)).rows) {
    await update($, shown, was => ({ ...was, rows: room }))
    await load($)
  }
  const { lines } = await read($, shown)
  const { first, last } = reach(lines)
  if (!first) return
  await move($, first)
  const its = lines.slice(0, lines.findIndex(l => l.press && keyOf(l.press) === first) + 1).filter(l => l.top)
  const top = topOf(its[its.length - 1])
  if (top) await see($, { key: top })
  if (last) await see($, { key: last })
  await see($, { key: first })
}

// The engine keeps the ring at its row when the list is drawn anew. It belongs to the choice, or it would stand on another one.
const stay = async ($: EngineInterface, was: string[], stops: string[]) => {
  if (!focused || !ring || !stops.length) return
  const over = about(ring) ?? ring.split(':')[0]!
  await move($, stops.includes(ring) ? ring : stops.includes(over) ? over : stops[Math.min(stops.length - 1, Math.max(0, was.indexOf(ring)))]!)
}

// Closed, it is a line of the list again, unanswered, and the ring stands on it.
const shut = async ($: EngineInterface, id: string) => {
  if (id.startsWith('held:')) await update($, shown, was => ({ ...was, opened: was.opened.filter(o => o !== id) }))
  else await $.process.run([`${$.plugin.root}/bin/asks`, 'shut', id])
  await load($)
  if (!reach((await read($, shown)).lines).stops.includes(id)) return // one that ended is gone
  if (focused) await move($, id)
  await see($, { key: id })
}

const means = (answer: string): 'nothing' | 'mark' | 'answer' => {
  const now = Date.now()
  if (now - sent < TWICE) return 'nothing' // the next question has moved up under the pointer
  if (marked.answer === answer && now - marked.at < TWICE) return 'nothing'
  if ((now - used < IN_USE && now - changed > SETTLED) || (marked.answer === answer && now - marked.at < MARKED + 3000)) {
    used = sent = now
    marked = { answer: '', at: 0 }
    return 'answer'
  }
  marked = { answer, at: now }
  return 'mark'
}

// Whether what is shown now is at least as new as this call: false where they folded or opened something meanwhile, and the lines stayed as they were.
const load = async ($: EngineInterface): Promise<boolean> => {
  const nth = ++asked
  try {
    const { columns, rows, opened } = await read($, shown)
    const ran = await $.process.run([`${$.plugin.root}/bin/asks`, 'pane', `${columns}x${rows}`, ...opened])
    const lines: Line[] = ran.exitCode === 0 ? JSON.parse(ran.stdout) : [{ p: [{ t: `No list: ${ran.stderr.slice(0, 200)}`, c: 'error' }] }]
    if (Date.now() - marked.at > MARKED) marked = { answer: '', at: 0 } // what is said to need one more press needs just one
    const next = reach(lines).stops
    let stops: string[] = []
    let isShown = true
    // a slower redraw from before the last click must not undo it
    if (nth < drawn) return true
    await update($, shown, was => {
      stops = reach(was.lines).stops
      isShown = JSON.stringify(was.opened) === JSON.stringify(opened)
      if (!isShown) return was
      drawn = Math.max(drawn, nth) // only now: one that wasn't shown overtakes nothing
      if (stops.join('\n') !== next.join('\n')) changed = Date.now()
      const sent = onTheirWay()
      const same = JSON.stringify(was.lines) === JSON.stringify(lines) && was.marked === marked.answer && (was.sent ?? []).join('\n') === sent.join('\n')
      return same ? was : { ...was, lines, marked: marked.answer, sent }
    })
    const now = reach((await read($, shown)).lines).stops
    if (now.join('\n') !== stops.join('\n')) await stay($, stops, now)
    return isShown
  } catch (why) {
    await update($, shown, was => ({ ...was, lines: [{ p: [{ t: `The list can't be shown: ${String(why).slice(0, 160)}`, c: 'error' }] }] })).catch(() => {})
    return true
  }
}

// However it was started (after a crash, by pooltime for a new Claude Code, with a new role), it only listens when something waits for news,
// and nothing but a turn can start that. So one begins when it is idle and nobody waits.
const WAKE = `<assistant-start>
You were started again, or \`sessions next\` ended without your hearing of it. Your conversation and the list are as they were. Start
\`sessions next\` in the background, look at \`asks show --unsorted\`, and finish what you were at if it was cut off. Write nothing in the chat.
</assistant-start>`
const DEAF = 30_000
const AGAIN = 300_000
let deaf = 0 // since when nobody waits though it is idle
let woken = 0
let looking = false
let there = 0 // when the owner last came, typed or left
let tries = 0
const listen = async ($: EngineInterface) => {
  if (looking) return
  looking = true
  try {
    const status = (await $.session.info()).state?.status ?? 'busy'
    const draft = !!(await $.prompt.read()).text
    if (draft) there = Date.now()
    const last = Math.floor(Math.max(used, sent, there) / 1000)
    const ran = await $.process.run([`${$.plugin.root}/bin/sessions`, 'here', status, draft ? 'draft' : 'empty', String(last)])
    if (status !== 'idle' || ran.exitCode !== 3) {
      deaf = 0 // any other end says nothing about who waits
      if (ran.exitCode === 0) tries = 0
    }
    else if (!deaf) deaf = Date.now()
    else if (Date.now() - deaf > DEAF && Date.now() - woken > Math.min(AGAIN * 2 ** (tries - 1), 3600_000)) {
      woken = Date.now()
      tries++ // turns that fail, as when no account has room, must not fill the conversation
      await $.prompt.submit({ text: WAKE })
    }
  } catch {
    // looked at again in a moment
  } finally {
    looking = false
  }
}

const told = /^(SendMessage|AskUserQuestion|.*__fleet_(start|stop|remove|answer|move))$/ // what it does to other sessions and asks the owner is shown

// The question folds at once, also when the assistant is busy and takes the answer later.
const answered = async ($: EngineInterface, text: string) => {
  await $.process.run([`${$.plugin.root}/bin/asks`, 'press', text]).catch(() => {}) // the answer itself goes with the message
  for (let n = 0; n < 5 && !(await load($)); n++); // until its row is gone
}

const hidden = ($: EngineInterface, e: any) => {
  const { Box } = $.ui.resolve(e)
  return <Box />
}

// Only an assistant's own session has ASKS_DIR; everywhere else this does nothing. The layout is made by `asks pane`.
export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    if (!(await $.env.get('ASKS_DIR'))) return next(e)
    mine = true
    await load($)
    $.clock.every(2000, () => load($))
    $.clock.every(10_000, () => listen($))
    await $.command.register({ name: 'pane', description: 'Show the list beside the chat' })
    void $.ui.open({ id: PANE, title: 'List' })
    return next(e)
  })

  on('command.run', { command: 'pane' }, async $ => {
    await $.ui.open({ id: PANE, title: 'List' })
    return { text: 'The list is open.' }
  })

  // Down on an empty prompt goes into the list, as it goes from a line to the next.
  on('ui.key', { component: 'Prompt', key: 'down' }, async ($, e, next) => {
    if (!mine || e.ctrl || e.shift || e.meta || (await $.prompt.read()).text) return next(e)
    used = Date.now()
    void $.ui.open({ id: PANE, title: 'List', focus: true }).then(() => toStart($)) // not waited for: a key that takes 50 ms goes on to the footer
    return {}
  })

  // Up and down in the list is using it. What takes the first option as the list gets the keyboard is not.
  on('ui.focus', { component: 'Pane', requestId: PANE }, ($, e, next) => {
    if (e.origin.kind === 'person' && focused) used = Date.now()
    ring = e.element ?? ''
    return next(e)
  })

  on('ui.key', { component: 'Pane', requestId: PANE, key: 'return' }, ($, e, next) => {
    entered = Date.now()
    return next(e)
  })

  // The engine moves the ring with the arrows only while the whole list fits: a longer one it scrolls, and the ring stays behind.
  on('ui.key', { component: 'Pane', requestId: PANE, key: ['up', 'down'] }, async ($, e, next) => {
    if (!mine || e.ctrl || e.shift || e.meta) return next(e)
    const { stops, first } = reach((await read($, shown)).lines)
    if (!first) return next(e)
    used = Date.now()
    const at = stops.indexOf(ring)
    const to = at < 0 ? first : stops[Math.min(stops.length - 1, Math.max(0, at + (e.key === 'up' ? -1 : 1)))]!
    void move($, to).then(() => see($, to === stops[0] ? 'start' : to === stops[stops.length - 1] ? 'end' : { key: to })) // not waited for: a key has 50 ms
    return {}
  })

  // Esc closes the open question; with none open it goes back to the chat, as the engine has it.
  on('ui.key', { component: 'Pane', requestId: PANE, key: 'escape' }, async ($, e, next) => {
    const id = mine && !e.ctrl && !e.shift && !e.meta && toShut((await read($, shown)).lines, ring)
    if (!id) return next(e)
    used = Date.now()
    void shut($, id) // not waited for: a key has 50 ms
    return {}
  })

  on('ui.key', { component: 'Prompt', key: 'escape' }, async ($, e, next) => {
    if (!mine || e.ctrl || e.shift || e.meta) return next(e)
    const { lines } = await read($, shown)
    if (!open(lines).length) return next(e)
    const [{ text }, panes] = await Promise.all([$.prompt.read(), $.ui.panes()])
    const id = toShut(lines, '', text)
    if (!id || !panes.some(x => x.id === PANE && x.isShown)) return next(e)
    if (!text.replace(OWN, '').trim() && text) void $.prompt.fill({ text: '' }) // words of theirs stay
    void shut($, id)
    return {}
  })

  on('session.attach', async ($, e, next) => {
    used = 0
    there = Date.now()
    if (mine) await $.process.run([`${$.plugin.root}/bin/asks`, 'anew'])
    return next(e)
  })

  on('session.detach', ($, e, next) => {
    there = Date.now()
    return next(e)
  })

  // The chat is for the two of them: the list's own upkeep stays out of it. ctrl+o shows all.
  on('ui.render', { component: 'AssistantMessage' }, ($, e, next) => (mine && /^[\s.…]*$/.test(e.props.text) ? hidden($, e) : next(e)))
  on('ui.render', { component: 'ToolUse' }, ($, e, next) => (mine && !e.props.isExpanded && !told.test(e.props.tool) ? hidden($, e) : next(e)))
  on('ui.render', { component: 'ToolResult' }, ($, e, next) => (mine && !e.props.isExpanded && !told.test(e.props.tool) ? hidden($, e) : next(e)))
  on('ui.render', { component: 'ToolGroup' }, ($, e, next) => (mine && !e.props.isExpanded ? hidden($, e) : next(e)))
  on('ui.render', { component: 'UserMessage' }, ($, e, next) => (mine && e.props.task ? hidden($, e) : next(e)))

  on('prompt.submit', async ($, e, next) => {
    if (/^(composer|bridge|sdk)$/.test(e.origin?.kind ?? '')) there = Date.now()
    if (mine && /^\s*(q\d+\s*:\s*\S|[1-9]\.?\s*$)/i.test(e.text)) await answered($, e.text)
    return next(e)
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Text, Button, Link } = $.ui.resolve(e)
    const now = await read($, shown)
    focused = e.props.isFocused
    const columns = Math.floor(e.props.bodyColumns)
    const rows = Math.floor(e.props.scroll.bodyRows)
    room = rows
    // a long draft or a dialog under it makes it lower and higher again: what they read must not fold or unfold by that, only when they come in or open one
    if (columns !== now.columns || !now.rows || (!used && rows > now.rows)) $.clock.after(0, () => void update($, shown, was => ({ ...was, columns, rows })).then(() => load($)))

    const { first } = reach(now.lines)
    const fold = async (what: Press) => {
      used = Date.now()
      const id = (what.close ?? what.turn ?? what.open)!
      if (open((await read($, shown)).lines).includes(id)) return shut($, id)
      if (what.turn) {
        await $.process.run([`${$.plugin.root}/bin/asks`, 'turn', id])
        await load($)
        return toStart($)
      }
      if (what.close) return
      if (id === 'asked' || id === 'fewer') await $.process.run([`${$.plugin.root}/bin/asks`, 'fewer'])
      if (id === 'fewer') {
        await load($)
        return focused ? move($, 'asked') : undefined // the row that stands there now
      }
      await update($, shown, was => ({
        ...was,
        opened: was.opened.includes(id) ? was.opened.filter(o => o !== id) : [...was.opened, id],
      }))
      await load($)
      if (id.startsWith('whole:')) {
        const top = topOf((await read($, shown)).lines.find(l => l.top === id.slice(6)))
        if (top) await see($, { key: top }, 'start') // all of a long question: read from its first row
      }
    }
    const press = async (what: Press, surface?: RenderSurface) => {
      const byEnter = Date.now() - entered < 200
      entered = 0
      if (byEnter && ring && ring !== keyOf(what)) return move($, ring) // Enter is for the choice they were at, not for what came to stand there
      if (what.copy) {
        const { isCopied } = await $.ui.copy({ text: what.copy, surface })
        $.ui.toast(isCopied ? "Copied. Nothing new to paste? Select the command's lines." : "Can't copy from here: select the command's lines.")
        if (isCopied && what.of) await $.process.run([`${$.plugin.root}/bin/asks`, 'copied', what.of])
        await load($)
      } else if (what.close || what.turn || what.open) {
        if (Date.now() - folded < TWICE) return // a double click is one
        folded = Date.now()
        await fold(what)
      } else if (what.fill) {
        const draft = (await $.prompt.read()).text // what the person had typed stays, after it
        await $.prompt.fill({ text: what.fill + draft.replace(/^Q\d+: /, '') })
      }
      else if (what.answer ?? what.submit) {
        const { lines } = await read($, shown)
        const over = what.answer && about(what.answer)
        if (over && (onTheirWay().some(x => about(x) === over) || !lines.some(l => l.press?.answer === what.answer))) return // answered by the press before
        const meant = means((what.answer ?? what.submit)!)
        if (meant === 'nothing') return
        const mine = { answer: what.answer ?? '', at: Date.now() }
        if (over && meant === 'answer') going.set(over, mine)
        await update($, shown, was => ({ ...was, marked: marked.answer, sent: onTheirWay() })).catch(() => {}) // only how it looks: the answer goes on
        if (meant === 'mark') return
        if (what.answer) {
          try {
            await answered($, what.answer)
          } finally {
            if (over && going.get(over) === mine) going.delete(over)
            await update($, shown, was => ({ ...was, sent: onTheirWay() })).catch(() => {})
          }
        }
        if (what.answer && focused) void toStart($)
        await $.prompt.submit({ text: (what.answer ?? what.submit)!, asUser: true })
      }
    }

    return (
      <Box flexDirection="column">
        {now.lines.map(line => {
          const what = line.press
          const lead = what?.link ? /^ */.exec(line.p[0]?.t ?? '')![0] : '' // a link underlines all of it, also the space before
          const pieces = line.p.map((x, n) => (
            <Text color={x.c} bold={!!x.b} dimColor={!!x.d} wrap="truncate-end">
              {n ? x.t : x.t.slice(lead.length)}
            </Text>
          ))
          const end = what?.key ? 1 : 2 // after its words: a mark takes the place of "my pick"
          if (now.marked && now.marked === (what?.answer ?? what?.submit)) pieces.splice(end, pieces.length, <Text color="warning">{'  ◂ press again'}</Text>)
          else if (what?.answer && now.sent?.includes(what.answer)) pieces.splice(end, pieces.length, <Text color="success">{'  ✓ answered'}</Text>)
          if (!line.p.length) return <Text> </Text>
          if (what?.link)
            return (
              <Box flexDirection="row">
                <Text>{lead}</Text>
                <Link href={what.link}>{pieces}</Link>
              </Box>
            )
          if (!what)
            return (
              <Box key={line.top && topOf(line)} flexDirection="row">
                {pieces}
              </Box>
            )
          if (what.key)
            return (
              <Box key={`row-${what.key}`} flexDirection="row">
                <Text>{'    '}</Text>
                <Button key={keyOf(what)} plain hotkey={what.key} autoFocus={keyOf(what) === first ? true : undefined} onPress={at => press(what, at.surface)}>
                  {pieces}
                </Button>
              </Box>
            )
          return (
            <Button key={keyOf(what)} plain autoFocus={keyOf(what) === first ? true : undefined} onPress={at => press(what, at.surface)}>
              {pieces}
            </Button>
          )
        })}
      </Box>
    )
  })
}
