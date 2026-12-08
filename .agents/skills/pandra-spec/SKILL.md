---
name: pandra-spec
description: Use when deciding how Pandra behaves - writing or changing the specification or the design documents, settling a feature's details, edge cases, errors, or security measures, brainstorming or grilling a Pandra feature, answering a plan's open questions - and whenever about to put a question to the owner about Pandra's behavior.
---

# Deciding Pandra's spec

Most open points of a spec have a natural answer: what the comparable tools, the harnesses, and the standards already do. Decide those yourself, with the evidence, and bring the owner only what precedent cannot decide. The policy behind this is the pandra-scope skill, security included.

When you question the owner in rounds, run steps 1 to 3 before every round: a round carries only the points step 3 gives the owner, and the decided ones go to the owner as step 5 says.

## 1. List the points

Walk the design tree, each decision and the ones that hang off it, and answer each point yourself first.

## 2. Find the precedent

For each point, read how the related tools do it, in their code and docs (the pandra-scope skill's comparable tools), the harnesses for anything a run touches, and the standard that governs it (an RFC, the Fetch standard, OCI, XDG). Note the tool, the file or URL, and what it does. A point with no precedent says so.

A fact is yours to find, never the owner's: how a harness behaves, who can set a setting, what a tool sends. Read the code or measure it; when that cannot happen now, the plan gets a step that checks it.

## 3. Classify each point

The first row that matches decides.

| The point | Outcome |
|---|---|
| Changes the product's scope or cost: a new harness or feature area, a paid service, large work, cutting what the spec requires | Ask |
| Contradicts, narrows, or adds an exception to an owner decision or a goal stated in the design documents | Ask |
| Changes the shape or the behavior of an item the owner confirmed, decides what a question or a confirmation item still waiting for the owner asks, or changes a document's JSON schema (a field added, removed, renamed, or given another meaning), also when it follows from an earlier answer | Ask: a new question, never a ruling |
| A case an attacker can cause on purpose through input Pandra does not trust, however rare (the pandra-scope skill's Security lists them) | Handle it: it is a vulnerability, even when no related tool handles it. A case whose worst result is a disclosure of internals that hold no secret, an effect that takes the attacker sustained effort for little gain, or an observation of minimal impact on its own, gets one line in the work's known issues instead. Decided |
| A secret or a value that Pandra itself would expose or change (the pandra-scope skill's Security) | Handle it the way the related tools do; refuse a value that cannot be delivered intact. Decided |
| Refusing, warning about, or restricting what the user configured, because of what the harness or a standard does with a value it received intact, the same way when used without Pandra | Do not; the spec states the limit in one sentence. Decided |
| A new capability no comparable tool offers, which users would use on purpose, as a convenience or a protection the harnesses lack | Propose it to the owner with its benefit; never drop it silently |
| The related tools agree | Do what they do. Decided |
| A rare situation that no attacker can cause and no related tool handles, a crash of Pandra's own or a race between two of its commands included | Skip it unless a Pandra requirement needs it; one line in the work's known issues. Decided |
| The tools split or there is no precedent, and the choice is user-visible and costly to change later (command-line surface, a file format, a default users rely on) | Ask |
| Naming, bytes, formats, internals | Follow the closest precedent. Decided |
| Anything else | Choose the simplest. Decided |

A choice the design documents already settled is followed; reopen it only with new evidence, as a question that cites it.

## 4. Write it down

Write each decision's behavior into the specification and its reason, with the precedent ("as uv and Cargo do", with the file or URL), into the design document that owns the topic, as `docs(spec)` and `docs(design)` commits. A behavior that depends on how Pandra runs says what happens in each mode: on a terminal, off one, in a dry run, and in a nested run, and for each entry point that reaches it: `run`, `resume`, the TUI, and ACP. A sentence about what a harness does with a value Pandra sends or omits states the case the work needs and says that the harness chooses otherwise, instead of describing what each harness does, as "when it sends one, the harness chooses the other" ends a resume's rule. A spec sentence that records an owner's ruling says what the ruling says and no more, since a sentence that grows past the ruling, such as a broader security claim, states more than holds.

A decision that renames what a user meets states the new name in each form it takes: the key, option, or file, each JSON value and error code, and the label in human output. A decision that reverses a documented rule changes every statement of the old rule: search `docs/` for its key words with `rg`, change each spec and design page in the same commits, and list each guide and example page that states it in the plan, or in your answer when there is no plan, so the guide changes with the behavior.

## 5. Give the owner one round

Each round gives the owner three lists, numbered so the owner can answer by id:

- **Questions** (`Q`): the points step 3 gives the owner. Each names the row that makes it the owner's, gives background for a reader who has not followed the work, the precedent (a table when several tools differ), and two to four options with a recommendation.
- **Confirmation items** (`I`): a decided point that does at least one of these:
  - rewrites a sentence the spec or design already had;
  - adds behavior the spec did not ask for that a user meets with a valid setup: an output, option, default, or error;
  - leaves a security risk to the user, a limit the spec now states;
  - makes a choice a user sees on weak precedent: one tool, tools that split, or none.

  Several such points on one topic make one item.
- **The `decided` list**: every other decided point, one line each with its precedent, so the owner can look without ticking anything. Naming, bytes, file modes and other internals, the handling of broken or hostile input (even where the tools handle it differently, since a user does not choose it), points the related tools agree on, and skipped edge cases go here.

Go on with the work while the owner reads it; the owner overturns a decision by its id, and the next round applies it.
