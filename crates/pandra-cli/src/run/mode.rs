//! Which interaction mode a run or a resume uses: the flag that names one or, without one, the
//! terminal, unless something only a headless run accepts is given. The choice carries the word
//! a dry run shows for what made it.

use std::io::{self, IsTerminal};

use pandra_fs::EnvVars;
use pandra_protocol::InteractionMode;

use super::{HarnessArgs, PROMPT_FROM_STDIN};
use crate::args::Cli;
use crate::context::NO_INTERACTIVE;

/// The interaction mode of an invocation and what chose it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ModeChoice {
    pub(crate) mode: InteractionMode,
    /// The flag that chose the mode or, without one, why, as the dry run shows it.
    pub(crate) origin: &'static str,
}

/// What the choice of the mode reads.
#[derive(Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is one fact the spec's mode rule reads"
)]
struct ModeFacts {
    flag: Option<InteractionMode>,
    /// `--detach`, which names headless as a flag does, after the flags that name a mode.
    detach: bool,
    /// Standard input and standard output are both a terminal.
    terminal: bool,
    nested: bool,
    no_interactive_flag: bool,
    no_interactive_var: bool,
    json: bool,
    dry_run: bool,
    events: bool,
    output_schema: bool,
    prompt_stdin: bool,
}

/// The mode `args` run in, and what chose it.
pub(crate) fn chosen(cli: &Cli, env_vars: &EnvVars, args: &HarnessArgs<'_>) -> ModeChoice {
    let shared = args.shared();
    choose(&ModeFacts {
        flag: mode_flag(args),
        detach: shared.detach,
        terminal: io::stdin().is_terminal() && io::stdout().is_terminal(),
        nested: pandra_ops::is_nested_env(env_vars),
        no_interactive_flag: cli.no_interactive,
        // A value that is not a flag counts as unset here: building the context reports it
        // before anything starts.
        no_interactive_var: matches!(env_vars.flag(NO_INTERACTIVE), Ok(Some(true))),
        json: cli.json,
        dry_run: shared.dry_run,
        events: shared.events.is_some(),
        output_schema: shared.output_schema.is_some(),
        prompt_stdin: shared.prompt == Some(PROMPT_FROM_STDIN),
    })
}

/// The mode the command line names, if it names one.
pub(super) fn mode_flag(args: &HarnessArgs<'_>) -> Option<InteractionMode> {
    let (headless, tui, acp) = match args {
        HarnessArgs::Run(args) => (args.headless, args.tui, args.acp),
        HarnessArgs::Resume(args) => (args.headless, args.tui, false),
    };
    if headless {
        Some(InteractionMode::Headless)
    } else if tui {
        Some(InteractionMode::Tui)
    } else if acp {
        Some(InteractionMode::Acp)
    } else {
        None
    }
}

/// The flag that names `mode`.
pub(super) fn flag(mode: InteractionMode) -> &'static str {
    match mode {
        InteractionMode::Headless => "--headless",
        InteractionMode::Tui => "--tui",
        InteractionMode::Acp => "--acp",
    }
}

/// The flag's mode, then headless with `--detach`, or the TUI on a terminal unless a reason for
/// headless applies; the first reason that applies, in the spec's order, is the origin.
fn choose(facts: &ModeFacts) -> ModeChoice {
    if let Some(mode) = facts.flag {
        return ModeChoice {
            mode,
            origin: flag(mode),
        };
    }
    if facts.detach {
        return ModeChoice {
            mode: InteractionMode::Headless,
            origin: "--detach",
        };
    }
    let reasons = [
        (!facts.terminal, "not a terminal"),
        (facts.nested, "nested"),
        (facts.no_interactive_flag, "--no-interactive"),
        (facts.no_interactive_var, "PANDRA_NO_INTERACTIVE"),
        // A dry run's own --json asks for the plan as JSON, not for a headless run.
        (facts.json && !facts.dry_run, "--json"),
        (facts.events, "--events"),
        (facts.output_schema, "--output-schema"),
        (facts.prompt_stdin, "--prompt -"),
    ];
    match reasons.into_iter().find(|(applies, _)| *applies) {
        Some((_, origin)) => ModeChoice {
            mode: InteractionMode::Headless,
            origin,
        },
        None => ModeChoice {
            mode: InteractionMode::Tui,
            origin: "terminal",
        },
    }
}

