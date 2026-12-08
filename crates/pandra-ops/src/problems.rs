//! The problems a preflight's checks find, each with the steps that fix it, and the steps that
//! repeat the pinned command before that command exists.

use pandra_harness::PandraSetting;
use pandra_protocol::{ErrorCode, Issue, IssueCode, PermissionMode};
use serde_json::Value;

use crate::{OpError, Remediation};

/// A step that a check names before the pinned command exists: the pinned command, changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinnedStep {
    /// How the step changes the pinned command.
    pub(crate) change: PinnedChange,
    /// Whether an AI agent must leave this step to the user.
    pub(crate) needs_user: bool,
    /// What the step does.
    pub(crate) description: String,
}

/// How a [`PinnedStep`] changes the pinned command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinnedChange {
    /// The command with this `--permission-mode`, or with none.
    Permission(Option<PermissionMode>),
    /// The command with Pandra's option for the setting.
    Set(PandraSetting),
    /// The run's command on the host: `--backend host`, without the VM options, which a host run
    /// refuses.
    Host,
    /// The run's command with `--workspace DIR` in place of its workspace options, for the user
    /// to choose the directory.
    Workspace,
    /// The run's command with `--target NAME`, for a target the user made.
    Target,
    /// The command with `--no-hooks`.
    NoHooks,
}

impl PinnedChange {
    /// Whether the step runs the command again with only its permission mode, a setting, or its
    /// hooks changed, so that it meets again a problem that made the rerun useless.
    fn keeps_the_run(self) -> bool {
        matches!(self, Self::Permission(_) | Self::Set(_) | Self::NoHooks)
    }
}

/// The problems the checks found, each with the steps that fix it, in the order found.
#[derive(Debug, Default)]
pub(crate) struct Problems {
    found: Vec<(Issue, Vec<Remediation>)>,
    /// The steps of found issues that repeat the pinned command, which exists once the checks
    /// are done.
    pinned: Vec<(Issue, Vec<PinnedStep>)>,
    /// Whether a problem was found that the pinned rerun would meet again.
    rerun_refused: bool,
    /// Whether a problem was found in the package itself, which every run of it meets again,
    /// on the host, in another workspace, or with another target too.
    package_refused: bool,
}

impl Problems {
    /// Puts a problem at `at` in the order found.
    pub(crate) fn insert(&mut self, at: usize, issue: Issue, steps: Vec<Remediation>) {
        self.found.insert(at.min(self.found.len()), (issue, steps));
    }

    pub(crate) fn add(&mut self, issue: Issue, steps: impl IntoIterator<Item = Remediation>) {
        self.found.push((issue, steps.into_iter().collect()));
    }

    /// Adds a problem whose steps repeat the pinned command, which [`Self::resolve_pinned`]
    /// builds them from.
    pub(crate) fn add_pinned(&mut self, issue: Issue, steps: Vec<PinnedStep>) {
        self.add_with_pinned(issue, Vec::new(), steps);
    }

    /// Adds a problem with its own `steps`, then the steps [`Self::resolve_pinned`] builds from
    /// `pinned`.
    pub(crate) fn add_with_pinned(
        &mut self,
        issue: Issue,
        steps: Vec<Remediation>,
        pinned: Vec<PinnedStep>,
    ) {
        self.found.push((issue.clone(), steps));
        self.pinned.push((issue, pinned));
    }

    /// Turns the steps that repeat the pinned command into commands with `resolve`, which gives
    /// none for a step the pinned command cannot take. Once a problem made the rerun useless
    /// ([`Self::omit_rerun`]), only the steps that change more than the permission mode or a
    /// setting are built, such as the run on the host: the others meet that problem again. Once
    /// a problem of the package's own was found ([`Self::omit_package_reruns`]), none is built.
    pub(crate) fn resolve_pinned(&mut self, resolve: impl Fn(&PinnedStep) -> Option<Remediation>) {
        let pinned = std::mem::take(&mut self.pinned);
        if self.package_refused {
            return;
        }
        let rerun_works = self.rerun_works();
        for (issue, steps) in pinned {
            if let Some((_, found)) = self.found.iter_mut().find(|(found, _)| *found == issue) {
                found.extend(
                    steps
                        .iter()
                        .filter(|step| rerun_works || !step.change.keeps_the_run())
                        .filter_map(&resolve),
                );
            }
        }
    }

