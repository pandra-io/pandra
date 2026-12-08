//! The scope of a quest's prompts: the steps a prompt may name, and the outputs whose fields it may
//! name.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use pandra_package::Untrusted;

use super::cases::Next;
use super::{Spot, Step};
use crate::definition::Walker;
use crate::guild::template::{Expr, StepRef, Template};

/// Reports each expression of the prompts of `steps`, and of their checks, that names a step it
/// cannot name or a field of an output without `output-schema`; `prompts` holds where each step's
/// prompt and its checks' prompts are written, and `index` each step's index by name.
pub(super) fn check_prompts(
    walker: &mut Walker<'_>,
    steps: &[Step],
    index: &BTreeMap<String, usize>,
    prompts: Vec<(Option<Spot>, Vec<Option<Spot>>)>,
) {
    let quest = Scoped {
        steps,
        index,
        jumps: Jumps::of(steps),
    };
    for (at, (prompt, checks)) in prompts.into_iter().enumerate() {
        if let (Some(template), Some(spot)) = (steps[at].doer.prompt(), prompt) {
            quest.check(walker, template, &spot, at, Scope::Step);
        }
        for (check, spot) in steps[at].checks.iter().zip(checks) {
            if let (Some(template), Some(spot)) = (check.doer.prompt(), spot) {
                quest.check(walker, template, &spot, at, Scope::Check);
            }
        }
    }
}

/// Whose prompt is checked: the step's own, or a check's of the step.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Step,
    Check,
}

/// A quest's steps, with what checking its prompts looks up: each step's index by name, and its
/// jumps.
struct Scoped<'quest> {
    steps: &'quest [Step],
    index: &'quest BTreeMap<String, usize>,
    jumps: Jumps,
}

impl Scoped<'_> {
    /// Reports each expression of `template`, the prompt of step `at` or of one of its checks, that
    /// names a step it cannot name or a field of an output without `output-schema`.
    fn check(
        &self,
        walker: &mut Walker<'_>,
        template: &Template,
        spot: &Spot,
        at: usize,
        scope: Scope,
    ) {
        let steps = self.steps;
        for expr in template.exprs() {
            let Expr::Output { step, field } = expr else {
                continue;
            };
            let shown = Untrusted(expr);
            let problem = match step {
                StepRef::Previous if field.is_empty() => None,
                StepRef::Previous if scope == Scope::Check => {
                    without_schema(&steps[at]).map(|name| no_schema(&shown, name))
                }
                StepRef::Previous if at == 0 => Some(format!(
                    "`{shown}` names a field of the first step's previous output, the request, which has no fields"
                )),
                StepRef::Previous => without_schema(&steps[at - 1])
                    .or_else(|| {
                        self.jumps.schemaless[at].map(|from| steps[from].name.as_str())
                    })
                    .map(|name| {
                        format!(
                            "`{shown}` names a field, but `{name}` can run just before this step and has no `output-schema`"
                        )
                    }),
                StepRef::Named(name) => match self.index.get(name.as_str()).copied() {
                    None => Some(format!("`{shown}` names no step of this quest")),
                    Some(named) if named > at || (named == at && scope == Scope::Step) => {
                        Some(format!("`{shown}` names a step that has not run yet"))
                    }
                    Some(named) if self.jumps.skippable(named, at) => Some(format!(
                        "`{shown}` names `{name}`, which a `next` can skip on the way here"
                    )),
                    Some(named) if !field.is_empty() => {
                        without_schema(&steps[named]).map(|name| no_schema(&shown, name))
                    }
                    Some(_) => None,
                },
            };
            if let Some(reason) = problem {
                walker.invalid(spot.offset, &spot.key, reason);
            }
        }
    }
}

/// Returns the step's name when it has no `output-schema`.
fn without_schema(step: &Step) -> Option<&str> {
    step.output_schema.is_none().then_some(step.name.as_str())
}

/// The reason for a field of the output of `step`, which has no schema.
fn no_schema(shown: &Untrusted<&Expr>, step: &str) -> String {
    format!("`{shown}` names a field, but `{step}` has no `output-schema`")
}

/// The jumps of the cases of a quest's `next`, indexed for the scope rule.
struct Jumps {
    /// For each step, the nearest step after it that a case of a step before it names, or
    /// `usize::MAX` when none does: a jump over the step lands there at the earliest.
    landing: Vec<usize>,
    /// For each step, the first step before it without `output-schema` that a case names it in,
    /// a command step that can run just before it.
    schemaless: Vec<Option<usize>>,
}

impl Jumps {
    /// Indexes the jumps of `steps`, in time linear in their steps and cases but for the heap.
    fn of(steps: &[Step]) -> Self {
        let mut landing = Vec::with_capacity(steps.len());
        let mut schemaless = vec![None; steps.len()];
        let mut pending = BinaryHeap::new();
        for (from, step) in steps.iter().enumerate() {
            while pending.peek().is_some_and(|&Reverse(to)| to <= from) {
                pending.pop();
            }
            landing.push(pending.peek().map_or(usize::MAX, |&Reverse(to)| to));
            for case in &step.next {
                if let Next::Step(to) = case.to {
                    pending.push(Reverse(to));
                    if step.output_schema.is_none() {
                        schemaless[to].get_or_insert(from);
                    }
                }
            }
        }
        Self {
            landing,
            schemaless,
        }
    }

    /// Reports whether a `next` can skip step `skipped` on the way to step `to`: a step before
    /// it has a case whose `to` names a step after it and not after `to`.
    fn skippable(&self, skipped: usize, to: usize) -> bool {
        self.landing[skipped] <= to
    }
}
