---
name: pandra-scope
description: Use when deciding whether Pandra should build or handle something - a feature, command, option, output, error, default, edge case, or security measure - when work adds what nobody asked for (YAGNI), when looking for how comparable tools do it, and when judging whether a review finding is fixed now, noted for later, or kept as it is.
---

# What Pandra builds

Pandra is a prototype. It builds what someone asked for, the simplest way that meets the need, and does what comparable tools do. Every addition is code, tests, documentation, and a spec sentence the owner keeps, so what nobody needs is left out.

## YAGNI

You aren't gonna need it. Agents add what nobody asked for, so put three questions to everything a piece of work adds, before adding it and in every review: what a user meets or configures (a command, option, flag, configuration key, output, error, file, or default), what only the code has (a task, type, error variant, abstraction, or edge-case handler), and each sentence it adds to the specification.

1. **Who asked for it**: a spec sentence written before this work, the development plan, an owner decision in the design documents, or the owner's answer to one of this work's questions. A spec sentence this work added counts only through the owner's answer or the precedent it was decided by.
2. **Is there a simpler way** that meets the same need: an existing command or option, a default instead of a setting, one behavior instead of a choice, a sentence in the guide instead of code, existing code, std, or an installed crate.
3. **How do comparable tools handle it**, as the next section says.

What has no answer to the first question is left out. A spec requirement that looks unneeded is not dropped: it goes to the owner as a question.

Three cases agents build anyway:

- A second reader of data that an existing reader already gives is not built: the new code calls the existing one.
- A limit on what a report shows, such as a walk that finds the names a list reports, cuts the report and warns: it never refuses the operation the report describes.
- A race between two of Pandra's own commands that is rare, that no attacker can cause, and that no related tool handles gets no handler unless a Pandra requirement needs it, only a line in the work's known issues.

## Comparable tools

[references/comparable-tools.md](references/comparable-tools.md) lists the tools Pandra is checked against. Read their code, not only their documentation, and only the tools related to the part at hand.

- Before building handling for a case, check what they do. When most of them do it, Pandra does too; when none of them does, Pandra skips it unless a Pandra requirement needs it. One tool is not a reason on its own: mise verifies PGP signatures of downloads and the others do not, so Pandra leans toward not doing it unless the benefit to users is large.
- That holds for handling situations that rarely happen, not for features. A feature no other tool has, which users would use on purpose, may be what makes Pandra worth using, so it goes to the owner as a proposal instead of being dropped.
- Among the approaches that meet the requirements, choose the simplest. A more complex one is worth it only when the simple one would clearly hurt the user experience, security, or performance.
- Drop handling for real edge cases actively, but keep what an existing plan needs soon, even when the current work does not use it yet: removing it now only means building it again.
- Follow how the tools build things as well as what they do: their architecture, module boundaries, data types, error handling, and tests. A different choice needs a reason.

## Security

Security follows the same rule, with the harnesses Pandra runs (Claude Code, Codex, Pi) and the standards they follow as the baseline.

- Pandra handles what it would expose or change itself: a secret in a file it writes, or a value it hands to the harness, which must arrive as configured (a value the harness would expand again or run as a command is escaped, or refused when it cannot be).
- It handles every case an attacker can cause on purpose through input Pandra does not trust (a package, a registry's or server's reply, another local process), however rare and whatever other tools do: a decompression bomb, an oversized or endless response, path traversal, a link or time-of-check-to-time-of-use race, a timing or other side channel. A case whose worst result is a disclosure of internals that hold no secret, an effect that takes the attacker sustained effort for little gain, or an observation of minimal impact on its own, waits as a line in the work's known issues instead.
- It does not refuse, warn about, or restrict a configuration because of what the harness does with a value it received intact, the same way as without Pandra, or because of what a standard defines; the spec states such a limit in one sentence instead. With the secret proxy off, Claude Code sends headers other than `Authorization` to the origin a server redirects to, as the Fetch standard does, so Pandra does not refuse such a server.
- Going beyond the baseline is the owner's product decision, worth it where it is a reason to use Pandra: the secret proxy brings Claude Code and Pi a protection that among the harnesses only Codex has.

## Judging findings

A reviewer asked to find problems always finds something, and every fix is new code that the next round reviews, so fixing every finding never converges. Judge each finding, from any reviewer, harness, or audit, by its input path (does a user or an agent realistically reach it), how likely it is, how bad it is, whether the next start or a retry recovers, and what comparable tools do.

- **Fix now** only a finding that names a concrete failure: an input path a user or an agent realistically reaches and the wrong result it gets, a sentence of the specification or an owner ruling that the work's code or text contradicts, a check that fails, a contract of the plan's Tests table with no test that fails on its regression, or a case an attacker can cause, as Security says. In a first review, an addition nobody asked for, such as a dependency the plan does not name, is fixed now too, as YAGNI says, and so is a simpler way that removes something a user meets or configures, or a whole task, type, or error variant; in a re-review, only an addition the new commits make. Its `priority` is 0 or 1.
- **Note for later** everything else, however short its fix: any other simpler form, a clearer name or sentence, a test for a case no input reaches, a rare case that a retry recovers. Its `priority` is 2 or 3. Give it its input path, likelihood, impact, recovery, and the rough size of the fix. An edge case that waits gets one line in the work's known issues; a feature that waits goes to deferred work. A recovery that gives a command gives one its writer ran, for each state the failure can leave.
- A `fix now` finding whose case is rare and whose fix takes 50 lines or more may be deferred with its line.
- A bound passed only briefly, by a copy of data the operation already holds in memory, is noted for later unless it is likely or important, since what the operation keeps stays within its bound.
- Code that handles a case comparable tools do not handle is a YAGNI finding: a deletion candidate.

## Facts first

A decision that turns on a fact you can find out (how a tool or library behaves, what a command prints, what a file format allows) is made after finding it out: read the source, or run a scratch check outside the repository with dummy data. "Not checked" or "behavior unknown" is never a reason to keep, drop, or defer anything; only a fact that needs what you cannot reach here (a real login, another platform, a deployed service) waits, named as the one fact that decides it.
