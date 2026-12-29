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
const TWICE = 350 // two presses closer than this are one: a double click, a key held down
let used = 0
let sent = 0
let focused = false
let marked = { answer: '', at: 0 }
let stops: string[] = [] // what the ring goes round, from top to bottom
let start = '' // where it begins: the first answer of the question that is open
let ring = ''

const keyOf = (x: Press) => (x.turn ?? x.open ?? x.copy ?? x.answer ?? x.fill ?? x.submit)!

const reach = (lines: Line[]) => {
  const presses = lines.flatMap(l => (l.press && !l.press.link ? [l.press] : []))
  return { presses, first: presses.find(x => x.key && x.answer) ?? presses.find(x => x.answer ?? x.submit) ?? presses[0] }
}

// The engine moves the ring with the arrows only while the whole list fits: a longer one it scrolls, and the ring stays behind.
const move = ($: EngineInterface, key: string) => {
  ring = key
  const to = key === stops[0] ? 'start' : key === stops[stops.length - 1] ? 'end' : { key }
  return $.ui.focus({ requestId: PANE, key }).then(() => $.ui.scroll({ to, in: PANE })).catch(() => {})
}

const means = (answer: string): 'nothing' | 'mark' | 'answer' => {
  const now = Date.now()
  if (now - sent < TWICE) return 'nothing' // the next question has moved up under the pointer
  if (marked.answer === answer && now - marked.at < TWICE) return 'nothing'
  if (now - used < IN_USE || (marked.answer === answer && now - marked.at < MARKED)) {
    used = sent = now
    marked = { answer: '', at: 0 }
    return 'answer'
  }
  marked = { answer, at: now }
  return 'mark'
}

const load = async ($: EngineInterface) => {
  try {
    const { columns, rows, opened } = await read($, shown)
    const ran = await $.process.run([`${$.plugin.root}/bin/asks`, 'pane', `${columns}x${rows}`, ...opened])
    const lines: Line[] = ran.exitCode === 0 ? JSON.parse(ran.stdout) : [{ p: [{ t: `No list: ${ran.stderr.slice(0, 200)}`, c: 'error' }] }]
    // a slower redraw from before the last click must not undo it
    await update($, shown, was =>
      JSON.stringify(was.opened) !== JSON.stringify(opened) || JSON.stringify(was.lines) === JSON.stringify(lines) ? was : { ...was, lines },
    )
  } catch (why) {
    await update($, shown, was => ({ ...was, lines: [{ p: [{ t: `The list can't be shown: ${String(why).slice(0, 160)}`, c: 'error' }] }] }))
  }
}

// They opened or answered one: the ring goes to the first choice of the question that is open now.
const toStart = async ($: EngineInterface) => {
  const { first } = reach((await read($, shown)).lines)
  if (first) await move($, keyOf(first))
}

const told = /^(SendMessage|AskUserQuestion|.*__fleet_(start|stop|remove|answer|move))$/ // what it does to other sessions and asks the owner is shown

