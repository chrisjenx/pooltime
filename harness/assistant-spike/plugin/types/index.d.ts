export type Piece = { t: string; c?: string; b?: 1; d?: 1 }
export type Press = { open?: string; answer?: string; fill?: string; submit?: string; link?: string; key?: string }
export type Line = { p: Piece[]; press?: Press }
export type Shown = { lines: Line[]; columns: number; rows: number; opened: string[] }

declare module 'claude-code' {
  interface PluginState {
    crew: { shown: Shaped<Shown> }
  }
}
