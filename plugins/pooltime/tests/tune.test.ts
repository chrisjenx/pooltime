// The fleet_tune hook (../hooks/tune.js), run by `claude plugin test plugins/pooltime`.
import { expect, mock, test } from 'claude-code/testing'

const TUNE = '/job/pooltime-tune.json'
const HOOK = '/job/pooltime-tune.hook.json'
const OWN = 'opus-own'
const STEP = { turnId: 't1', index: 0, model: OWN, effort: 'high', messageCount: 3 } as const

type World = { id?: string; dead?: string[]; flags?: string[]; says?: object }

// A job whose agent wrote `tune`, run by the session `id`: the requests it sends (a `dead` model
// never answers), its files, and its clock (now 1000).
function session(on: any, tune: object | string | undefined, world: World = {}) {
  const files: Record<string, string> = {
    '/job/state.json': JSON.stringify({
      sessionId: 's1',
      resumeSessionId: 's2',
      respawnFlags: world.flags ?? ['--model', 'opus', '--effort=high'],
    }),
  }
  if (tune !== undefined) files[TUNE] = typeof tune === 'string' ? tune : JSON.stringify(tune)
  if (world.says) files[HOOK] = JSON.stringify(world.says)
  const sent: string[] = []
  mock.env(on, { CLAUDE_JOB_DIR: '/job' })
  const clock = mock.clock(on, { now: 1000 })
  on('session.id', () => ({ value: world.id ?? 's1' }))
  on('session.model', () => ({ value: OWN }))
  on('process.run', () => ({ value: { exitCode: 0, stdout: '4242\n', stderr: '' } }))
  on('session.start', (_: unknown, e: any) => ({ cwd: e.cwd }))
  on('fs.read', (_: unknown, e: any) => {
    if (!(e.path in files)) throw new Error('no such file')
    return { value: files[e.path] }
  })
  on('fs.write', (_: unknown, e: any) => {
    files[e.path] = e.text
    return { value: undefined }
  })
  on('turn.step', async function* (_: unknown, e: any) {
    sent.push(`${e.model} ${e.effort}`)
    const { turnId, index } = e
    const isDead = world.dead?.includes(e.model)
    if (!isDead) yield { kind: 'text', index: 0, text: 'hi' }
    const answer = isDead ? '' : 'hi'
    return { turnId, index, answer, toolUses: [], stopReason: isDead ? null : 'end_turn', usage: null }
  })
  return { files, sent, clock, says: () => JSON.parse(files[HOOK] ?? '{}') }
}

const set = (value: string, own: string | undefined, at = 900) => ({ value, at, own })
const BOTH = { model: set('sonnet', 'opus'), effort: set('low', 'high') }

async function step($: any, more = {}) {
  let text = ''
  for await (const chunk of $.turn.step({ ...STEP, ...more })) text += chunk.text ?? ''
  return text
}

async function prints($: any, text: string, type = 'user') {
  const content = [{ type: 'text', text: `<local-command-stdout>${text}</local-command-stdout>` }]
  const row = { message: { type, role: 'user', content }, door: 'command' }
  await $.session.append({ ...row, origin: { kind: 'engine' }, uuid: 'u1' } as any)
}

test('main runs on the tuned model and effort, a subagent on its own', async ($, on) => {
  const { sent } = session(on, BOTH)
  expect(await step($)).toBe('hi')
  await step($, { agentId: 'a1' })
  expect(sent).toEqual(['sonnet low', 'opus-own high'])
})

test('it holds after /clear, whose conversation has another id', async ($, on) => {
  const { sent } = session(on, BOTH, { id: 's2' })
  await step($)
  expect(sent).toEqual(['sonnet low'])
})

test("a session started from this one's Bash is another", async ($, on) => {
  const { files, sent } = session(on, BOTH, { id: 'nested' })
  await $.session.start({ cwd: '/r', surface: 'terminal', isInteractive: false } as any)
  await step($)
  await prints($, 'Set model to `Opus`')
  expect(sent).toEqual(['opus-own high'])
  expect(files[HOOK]).toBeUndefined()
})

