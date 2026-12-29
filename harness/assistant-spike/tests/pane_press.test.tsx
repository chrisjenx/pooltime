import { expect, test } from 'claude-code/testing'

const PANE = {
  plugin: 'crew', component: 'Pane', requestId: 'list', surface: 'terminal',
  props: { title: 'List', isFocused: true, bodyColumns: 78, placement: 'dock', scroll: { offset: 0, bodyRows: 0 }, view: {} },
} as const
const LINES = [
  { p: [{ t: '' }, { t: 'Open it' }, { t: '  ✦ my pick' }], press: { answer: 'Q1: 1', key: '1' } },
  { p: [{ t: '' }, { t: 'Keep it closed' }], press: { answer: 'Q1: 2', key: '2' } },
]

const NEXT = [{ p: [{ t: '' }, { t: 'Yes' }], press: { answer: 'Q2: 1', key: '1' } }]

const start = async ($: any, on: any, next = false) => {
  const sent: string[] = []
  on('env.get', () => ({ value: '/x' }))
  let pressed = false
  on('process.run', (_: any, e: any) => ((pressed ||= next && e.argv.includes('press')), { value: { exitCode: 0, stdout: JSON.stringify(pressed ? NEXT : LINES), stderr: '' } }))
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

// Going in with the down key and moving with the arrows can't be raised here: tried in a real session.
