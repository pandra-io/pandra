// Checks every internal link in the built site: each href that stays on the
// site must name a page or file that exists, and each #fragment an id on
// that page. Run after `vitepress build`; exits 1 and lists what is broken.
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const dist = fileURLToPath(new URL('./dist', import.meta.url))
const base = process.env.DOCS_BASE ?? '/'

function walk(dir) {
  return readdirSync(dir).flatMap((f) => {
    const p = path.join(dir, f)
    return statSync(p).isDirectory() ? walk(p) : [p]
  })
}

const pages = walk(dist).filter((f) => f.endsWith('.html'))
const ids = new Map()
const idsOf = (file) => {
  if (!ids.has(file)) {
    const html = readFileSync(file, 'utf8')
    ids.set(file, new Set([...html.matchAll(/\sid="([^"]+)"/g)].map((m) => m[1])))
  }
  return ids.get(file)
}

// The file a site path serves, as the server resolves clean URLs.
function resolve(sitePath) {
  const rel = decodeURIComponent(sitePath.slice(base.length))
  const candidates = rel === '' || rel.endsWith('/')
    ? [`${rel}index.html`]
    : [rel, `${rel}.html`, `${rel}/index.html`]
  for (const c of candidates) {
    const f = path.join(dist, c)
    if (existsSync(f) && statSync(f).isFile()) return f
  }
  return null
}

const broken = []
for (const page of pages) {
  const html = readFileSync(page, 'utf8')
  // The URL the page is served at, without .html and index.html.
  const pageUrl = base + path.relative(dist, page).replace(/(^|\/)index\.html$/, '$1').replace(/\.html$/, '')
  for (const [, href] of html.matchAll(/<a\s[^>]*href="([^"]+)"/g)) {
    if (/^[a-z][a-z0-9+.-]*:/i.test(href) || href.startsWith('//')) continue
    const url = new URL(href.replace(/&amp;/g, '&'), `https://site.invalid${pageUrl}`)
    if (url.pathname.startsWith('/assets/')) continue
    const target = resolve(url.pathname)
    const where = path.relative(dist, page)
    if (!target) {
      broken.push(`${where}: ${href} (no page)`)
      continue
    }
    const frag = decodeURIComponent(url.hash.slice(1))
    if (frag && target.endsWith('.html') && !idsOf(target).has(frag)) {
      broken.push(`${where}: ${href} (no #${frag} on ${path.relative(dist, target)})`)
    }
  }
}

// The Worker links to the site's pages too: its Markdown 404 and its Link headers.
const worker = readFileSync(fileURLToPath(new URL('./worker.js', import.meta.url)), 'utf8')
for (const [, md, header] of worker.matchAll(/\]\((\/[^)]*)\)|<(\/[^>]*)>/g)) {
  const href = md ?? header
  if (!resolve(base + href.slice(1))) broken.push(`worker.js: ${href} (no page)`)
}

// Development phases are the team's own plan; the published docs never name them.
for (const page of pages) {
  const text = readFileSync(page, 'utf8').replace(/<script[\s\S]*?<\/script>/g, '').replace(/<[^>]+>/g, ' ')
  const m = text.match(/\bphases? \d/i)
  if (m) broken.push(`${path.relative(dist, page)}: mentions a development phase ("${m[0]}")`)
}

const unique = [...new Set(broken)]
if (unique.length) {
  console.error(`Problems: ${unique.length}`)
  for (const b of unique) console.error(`  ${b}`)
  process.exit(1)
}
console.log(`Links OK: ${pages.length} pages checked`)
