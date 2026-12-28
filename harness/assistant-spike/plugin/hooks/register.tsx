import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register, RenderSurface } from 'claude-code'

import type { Line, Press, Shown } from '../types'

const PANE = 'list'
const nothing: Shown = { lines: [], columns: 78, rows: 0, opened: [] }
const shown = atom({ plugin: 'crew', key: 'shown' } as const, nothing, { shape: 'shown-2' })

let mine = false // whether this session has a list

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
    void $.ui.open({ id: PANE, title: 'List', focus: true }) // not waited for: a key that takes 50 ms goes on to the footer
    return {}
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
    const columns = Math.floor(e.props.bodyColumns)
    const rows = Math.floor(e.props.scroll.bodyRows)
    if (columns !== now.columns || rows !== now.rows) void update($, shown, was => ({ ...was, columns, rows })).then(() => load($))

    const presses = now.lines.flatMap(l => (l.press && !l.press.link ? [l.press] : []))
    const first = presses.find(x => x.answer ?? x.submit) ?? presses[0] // the ring starts on the first answer
    const press = async (what: Press, surface?: RenderSurface) => {
      if (what.copy) {
        const { isCopied } = await $.ui.copy({ text: what.copy, surface })
        $.ui.toast(isCopied ? "Copied. Nothing new to paste? Select the command's lines." : "Can't copy from here: select the command's lines.")
        if (isCopied && what.of) await $.process.run([`${$.plugin.root}/bin/asks`, 'copied', what.of])
        await load($)
      } else if (what.open) {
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
        if (what.answer) await answered($, what.answer)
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
                <Button key={what.copy ?? what.answer ?? what.fill} plain hotkey={what.key} autoFocus={what === first ? true : undefined} onPress={at => press(what, at.surface)}>
                  {pieces}
                </Button>
              </Box>
            )
          return (
            <Button key={what.open ?? what.copy ?? what.answer ?? what.fill ?? what.submit} plain autoFocus={what === first ? true : undefined} onPress={at => press(what, at.surface)}>
              {pieces}
            </Button>
          )
        })}
      </Box>
    )
  })
}
