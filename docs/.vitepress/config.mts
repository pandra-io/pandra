import { defineConfig, type DefaultTheme, type HeadConfig } from 'vitepress'
import GithubSlugger from 'github-slugger'
import llmstxt from 'vitepress-plugin-llms'
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { posix } from 'node:path'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { harnesses } from './harnesses'

// Files the site does not publish: plans and deferred work, the design
// documents, and the specifications, which also describe what is not built
// yet. They are internal development documents, and published pages must not
// link them.
const unpublished = ['development/**', 'design/**', 'spec/**']
// Asset usage notes are copied as static files, not rendered as site pages.
const excludedPages = [...unpublished, 'public/**']

// The diagrams that theme/index.ts registers for guide pages.
const pageDiagrams = ['OverviewDiagram', 'LockBuildDiagram', 'ShareDiagram', 'RunDiagram', 'GuildMembersDiagram', 'QuestDiagram', 'TargetDiagram', 'CredentialDiagram', 'SecretPathsDiagram', 'HarnessDiagram', 'ContainerDiagram', 'SessionDiagram', 'VmDiagram']

// The source repository. Pages outside the site, such as source files,
// link here instead of breaking.
const repo = 'https://github.com/pandra-io/pandra'
// GitHub Pages and Cloudflare serve the site at a subpath or a domain root.
const base = process.env.DOCS_BASE ?? '/'
// Where the site is served, for absolute URLs (canonical links, the sitemap).
const siteUrl = process.env.DOCS_SITE_URL ?? 'https://pandra.io'

// A Phosphor icon as inline SVG, so it takes the text color. The theme's
// components import the same files with ?raw; this file runs in Node.
const require = createRequire(import.meta.url)
function icon(name: string, className: string, size?: number): string {
  const svg = readFileSync(require.resolve(`@phosphor-icons/core/regular/${name}.svg`), 'utf8').trim()
  const dims = size ? ` width="${size}" height="${size}"` : ''
  return svg.replace('<svg ', `<svg aria-hidden="true" class="${className}"${dims} `)
}

// The guide's group headings carry the icons the home page uses for the same parts.
const group = (name: string, text: string) => icon(name, 'side-icon') + text

// An experimental page's item carries a flask after its name. The last word
// and the flask never wrap apart, so the flask stays on the name's line.
const FLASK = `<span class="experimental-icon" role="img" aria-label="Experimental" title="Experimental">${icon('flask', 'flask', 14)}</span>`
function experimental(text: string): string {
  const last = text.lastIndexOf(' ') + 1
  return `${text.slice(0, last)}<span class="experimental-item">${text.slice(last)}${FLASK}</span>`
}

// The page a Markdown copy at `served` (a path in the output) was made from.
function sourceOf(served: string, srcDir: string): string {
  if (served === 'overview.md') return 'README.md'
  const readme = served.replace(/\.md$/, '/README.md')
  return !existsSync(`${srcDir}/${served}`) && existsSync(`${srcDir}/${readme}`) ? readme : served
}

