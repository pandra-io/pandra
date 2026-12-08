// Serves the built documentation site. Static files come from the assets
// binding; this Worker adds what static hosting cannot: Markdown for clients
// that ask for it with `Accept: text/markdown`, a Markdown 404 for them, and
// the `Vary` and `Link` headers that tell caches and agents about both.

const MARKDOWN = 'text/markdown; charset=utf-8'

export default {
  async fetch(request, env) {
    const url = new URL(request.url)
    const wantsMarkdown = /\btext\/markdown\b/i.test(request.headers.get('Accept') ?? '')
    const hasExtension = /\.[a-z0-9]+$/i.test(url.pathname)

    if (wantsMarkdown && !hasExtension) {
      const res = await env.ASSETS.fetch(new URL(markdownPath(url.pathname), url))
      if (res.ok) return withHeaders(res, url, { 'Content-Type': MARKDOWN })
      return notFoundMarkdown(url)
    }

    const res = await env.ASSETS.fetch(request)
    const type = res.headers.get('Content-Type') ?? ''
    if (type.startsWith('text/html')) return withHeaders(res, url)
    if (url.pathname.endsWith('.md')) return withHeaders(res, url, { 'Content-Type': MARKDOWN })
    return res
  },
}

// The Markdown copy of a page sits next to its HTML: /running-agents is
// /running-agents.md, and a directory's index /harnesses/ is /harnesses.md.
// The home page has no copy; agents get the index of the docs instead.
function markdownPath(pathname) {
  const path = pathname.replace(/\/+$/, '')
  return path === '' ? '/llms.txt' : `${path}.md`
}

function withHeaders(res, url, extra = {}) {
  const headers = new Headers(res.headers)
  headers.append('Vary', 'Accept')
  const links = ['</sitemap.xml>; rel="sitemap"', '</llms.txt>; rel="describedby"; type="text/plain"']
  if (!/\.[a-z0-9]+$/i.test(url.pathname) && url.pathname !== '/') {
    links.unshift(`<${markdownPath(url.pathname)}>; rel="alternate"; type="text/markdown"`)
  }
  headers.set('Link', links.join(', '))
  for (const [k, v] of Object.entries(extra)) headers.set(k, v)
  return new Response(res.body, { status: res.status, statusText: res.statusText, headers })
}

function notFoundMarkdown(url) {
  const body = `# Page not found

There is no page at \`${url.pathname}\`.

- [Documentation index](/llms.txt)
- [Overview](/overview.md)
- [Sitemap](/sitemap.xml)
`
  return new Response(body, {
    status: 404,
    headers: {
      'Content-Type': MARKDOWN,
      Vary: 'Accept',
      Link: '</sitemap.xml>; rel="sitemap"',
    },
  })
}
