// The fleet_tune hook (../hooks/tune.js), run by `claude plugin test plugins/pooltime`.
import { expect, mock, test } from 'claude-code/testing'
import { register } from '../hooks/tune.js'

const TUNE = '/cfg/jobs/abc/pooltime-tune.json'
const HOOK = '/cfg/jobs/abc/pooltime-tune.hook.json'
const OWN = 'opus-own'
const STEP = { turnId: 't1', index: 0, model: OWN, effort: 'high', messageCount: 3 } as const

type World = {
  // What the session takes for its own model.
  model?: string
  dead?: string[]
  flags?: string[]
  says?: object
  readonly?: boolean
  // Claude Code's record of this process.
  process?: object
}

// The job `abc` whose agent wrote `tune`: the requests it sends (a `dead` model or effort never
// answers), its files, the pieces it was shown and its clock (now 1000).
function session(on: any, tune: object | string | undefined, world: World = {}) {
  const flags = world.flags ?? ['--model', 'opus', '--effort=high']
  const files: Record<string, string> = {
    '/cfg/jobs/abc/state.json': JSON.stringify({ sessionId: 's1', respawnFlags: flags }),
    '/cfg/sessions/4242.json': JSON.stringify(
      world.process ?? { pid: 4242, sessionId: 's1', kind: 'bg', jobId: 'abc' },
    ),
  }
  if (tune !== undefined) files[TUNE] = typeof tune === 'string' ? tune : JSON.stringify(tune)
  if (world.says) files[HOOK] = JSON.stringify(world.says)
  const sent: string[] = []
  const ended: string[] = []
  mock.env(on, { CLAUDE_JOB_DIR: '/cfg/jobs/abc' })
  const clock = mock.clock(on, { now: 1000 })
  on('session.id', () => ({ value: 's1' }))
  on('session.model', () => ({ value: world.model ?? OWN }))
  on('process.run', () => ({ value: { exitCode: 0, stdout: '4242\n', stderr: '' } }))
  on('session.start', (_: unknown, e: any) => ({ cwd: e.cwd }))
  on('classic.PostModelSwitch', () => ({}))
  on('fs.read', (_: unknown, e: any) => {
    if (!(e.path in files)) throw new Error('no such file')
    return { value: files[e.path] }
  })
  on('fs.write', (_: unknown, e: any) => {
    if (world.readonly) throw new Error('disk full')
    files[e.path] = e.text
    return { value: undefined }
  })
  on('fs.rename', (_: unknown, e: any) => {
    files[e.to] = files[e.from]
    delete files[e.from]
    return { value: undefined }
  })
  on('turn.step', async function* (_: unknown, e: any) {
    sent.push(`${e.model} ${e.effort}`)
    const { turnId, index } = e
    const isDead = world.dead?.includes(e.model) || world.dead?.includes(e.effort)
    let isDone = false
    try {
      if (!isDead) yield { kind: 'text', index: 0, text: 'hi' }
      isDone = true
    } finally {
      if (!isDone) ended.push(e.model)
    }
    const usage = isDead ? null : { input_tokens: 1, output_tokens: 1, model: `${e.model}-1` }
    const stopReason = isDead ? null : 'end_turn'
    return { turnId, index, answer: isDead ? '' : 'hi', toolUses: [], stopReason, usage }
  })
  return { files, sent, clock, ended, says: () => JSON.parse(files[HOOK] ?? '{}') }
}

const set = (value: string, own: string | undefined, at = 900) => ({ value, at, own })
// Ten minutes: how long a pick can't be tuned over.
const HOLD = 600_000
const BOTH = { model: set('sonnet', 'opus'), effort: set('low', 'high') }

const start = ($: any) => $.session.start({ cwd: '/r', surface: 'terminal', isInteractive: true })
const started = new WeakSet()