    /// The problems in the order found, each with its steps.
    pub(crate) fn found(&self) -> &[(Issue, Vec<Remediation>)] {
        &self.found
    }

    /// Keeps only the problems `keep` accepts.
    pub(crate) fn retain(&mut self, keep: impl FnMut(&(Issue, Vec<Remediation>)) -> bool) {
        self.found.retain(keep);
    }

    /// Adds `other`'s problems after these, with its steps that repeat the pinned command and
    /// its refusal of the rerun.
    pub(crate) fn append(&mut self, other: Problems) {
        self.found.extend(other.found);
        self.pinned.extend(other.pinned);
        self.rerun_refused |= other.rerun_refused;
        self.package_refused |= other.package_refused;
    }

    /// The problems in the order found, each with its steps. A step that repeats the pinned
    /// command is left out until [`Self::resolve_pinned`] has built it.
    pub(crate) fn into_found(self) -> Vec<(Issue, Vec<Remediation>)> {
        self.found
    }

    /// Whether nothing was found.
    pub(crate) fn is_empty(&self) -> bool {
        self.found.is_empty()
    }

    /// Whether a problem with `code` was found.
    pub(crate) fn has(&self, code: IssueCode) -> bool {
        self.found.iter().any(|(issue, _)| issue.code == code)
    }

    /// The issues alone, as a listing reports them.
    pub(crate) fn into_issues(self) -> Vec<Issue> {
        self.found.into_iter().map(|(issue, _)| issue).collect()
    }

    /// Leaves the pinned rerun out of the error: a problem was found that it would meet again,
    /// such as a harness version that cannot run what was asked, or one no step fixes from where
    /// the command ran, such as the nesting depth.
    pub(crate) fn omit_rerun(&mut self) {
        self.rerun_refused = true;
    }

    /// Leaves out every step that runs the package again, the pinned rerun and the runs on the
    /// host, in another workspace, or with another target: a problem was found in the package
    /// itself, such as a server name only Pandra may use, which no such run changes.
    pub(crate) fn omit_package_reruns(&mut self) {
        self.rerun_refused = true;
        self.package_refused = true;
    }

    /// Whether a step approves or allows something tied to the checked content: the package, or
    /// an MCP server it defines.
    pub(crate) fn records_checked_content(&self) -> bool {
        [
            IssueCode::PackageNotApproved,
            IssueCode::PackageChanged,
            IssueCode::McpServerNotAllowed,
            IssueCode::McpServerChanged,
        ]
        .into_iter()
        .any(|code| self.has(code))
    }

    /// Whether the pinned rerun can succeed once the other steps are taken.
    pub(crate) fn rerun_works(&self) -> bool {
        !self.rerun_refused
    }

    /// The `preflight_failed` error for `subject`, ending with the `pinned` reruns unless a
    /// problem made them useless ([`Self::omit_rerun`]).
    pub(crate) fn into_error(self, subject: &str, pinned: Vec<Remediation>) -> OpError {
        let pinned = if self.rerun_works() {
            pinned
        } else {
            Vec::new()
        };
        let count = self.found.len();
        let noun = if count == 1 { "problem" } else { "problems" };
        let (issues, steps): (Vec<Issue>, Vec<Vec<Remediation>>) = self.found.into_iter().unzip();
        let mut error = OpError::new(
            ErrorCode::PreflightFailed,
            format!("{subject} cannot start: {count} {noun}"),
        )
        .with_issues(issues);
        // Several problems often share a fix, such as two missing inputs of one agent, and a
        // step listed again fixes nothing more. A problem's own step can be the pinned rerun in
        // other words, which then is not repeated.
        let mut listed: Vec<Remediation> = Vec::new();
        for step in steps.into_iter().flatten() {
            if !listed.contains(&step) {
                listed.push(step.clone());
                error = error.with_remediation(step);
            }
        }
        for step in pinned {
            if !listed.iter().any(|listed| listed.command == step.command) {
                listed.push(step.clone());
                error = error.with_remediation(step);
            }
        }
        error
    }
}

