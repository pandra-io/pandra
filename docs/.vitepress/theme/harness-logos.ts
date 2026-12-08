// The harnesses' logos in their own colors, which mark the harness each run
// in the setup diagram uses. Claude Code's, Codex's, and Antigravity's come
// from @lobehub/icons-static-svg (MIT).
import claudeCode from '@lobehub/icons-static-svg/icons/claudecode-color.svg?raw'
import codexIcon from '@lobehub/icons-static-svg/icons/codex-color.svg?raw'
import antigravity from '@lobehub/icons-static-svg/icons/antigravity-color.svg?raw'

// The row names the harnesses once, so the files' own titles go.
const untitled = (svg: string) => svg.replace(/<title>[^<]*<\/title>/, '')

// The colored Codex file is the app icon, the mark on a white tile; the page
// shows the mark alone, as the single-color file does.
const codex = untitled(codexIcon).replace(/<path d="M19\.503 0H4\.496[^>]*fill="#fff"><\/path>/, '')

// Pi's logo as its repository draws it (badlogic/pi-mono, apps/p2/public/icons/favicon.svg, MIT).
const pi =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4" width="1em" height="1em" shape-rendering="crispEdges">' +
  '<rect width="3" height="1" fill="rgb(228 138 122)"/><rect x="2" y="1" width="1" height="1" fill="rgb(228 138 122)"/>' +
  '<rect y="1" width="1" height="3" fill="rgb(79 142 179)"/><rect x="1" y="2" width="1" height="1" fill="rgb(79 142 179)"/>' +
  '<rect x="3" y="2" width="1" height="2" fill="rgb(234 182 93)"/></svg>'

export const harnessLogos = [
  { name: 'Claude Code', svg: untitled(claudeCode) },
  { name: 'Codex', svg: codex },
  { name: 'Pi', svg: pi },
  { name: 'Antigravity', svg: untitled(antigravity) },
]
