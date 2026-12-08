// Writes docs/reference/pandra-toml.md, docs/reference/pandra-guild-toml.md,
// docs/reference/quest-toml.md, docs/reference/config-toml.md, and the code lists of
// docs/reference/errors.md from the JSON Schemas that Pandra embeds and checks files against, so
// the reference lists exactly the keys and codes Pandra accepts and prints. `pnpm docs:reference`
// writes them, and `pnpm docs:build` checks them; the files are committed so they also read on
// GitHub.
import { readFileSync, writeFileSync, mkdirSync, existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../../', import.meta.url))
const files = [
  {
    schema: 'crates/pandra-project/schemas/pandra-toml/v0.json',
    out: 'docs/reference/pandra-toml.md',
    title: 'pandra.toml',
    intro: 'The agent definition: the file at the root of an agent project. [Build an agent](../build/README.md) shows how to write one.',
  },
  {
    schema: 'crates/pandra-project/schemas/pandra-guild-toml/v0.json',
    out: 'docs/reference/pandra-guild-toml.md',
    title: 'pandra-guild.toml',
    note: 'Guilds are [experimental](experimental.md).',
    intro: "The guild file: the agents a repository works with and the files of the quests they carry out, usually at the repository's root. [Declaring members](../guilds/members.md) and [Agent workflows](../quests/README.md) show how to write one.",
  },
  {
    schema: 'crates/pandra-project/schemas/quest-toml/v0.json',
    out: 'docs/reference/quest-toml.md',
    title: 'quest.toml',
    note: 'Quests are [experimental](experimental.md).',
    intro: "The guild file names each quest's file with `path`. [Agent workflows](../quests/README.md) shows how to write one.",
  },
  {
    schema: 'crates/pandra-config/schemas/config-toml/v0.json',
    out: 'docs/reference/config-toml.md',
    title: 'config.toml',
    intro: 'Your configuration: targets, harness settings, secrets, MCP configurations, and per-agent settings. [Configuration](../configure/README.md) shows where it lives and how to change it.',
  },
]

// `note`, for the file of an experimental feature, is the one-line warning under the title.
function render({ schema: schemaPath, title, note, intro }) {
  const schema = JSON.parse(readFileSync(root + schemaPath, 'utf8'))
  const defs = schema.$defs ?? {}
  const deref = (s) => (s?.$ref ? { ...defs[s.$ref.split('/').pop()], ...without(s, '$ref') } : s ?? {})
  const sections = []
  const seen = new Set()

  // The properties of an object schema, merging the variants of oneOf/anyOf. A variant that only
  // narrows a key, such as with `propertyNames`, keeps the key's type and description.
  function props(s) {
    s = deref(s)
    const out = { ...(s.properties ?? {}) }
    for (const v of [...(s.oneOf ?? []), ...(s.anyOf ?? []), ...(s.allOf ?? [])]) {
      for (const [key, p] of Object.entries(props(v))) out[key] = out[key] ? { ...p, ...out[key] } : p
    }
    return out
  }
  function isTable(s) {
    s = deref(s)
    return Object.keys(props(s)).length > 0
  }
  function typeOf(s) {
    s = deref(s)
    if (s.enum) return s.enum.map((v) => `\`${JSON.stringify(v).replace(/^"|"$/g, '"')}\``).join(', ')
    if (s.const !== undefined) return `\`${JSON.stringify(s.const)}\``
    const variants = s.oneOf ?? s.anyOf
    if (variants && !isTable(s)) return [...new Set(variants.map(typeOf))].join(' or ')
    if (s.type === 'array') return `array of ${typeOf(s.items)}`
    if (s.type === 'object' && s.additionalProperties && !s.properties) return `table of ${typeOf(s.additionalProperties)}`
    if (isTable(s)) return 'table'
    // A JSON object is a TOML table.
    return Array.isArray(s.type) ? s.type.map((t) => (t === 'object' ? 'table' : t)).join(' or ') : s.type ?? 'any'
  }
  function cell(text) {
    return (text ?? '').replace(/\n+/g, ' ').replace(/\|/g, '\\|').trim()
  }
  function keyTable(path, s) {
    s = deref(s)
    const p = props(s)
    // Of the variants of oneOf that are tables or require keys (not a string), a key each requires is
    // required; the keys only some require are alternatives, named together below the table.
    const variants = (s.oneOf ?? []).filter((v) => isTable(v) || deref(v).required).map((v) => deref(v).required ?? [])
    const inEvery = variants.length ? variants.reduce((a, b) => a.filter((k) => b.includes(k))) : []
    const required = new Set([...(s.required ?? []), ...inEvery])
    const alternatives = variants
      .map((r) => r.filter((k) => !required.has(k)))
      .filter((r) => r.length)
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([first, ...rest]) => `\`${first}\`` + (rest.length ? ` with ${rest.map((k) => `\`${k}\``).join(' and ')}` : ''))
    const rows = Object.entries(p).sort(([a], [b]) => a.localeCompare(b))
    const lines = []
    if (path) {
      lines.push(`## \`${path}\``, '')
      if (s.description) lines.push(cell(s.description), '')
    }
    lines.push('| Key | Type | Description |', '| --- | --- | --- |')
    for (const [key, v] of rows) {
      const d = deref(v)
      const req = required.has(key) ? ' Required.' : ''
      lines.push(`| \`${key}\` | ${cell(typeOf(v))} | ${cell((v.description ?? d.description ?? '') + req)} |`)
    }
    if (alternatives.length > 1) {
      const list =
        alternatives.length === 2
          ? alternatives.join(' or ')
          : `${alternatives.slice(0, -1).join(', ')}, or ${alternatives.at(-1)}`
      lines.push('', `One of ${list} is required.`)
    }
    sections.push(lines.join('\n'))
    for (const [key, v] of rows) visit(path, key, v)
  }
  // A key whose value is a table, an array of tables, or a map of tables gets its own section.
  function visit(parent, key, v) {
    const d = deref(v)
    const quoted = /^[A-Za-z0-9_-]+$/.test(key) ? key : JSON.stringify(key)
    const base = parent ? `${parent.replace(/^\[+|\]+$/g, '')}.${quoted}` : quoted
    let path
    let target
    if (d.type === 'array' && isTable(d.items)) {
      path = `[[${base}]]`
      target = d.items
    } else if (d.type === 'object' && d.additionalProperties && typeof d.additionalProperties === 'object' && isTable(d.additionalProperties)) {
      path = `[${base}.<name>]`
      target = d.additionalProperties
    } else if (isTable(d)) {
      path = `[${base}]`
      target = d
    } else {
      return
    }
    if (seen.has(path) || path.split('.').length > 5) return
    seen.add(path)
    keyTable(path, { ...deref(target), description: v.description ?? deref(target).description })
  }

  keyTable('', schema)
  const header = `# ${title}\n\n${note ? `::: warning ${note}\n:::\n\n` : ''}<!-- Generated from ${schemaPath} by docs/.vitepress/schema-reference.mjs. Do not edit. -->\n\n${intro}\n\n${schema.description ? cell(schema.description) + '\n\n' : ''}`
  return header + '## Top-level keys\n\n' + sections.join('\n\n') + '\n'
}