// Rewrites the relative links of a Markdown copy at `served` to the paths the
// site serves their targets at, outside code blocks.
function servedLinks(text: string, served: string, srcDir: string): string {
  const dir = posix.dirname(sourceOf(served, srcDir))
  let fence = false
  return text.split('\n').map((line) => {
    if (/^\s*(```|~~~)/.test(line)) fence = !fence
    if (fence) return line
    return line.replace(/(\]\()([^)\s#]+)(#[^)\s]*)?(?=[)\s])/g, (m, open, path, hash = '') => {
      if (/^[a-z][a-z0-9+.-]*:|^\//i.test(path)) return m
      const target = posix.normalize(posix.join(dir, path))
      if (target.startsWith('../')) return open + `${repo}/blob/main/${posix.normalize(posix.join('docs', target))}` + hash
      const page = target === 'README.md' ? 'overview.md' : target.replace(/\/README\.md$/, '.md')
      return open + base + page + hash
    })
  }).join('\n')
}

// llms.txt titles its sections with the sidebar's text, which must not carry the icons.
const withoutIcons = (items: DefaultTheme.SidebarItem[]): DefaultTheme.SidebarItem[] =>
  items.map((i) => ({
    ...i,
    text: i.text?.replace(/<svg[\s\S]*?<\/svg>/g, '').replace(/<\/?span[^>]*>/g, ''),
    items: i.items && withoutIcons(i.items),
  }))

// Every group but Get started starts collapsed; VitePress opens the group of
// the current page. The group of an experimental feature carries the flask on
// its heading too, so a collapsed group shows it.
const section = (text: string, iconName: string, pages: [string, string][], isExperimental = false): DefaultTheme.SidebarItem => ({
  text: group(iconName, isExperimental ? experimental(text) : text),
  collapsed: true,
  items: pages.map(([t, link]) => ({ text: isExperimental ? experimental(t) : t, link })),
})

// Twelve groups, one level deep. A section's overview is listed under the task
// it covers, and files keep their directories, so links outside the sidebar
// stay valid.
const guide: DefaultTheme.SidebarItem[] = [
  { text: group('rocket-launch', 'Get started'), items: [
    { text: 'Overview', link: '/overview' },
    { text: 'Installation', link: '/installation' },
    { text: 'Quickstart', link: '/quickstart' },
    { text: 'Pandra at a glance', link: '/glance' },
  ] },
  section('Build', 'package', [
    ['Build an agent', '/build/'],
    ['Agent components', '/build/components'],
    ['Hooks', '/build/hooks'],
    ['Building on another agent', '/build/base'],
    ['Locking and building', '/build/packages'],
  ]),
  section('Share', 'share-network', [
    ['Share an agent', '/share/'],
    ['Git, registries, and files', '/share/publishing'],
    ['Pulling agents', '/share/pulling'],
  ]),
  section('Run', 'play', [
    ['Run an agent', '/run/'],
    ['Starting a run', '/run/starting'],
    ['Trusting agents', '/run/trust'],
    ['Workspaces and sessions', '/run/workspaces'],
    ['Running in the background', '/run/background'],
    [experimental('Running in a microVM'), '/run/vm'],
  ]),
  section('Configure', 'sliders-horizontal', [
    ['Overview', '/configure/'],
    ['Targets and harnesses', '/configure/targets'],
    ['Agent settings', '/configure/agent-settings'],
    ['Instructions and skills', '/configure/instructions-and-skills'],
    ['Setting up an agent', '/configure/setup'],
    ['The console', '/configure/console'],
  ]),
  section('Secrets', 'key', [
    ['Overview', '/secrets/'],
    ['Secret stores', '/secrets/stores'],
    ['Giving secrets to agents', '/secrets/using'],
  ]),
  section('MCP servers', 'plug', [
    ['Overview', '/mcp-servers/'],
    ['Allowing servers', '/mcp-servers/allowing'],
    ['Methods and replacements', '/mcp-servers/methods'],
  ]),
  section('Harnesses', 'cpu', [
    ['Overview', '/harnesses/'],
    ['Choosing a harness', '/harnesses/choosing'],
    ['Permissions', '/harnesses/permissions'],
    ...harnesses.map((h): [string, string] => [h.experimental ? experimental(h.name) : h.name, `/harnesses/${h.id}`]),
  ]),
  section('Guilds', 'users-three', [
    ["Your repository's agents", '/guilds/'],
    ['Declaring members', '/guilds/members'],
    ['Pinning and approving', '/guilds/pinning'],
    ['Running members', '/guilds/running'],
    ['Preparing for offline runs', '/guilds/offline'],
  ], true),
  section('Quests', 'flag-checkered', [
    ['Agent workflows', '/quests/'],
    ['Writing steps', '/quests/steps'],
    ['Checks', '/quests/checks'],
    ['Scripts', '/quests/scripts'],
    ['Running quests', '/quests/running'],
    ['Stopping and resuming', '/quests/resuming'],
  ], true),
  section('Automate', 'gear-six', [
    ['Automate Pandra', '/automate/'],
    ['Output and errors', '/automate/output'],
    ['Use by AI agents', '/automate/ai-agents'],
  ]),
  section('Integrate', 'puzzle-piece', [
    ['Integrate with other tools', '/integrations/'],
    ['Running in CI', '/integrations/ci'],
    ['Container images', '/integrations/containers'],
    ['In an editor', '/integrations/editor'],
    ['From an MCP client', '/integrations/mcp'],
  ]),
]

// The Docs pages sit at the root of docs/, so each one names the Docs sidebar.
const docsPaths = guide.flatMap((g) => g.items!.map((i) => i.link!))
const docsSidebar = Object.fromEntries(docsPaths.map((l) => [l, guide]))
const docsActive = '^(' + docsPaths.join('|') + ')'

// An Examples group carries the icon of the Docs group that covers the same
// part, where one does; the others have icons of their own. Unlike the Docs
// groups, the Examples groups are never collapsed.
const examples: DefaultTheme.SidebarItem[] = [
  { text: group('book-open-text', 'Examples'), items: [{ text: 'Overview', link: '/examples/' }] },
  // Recipes first: they are the short tasks a reader looks for after the quickstart.
  { text: group('package', 'Recipes: build'), items: [
    { text: 'From a Claude Code setup', link: '/examples/claude-code-setup-to-agent' },
    { text: 'Add and update a skill', link: '/examples/update-a-skill' },
    { text: 'Skills from a plugin', link: '/examples/skills-from-a-plugin' },
    { text: 'Build on another agent', link: '/examples/override-a-base-agent' },
  ] },
  { text: group('play', 'Recipes: run'), items: [
    { text: 'Give a server a token', link: '/examples/mcp-server-token' },
    { text: 'Run from a script', link: '/examples/run-from-a-script' },
    { text: 'Continue a conversation', link: '/examples/continue-a-conversation' },
    { text: experimental('Your own image in a VM'), link: '/examples/vm-image' },
  ] },
  { text: group('cpu', 'Recipes: harness'), items: [
    { text: 'Give an API key', link: '/examples/harness-api-key' },
    { text: 'Pin the version', link: '/examples/pin-a-harness' },
  ] },
  { text: group('share-network', 'Recipes: share and maintain'), items: [
    { text: 'Share on GitHub', link: '/examples/share-on-github' },
    { text: 'Publish to ghcr.io', link: '/examples/publish-to-ghcr' },
    { text: 'Get a new version', link: '/examples/update-an-agent' },
    { text: 'Remove what you do not use', link: '/examples/remove-unused' },
  ] },
  { text: group('users-three', 'Teams and sharing'), items: [
    { text: 'Share one agent with your team', link: '/examples/share-a-team-agent' },
    { text: experimental("Pin a repository's agents"), link: '/examples/pin-repository-agents' },
  ] },
  { text: group('flask', 'Trying agents'), items: [
    { text: 'Try a published agent', link: '/examples/try-an-agent-from-github' },
    { text: 'Switch harnesses', link: '/examples/one-agent-on-two-harnesses' },
  ] },
  { text: group('cloud-arrow-up', 'CI and production'), items: [
    { text: 'Your agent in a container', link: '/examples/your-agent-in-a-container' },
    { text: 'Published agent in a container', link: '/examples/agent-in-a-container' },
    { text: 'Review pull requests in CI', link: '/examples/review-pull-requests-in-ci' },
  ] },
]


const reference: DefaultTheme.SidebarItem[] = [
  { text: 'Reference', items: [
    { text: 'Overview', link: '/reference/' },
    { text: 'Command line', link: '/reference/cli' },
    { text: 'pandra.toml', link: '/reference/pandra-toml' },
    { text: 'pandra.lock', link: '/reference/lockfile' },
    { text: experimental('pandra-guild.toml'), link: '/reference/pandra-guild-toml' },
    { text: experimental('quest.toml'), link: '/reference/quest-toml' },
    { text: experimental('pandra-guild.lock'), link: '/reference/guild-lockfile' },
    { text: 'config.toml', link: '/reference/config-toml' },
    { text: 'Agent package', link: '/reference/agent-package' },
    { text: 'Network and Git access', link: '/reference/network' },
    { text: experimental('MicroVM backend'), link: '/reference/vm' },
    { text: 'Exit codes and errors', link: '/reference/errors' },
  ] },
  { text: 'Help', items: [
    { text: 'Troubleshooting', link: '/reference/troubleshooting' },
    { text: 'Glossary', link: '/glossary' },
    { text: 'Security', link: '/reference/security' },
    { text: 'Experimental features', link: '/reference/experimental' },
  ] },
  // Pages about Pandra rather than about using it.
  { text: 'About', items: [
    { text: 'Why Pandra', link: '/manifesto' },
    { text: 'Design principles', link: '/design-principles' },
  ] },
]

const slugger = new GithubSlugger()

const TERMINAL_ICON = icon('terminal-window', 'code-title-icon', 14)
const FILE_ICON = icon('file-text', 'code-title-icon', 14)
const LOCK_ICON = icon('lock-simple', 'security-icon', 14)

function isUnpublished(docsPath: string): boolean {
  const rel = docsPath.replace(/^\/docs\//, '')
  return unpublished.some((p) => (p.endsWith('/**') ? rel.startsWith(p.slice(0, -2)) : rel === p))
}

function plainText(md: string): string {
  return md
    .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/[`*_]/g, '')
    .replace(/\s+/g, ' ')
    .trim()
}

function addedLines(meta: string | undefined): Set<number> {
  const m = /\badd=([\d,-]+)/.exec(meta ?? '')
  const out = new Set<number>()
  for (const part of m ? m[1].split(',') : []) {
    const [a, b = a] = part.split('-').map(Number)
    for (let i = a; i <= b; i++) out.add(i)
  }
  return out
}

export default defineConfig({
  title: 'Pandra',
  description: "One tool for an AI agent's whole life. Define it in one file and run it on Claude Code, Codex, and more, in a context of its own. Share it through Git, or ship it to CI and containers.",
  lang: 'en-US',
  base,
  cleanUrls: true,
  // A static build without client routing, for previews that cannot serve a single-page app.
  mpa: process.env.DOCS_MPA === '1',
  outDir: process.env.DOCS_MPA === '1' ? '.vitepress/dist-static' : '.vitepress/dist',
  lastUpdated: true,
  srcExclude: excludedPages,
  rewrites: {
    'README.md': 'overview.md',
    ':dir/README.md': ':dir/index.md',
  },
  head: [
    ['meta', { name: 'text-scale', content: 'scale' }],
    ['meta', { name: 'theme-color', content: '#f4f3ef', media: '(prefers-color-scheme: light)' }],
    ['meta', { name: 'theme-color', content: '#1a1917', media: '(prefers-color-scheme: dark)' }],
    ['link', { rel: 'icon', type: 'image/x-icon', sizes: '32x32', href: `${base}favicon.ico` }],
    ['link', { rel: 'icon', type: 'image/png', sizes: '32x32', href: `${base}favicon.png` }],
    ['link', { rel: 'icon', type: 'image/svg+xml', href: `${base}favicon.svg` }],
    ['link', { rel: 'apple-touch-icon', sizes: '180x180', href: `${base}apple-touch-icon.png` }],
  ],
  // Each page also has a Markdown copy at the same path with .md, for agents.
  sitemap: { hostname: siteUrl },
  // Each page's description is its first paragraph, for search results,
  // link previews, and llms.txt.
  transformPageData(pageData) {
    if (pageData.frontmatter.description || pageData.frontmatter.layout === 'home') return
    const text = readFileSync(new URL(`../${pageData.filePath}`, import.meta.url), 'utf8')
    const para = text.split(/\n\n+/).find((b) => /^[A-Za-z`*\[]/.test(b.trim()) && !b.startsWith('#') && !/^Status:/.test(b))
    if (para) pageData.description = plainText(para).slice(0, 300)
  },
  transformHead({ pageData, page, title, description }) {
    const path = '/' + page.replace(/(^|\/)index\.md$/, '$1').replace(/\.md$/, '')
    const url = new URL(path, siteUrl).href
    const head: HeadConfig[] = [
      ['link', { rel: 'canonical', href: url }],
      ['meta', { property: 'og:type', content: page === 'index.md' ? 'website' : 'article' }],
      ['meta', { property: 'og:site_name', content: 'Pandra' }],
      ['meta', { property: 'og:title', content: title }],
      ['meta', { property: 'og:description', content: description }],
      ['meta', { property: 'og:url', content: url }],
      ['meta', { property: 'og:image', content: new URL('/og.png', siteUrl).href }],
      ['meta', { property: 'og:image:width', content: '1200' }],
      ['meta', { property: 'og:image:height', content: '630' }],
      ['meta', { property: 'og:image:alt', content: 'Pandra: Declarative, portable, and reproducible AI agents' }],
      ['meta', { name: 'twitter:card', content: 'summary_large_image' }],
    ]
    const ld =
      page === 'index.md'
        ? {
            '@context': 'https://schema.org',
            '@graph': [
              { '@type': 'WebSite', name: 'Pandra', url: siteUrl, description },
              {
                '@type': 'SoftwareApplication',
                name: 'Pandra',
                applicationCategory: 'DeveloperApplication',
                operatingSystem: 'macOS, Linux',
                description,
                license: 'https://www.apache.org/licenses/LICENSE-2.0',
                url: siteUrl,
                sameAs: [repo],
              },
            ],
          }
        : {
            '@context': 'https://schema.org',
            '@type': 'TechArticle',
            headline: pageData.title,
            description,
            url,
            inLanguage: 'en',
            ...(pageData.lastUpdated ? { dateModified: new Date(pageData.lastUpdated).toISOString() } : {}),
            isPartOf: { '@type': 'WebSite', name: 'Pandra', url: siteUrl },
          }
    head.push(['script', { type: 'application/ld+json' }, JSON.stringify(ld)])
    if (page !== 'index.md') {
      head.push(['link', { rel: 'alternate', type: 'text/markdown', href: `${base}${page.replace(/\/index\.md$/, '.md')}` }])
    }
    return head
  },
  // robots.txt names the sitemap, and its Content-Signal line states how the
  // content may be used (https://contentsignals.org): all of it, so that AI
  // agents learn to use Pandra.
  buildEnd({ outDir, srcDir }) {
    writeFileSync(
      `${outDir}/robots.txt`,
      `User-agent: *\nContent-Signal: search=yes, ai-input=yes, ai-train=yes\nAllow: /\n\nSitemap: ${new URL('/sitemap.xml', siteUrl).href}\n`,
    )
    // The Markdown copies keep their source's relative links, but a README's
    // copy is served elsewhere (build/README.md as /build.md), and the links
    // name README files the site serves under other paths. Each relative link
    // becomes the absolute path the site serves.
    for (const file of readdirSync(outDir, { recursive: true, encoding: 'utf8' })) {
      if (!file.endsWith('.md')) continue
      writeFileSync(`${outDir}/${file}`, servedLinks(readFileSync(`${outDir}/${file}`, 'utf8'), file, srcDir))
    }
    const full = `${outDir}/llms-full.txt`
    if (existsSync(full)) {
      writeFileSync(
        full,
        readFileSync(full, 'utf8').replace(/(^---\nurl: \/(\S+\.md)\n---\n)([\s\S]*?)(?=^---\nurl: |(?![\s\S]))/gm, (_, head, url, body) => head + servedLinks(body, url, srcDir)),
      )
    }
  },
  markdown: {
    theme: { light: 'vitesse-light', dark: 'vitesse-dark' },
    // The docs are read on GitHub too, so they hold no HTML; text like <name> is literal.
    html: false,
    // GitHub's heading IDs, so the anchors the files already use keep working.
    anchor: { slugify: (s: string) => { slugger.reset(); return slugger.slug(s) } },
    // ```toml add=8-12 marks lines 8 to 12 as added, like a diff. GitHub
    // ignores everything after the language, so the files still read there.
    codeTransformers: [
      {
        // Shell blocks show a "$" before each command, not before comments
        // or continuation lines; the prompt is not part of the copied text.
        name: 'pandra:shell-prompt',
        line(node, line) {
          if (!['sh', 'bash', 'shell'].includes(this.options.lang)) return
          const lines = this.source.split('\n')
          const text = lines[line - 1] ?? ''
          const prev = lines[line - 2] ?? ''
          if (text.trim() && !text.trimStart().startsWith('#') && !prev.trimEnd().endsWith('\\')) {
            this.addClassToHast(node, 'cmd')
          }
        },
      },
      {
        name: 'pandra:added-lines',
        pre(node) {
          if (addedLines(this.options.meta?.__raw).size) this.addClassToHast(node, 'has-diff')
        },
        line(node, line) {
          if (addedLines(this.options.meta?.__raw).has(line)) this.addClassToHast(node, ['diff', 'add'])
        },
      },
    ],
    config(md) {
      // A code block whose first line is a comment naming a file, such as
      // "# pandra.toml", shows that name as its title; shell blocks are titled
      // "terminal".
      const fence = md.renderer.rules.fence!
      md.renderer.rules.fence = (tokens, idx, options, env, self) => {
        const token = tokens[idx]
        const lang = token.info.trim().split(/\s+/)[0]
        // A ```mermaid block is drawn in the browser by theme/components/Mermaid.vue;
        // without JavaScript, or on GitHub's plain view, its source stays readable.
        if (lang === 'mermaid') return `<pre v-pre class="mermaid">${md.utils.escapeHtml(token.content)}</pre>\n`
        let title = ''
        const first = /^(?:#|\/\/) ?(\S+)\n/.exec(token.content)
        if (lang !== 'sh' && lang !== 'text' && first && /[./]|^Dockerfile$/.test(first[1]) && !/\s/.test(first[1])) {
          title = first[1]
          token.content = token.content.slice(first[0].length)
          // Keep added-line numbers pointing at the same lines.
          token.info = token.info.replace(/\badd=([\d,-]+)/, (_, r: string) =>
            'add=' + r.replace(/\d+/g, (n) => String(Number(n) - 1)),
          )
        } else if (lang === 'sh') {
          title = 'terminal'
        }
        const html = fence(tokens, idx, options, env, self)
        if (!title) return html
        return html.replace(
          /^(<div class="[^"]*language-[^"]*"[^>]*>)/,
          `$1<div class="code-title">${title === 'terminal' ? TERMINAL_ICON : FILE_ICON}${md.utils.escapeHtml(title)}</div>`,
        ).replace(/^<div class="/, '<div class="has-title ')
      }

      // "::: security" opens a note on where Pandra's protection ends, such as
      // that an agent runs as the user, and a line of ":::" closes it. The
      // theme draws it quieter than a tip; GitHub shows the two lines as text.
      md.block.ruler.before('fence', 'pandra_security', (state, startLine, endLine, silent) => {
        const text = (line: number) => state.src.slice(state.bMarks[line] + state.tShift[line], state.eMarks[line]).trim()
        const marker = (line: number, want: string) =>
          state.sCount[line] >= state.blkIndent && state.sCount[line] - state.blkIndent < 4 && text(line) === want
        if (!marker(startLine, '::: security')) return false
        let close = startLine + 1
        while (close < endLine && !marker(close, ':::')) close++
        if (close >= endLine) return false
        if (silent) return true
        const { parentType, lineMax } = state
        state.parentType = 'container' as typeof state.parentType
        state.lineMax = close
        state.push('security_open', 'div', 1).map = [startLine, close + 1]
        state.md.block.tokenize(state, startLine + 1, close)
        state.push('security_close', 'div', -1)
        state.parentType = parentType
        state.lineMax = lineMax
        state.line = close + 1
        return true
      }, { alt: ['paragraph', 'reference', 'blockquote', 'list'] })
      md.renderer.rules.security_open = () =>
        `<div class="security custom-block"><p class="custom-block-title">${LOCK_ICON}Security</p>\n`
      md.renderer.rules.security_close = () => '</div>\n'

      // VitePress renders a box's title apart from its page, so a link in the
      // title, such as an experimental page's note, would miss the page's path
      // and go to the repository; render it with the page's, as its other links.
      for (const kind of ['info', 'tip', 'warning', 'danger']) {
        const open = md.renderer.rules[`container_${kind}_open`]!
        md.renderer.rules[`container_${kind}_open`] = (tokens, idx, options, env, self) => {
          const title = tokens[idx].info.trim().slice(kind.length).trim()
          if (!title) return open(tokens, idx, options, env, self)
          return `<div class="${kind} custom-block"${self.renderAttrs(tokens[idx])}><p class="custom-block-title">${md.renderInline(title, env)}</p>\n`
        }
      }

      // A "<!-- diagram: NAME -->" line before a list draws the diagram NAME,
      // one of pageDiagrams, with the list under it as its caption: the
      // numbered list matches the diagram's badges, and screen readers read
      // the list instead of the drawing. GitHub and the Markdown copies for
      // agents keep the list alone.
      md.core.ruler.push('pandra_diagrams', (state) => {
        const rel = (state.env.relativePath as string | undefined) ?? ''
        const html = (content: string) => {
          const t = new state.Token('html_block', '', 0)
          t.content = content
          return t
        }
        const out: typeof state.tokens = []
        for (let i = 0; i < state.tokens.length; i++) {
          const t = state.tokens[i]
          const m = t.type === 'paragraph_open' ? /^<!-- diagram: (\w+) -->$/.exec(state.tokens[i + 1].content.trim()) : null
          if (!m) {
            out.push(t)
            continue
          }
          if (!pageDiagrams.includes(m[1])) {
            throw new Error(`${rel}: ${m[1]} is not a diagram that theme/index.ts registers for pages`)
          }
          // The comment's paragraph is three tokens; the list follows it.
          let end = i + 3
          if (!/^(bullet|ordered)_list_open$/.test(state.tokens[end]?.type ?? '')) {
            throw new Error(`${rel}: the ${m[1]} line needs a list after it that describes the diagram`)
          }
          const list: typeof state.tokens = []
          let depth = 0
          do {
            const t = state.tokens[end++]
            depth += t.nesting
            list.push(t)
          } while (depth > 0)
          out.push(html(`<figure class="fg-figure">\n<${m[1]} />\n<figcaption>\n`), ...list, html('</figcaption>\n</figure>\n'))
          i = end - 1
        }
        state.tokens = out
      })

      // An HTML comment, such as a generated file's note, is hidden as GitHub hides it.
      md.core.ruler.push('pandra_hide_comments', (state) => {
        const isComment = (t: { type: string; content: string }) =>
          (t.type === 'inline' || t.type === 'html_block') && /^<!--[\s\S]*-->$/.test(t.content.trim())
        state.tokens = state.tokens.filter((t, i, all) => {
          if (isComment(t)) return false
          if (t.type === 'paragraph_open' && all[i + 1] && isComment(all[i + 1])) return false
          if (t.type === 'paragraph_close' && all[i - 1] && isComment(all[i - 1])) return false
          return true
        })
      })

      // A paragraph that is only an image linked to an MP4, [![alt](poster.jpg)](video.mp4),
      // becomes a player with that poster; GitHub shows the poster, which opens the video.
      md.core.ruler.push('pandra_videos', (state) => {
        const esc = md.utils.escapeHtml
        for (let i = 0; i + 2 < state.tokens.length; i++) {
          const [open, inline, close] = state.tokens.slice(i, i + 3)
          const c = inline.children ?? []
          if (open.type !== 'paragraph_open' || inline.type !== 'inline' || close.type !== 'paragraph_close') continue
          if (c.length !== 3 || c[0].type !== 'link_open' || c[1].type !== 'image' || c[2].type !== 'link_close') continue
          const src = c[0].attrGet('href') ?? ''
          if (!/\.mp4(\?|$)/.test(src)) continue
          const t = new state.Token('html_block', '', 0)
          t.content = `<video class="doc-video" controls preload="metadata" playsinline poster="${esc(c[1].attrGet('src') ?? '')}" src="${esc(src)}" aria-label="${esc(c[1].content)}"></video>\n`
          state.tokens.splice(i, 3, t)
        }
      })

      // The page's meta line (last updated, Markdown copy) sits under its title.
      md.core.ruler.push('pandra_page_actions', (state) => {
        const i = state.tokens.findIndex((t) => t.type === 'heading_close' && t.tag === 'h1')
        if (i < 0) return
        const t = new state.Token('html_block', '', 0)
        t.content = '<PageActions />\n'
        state.tokens.splice(i + 1, 0, t)
      })

      // Consecutive "## 1. Title" sections become a list of steps with
      // numbered markers and a connecting line, as Bun's guides show them.
      // The Markdown stays plain numbered headings, so GitHub reads it as is.
      // In the quickstart, the "###" sections under each "##" become steps,
      // numbered from 1 again in each "##" section.
      md.core.ruler.push('pandra_steps', (state) => {
        // Only procedures get steps; numbered sections in the specifications
        // and design documents are an outline, not an order to follow.
        const rel = (state.env.relativePath as string | undefined) ?? ''
        const quickstart = rel === 'quickstart.md'
        if (!rel.startsWith('examples/') && !quickstart) return
        const out: typeof state.tokens = []
        let inSteps = false
        let inStep = false
        let n = 0
        const html = (content: string) => {
          const t = new state.Token('html_block', '', 0)
          t.content = content
          return t
        }
        const close = () => {
          if (inStep) out.push(html('</div>\n'))
          if (inSteps) out.push(html('</div>\n'))
          inStep = inSteps = false
        }
        for (let i = 0; i < state.tokens.length; i++) {
          const t = state.tokens[i]
          if (t.type === 'heading_open' && (t.tag === 'h1' || t.tag === 'h2' || (quickstart && t.tag === 'h3'))) {
            const inline = state.tokens[i + 1]
            if (quickstart && t.tag === 'h3') {
              if (inStep) out.push(html('</div>\n'))
              if (!inSteps) out.push(html('<div class="steps">\n'))
              out.push(html(`<div class="step" data-step="${++n}">\n`))
              inSteps = inStep = true
              out.push(t)
              continue
            }
            const m = t.tag === 'h2' && !quickstart ? /^(\d+)\.\s+/.exec(inline.content) : null
            if (m) {
              if (inStep) out.push(html('</div>\n'))
              if (!inSteps) out.push(html('<div class="steps">\n'))
              out.push(html(`<div class="step" data-step="${m[1]}">\n`))
              inSteps = inStep = true
              inline.content = inline.content.slice(m[0].length)
              const first = inline.children?.[0]
              if (first?.type === 'text') first.content = first.content.replace(/^\d+\.\s+/, '')
            } else {
              close()
              n = 0
            }
          }
          out.push(t)
        }
        close()
        state.tokens = out
      })

      // Vue would read {{ in prose as an interpolation.
      for (const rule of ['text', 'code_inline'] as const) {
        const orig = md.renderer.rules[rule] ?? ((t, i) => md.utils.escapeHtml(t[i].content))
        md.renderer.rules[rule] = (...args) => {
          const out = orig(...args)
          return out.includes('{{') || out.includes('}}') ? `<span v-pre>${out}</span>` : out
        }
      }
      // A table too wide for a narrow screen scrolls inside its own box, not the page.
      md.renderer.rules.table_open = (t, i, o, e, self) => `<div class="table-scroll">${self.renderToken(t, i, o)}`
      md.renderer.rules.table_close = (t, i, o, e, self) => `${self.renderToken(t, i, o)}</div>`
      // A table whose first column is headed "Platform" shows each operating
      // system's logo before its name, as the home page's install line does.
      // The Markdown stays plain text, so the table reads the same on GitHub.
      const osLogos: [RegExp, string][] = [
        [/^macOS\b/, 'apple-logo-fill'],
        [/^Linux\b/, 'linux-logo-fill'],
      ].map(([re, name]) => [re as RegExp, readFileSync(require.resolve(`@phosphor-icons/core/fill/${name}.svg`), 'utf8').trim().replace('<svg ', '<svg aria-hidden="true" ')])
      md.core.ruler.push('platform_logos', (state) => {
        let inPlatforms = false
        let column = 0
        for (let i = 0; i < state.tokens.length; i++) {
          const t = state.tokens[i]
          if (t.type === 'table_open') inPlatforms = state.tokens[i + 3]?.type === 'th_open' && state.tokens[i + 4]?.content === 'Platform'
          if (!inPlatforms) continue
          if (t.type === 'tr_open') column = 0
          if (t.type === 'td_open' && column++ === 0) {
            const inline = state.tokens[i + 1]
            const logo = osLogos.find(([re]) => re.test(inline?.content ?? ''))
            if (logo && inline.children) {
              const html = new state.Token('html_inline', '', 0)
              html.content = `<span class="pd-icon os-icon">${logo[1]}</span>`
              inline.children.unshift(html)
            }
          }
        }
      })
      // Links to files outside docs/ go to the repository. The internal
      // documents (`unpublished`) are not for users, so a published page that
      // links one fails the build.
      md.core.ruler.push('repo_links', (state) => {
        const rel = (state.env.relativePath as string | undefined) ?? ''
        for (const block of state.tokens) {
          for (const t of block.children ?? []) {
            if (t.type !== 'link_open') continue
            const href = t.attrGet('href')
            if (!href || /^[a-z]+:|^#|^\//.test(href)) continue
            const target = new URL(href, `file:///docs/${rel}`).pathname
            // A link to a directory (../reference) is its index page.
            const onDisk = fileURLToPath(new URL(`../..${target}`, import.meta.url))
            if (!href.endsWith('/') && statSync(onDisk, { throwIfNoEntry: false })?.isDirectory()) {
              t.attrSet('href', href.replace(/(#|$)/, '/$1'))
            }
            if (isUnpublished(target)) {
              throw new Error(`${rel} links ${href}, an internal document the site does not publish: link a user page or drop the link`)
            }
            if (!target.startsWith('/docs/')) {
              t.attrSet('href', `${repo}/blob/main${target}${new URL(href, 'file:///x').hash}`)
            } else if (target.endsWith('/README.md')) {
              // README.md files are served as their directory's index, and
              // docs/README.md as /overview (see rewrites).
              const hash = href.includes('#') ? href.slice(href.indexOf('#')) : ''
              const dir = target.slice('/docs/'.length, -'README.md'.length)
              t.attrSet('href', `${base}${dir === '' ? 'overview' : dir}${hash}`)
            }
          }
        }
      })
    },
  },
  vite: {
    // The hero's text holds markup for its line break, so llms.txt gets its own
    // copy, and the sidebar's group headings hold icons, so it gets them without.
    plugins: [
      llmstxt({
        ignoreFiles: excludedPages,
        injectLLMHint: false,
        description: 'Declarative, portable, and reproducible AI agents',
        // Many paths share one sidebar; llms.txt lists each sidebar once.
        sidebar: (sidebar) => {
          if (!sidebar) return sidebar
          if (Array.isArray(sidebar)) return withoutIcons(sidebar)
          const seen = new Set<unknown>()
          return Object.fromEntries(
            Object.entries(sidebar)
              .filter(([, v]) => !seen.has(v) && seen.add(v))
              .map(([k, v]) => [k, Array.isArray(v) ? withoutIcons(v) : { ...v, items: withoutIcons(v.items) }]),
          )
        },
      }),
    ],
  },
  themeConfig: {
    logo: { light: '/brand/pandra-logo-light.svg', dark: '/brand/pandra-logo-dark.svg', alt: 'Pandra' },
    siteTitle: false,
    nav: [
      { text: 'Docs', link: '/overview', activeMatch: docsActive },
      { text: 'Examples', link: '/examples/', activeMatch: '^/examples/' },
      { text: 'Reference', activeMatch: '^/(reference/|glossary|manifesto|design-principles)', items: [
        { items: [
          { text: 'Command line', link: '/reference/cli' },
          { text: 'pandra.toml', link: '/reference/pandra-toml' },
          { text: 'pandra.lock', link: '/reference/lockfile' },
    { text: experimental('pandra-guild.toml'), link: '/reference/pandra-guild-toml' },
    { text: experimental('quest.toml'), link: '/reference/quest-toml' },
    { text: experimental('pandra-guild.lock'), link: '/reference/guild-lockfile' },
          { text: 'config.toml', link: '/reference/config-toml' },
          { text: 'Agent package', link: '/reference/agent-package' },
          { text: 'Network and Git access', link: '/reference/network' },
          { text: experimental('MicroVM backend'), link: '/reference/vm' },
          { text: 'Exit codes and errors', link: '/reference/errors' },
        ] },
        { items: [
          { text: 'Troubleshooting', link: '/reference/troubleshooting' },
          { text: 'Glossary', link: '/glossary' },
          { text: 'Security', link: '/reference/security' },
          { text: 'Experimental features', link: '/reference/experimental' },
        ] },
        { items: [
          { text: 'Why Pandra', link: '/manifesto' },
          { text: 'Design principles', link: '/design-principles' },
        ] },
      ] },
    ],
    sidebar: {
      ...docsSidebar,
      '/examples/': examples,
      '/manifesto': reference,
      '/design-principles': reference,
      '/reference/': reference,
      '/glossary': reference,
    },
    outline: { level: [2, 3], label: 'On this page' },
    search: { provider: 'local' },
    socialLinks: [{ icon: 'github', link: repo }],
    footer: {
      message: 'Released under the Apache License 2.0',
      copyright: 'Coding agents can read these docs as Markdown, starting from <a href="/llms.txt">llms.txt</a>',
    },
  },
})
