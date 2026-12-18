---
name: pandra-docs-writing
description: Use when writing, editing, reviewing, simplifying, or trimming Pandra documentation - the specification, the design documents, the user documentation (the guide, examples, and reference pages under docs/), README files, the records of the work, the skills in .agents/skills, or the agents' instructions in agents/ - and when a page repeats itself or another page, explains internals a user does not need, uses a term before explaining it, or reads as machine-written.
---

# Writing Pandra documentation

Every page has one reader and one job. Write what that reader needs, in the order they need it, once, in sentences a tired reader understands on the first read.

This skill is about how a fact is written down. What Pandra does is decided with the pandra-spec skill first.

## Mode

- **Apply**: you are writing, or you own the text. You write, check, and report.
- **Review**: the text is someone else's, or you were told you are read-only. A review edits nothing and reports numbered findings: what makes a page wrong or hard to use for its reader, by sections 1 to 4 and [The site](#the-site). Sections 5 and 6 are for writing; a review reports a sentence only when a reader can misread it.

The scope is the files you were given, or the Markdown files a range changed (`git diff --name-only BASE..HEAD -- docs '*.md'`). First check that each statement you write or review is true: behavior against the specification, and a claim about the repository (a path, a count, a command) against its source. In apply mode this covers every statement you change or reword; a statement moved word for word needs no new check. Settle a wrong statement before its wording. Then work through sections 1 to 6 in order.

## 1. Give each page its reader and its job

| Pages | Reader | Job | Holds | Links to, instead of restating |
|---|---|---|---|---|
| `docs/guides/` | a user with a goal | tutorial | one story, start to finish, each step with what the user sees | guide pages for each step's details |
| Docs pages: `docs/*.md` and every section directory whose pages no other row holds (`docs/run/`, `docs/build/`, ...) | a user looking to learn about a topic | explanation | the entire surface area of the product, usage and explanations. common cases first | reference for the full lists |
| `docs/reference/` | a user looking up technical information | reference | every command, field, and code, complete and dry | guide pages for how to use them |
| The specification | whoever builds or checks Pandra | reference | the exact behavior: inputs, outputs, errors, edge cases | design for why |
| The design documents | whoever changes the design | explanation | why, the precedent, the alternatives rejected | spec for the behavior |
| The records of the work | the owner and the agents | record | the development plan, the plans of each piece of work, research, and deferred work; never a development rule, style, or guideline, which goes to an agent's instructions or a skill | the spec and design |
| `.agents/skills/` and `agents/` | an agent, or a session working in the checkout | instructions | the rules and steps it follows | another skill by its name, under the Instructions rule below; a repository file by its path from the root, never a relative link out of the skill's directory |

The directory gives a page's default job; a page whose purpose is another keeps it, such as the glossary, which is reference. A section's `README.md` is an overview, which opens with what the section covers instead of a command; a part of it that teaches a task is a how-to.

