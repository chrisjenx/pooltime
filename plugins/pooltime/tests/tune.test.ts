// The fleet_tune hook (../hooks/tune.js), run by `claude plugin test plugins/pooltime`.
import { expect, mock, test } from 'claude-code/testing'

const FILE = '/job/pooltime-tune.json'
const STEP = { turnId: 't1', index: 0, model: 'opus-own', effort: 'high', messageCount: 3 } as const

// A session whose agent wrote `tune`: the requests it sends (`dead` never answers) and the file.
function session(on: any, tune: string | undefined, dead?: string) {
  const files: Record<string, string> = tune === undefined ? {} : { [FILE]: tune }
  const sent: string[] = []
  mock.env(on, { CLAUDE_JOB_DIR: '/job' })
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
    const isDead = e.model === dead
    if (!isDead) yield { kind: 'text', index: 0, text: 'hi' }
    const answer = isDead ? '' : 'hi'
    return { turnId, index, answer, toolUses: [], stopReason: isDead ? null : 'end_turn', usage: null }
  })
  return { files, sent }
}

async function step($: any, more = {}) {
  let text = ''
  for await (const chunk of $.turn.step({ ...STEP, ...more })) text += chunk.text ?? ''
  return text
}

test('main runs on the tuned model and effort, a subagent on its own', async ($, on) => {
  const { sent } = session(on, '{"model":"sonnet","effort":"low"}')
  expect(await step($)).toBe('hi')
  await step($, { agentId: 'a1' })
  expect(sent).toEqual(['sonnet low', 'opus-own high'])
})

test('no file, or one that cannot be read, changes nothing', async ($, on) => {
  const { files, sent } = session(on, undefined)
  await step($)
  files[FILE] = '{"mod'
  await step($)
  files[FILE] = '{"model":3}'
  await step($)
  expect(sent).toEqual(['opus-own high', 'opus-own high', 'opus-own high'])
})

test('a model that gives no answer hands the session back to its own', async ($, on) => {
  const { files, sent } = session(on, '{"model":"gone","effort":"low"}', 'gone')
  expect(await step($)).toBe('hi')
  expect(JSON.parse(files[FILE]!)).toEqual({ model: 'gone', effort: 'low', failed: 'gone' })
  await step($)
  expect(sent).toEqual(['gone low', 'opus-own low', 'opus-own low'])
})

test('what the owner picks in the session wins', async ($, on) => {
  const { files } = session(on, '')
  const said = async (text: string) => {
    files[FILE] = '{"model":"sonnet","effort":"low"}'
    const content = [{ type: 'text', text: `<local-command-stdout>${text}</local-command-stdout>` }]
    const row = { message: { type: 'user', role: 'user', content }, door: 'command' }
    await $.session.append({ ...row, origin: { kind: 'engine' }, uuid: 'u1' } as any)
    return JSON.parse(files[FILE]!)
  }
  expect(await said('Kept model as `Opus`')).toEqual({ model: 'sonnet', effort: 'low' })
  expect(await said('Set model to `Opus` for this session only')).toEqual({ effort: 'low' })
  expect(await said('Set model to `Opus` for this session only with `max` effort')).toEqual({})
  expect(await said('Set effort level to max (this session only)')).toEqual({ model: 'sonnet' })
})

test('a session says that it has the hook', async ($, on) => {
  const { files } = session(on, undefined)
  on('session.start', (_: unknown, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: '/r', surface: 'terminal', isInteractive: true } as any)
  expect(files['/job/pooltime-tune.ready']).toBe('1')
})
