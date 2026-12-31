import { expect, test } from 'claude-code/testing'

import { toShut } from '../hooks/register' // run it in a copy of the plugin, in `hooks/`

const PANE = {
  plugin: 'crew', component: 'Pane', requestId: 'list', surface: 'terminal',
  props: { title: 'List', isFocused: true, bodyColumns: 78, placement: 'dock', scroll: { offset: 0, bodyRows: 40 }, view: {} },
} as const
const LINES = [
  { p: [{ t: 'Open it' }, { t: '  ✦ my pick' }], press: { answer: 'Q1: 1', key: '1' } },
  { p: [{ t: 'Keep it closed' }], press: { answer: 'Q1: 2', key: '2' } },
]

const NEXT = [{ p: [{ t: 'Yes' }], press: { answer: 'Q2: 1', key: '1' } }]

const start = async ($: any, on: any, next = false, run?: any) => {
  const sent: string[] = []
  on('env.get', () => ({ value: '/x' }))
  let pressed = false
  on('process.run', (_: any, e: any) => run ? run(e) : ((pressed ||= next && e.argv.includes('press')), { value: { exitCode: 0, stdout: JSON.stringify(pressed ? NEXT : LINES), stderr: '' } }))
  on('clock.every', () => ({ value: {} }))
  on('command.register', () => ({ value: { command: 'pane' } }))
  on('ui.open', () => ({ value: { isPlaced: true } }))
  on('prompt.read', () => ({ value: { text: '' } }))
  on('prompt.submit', (_: any, e: any) => { sent.push(e.text); return { text: e.text } })
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  return { sent, ui: await $.ui.mount(PANE) }
}
const wait = (ms: number) => new Promise(r => setTimeout(r, ms))

test('a press out of nowhere only marks the option, the next one answers', async ($, on) => {
  const { sent, ui } = await start($, on)
  await ui.press({ key: 'Q1: 1' })
  await ui.press({ key: 'Q1: 1' }) // a double click is one press
  expect(sent).toEqual([])
  expect((await ui.find({ type: 'Text', text: /press again/ }))?.text).toContain('press again')
  await wait(400)
  await ui.press({ key: 'Q1: 1' })
  expect(sent).toEqual(['Q1: 1'])
})

test('another option than the marked one is marked, not answered', async ($, on) => {
  const { sent, ui } = await start($, on)
  await ui.press({ key: 'Q1: 1' })
  await wait(400)
  await ui.press({ key: 'Q1: 2' })
  expect(sent).toEqual([])
})

test('in use, one press answers, and what moves up under it is not answered too', async ($, on) => {
  const { sent, ui } = await start($, on)
  await ui.press({ key: 'Q1: 1' })
  await wait(400)
  await ui.press({ key: 'Q1: 1' })
  await ui.press({ key: 'Q1: 2' })
  expect(sent).toEqual(['Q1: 1'])
  await wait(1500)
  await ui.press({ key: 'Q1: 2' })
  expect(sent).toEqual(['Q1: 1', 'Q1: 2'])
})

test('a question that has just come up is not answered by a press meant for the one before', async ($, on) => {
  const { sent, ui } = await start($, on, true)
  await ui.press({ key: 'Q1: 1' })
  await wait(400)
  await ui.press({ key: 'Q1: 1' })
  await wait(800)
  await ui.press({ key: 'Q2: 1' })
  expect(sent).toEqual(['Q1: 1'])
  await wait(400)
  await ui.press({ key: 'Q2: 1' })
  expect(sent).toEqual(['Q1: 1', 'Q2: 1'])
})