// The text of a step's answer; the first starts the session.
async function step($: any, more = {}) {
  if (!started.has($)) await start($)
  started.add($)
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

for (const [what, process] of [
  ['another conversation', { pid: 4242, sessionId: 'other', kind: 'interactive' }],
  ['a second process of the same one', { pid: 4242, sessionId: 's1', kind: 'interactive' }],
  ['a job of its own', { pid: 4242, sessionId: 's2', kind: 'bg', jobId: 'def' }],
] as const) {
  test(`what a session starts from its Bash is not the session: ${what}`, async ($, on) => {
    const { files, sent } = session(on, BOTH, { process })
    await step($)
    await prints($, 'Set model to `Opus`')
    expect(sent).toEqual(['opus-own high'])
    expect(files[HOOK]).toBeUndefined()
  })
}

test('a session that was never tuned is left alone', async ($, on) => {
  const { sent, says } = session(on, undefined)
  await step($)
  expect(sent).toEqual(['opus-own high'])
  expect(says()).toEqual({ pid: 4242 })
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
  expect(sent).toEqual(['fallback high'])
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
  expect(says().failed).toEqual({ at: 1000 })
  await step($)
  const own = 'opus-own high'
  expect(sent).toEqual(['sonnet low', 'sonnet low', own, 'sonnet low', own, own])
  // Set again since: tried again.
  dead.length = 0
  files[TUNE] = JSON.stringify({ model: set('sonnet', 'opus', 1001) })
  await step($)
  expect(sent.at(-1)).toBe('sonnet high')
})

test('an effort alone that goes unanswered is given up the same way', async ($, on) => {
  const { sent, says } = session(on, { effort: set('low', 'high') }, { dead: ['low'] })
  for (let i = 0; i < 3; i++) expect(await step($)).toBe('hi')
  const own = 'opus-own high'
  expect(sent).toEqual(['opus-own low', own, 'opus-own low', own, own])
  expect(says().failed).toEqual({ at: 1000 })
})

test('an answer in between starts the count anew, and so does another tune', async ($, on) => {
  const dead = ['sonnet']
  const { files, says } = session(on, BOTH, { dead })
  await step($)
  expect(says().misses).toEqual({ of: 900, count: 1 })
  dead.length = 0
  await step($)
  expect(says().misses).toBeUndefined()
  dead.push('sonnet')
  await step($)
  expect(says().failed).toBeUndefined()
  files[TUNE] = JSON.stringify({ model: set('sonnet', 'opus', 950) })
  await step($)
  expect(says().misses).toEqual({ of: 950, count: 1 })
  expect(says().failed).toBeUndefined()
})

test('a session woken for each message counts on', async ($, on) => {
  const says = { misses: { of: 900, count: 1 } }
  const w = session(on, BOTH, { dead: ['sonnet'], says })
  await step($)
  expect(w.says().failed).toEqual({ at: 1000 })
})

test('an outage of both says nothing about the model', async ($, on) => {
  const { says } = session(on, BOTH, { dead: ['sonnet', OWN] })
  for (let i = 0; i < 3; i++) await step($)
  expect(says().failed).toBeUndefined()
  expect(says().misses).toBeUndefined()
})

test('a request that is broken off ends beneath, and counts for nothing', async ($, on) => {
  const { sent, ended, says } = session(on, BOTH)
  await start($)
  for await (const chunk of $.turn.step(STEP as any)) if (chunk.kind === 'text') break
  expect(sent).toEqual(['sonnet low'])
  expect(ended).toEqual(['sonnet'])
  expect(says().misses).toBeUndefined()
})

// The test kit makes no `engine` chunks and has no way to interrupt: a step of the hook by itself,
// each request answered by `answer`. What it sent, what it showed and what it returned; with
// `leaves`, the engine stops reading after the first piece.
async function alone(
  answer: (model: string, cut: () => void) => AsyncGenerator<any, any>,
  leaves = false,
) {
  const hooks: Record<string, any> = {}
  register(((name: string, a: any, b: any) => (hooks[name] = b ?? a)) as any)
  const files: Record<string, unknown> = {
    'pooltime-tune.json': BOTH,
    'state.json': { respawnFlags: ['--model', 'opus', '--effort', 'high'] },
    '4242.json': { pid: 4242, jobId: 'abc' },
  }
  const $ = {
    env: { get: async () => '/cfg/jobs/abc' },
    process: { run: async () => ({ stdout: '4242\n' }) },
    session: { model: async () => OWN },
    clock: { now: async () => 1000 },
    fs: {
      read: async (path: string) => JSON.stringify(files[path.split('/').pop()!] ?? {}),
      write: async () => {},
      rename: async () => {},
    },
  }
  const sent: string[] = []
  const cut = new AbortController()
  const request = (e: any) => {
    sent.push(e.model)
    return answer(e.model, () => cut.abort())
  }
  // Heard only where the session starts as a job of its own.
  expect(hooks['turn.step']).toBeUndefined()
  await hooks['session.start']($, {}, async () => ({}))
  const stream = hooks['turn.step']($, STEP, Object.assign(request, { signal: cut.signal }))
  const shown: unknown[] = []
  for (;;) {
    const { done, value } = await stream.next()
    if (done) return { sent, shown, result: value }
    shown.push(value)
    if (leaves) return { sent, shown, result: await stream.return() }
  }
}

test('nothing of a request that went unanswered is shown', async () => {
  const { sent, shown, result } = await alone(async function* (model) {
    yield { kind: 'engine', ref: `${model} begins` }
    if (model === OWN) yield { kind: 'text', text: 'hi' }
    return { stopReason: model === OWN ? 'end_turn' : null }
  })
  expect(sent).toEqual(['sonnet', OWN])
  expect(shown).toEqual([{ kind: 'engine', ref: 'opus-own begins' }, { kind: 'text', text: 'hi' }])
  expect(result).toEqual({ stopReason: 'end_turn' })
})

test('an answer is shown whole and in order', async () => {
  const chunks = [{ kind: 'engine', ref: 1 }, { kind: 'text', text: 'hi' }, { kind: 'engine', ref: 2 }]
  const { sent, shown } = await alone(async function* () {
    yield* chunks
    return { stopReason: 'end_turn' }
  })
  expect(sent).toEqual(['sonnet'])
  expect(shown).toEqual(chunks)
})

test('a request whose answer nobody reads on is ended', async () => {
  const ended: string[] = []
  await alone(async function* (model) {
    try {
      yield { kind: 'text', text: 'hi' }
      yield { kind: 'text', text: 'there' }
    } finally {
      ended.push(model)
    }
  }, true)
  expect(ended).toEqual(['sonnet'])
})

test('a request that the user interrupts before an answer does not go out again', async () => {
  const { sent, result } = await alone(async function* (_, cut) {
    yield { kind: 'engine', ref: 1 }
    cut()
    return { stopReason: null }
  })
  expect(sent).toEqual(['sonnet'])
  expect(result).toEqual({ stopReason: null })
})

// A woken session may take the model of its last answer for its own.
const NOFLAG = { model: set('sonnet', undefined) }
const KEPT = { own: { model: OWN, effort: 'high' }, ran: ['sonnet'] }

test('the first tune keeps what the session had before', async ($, on) => {
  const { files, sent, says } = session(on, NOFLAG, { flags: [] })
  await step($)
  expect(sent).toEqual(['sonnet high'])
  expect(says()).toEqual({ pid: 4242, ...KEPT })
  // Written whole.
  expect(Object.keys(files).filter((f) => f.endsWith('.tmp'))).toEqual([])
})

for (const says of [KEPT, { ...KEPT, misses: { of: 900, count: 1 } }]) {
  const wake = 'misses' in says ? 'second' : 'first'
  test(`the tuned model restored as its own, ${wake} wake: a dead one hands back`, async ($, on) => {
    const world = { flags: [], says, model: 'sonnet-1', dead: ['sonnet', 'sonnet-1'] }
    const w = session(on, NOFLAG, world)
    expect(await step($, { model: 'sonnet-1' })).toBe('hi')
    expect(w.sent).toEqual(['sonnet high', 'opus-own high'])
    expect(w.says().own).toEqual(KEPT.own)
    expect(w.says().failed).toEqual(wake === 'second' ? { at: 1000 } : undefined)
  })
}

test('after a failure, main and its subagents stay on what the session had', async ($, on) => {
  const says = { ...KEPT, failed: { at: 950 } }
  const { sent } = session(on, NOFLAG, { flags: [], says, model: 'sonnet-1[1m]' })
  await step($, { model: 'sonnet-1[1m]' })
  await step($, { model: 'sonnet-1[1m]', agentId: 'a1' })
  // The model that a subagent was given.
  await step($, { model: 'haiku', agentId: 'a2' })
  expect(sent).toEqual(['opus-own high', 'opus-own high', 'haiku high'])
})

test('the tuned model that the owner picks as their own stays', async ($, on) => {
  const { sent, says } = session(on, NOFLAG, { flags: [], says: KEPT, model: 'sonnet-1' })
  await prints($, 'Set model to `Sonnet`')
  await step($, { model: 'sonnet-1' })
  expect(sent).toEqual(['sonnet-1 high'])
  expect(says().own.model).toBe('sonnet-1')
})

test('a model that Claude Code itself switched to is the session\'s own from then', async ($, on) => {
  const says = { ...KEPT, failed: { at: 950 } }
  const { sent } = session(on, NOFLAG, { flags: [], says, model: 'sonnet-1' })
  await ($ as any).classic.PostModelSwitch({ source: 'auto', from_model: OWN, to_model: 'sonnet-1' })
  await step($, { model: 'sonnet-1' })
  expect(sent).toEqual(['sonnet-1 high'])
})

test('nothing goes out on a tune before what the session had is kept', async ($, on) => {
  const world = { flags: [], readonly: true }
  const { sent } = session(on, NOFLAG, world)
  await step($)
  await step($)
  const own = 'opus-own high'
  expect(sent).toEqual([own, own])
  world.readonly = false
  await step($)
  expect(sent).toEqual([own, own, 'sonnet high'])
})

test('a pick holds also when it cannot be written', async ($, on) => {
  const world = { flags: [], readonly: false }
  const { sent } = session(on, NOFLAG, world)
  await step($)
  world.readonly = true
  await prints($, 'Set model to `Opus`')
  await step($)
  expect(sent).toEqual(['sonnet high', 'opus-own high'])
})

// The default, picked after a tune: the woken session takes the tuned model of its last answer.
test('the default picked in a view: the model it restarts with is its own', async ($, on) => {
  const says = { own: { model: 'fable-own', effort: 'high' }, ran: ['sonnet'] }
  const flags = ['--launch-model-request', 'default', '--model', OWN]
  const w = session(on, { picked: { model: 950 } }, { flags, says })
  await step($)
  expect(w.sent).toEqual(['opus-own high'])
  expect(w.says().own.model).toBe(OWN)
})

test('the default picked in the session, asleep before an answer on it', async ($, on) => {
  const tune = { model: set('sonnet', 'fable') }
  const world = { flags: ['--model', 'fable'], model: 'fable-own' }
  const w = session(on, tune, world)
  await step($, { model: 'fable-own' })
  // `/model default` takes the flag out.
  world.flags = []
  world.model = OWN
  w.files['/cfg/jobs/abc/state.json'] = JSON.stringify({ respawnFlags: [] })
  await prints($, 'Set model to `Opus`')
  // Woken up.
  world.model = 'sonnet-1'
  await step($, { model: 'sonnet-1' })
  await step($, { model: 'sonnet-1' })
  expect(w.sent).toEqual(['sonnet high', 'opus-own high', 'opus-own high'])
  expect(w.says().own.model).toBe(OWN)
})

test("a --model that the profile's settings add says nothing about a restored one", async ($, on) => {
  const says = { ...KEPT, failed: { at: 950 } }
  const world = { flags: ['--model', 'haiku'], says, model: 'sonnet-1' }
  const { sent } = session(on, NOFLAG, world)
  await step($, { model: 'sonnet-1' })
  expect(sent).toEqual(['opus-own high'])
})

for (const [what, tune] of [
  ['picked over', { picked: { model: 950 } }],
  ['failed', { model: set('sonnet', 'opus') }],
] as const) {
  test(`a tune that is over leaves the requests alone: ${what}`, async ($, on) => {
    // `opus` means a newer model by now.
    const says = { ...KEPT, failed: { at: 950 } }
    const w = session(on, tune, { says, model: 'opus-newer' })
    await step($, { model: 'opus-newer' })
    await step($, { model: 'opus-newer', agentId: 'a1' })
    expect(w.sent).toEqual(['opus-newer high', 'opus-newer high'])
    expect(w.says().own.model).toBe('opus-newer')
  })
}

test('a model that was never set here is the session\'s own', async ($, on) => {
  const says = { ...KEPT, failed: { at: 950 } }
  const { sent } = session(on, NOFLAG, { flags: [], says, model: 'fable-1' })
  await step($, { model: 'fable-1' })
  expect(sent).toEqual(['fable-1 high'])
})

test('a restored model that was set before the last one is not its own either', async ($, on) => {
  const world = { flags: [], model: OWN }
  const { files, sent } = session(on, NOFLAG, world)
  await step($)
  files[TUNE] = JSON.stringify({ model: set('haiku', undefined, 950) })
  await step($)
  // Woken up on the first, the second picked over in a view.
  world.model = 'sonnet-1'
  files[TUNE] = JSON.stringify({ picked: { model: 960 } })
  await step($, { model: 'sonnet-1' })
  expect(sent).toEqual(['sonnet high', 'haiku high', 'opus-own high'])
})

test('without a readable note of its own, what the agent saw counts', async ($, on) => {
  const tune = { ...NOFLAG, from: { model: OWN } }
  const w = session(on, tune, { flags: [], model: 'sonnet-1', dead: ['sonnet'] })
  w.files[HOOK] = '{"own":{"mod'
  await step($, { model: 'sonnet-1' })
  expect(w.sent).toEqual(['sonnet high', 'opus-own high'])
  expect(w.says().own.model).toBe(OWN)
})

test('the agent leaves out the context window that the session itself has', async ($, on) => {
  const tune = { model: set('opus', undefined), from: { model: OWN } }
  const w = session(on, tune, { flags: [], model: `${OWN}[1m]` })
  await step($, { model: `${OWN}[1m]` })
  expect(w.says().own.model).toBe(`${OWN}[1m]`)
})

test('nothing hears the answers of a process that is no job', async () => {
  const hooks: Record<string, any> = {}
  register(((name: string, a: any, b: any) => (hooks[name] = b ?? a)) as any)
  const $ = { env: { get: async () => undefined } }
  await hooks['session.start']($, {}, async () => ({}))
  expect(hooks['turn.step']).toBeUndefined()
})

test('so does one picked while the hook was off', async ($, on) => {
  const says = { ...KEPT, failed: { at: 950 } }
  const world = { flags: ['--model', 'sonnet'], says, model: 'sonnet-1' }
  const { sent } = session(on, NOFLAG, world)
  await step($, { model: 'sonnet-1' })
  expect(sent).toEqual(['sonnet-1 high'])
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
    // What the fleet set before it knew of the pick doesn't.
    const later = (at: number) =>
      JSON.stringify({ model: set('haiku', 'opus', at), effort: set('max', 'high', at) })
    files[TUNE] = later(1000 + HOLD)
    await step($)
    if (!runs.startsWith('sonnet')) expect(sent.at(-1)).toStartWith('opus-own')
    if (!runs.endsWith('low')) expect(sent.at(-1)).toEndWith('high')
    // What it sets ten minutes later holds again.
    files[TUNE] = later(1001 + HOLD)
    await step($)
    expect(sent.at(-1)).toBe('haiku max')
  })
}

// A switch that nothing was printed for.
for (const [source, runs] of [
  ['command', 'opus-own low'],
  ['picker', 'opus-own low'],
  ['sdk', 'opus-own low'],
  ['auto', 'sonnet low'],
  ['resume', 'sonnet low'],
] as const) {
  test(`a switch of the model by ${source}`, async ($, on) => {
    const { sent } = session(on, BOTH)
    await ($ as any).classic.PostModelSwitch({ source, from_model: 'x', to_model: OWN })
    await step($)
    expect(sent).toEqual([runs])
  })
}

test('a pick wins also when this clock is behind the one that set', async ($, on) => {
  const { sent } = session(on, { model: set('sonnet', 'opus', 5000) })
  await prints($, 'Set model to `Opus`')
  await step($)
  expect(sent).toEqual(['opus-own high'])
})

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
  await start($)
  expect(says()).toEqual({ pid: 4242, picked })
  started.add($)
  await step($)
  expect(sent).toEqual(['opus-own low'])
})