function without(o, k) {
  const { [k]: _, ...rest } = o
  return rest
}

// The exit codes are written here; the error and issue codes come from the schema of the error
// document, so the list always matches the codes Pandra can print.
function renderErrors() {
  const schemaPath = 'crates/pandra-protocol/schemas/1.0/error.schema.json'
  const schema = JSON.parse(readFileSync(root + schemaPath, 'utf8'))
  const cell = (text) => (text ?? '').replace(/\n+/g, ' ').replace(/\|/g, '\\|').trim()
  const table = (def) =>
    '| Code | Meaning |\n| --- | --- |\n' +
    schema.$defs[def].oneOf.map((v) => `| \`${v.const}\` | ${cell(v.description)} |`).join('\n')
  return `# Exit codes and errors

<!-- The code lists are generated from ${schemaPath} by docs/.vitepress/schema-reference.mjs. Do not edit. -->

Every command exits with one of a few codes, and a failing command says what went wrong with a stable error code, the problems it found, and the commands that fix them. [Output and errors](../automate/output.md#errors) shows the error document that \`--json\` prints.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success. A dry run that would start, and a quest that waits for the user, also exit 0. |
| 1 | Pandra failed, with an error code from the list below. \`pandra lock --check\` and \`pandra guild lock --check\` also exit 1 when their lockfile is stale, or missing although it is required. |
| 2 | Usage error: the command line is not valid (\`usage_error\`). |
| 124 | \`pandra session wait\` and \`pandra quest wait\`: the timeout ended the wait while the run or the quest was still running. |
| 129, 143 | A command that SIGHUP or SIGTERM stopped, other than \`quest run\` and a \`run\`, \`resume\`, or \`guild run\` without \`--dry-run\`: 128 plus the signal's number. It prints nothing, also with \`--json\`. Those commands report the interruption in their output instead. |
| 130 | Interrupted, for example with Ctrl-C, and also when you answer no to a question the command needs to go on, or cancel it; the command goes no further, and what it already did is kept. |
| Other | When the harness reports a failed turn, \`run\` and \`resume\` exit with the harness's exit code, or 1 when that is 0, or 128 plus N when a signal N that Pandra did not send ended the harness. A TUI run exits with the harness's own exit code, or 128 plus N when a signal N ended the harness. \`pandra quest run\` exits with the status of a failed command step's script, with \`quest_command_failed\`. |

A dry run that would not start exits with the code the run would exit with.

## Error codes

The \`code\` of an error says what failed. Codes are stable: a code is never reused for another meaning.

${table('ErrorCode')}

## Issue codes

An error lists the problems it found as issues, each with its own code, such as the blockers of \`pandra agent list\` and the problems of a dry run.

${table('IssueCode')}
`
}

// With --check, nothing is written: the build fails when a committed page differs from what the
// schemas produce, so a hand edit to a generated page, or a schema change without its page, is
// caught instead of being overwritten on deploy. Run without --check to rewrite the pages.
const outputs = [
  ...files.map((f) => [f.out, render(f)]),
  ['docs/reference/errors.md', renderErrors()],
]
if (process.argv.includes('--check')) {
  const stale = outputs.filter(([out, text]) => !existsSync(root + out) || readFileSync(root + out, 'utf8') !== text)
  if (stale.length) {
    console.error('Generated reference pages are out of date; run `pnpm docs:reference` and commit them:')
    for (const [out] of stale) console.error(`  ${out}`)
    process.exit(1)
  }
  console.log('schema reference up to date')
} else {
  mkdirSync(root + 'docs/reference', { recursive: true })
  for (const [out, text] of outputs) writeFileSync(root + out, text)
  console.log('schema reference written')
}
