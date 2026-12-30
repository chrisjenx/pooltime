export type Piece = { t: string; c?: string; b?: 1; d?: 1 }
export type Press = { open?: string; turn?: string; answer?: string; fill?: string; submit?: string; link?: string; copy?: string; of?: string; key?: string; here?: 1 }
export type Line = { p: Piece[]; press?: Press; top?: string } // top: the first row of this open question
export type Shown = { lines: Line[]; columns: number; rows: number; opened: string[]; marked: string }

declare module 'claude-code' {
  interface PluginState {
    crew: { shown: Shaped<Shown> }
  }
}
