// The pieces of a guide page's diagram, laid out by hand in the SVG's own
// units: boxes for things, groups for what holds them, arrows for what a
// command does, and lanes for a sequence. Diagram.vue draws a layout; each
// diagram gives one for the content column and one for a phone.

// A line of text in a box: plain, or a name in monospace.
export type Line = string | { mono: string }

export type Item =
  // A thing: a file, the agent, a package, a harness, a repository. `key`
  // marks the one thing the figure is about, in the accent color.
  | { k: 'box'; x: number; y: number; w: number; h: number; title?: Line; lines?: Line[]; key?: boolean; center?: boolean; step?: number }
  // What holds other things, named by a small label at its top. `key` marks
  // the one group the figure is about: a tinted area inside a dashed accent
  // outline, which reads as a boundary.
  | { k: 'group'; x: number; y: number; w: number; h: number; label: string; key?: boolean; step?: number }
  // An action: a path through `pts`, its head at the last point, with the
  // command or result it stands for at (lx, ly) and a numbered badge at (bx, by).
  | {
      k: 'arrow'
      pts: [number, number][]
      label?: Line | Line[]
      lx?: number
      ly?: number
      anchor?: 'start' | 'middle' | 'end'
      badge?: number
      bx?: number
      by?: number
      // A reply or a result, drawn dashed.
      back?: boolean
      // A branch that joins another arrow's line, drawn without a head.
      join?: boolean
      step?: number
    }
  // A lane of a sequence: its name at the top, on one line or more, and a
  // dashed line down.
  | { k: 'lane'; x: number; y1: number; y2: number; title: string | string[] }
  // A numbered badge on its own, beside the thing its list item describes.
  | { k: 'badge'; x: number; y: number; n: number; step?: number }
  // A free label.
  | { k: 'text'; x: number; y: number; text: Line; anchor?: 'start' | 'middle' | 'end'; muted?: boolean; step?: number }

export type Layout = { w: number; h: number; items: Item[] }

export const text = (l: Line) => (typeof l === 'string' ? l : l.mono)
export const isMono = (l: Line) => typeof l !== 'string'

// The path of an arrow, its corners rounded.
export function arrowPath(pts: [number, number][], r = 8): string {
  let d = `M${pts[0][0]},${pts[0][1]}`
  for (let i = 1; i < pts.length; i++) {
    const [x, y] = pts[i]
    if (i === pts.length - 1) {
      d += ` L${x},${y}`
      break
    }
    const [px, py] = pts[i - 1]
    const [nx, ny] = pts[i + 1]
    const a = Math.min(r, Math.hypot(x - px, y - py) / 2, Math.hypot(nx - x, ny - y) / 2)
    const toward = (fx: number, fy: number) => {
      const len = Math.hypot(fx - x, fy - y)
      return [x + ((fx - x) / len) * a, y + ((fy - y) / len) * a]
    }
    const [ax, ay] = toward(px, py)
    const [bx, by] = toward(nx, ny)
    d += ` L${ax},${ay} Q${x},${y} ${bx},${by}`
  }
  return d
}

// The head at an arrow's last point, along its last segment. The line stops
// at the head's base, so a dashed line ends cleanly.
export function arrowHead(pts: [number, number][], size = 7): { head: string; end: [number, number] } {
  const [x, y] = pts[pts.length - 1]
  const [px, py] = pts[pts.length - 2]
  const len = Math.hypot(x - px, y - py)
  const ux = (x - px) / len
  const uy = (y - py) / len
  const bx = x - ux * size
  const by = y - uy * size
  const w = size * 0.55
  return {
    head: `M${x},${y} L${bx - uy * w},${by + ux * w} L${bx + uy * w},${by - ux * w} Z`,
    end: [bx + ux, by + uy],
  }
}