// The question folds at once, also when the assistant is busy and takes the answer later.
const answered = async ($: EngineInterface, text: string) => {
  await $.process.run([`${$.plugin.root}/bin/asks`, 'press', text])
  await load($)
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
    void $.ui.open({ id: PANE, title: 'List', focus: true }) // not waited for: a key that takes 50 ms goes on to the footer
    return {}
  })

  // Up and down in the list is using it. What takes the first option as the list gets the keyboard is not.
  on('ui.focus', { component: 'Pane', requestId: PANE }, ($, e, next) => {
    if (e.origin.kind === 'person' && focused) used = Date.now()
    ring = e.element ?? ''
    return next(e)
  })

  on('ui.key', { component: 'Pane', requestId: PANE, key: ['up', 'down'] }, ($, e, next) => {
    if (!mine || e.ctrl || e.shift || e.meta || !stops.length) return next(e)
    used = Date.now()
    const at = stops.indexOf(ring)
    void move($, at < 0 ? start : stops[Math.min(stops.length - 1, Math.max(0, at + (e.key === 'up' ? -1 : 1)))]) // not waited for: a key has 50 ms
    return {}
  })

  on('session.attach', async ($, e, next) => {
    used = 0
    if (mine) await $.process.run([`${$.plugin.root}/bin/asks`, 'anew'])
    return next(e)
  })

  // The chat is for the two of them: the list's own upkeep stays out of it. ctrl+o shows all.
  on('ui.render', { component: 'AssistantMessage' }, ($, e, next) => (mine && /^[\s.…]*$/.test(e.props.text) ? hidden($, e) : next(e)))
  on('ui.render', { component: 'ToolUse' }, ($, e, next) => (mine && !e.props.isExpanded && !told.test(e.props.tool) ? hidden($, e) : next(e)))
  on('ui.render', { component: 'ToolResult' }, ($, e, next) => (mine && !e.props.isExpanded && !told.test(e.props.tool) ? hidden($, e) : next(e)))
  on('ui.render', { component: 'ToolGroup' }, ($, e, next) => (mine && !e.props.isExpanded ? hidden($, e) : next(e)))
  on('ui.render', { component: 'UserMessage' }, ($, e, next) => (mine && e.props.task ? hidden($, e) : next(e)))

  on('prompt.submit', async ($, e, next) => {
    if (mine && /^\s*(q\d+\s*:\s*\S|[1-9]\.?\s*$)/i.test(e.text)) await answered($, e.text)
    return next(e)
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Text, Button, Link } = $.ui.resolve(e)
    const now = await read($, shown)
    focused = e.props.isFocused
    const columns = Math.floor(e.props.bodyColumns)
    const rows = Math.floor(e.props.scroll.bodyRows)
    if (columns !== now.columns || rows !== now.rows) void update($, shown, was => ({ ...was, columns, rows })).then(() => load($))

    const { presses, first } = reach(now.lines)
    stops = presses.map(keyOf)
    start = first ? keyOf(first) : ''
    const press = async (what: Press, surface?: RenderSurface) => {
      if (what.copy) {
        const { isCopied } = await $.ui.copy({ text: what.copy, surface })
        $.ui.toast(isCopied ? "Copied. Nothing new to paste? Select the command's lines." : "Can't copy from here: select the command's lines.")
        if (isCopied && what.of) await $.process.run([`${$.plugin.root}/bin/asks`, 'copied', what.of])
        await load($)
      } else if (what.turn) {
        used = Date.now()
        await $.process.run([`${$.plugin.root}/bin/asks`, 'turn', what.turn])
        await load($)
        await toStart($)
      } else if (what.open) {
        used = Date.now()
        const id = what.open
        await update($, shown, was => ({
          ...was,
          opened: was.opened.includes(id) ? was.opened.filter(o => o !== id) : [...was.opened, id],
        }))
        await load($)
      } else if (what.fill) {
        const draft = (await $.prompt.read()).text // what the person had typed stays, after it
        await $.prompt.fill({ text: what.fill + draft.replace(/^Q\d+: /, '') })
      }
      else if (what.answer ?? what.submit) {
        const meant = means((what.answer ?? what.submit)!)
        if (meant === 'nothing') return
        await update($, shown, was => ({ ...was, marked: marked.answer }))
        if (meant === 'mark') return
        if (what.answer) await answered($, what.answer)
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
          if (now.marked && now.marked === (what?.answer ?? what?.submit)) pieces.splice(2, pieces.length, <Text color="warning">{'  ◂ press again'}</Text>)
          if (!line.p.length) return <Text> </Text>
          if (what?.link)
            return (
              <Box flexDirection="row">
                <Text>{lead}</Text>
                <Link href={what.link}>{pieces}</Link>
              </Box>
            )
          if (!what) return <Box flexDirection="row">{pieces}</Box>
          if (what.key)
            return (
              <Box key={`row-${what.key}`} flexDirection="row">
                <Text>{'    '}</Text>
                <Button key={keyOf(what)} plain hotkey={what.key} autoFocus={what === first ? true : undefined} onPress={at => press(what, at.surface)}>
                  {pieces}
                </Button>
              </Box>
            )
          return (
            <Button key={keyOf(what)} plain autoFocus={what === first ? true : undefined} onPress={at => press(what, at.surface)}>
              {pieces}
            </Button>
          )
        })}
      </Box>
    )
  })
}