The job decides what a page may contain ([Diataxis](https://diataxis.fr/)):

- **Tutorial**: say at the start what the reader will have at the end. Background is one clause and a link.
- **How-to**: assume a competent reader with a goal. Give the steps and the choices on the way ("If the server needs a token, ..."); link the background.
- **Reference**: describe in the structure of the thing described (a command's options, a file's fields), with no tutorial steps, advice, or hedging; a troubleshooting entry gives the fix for its symptom.
- **Explanation**: opinion belongs here and nowhere else.
- **Instructions** (a skill, or an agent's instructions): tell the agent what to do and when, in the imperative, with the reason in a clause where it changes how the agent acts. History and background the agent does not act on go, and a rule carries no note of the work or review that found it broken.
  - A skill says how to do a task, never which agent does it or what an agent may do: a role and its limits go in the agent's instructions under `agents/`.
  - A skill or an agent's instructions work the same however they are called, and their responsibilities are split so that each still works in another repository or workflow. They say nothing of the workflow that calls them or of who reads the answer, such as a quest's checks and scripts, the main session, or another member, and a skill gives general examples, not the details of how this repository uses it today. What a run needs from its caller goes in the caller's prompt, such as a quest's prompts in its quest file, which name the sections of the instructions they rely on.
  - A skill stands alone: a rule of one or two sentences that another skill also holds is written out where the agent acts on it, and a longer rule is named by its skill and section. Name another skill only when every agent in `agents/` that loads this skill, or follows these instructions, also loads it; `pandra agent inspect ./agents/<name>` lists an agent's skills and instructions. When an agent lacks the named skill, add the skill to its `pandra.toml`, or write the rule out.

A page that does two jobs is split, and the parts link each other, as an option table inside a guide page goes to the reference.

## 2. Put each fact in its one place

Before you write a fact, search for it (`grep -rn` over `docs/`, `.agents/skills/`, and `agents/`). Where it already has a home, link to that section; in a skill or an agent's instructions, the Instructions rule of section 1 decides between naming it and writing it out. Repeat at most the clause the reader needs to follow your sentence.

When a change adds an item to a set (a member, a step, a check, a way to do something) or an exception to a rule, search the same way, the specification included, for each sentence that lists the set, names its only members, or states the rule, and update each one in the same commit.

- A guide page and the spec may both describe one behavior; two guide pages, or two spec pages, do not hold the same details.
- Among spec pages, the page that specifies the thing holds the detail (the file's page for a file's fields, the CLI specification for a command's options) and the others link it. The spec's "(owner, date)" attributions stay.
- A one-sentence reminder of a safety constraint or a prerequisite, with a link to its home, may stand where the reader acts on it, and two pages may show the same output sample.
- When the fact's home does not exist yet (the reference lacks the field, say), leave the fact where it is and say so in the report.

## 3. Write for the user what the user needs

User documentation (examples, guide, reference) holds what changes what a user types, sees, decides, or must watch out for. Ask of each sentence: would a user do anything differently without it? If not, it belongs in the spec or design, or nowhere.

| Belongs in the spec or design | Write for the user instead |
|---|---|
| How Pandra stores, computes, or caches something; which file or process reads what | What the user runs and sees, and the files they edit |
| The order of internal steps | The order the user sees, when it matters to them (what is asked before anything changes) |
| Which code handles a case, and cases no user meets in normal use | The error a user can hit, and the command that fixes it |

When an internal behavior shows up in what the user sees, write what they see and when, not the mechanism behind it.

Security consequences are user facts: say what an agent can reach, what a user approves, and what is not protected, in a `::: security` block ([The site](#the-site)).

Show real output from the built binary, never output written from memory. A sample may shorten output or replace a value the user's own run differs in (a digest, a path) when the page says so. In apply mode, run the binary for a sample you add or change, and check any other sample as a review does. A review checks a changed sample against the code that renders it or the tests that pin it, or runs the binary; a sample whose lines match the format the renderer prints counts as checked, whatever its values. List a sample you could not check as Unconfirmed, never under Checked, nothing found.

## 4. Shape the page: start simple, then build up

1. **Open with the point.** A guide page opens with the common task working: the shortest command that does it and what the user sees. A spec or design section opens with its rule or its answer, then the details.
2. **Add one idea per section.** A user page assumes a reader who has installed Pandra, runs shell commands, and knows what an AI coding agent is, plus what earlier pages in the sidebar taught. A term the reader does not have yet is explained where it first appears, in a clause. On a user page, the clause links the page that explains what the user does with the term, such as `docs/run/starting.md#headless-tui-and-acp` for a headless run, and links the term's entry in `docs/glossary.md` only where no guide or reference page explains it.
3. **Put rare options, edge cases, and full lists last**, or in the reference with a link.

Choose each block's form for what it carries:

- A numbered list for steps the reader follows in order, one action per step, introduced by a sentence that says the goal.
- A code block for anything the reader runs or reads as output, inline code for a single name. Before a command, say what it does ("To install the harness:").
- What a command prints goes in a `text` block right after the command's `sh` block, introduced by a sentence that says what it shows. Show an output only when it tells the reader something the command does not, and leave out one that only confirms that the command did what it says, such as a login's or a stored secret's confirmation, or a model's answer that no later step uses. An output is long when it has about 15 lines or more, or lines much wider than the text column. Fold a long output into a `::: details` block when the reader need not read it line by line to follow the page, and fold no other output. The block's title says what the output is, such as "What `pandra add --plugin` prints", in place of the introducing sentence unless that sentence says more, and a folded output is whole. A long output in the open is shown as an excerpt: the lines the prose talks about, and one line holding `...` alone where lines are left out. A short exchange whose command and output read best together can be one `text` block, `$ ` before each command. In the user documentation, never use a `console` block.
- A callout only for a warning the reader must see before a step, placed before that step.

Headings say the point of their section, with no skipped levels and no links. A heading other pages link to changes only when its words mislead, and the same change fixes every link to it. Link text names where it goes (the page or section title); never "here" or "this page".

Across pages the order is the sidebar's: the overview, installation, and quickstart, then the sections (Build, Share, Run, Configure, Secrets, MCP servers, Harnesses, Guilds, Quests, Automate, Integrate: guilds and quests are advanced, so they follow what a reader needs to share, run, and configure one agent), then the reference.

In the spec, a rule with several cases becomes a list, one case per item.

## 5. Write plain sentences

- **Cut words that do no work** ("in order to", "note that", "please", "simply", "just"), and write "for example", "that is", and "such as" for "e.g.", "i.e.", and "etc.". Use the short everyday word ("use", not "utilize") and the verb, not a noun that hides it ("verifies", not "performs verification of").
- **Name things by their real name** (the command, flag, field, or file), and call one thing by one name everywhere. A term the glossary (`docs/glossary.md`) defines keeps its glossary name, such as "logical secret". The glossary is the normative terminology for the documentation, the source code, CLI output, and commit messages: another document can restate a definition but must not contradict it or use a term it does not define, and a term changes in the glossary first. The terms of features no command uses yet are in the design documents' README, since the glossary is published. Write "environment variable" in full, never "environment", which means an agent environment.
- **Talk to the reader** as "you", in the present tense, with the actor named: "Pandra asks", not "approval is requested". Use "must" for a requirement and "can" for a choice, not "should" or "may".
- **Put the condition before the instruction.**
- **One idea per sentence**, in plain order: subject, verb, object, each clause with its own verb.
- **Name planned work by what it builds.** The spec and design say "with the microVM backend", never a number or a stage of the development plan.
- **Leave no second reading.** Keep "the", "a", "that", and the verbs: no arrows, symbol-speak, or verbless fragments. Put "only" and "not" next to the word they limit. Break noun strings of more than two nouns. Every "it", "this", and "they" points at one noun. Write "a, b, or both", not "a/b" or "and/or". No idioms.
- **Be specific**: "a renamed field fails `pandra build`", not "catches schema issues early".

## 6. Remove what reads as machine-written

Rewrite each of these plainly:

- Words: "crucial", "robust", "seamless", "powerful", "comprehensive", "delve", "enhance", "foster", "pivotal", "showcase", "underscore", "landscape", "ecosystem", and "additionally" at the start of a sentence; "serves as", "boasts", or "features" where "is" or "has" is meant.
- "Not just X, but Y"; three items where the facts give two or four; a trailing "-ing" phrase that only comments ("..., ensuring a smooth setup").
- Abstract nouns as metaphors ("surface", "primitive", "north star") and code that acts like a person ("the lockfile remembers").
- In prose, dashes used as punctuation, colons that join two thoughts where a period would do, and semicolons that chain more than two clauses.
- Bold scattered over words for emphasis, and a closing line that sums up, reassures, or promises.

If a rule makes a sentence worse, write the sentence another way.

## The site

`docs/.vitepress/` builds the published pages of `docs/` with VitePress: `pnpm install` once, then `pnpm docs:dev` previews them while you write.

- Outside the user documentation, draw a quest's flow, such as in its README under `quests/`, in [Excalidraw](https://excalidraw.com), and any other diagram as a ```` ```mermaid ```` block, or in Excalidraw when mermaid's layout cannot show it clearly. Draw in Excalidraw on a white background. Save the scene as `NAME.excalidraw` beside its page and render it with `pnpm dlx @excalidraw/cli@0.3.0 render NAME.excalidraw --out NAME.excalidraw.svg`, which needs Chrome, Chromium, Edge, or Firefox (add `--browser-path PATH` when it finds none). To change it, edit the scene and render it again. Link the SVG as an image whose alt text says everything the diagram shows.
- Draw every diagram in the user documentation as a Vue component, `NAMEDiagram.vue` in `docs/.vitepress/theme/components`, that gives `Diagram.vue` two layouts of the pieces in `docs/.vitepress/theme/drawing.ts`: `wide`, 720 units across, and `narrow` for a phone, 340 units across, so no text is clipped or shrunk out of reading size. Draw one idea per figure, under the prose that introduces it, and never terminal output. Look at both layouts in the browser, in the light and the dark theme, before you commit.
  - Style A, the default, is a static flow: a box for each thing and an arrow for each action, labeled with its command in monospace. The accent color (`key`) marks only the one thing the figure is about.
  - Style B, for a figure whose point is an order in time, such as a run and its resume, is a sequence (`sequence` on `Diagram.vue`): a lane for each actor, time flowing down, and each arrow labeled with one command or a short result. Animate no other diagram.
  - Commands and names in a diagram are the real ones the page uses, and it shows no digests or IDs apart from a short session ID that a sequence needs. Open from what the reader already knows, such as the files a Claude Code user keeps today, and name the example, so a word such as "agent" means one thing they can see.
  - Give each arrow a numbered badge, and put the diagram on the page as a `<!-- diagram: NAMEDiagram -->` line followed by a numbered list with one item per badge. Register the component in `docs/.vitepress/theme/index.ts` and add its name to `pageDiagrams` in `docs/.vitepress/config.mts`.
- Write a note on where Pandra's protection ends, such as that a workspace or a limit is not a boundary, as a `::: security` block closed by a line of `:::`. Put it where the reader acts on it, never at the top of a page. A note never promises safety: an option such as `--workspace new` limits what the agent starts with and what it leaves behind, not what it can reach.
- Use a `text` block for a file tree, never for a flow.
- Four reference pages are generated and committed; never edit them by hand. `docs/reference/cli.md` comes from the command definitions: rewrite it with `PANDRA_UPDATE_REFERENCE=1 cargo test -p pandra-cli --bin pandra reference`, which `cargo xtask test` checks without the variable. `docs/reference/pandra-toml.md`, `docs/reference/config-toml.md`, and the code lists of `docs/reference/errors.md` come from the JSON Schemas: rewrite them with `pnpm docs:reference`; the exit codes and other text of `errors.md` live in `docs/.vitepress/schema-reference.mjs`.

## Check (apply mode)

For a change under `docs/`, run `pnpm install --frozen-lockfile` if the lockfile changed, then `pnpm docs:build`, which checks the generated pages and the links between published pages, and fails when a published page links an unpublished one: the specifications, design documents, and development pages are never published, so a user page links the reference or another user page instead, or nothing. Moving a fact means fixing every link to its old place: search for the old anchor. Edit outside the scope only for a move or a heading change you made, and report any other fix outside the scope instead. Then read each changed page once from the top as its reader.

## Report

Apply mode, one line per change, then the facts you checked (each changed or reworded statement with the spec or source line it agrees with), the samples (each with how you checked it, or unconfirmed), and the build:

```
docs/run/trust.md: the untrust paragraph now opens with the common case; the digest form moved to the reference (order)
Facts: trust.md:74 untrust after the file is gone - the trust specification, line 88
Samples: trust.md:20-31 pandra pull - matches crates/pandra-cli/src/render.rs:79-115; trust.md:60 untrust prompt - unconfirmed
pnpm docs:build: passed
```

Review mode, numbered findings (accuracy first, then by how much a reader gains), then what you checked:

```
1. internal - docs/run/trust.md:74 - "without reading the store or the file" describes how untrust works. Write the effect: it works after the package file is gone.

Checked, nothing found: docs/run/starting.md.
Unconfirmed: the `pandra agent list` sample at docs/build/packages.md:127-129 (not rendered by any test; binary not run).
```

Each finding gives its kind, the location, and the change. The kinds, in this order:

- **accuracy**: a statement the spec or the repository contradicts; the finding cites the line that contradicts it, and checks that no reading makes both true.
- **page job**, **one place**, **internal**, **order**, and **term**: a break of sections 1 to 4.
- **output**: output that the built binary does not print, apart from the shortening and replaced values the page names.
- **form**: broken Markdown, or a heading whose words mislead.
- **link**: a link that points nowhere, to a generated or numbered anchor (`#agent-settings-1`), or to a page other than the one its text names.
- **sentence**: a sentence a reader can misread (section 5).

A finding that fits two kinds takes the earlier one. When a finding's change belongs in a file outside the scope, the finding names that file. Report a repeated sentence once, with every line it appears on. Something you considered and would keep goes under Checked, nothing found, with the reason.