/// Adds plain problems, which repeat no pinned command, after these.
impl Extend<(Issue, Vec<Remediation>)> for Problems {
    fn extend<T: IntoIterator<Item = (Issue, Vec<Remediation>)>>(&mut self, problems: T) {
        self.found.extend(problems);
    }
}

/// An issue with details.
pub(crate) fn issue(code: IssueCode, message: String, details: Value) -> Issue {
    Issue {
        code,
        message,
        details: Some(details),
    }
}

#[cfg(test)]
mod tests {
    use pandra_protocol::{CommandLine, ErrorCode};

    use super::*;

    fn step(command: &str, description: &str) -> Remediation {
        Remediation {
            command: CommandLine::new(vec!["pandra".to_owned(), command.to_owned()]),
            needs_user: false,
            description: description.to_owned(),
        }
    }

    #[test]
    fn a_problems_pinned_steps_follow_its_own_steps() {
        let issue = issue(
            IssueCode::BypassRequiresNonRoot,
            "refused".to_owned(),
            Value::Null,
        );
        let own = step("config", "change the configuration");
        let rerun = step("run", "run it");
        let mut problems = Problems::default();
        problems.add_with_pinned(
            issue.clone(),
            vec![own.clone()],
            vec![PinnedStep {
                change: PinnedChange::Permission(Some(PermissionMode::Auto)),
                needs_user: false,
                description: "run it".to_owned(),
            }],
        );

        problems.resolve_pinned(|_| Some(rerun.clone()));

        assert_eq!(
            problems.found(),
            [(issue, vec![own.clone(), rerun.clone()])]
        );
        let error = problems
            .into_error("x", vec![rerun.clone()])
            .to_error_object();
        assert_eq!(error.code, ErrorCode::PreflightFailed);
        let commands: Vec<_> = error
            .remediation
            .iter()
            .map(|step| step.command.clone())
            .collect();
        assert_eq!(
            commands,
            [own.command.render(), rerun.command.render()].map(Some)
        );
    }

    #[test]
    fn a_refused_rerun_builds_only_the_steps_that_change_the_run() {
        let issue = issue(
            IssueCode::BypassRequiresNonRoot,
            "refused".to_owned(),
            Value::Null,
        );
        let own = step("config", "change the configuration");
        let mut problems = Problems::default();
        problems.add_with_pinned(
            issue.clone(),
            vec![own.clone()],
            vec![
                PinnedStep {
                    change: PinnedChange::Permission(Some(PermissionMode::Auto)),
                    needs_user: false,
                    description: "run it".to_owned(),
                },
                PinnedStep {
                    change: PinnedChange::Host,
                    needs_user: false,
                    description: "run on the host".to_owned(),
                },
            ],
        );
        problems.omit_rerun();
        let host = step("run", "run on the host");

        problems.resolve_pinned(|pinned| Some(step("run", &pinned.description)));

        assert_eq!(problems.found(), [(issue, vec![own, host])]);
    }

    #[test]
    fn a_refused_package_builds_no_step_that_runs_it_again() {
        let issue = issue(
            IssueCode::McpServerNameReserved,
            "refused".to_owned(),
            Value::Null,
        );
        let own = step("config", "change the configuration");
        let mut problems = Problems::default();
        problems.add_with_pinned(
            issue.clone(),
            vec![own.clone()],
            vec![
                PinnedStep {
                    change: PinnedChange::Host,
                    needs_user: false,
                    description: "run on the host".to_owned(),
                },
                PinnedStep {
                    change: PinnedChange::Workspace,
                    needs_user: true,
                    description: "choose the workspace".to_owned(),
                },
            ],
        );
        let mut package = Problems::default();
        package.omit_package_reruns();
        problems.append(package);

        problems.resolve_pinned(|pinned| Some(step("run", &pinned.description)));

        assert_eq!(problems.found(), [(issue, vec![own])]);
        assert!(!problems.rerun_works());
    }
}