#[cfg(test)]
mod tests {
    use pandra_protocol::InteractionMode::{Acp, Headless, Tui};

    use super::{ModeChoice, ModeFacts, choose};

    /// The facts of an invocation on a terminal, changed by `set`.
    fn on_terminal(set: impl FnOnce(&mut ModeFacts)) -> ModeFacts {
        let mut facts = ModeFacts {
            terminal: true,
            ..ModeFacts::default()
        };
        set(&mut facts);
        facts
    }

    #[test]
    fn choose_follows_the_flag_then_the_reasons_in_order() {
        let every_reason = ModeFacts {
            nested: true,
            no_interactive_flag: true,
            no_interactive_var: true,
            json: true,
            events: true,
            output_schema: true,
            prompt_stdin: true,
            ..ModeFacts::default()
        };
        let tui_off_a_terminal = ModeFacts {
            flag: Some(Tui),
            json: true,
            ..ModeFacts::default()
        };
        let rows = [
            (tui_off_a_terminal, Tui, "--tui"),
            (on_terminal(|f| f.flag = Some(Acp)), Acp, "--acp"),
            (
                on_terminal(|f| f.flag = Some(Headless)),
                Headless,
                "--headless",
            ),
            (on_terminal(|_| {}), Tui, "terminal"),
            (ModeFacts::default(), Headless, "not a terminal"),
            (every_reason, Headless, "not a terminal"),
            (on_terminal(|f| f.nested = true), Headless, "nested"),
            (
                on_terminal(|f| f.no_interactive_flag = true),
                Headless,
                "--no-interactive",
            ),
            (
                on_terminal(|f| f.no_interactive_var = true),
                Headless,
                "PANDRA_NO_INTERACTIVE",
            ),
            (on_terminal(|f| f.json = true), Headless, "--json"),
            (on_terminal(|f| f.events = true), Headless, "--events"),
            (
                on_terminal(|f| f.output_schema = true),
                Headless,
                "--output-schema",
            ),
            (
                on_terminal(|f| f.prompt_stdin = true),
                Headless,
                "--prompt -",
            ),
            // Each reason before the next in the spec's list.
            (
                on_terminal(|f| (f.nested, f.no_interactive_flag) = (true, true)),
                Headless,
                "nested",
            ),
            (
                on_terminal(|f| (f.no_interactive_flag, f.no_interactive_var) = (true, true)),
                Headless,
                "--no-interactive",
            ),
            (
                on_terminal(|f| (f.no_interactive_var, f.json) = (true, true)),
                Headless,
                "PANDRA_NO_INTERACTIVE",
            ),
            (
                on_terminal(|f| (f.json, f.events) = (true, true)),
                Headless,
                "--json",
            ),
            (
                on_terminal(|f| (f.events, f.output_schema) = (true, true)),
                Headless,
                "--events",
            ),
            (
                on_terminal(|f| (f.output_schema, f.prompt_stdin) = (true, true)),
                Headless,
                "--output-schema",
            ),
            // A dry run's own --json does not choose headless; its --events does.
            (
                on_terminal(|f| (f.dry_run, f.json) = (true, true)),
                Tui,
                "terminal",
            ),
            (
                on_terminal(|f| (f.dry_run, f.json, f.events) = (true, true, true)),
                Headless,
                "--events",
            ),
        ];
        for (facts, mode, origin) in rows {
            assert_eq!(choose(&facts), ModeChoice { mode, origin }, "{facts:?}");
        }
    }

    #[test]
    fn choose_takes_detach_after_the_flags_and_before_every_reason() {
        let off_a_terminal_with_every_reason = ModeFacts {
            detach: true,
            nested: true,
            no_interactive_flag: true,
            no_interactive_var: true,
            json: true,
            events: true,
            output_schema: true,
            prompt_stdin: true,
            ..ModeFacts::default()
        };
        let rows = [
            (on_terminal(|f| f.detach = true), Headless, "--detach"),
            (off_a_terminal_with_every_reason, Headless, "--detach"),
            (
                on_terminal(|f| (f.detach, f.flag) = (true, Some(Headless))),
                Headless,
                "--headless",
            ),
        ];
        for (facts, mode, origin) in rows {
            assert_eq!(choose(&facts), ModeChoice { mode, origin }, "{facts:?}");
        }
    }
}