// `asks` on a machine that is busy with other things: what a press runs takes a while, and until then its row stands there as before.
const slow = async ($: any, on: any) => {
  on('clock.after', () => ({ value: {} }))
  const draw = { holds: false, go: () => {} }
  const two: any[] = [{ p: [{ t: '▸ Sessions' }], press: { open: 'sessions' } }, ...LINES, ...NEXT.map(l => ({ ...l, press: { answer: 'Q2: 1' } }))]
  let lines = two
  const ran: string[] = [], waits: (() => void)[] = []
  const { sent, ui } = await start($, on, false, async (e: any) => {
    if (e.argv.includes('press')) {
      ran.push(e.argv[e.argv.length - 1])
      await new Promise<void>(r => waits.push(r))
      lines = lines.filter(l => !l.press.answer?.startsWith(ran[ran.length - 1]!.split(':')[0]!))
    } else if (draw.holds) await new Promise<void>(r => { const before = draw.go; draw.go = () => (before(), r()) })
    return { value: { exitCode: 0, stdout: JSON.stringify(lines), stderr: '' } }
  })
  await ui.press({ key: 'Q1: 1' }) // in use from here on
  await wait(1600)
  return { sent, ui, ran, draw, done: () => waits.splice(0).forEach(r => r()) }
}

test('an answer that is on its way says so and takes no second press, however long that is', async ($, on) => {
  const { sent, ui, ran, done } = await slow($, on)
  const first = ui.press({ key: 'Q1: 1' })
  await wait(100)
  const says = JSON.stringify(await $.ui.render(PANE)) // `find` waits until the press is over
  for (const key of ['Q1: 1', 'Q1: 2']) {
    await wait(400)
    await Promise.race([ui.press({ key }), wait(100)])
  }
  done()
  await first
  expect(ran).toEqual(['Q1: 1'])
  expect(says).toContain('Open it  ✓ answered')
  expect(sent).toEqual(['Q1: 1'])
  expect(await ui.find({ type: 'Text', text: /answered/ })).toBe(undefined)
})

test('a row folded while the list is drawn anew brings no answered question back', async ($, on) => {
  const { sent, ui, ran, done, draw } = await slow($, on)
  const first = ui.press({ key: 'Q1: 1' })
  await wait(100)
  draw.holds = true // what the press has drawn anew takes a while
  done()
  await wait(100)
  const fold = ui.press({ key: 'sessions' })
  await wait(100)
  draw.holds = false
  draw.go()
  await wait(400)
  await Promise.all([first, fold])
  await ui.press({ key: 'Q1: 2' }).catch(() => {}) // its row is gone
  expect(ran).toEqual(['Q1: 1'])
  expect(sent).toEqual(['Q1: 1'])
})

test('an answer goes out also when the list could not note the press', async ($, on) => {
  const { sent, ui } = await start($, on, false, (e: any) => {
    if (e.argv.includes('press')) throw new Error('timed out')
    return { value: { exitCode: 0, stdout: JSON.stringify(LINES), stderr: '' } }
  })
  await ui.press({ key: 'Q1: 1' })
  await wait(400)
  await ui.press({ key: 'Q1: 1' })
  expect(sent).toEqual(['Q1: 1'])
})

test('another question can be answered while the answer to the first is on its way', async ($, on) => {
  const { sent, ui, ran, done } = await slow($, on)
  const first = ui.press({ key: 'Q1: 1' })
  await wait(400)
  const other = ui.press({ key: 'Q2: 1' })
  await wait(100)
  expect(ran).toEqual(['Q1: 1', 'Q2: 1'])
  done()
  await Promise.all([first, other])
  expect(sent.sort()).toEqual(['Q1: 1', 'Q2: 1'])
})

