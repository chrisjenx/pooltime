import { atom, read, update } from 'claude-code'
import type { Register } from 'claude-code'

import type { Line, Press, Shown } from '../types'

const PANE = 'list'
const nothing: Shown = { lines: [], columns: 78, opened: [] }
const shown = atom({ plugin: 'crew', key: 'shown' } as const, nothing, { shape: 'shown-1' })

// Only an assistant's own session has ASKS_DIR; everywhere else this does nothing. The layout is made by `asks pane`.
export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    if (!(await $.env.get('ASKS_DIR'))) return next(e)
    const load = async () => {
      const { columns, opened } = await read($, shown)
      const ran = await $.process.run([`${$.plugin.root}/bin/asks`, 'pane', String(columns), ...opened])
      const lines: Line[] = ran.exitCode === 0 ? JSON.parse(ran.stdout) : [{ p: [{ t: `No list: ${ran.stderr.slice(0, 200)}`, c: 'error' }] }]
      await update($, shown, was => (JSON.stringify(was.lines) === JSON.stringify(lines) ? was : { ...was, lines }))
    }
    const careful = () =>
      load().catch(why => update($, shown, was => ({ ...was, lines: [{ p: [{ t: `The list can't be shown: ${String(why).slice(0, 160)}`, c: 'error' }] }] })))
    await careful()
    $.clock.every(2000, careful)
    await $.command.register({ name: 'pane', description: 'Show the list beside the chat' })
    void $.ui.open({ id: PANE, title: 'List' })
    return next(e)
  })

  on('command.run', { command: 'pane' }, async $ => {
    await $.ui.open({ id: PANE, title: 'List' })
    return { text: 'The list is open.' }
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Text, Button } = $.ui.resolve(e)
    const now = await read($, shown)
    const columns = Math.floor(e.props.bodyColumns)
    if (columns !== now.columns) void update($, shown, was => ({ ...was, columns }))

    const press = async (what: Press) => {
      if (what.open) {
        const id = what.open
        await update($, shown, was => ({
          ...was,
          opened: was.opened.includes(id) ? was.opened.filter(o => o !== id) : [...was.opened, id],
        }))
      } else if (what.fill) await $.prompt.fill({ text: what.fill })
      else if (what.answer ?? what.submit) await $.prompt.submit({ text: (what.answer ?? what.submit)!, asUser: true })
    }

    return (
      <Box flexDirection="column">
        {now.lines.map((line, n) => {
          const pieces = line.p.map(x => (
            <Text color={x.c} bold={!!x.b} dimColor={!!x.d} wrap="truncate-end">
              {x.t}
            </Text>
          ))
          const what = line.press
          if (!line.p.length) return <Text> </Text>
          if (!what) return <Box flexDirection="row">{pieces}</Box>
          return (
            <Button key={`${n}-${what.open ?? what.answer ?? what.fill ?? what.submit}`} plain onPress={() => press(what)}>
              {pieces}
            </Button>
          )
        })}
      </Box>
    )
  })
}