test('no file, or one that cannot be read, changes nothing', async ($, on) => {
  const { files, sent } = session(on, undefined)
  await step($)
  for (const bad of ['{"mod', '[]', '{"model":3}', '{"model":{"value":3}}']) {
    files[TUNE] = bad
    await step($)
  }
  expect(new Set(sent)).toEqual(new Set(['opus-own high']))
})

test("Claude Code's own fallback model stands", async ($, on) => {
  const { sent } = session(on, BOTH)
  await step($, { model: 'fallback' })
  expect(sent).toEqual(['fallback low'])
})

test('a model that stops answering hands the session back to its own', async ($, on) => {
  const dead: string[] = []
  const { files, sent, says } = session(on, BOTH, { dead })
  expect(await step($)).toBe('hi')
  dead.push('sonnet')
  expect(await step($)).toBe('hi')
  // Once may be a hiccup.
  expect(says().failed).toBeUndefined()
  expect(await step($)).toBe('hi')
  expect(says().failed).toEqual({ model: 'sonnet', at: 1000 })
  await step($)
  const own = 'opus-own high'
  expect(sent).toEqual(['sonnet low', 'sonnet low', own, 'sonnet low', own, 'opus-own low'])
  // Set again since: tried again.
  dead.length = 0
  files[TUNE] = JSON.stringify({ model: set('sonnet', 'opus', 1001) })
  await step($)
  expect(sent.at(-1)).toBe('sonnet high')
})

test('an outage of both says nothing about the model', async ($, on) => {
  const { says } = session(on, BOTH, { dead: ['sonnet', OWN] })
  for (let i = 0; i < 3; i++) await step($)
  expect(says().failed).toBeUndefined()
})

const PICKS = [
  ['Set model to `Opus` for this session only', 'opus-own low'],
  ['Set model to `Opus` for this session only with `max` effort', 'opus-own high'],
  ['Set effort level to max (this session only): Maximum capability', 'sonnet high'],
  ['Effort level set to auto', 'sonnet high'],
  ['Effort set to auto for this session', 'sonnet high'],
  ['Kept model as `Opus`', 'sonnet low'],
  ["Model 'nope' not found", 'sonnet low'],
] as const
for (const [text, runs] of PICKS) {
  test(`what the owner picks wins: ${text}`, async ($, on) => {
    const { files, sent } = session(on, BOTH)
    // A command sent while a turn runs or a dialog is open is a system row.
    await prints($, text, text.includes('auto') ? 'system' : 'user')
    await step($)
    expect(sent).toEqual([runs])
    // What the fleet sets after that holds again.
    files[TUNE] = JSON.stringify({ model: set('haiku', 'opus', 1001), effort: set('max', 'high', 1001) })
    await step($)
    expect(sent.at(-1)).toBe('haiku max')
  })
}

test('what was picked while the hook was off wins', async ($, on) => {
  const { sent } = session(on, BOTH, { flags: ['--model=fable', '--effort', 'high'] })
  await step($)
  expect(sent).toEqual(['opus-own low'])
})

test('a --model that Claude Code adds by itself is no pick, an --effort is one', async ($, on) => {
  const tune = { model: set('sonnet', undefined), effort: set('low', undefined) }
  const { sent } = session(on, tune, { flags: ['--model', 'opus', '--effort', 'high'] })
  await step($)
  expect(sent).toEqual(['sonnet high'])
})

test('a session says which process has the hook, and keeps what it said', async ($, on) => {
  const picked = { model: 950 }
  const { sent, says } = session(on, BOTH, { says: { pid: 1, picked } })
  await $.session.start({ cwd: '/r', surface: 'terminal', isInteractive: true } as any)
  expect(says()).toEqual({ pid: 4242, picked })
  await step($)
  expect(sent).toEqual(['opus-own low'])
})