// A list that behaves as `asks` does: two questions, Q1 open by itself.
const listed = async ($: any, on: any) => {
  const open = new Set(['Q1'])
  const ran: string[] = [], sent: string[] = []
  const rows = () =>
    ['Q1', 'Q2'].flatMap(q => [
      { p: [{ t: open.has(q) ? '▾ ' : '▸ ' }, { t: `Which ${q}?` }], press: { turn: q }, ...(open.has(q) ? { top: q, shut: q } : {}) },
      ...(open.has(q) ? [{ p: [{ t: 'Yes' }], press: { answer: `${q}: 1` } }, { p: [{ t: '▴ Close' }], press: { close: q } }] : []),
    ]).concat([{ p: [{ t: '▾ fewer' }], press: { open: 'asked' } }, { p: [{ t: '▾ fewer' }], press: { open: 'fewer' } }] as any)
  on('env.get', () => ({ value: '/x' }))
  on('process.run', (_: any, e: any) => {
    const [, what, id] = e.argv
    if (what !== 'pane') ran.push([what, id].filter(Boolean).join(' '))
    if (what === 'shut' || (what === 'turn' && open.has(id))) open.delete(id)
    else if (what === 'turn') open.add(id)
    return { value: { exitCode: 0, stdout: JSON.stringify(rows()), stderr: '' } }
  })
  on('clock.every', () => ({ value: {} }))
  on('clock.after', () => ({ value: {} }))
  on('command.register', () => ({ value: { command: 'pane' } }))
  on('ui.open', () => ({ value: { isPlaced: true } }))
  on('ui.focus', () => ({}))
  on('ui.scroll', () => ({}))
  on('prompt.read', () => ({ value: { text: '' } }))
  on('prompt.submit', (_: any, e: any) => (sent.push(e.text), { text: e.text }))
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  return { open, ran, sent, ui: await $.ui.mount(PANE) }
}

test('a press on its first line or on Close closes it unanswered, a double click only opens', async ($, on) => {
  const { open, ran, sent, ui } = await listed($, on)
  await ui.press({ key: 'Q1' })
  expect([...open]).toEqual([])
  expect(await ui.find({ type: 'Text', text: /Close/ })).toBe(undefined)
  await wait(400)
  await ui.press({ key: 'Q1' })
  await ui.press({ key: 'Q1' })
  expect([...open]).toEqual(['Q1'])
  await wait(400)
  await ui.press({ key: 'close:Q1' })
  expect([...open]).toEqual([])
  expect(ran).toEqual(['shut Q1', 'turn Q1', 'shut Q1'])
  expect(sent).toEqual([])
})

test('fewer lets go of the line of the one they closed last', async ($, on) => {
  const { ran, ui } = await listed($, on)
  await ui.press({ key: 'asked' })
  await wait(400)
  await ui.press({ key: 'fewer' })
  expect(ran).toEqual(['fewer', 'fewer'])
})

const row = (press: any, shut?: string) => ({ p: [{ t: 'x' }], press, ...(shut ? { shut } : {}) })
const TWO = [row({ turn: 'Q1' }, 'Q1'), row({ answer: 'Q1: 1' }), row({ turn: 'Q12', mouse: 1 }, 'Q12'), row({ answer: 'Q12: 1', key: '1' }), row({ turn: 'Q3' })]

test('esc closes the open question they are at, else the one with the keys, and is let through when none is open', async () => {
  expect(toShut(TWO, 'Q1: 1')).toBe('Q1')
  expect(toShut(TWO, 'Q12: 1')).toBe('Q12')
  for (const at of ['', 'Q3', 'R1', 'sessions']) expect(toShut(TWO, at)).toBe('Q12')
  expect(toShut([row({ turn: 'Q3' }), row({ open: 'held:Q4' }, 'held:Q4'), row({ answer: 'Q4: 1' })], 'Q4: 1')).toBe('held:Q4')
  expect(toShut([row({ turn: 'Q3' })], 'Q3')).toBe(undefined)
  const commands = [row({ turn: 'Q1' }, 'Q1'), row({ copy: 'ls', of: 'Q1' }), row({ turn: 'Q2', mouse: 1 }, 'Q2'), row({ copy: 'ls', of: 'Q2', key: 'c' }), row({ turn: 'Q3' }, 'Q3')]
  expect(toShut(commands, 'copy:Q1:ls')).toBe('Q1')
  for (const at of ['', 'copy:Q2:ls']) expect(toShut(commands, at)).toBe('Q2') // the same command stands in both
})

test('at the prompt esc closes it from an empty line and from words for it, and stays what it is over a draft', async () => {
  const at = (text: string) => toShut(TWO, '', text)
  expect(at('')).toBe('Q12')
  expect(at('Q1: maybe green')).toBe('Q1')
  expect(at('Q3: not open')).toBe(undefined)
  expect(at('and one more thing')).toBe(undefined)
})

// Going in with the down key, moving with the arrows, esc itself, and a slow refresh that ends after a press can't be raised here: tried in a real session.
