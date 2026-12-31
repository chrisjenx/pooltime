export type Piece = { t: string; c?: string; b?: 1; d?: 1 }
// mouse: no stop for the arrows
export type Press = { open?: string; turn?: string; close?: string; mouse?: 1; answer?: string; fill?: string; submit?: string; link?: string; copy?: string; of?: string; key?: string; here?: 1 }
export type Line = { p: Piece[]; press?: Press; top?: string; shut?: string } // the first row of an open question: top, and what closes it
export type Shown = { lines: Line[]; columns: number; rows: number; opened: string[]; marked: string; sent?: string[] }

declare module 'claude-code' {
  interface PluginState {
    crew: { shown: Shaped<Shown> }
  }
}
