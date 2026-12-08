//! What the preflight checked, and the plan it assembles from it.

use std::path::Path;

use pandra_config::{Configuration, RunSettings};
use pandra_harness::Adapter;
use pandra_harness::managed::ReleaseVersion;
use pandra_protocol::{
    ApprovalDetail, CommandLine, HarnessKind, Identity, InteractionMode, IssueCode, PermissionMode,
    PlannedInstallation, SessionId, SessionName,
};
use pandra_state::{NestedLimits, PackageApproval, RunAncestry};
use serde_json::json;

use super::Agent;
use crate::harness::Implicit;
use crate::problems::{Problems, issue};
use crate::run::PlannedWorkspace;
use crate::run::added::Added;
use crate::run::grants::{
    allow_first_use, check_grants, grant_problems, inputs_changed, record_allowances,
};
use crate::run::input_prompt::ask_missing_inputs;
use crate::run::installation::{self, ChosenBy, PendingInstall};
use crate::run::login_steps::LoginSteps;
use crate::run::mcp::McpPlan;
use crate::run::mode::home_alternatives;
use crate::run::options::refuse_command;
use crate::run::plan::{
    DryPlan, PinnedCommand, PlannedBackend, PlannedHarness, PlannedSchema, PreflightMode,
    Preflighted, RunPlan, instructions_of,
};
use crate::vm::HarnessVersionBy;
use crate::{Context, OpError, Remediation};

/// How the checks change the `--permission-mode` of the pinned command and the steps built from
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PinnedPermission {
    /// The option as the invocation gave it, which only the pinned command holds.
    AsGiven,
    /// This mode in its place, or none.
    Replaced(Option<PermissionMode>),
}

/// What the checks a run and a resume share found and decided.
pub(super) struct Checked<'a> {
    pub(super) problems: Problems,
    /// The harness, when it was found and its version is supported.
    pub(super) harness: Option<PlannedHarness>,
    /// The adapter of the run's harness, whose owned arguments are checked also when the harness
    /// is not planned, such as in a run another problem already refuses.
    pub(super) adapter: Option<&'static dyn Adapter>,
    /// The installation a dry run shows.
    pub(super) installation: Option<PlannedInstallation>,
    /// A dry run's note that the run would download the harness at its start.
    pub(super) at_start: Option<String>,
    /// What asked for the installation, which a dry run shows.
    pub(super) chosen_by: Option<ChosenBy>,
    /// How the checks change the pinned command's `--permission-mode`: `auto` when the root rule
    /// refused `bypass`, the first of the [`alternatives`](crate::run::mode::alternatives) on a
    /// harness without the requested mode, since the steps built from the pinned command must be
    /// ones that work.
    pub(super) pinned_permission: PinnedPermission,
    /// The harness the pinned steps name, when the run refused a mode it lacks: the run's own
    /// choice might otherwise fall on another harness.
    pub(super) pinned_harness: Option<HarnessKind>,
    /// The modes the last steps offer when the harness lacks the requested one: its
    /// [`alternatives`](crate::run::mode::alternatives), less each one the resumed session's home
    /// refuses or that could not be checked against it.
    pub(super) offered: Vec<PermissionMode>,
    pub(super) ancestry: Option<(RunAncestry, NestedLimits)>,
    pub(super) config_file: Option<&'a Path>,
    /// The agent's MCP servers, planned.
    pub(super) mcp: McpPlan,
    /// The install the run makes once every check passed.
    pub(super) pending: Option<PendingInstall>,
    /// The harness version a VM run's guest runs, when it is known, and what named it.
    pub(super) vm_harness: Option<(ReleaseVersion, HarnessVersionBy)>,
}

impl Checked<'_> {
    /// Offers in place of a mode the harness lacks only the [`home_alternatives`] of the
    /// session's harness `home`, so that no step meets the resume's refusal of the home. When the
    /// home cannot be read, its error joins the problems beside the refusal of the mode.
    pub(super) fn offer_what_home_allows(&mut self, home: &Path) {
        let Some(harness) = self.pinned_harness else {
            return;
        };
        let (modes, unreadable) = home_alternatives(harness, home);
        self.offered = modes;
        if let Some(error) = unreadable {
            self.problems.add(
                issue(IssueCode::IoError, error.message().to_owned(), json!({})),
                [],
            );
        }
    }

    /// The last step before the run's first change: the install the harness waits for, unless a
    /// check refused the run, whose problems then say the harness is not installed too.
    async fn install_pending(&mut self, cx: &Context, mode: PreflightMode) -> Result<(), OpError> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        if mode != PreflightMode::Run {
            return Ok(());
        }
        let installed = if self.problems.is_empty() {
            installation::install_pending(cx, &pending).await?
        } else {
            Err(pending.missing(cx, None, ""))
        };
        match installed {
            Ok(harness) => self.harness = Some(harness),
            Err((issue, steps)) => {
                self.harness = None;
                self.problems.add(issue, steps);
            }
        }
        Ok(())
    }

    /// Before any secret is read, and once every other check passed: a run allows each assigned
    /// server not allowed yet at its first use, unless its other problems stop it, and asks on a
    /// terminal about each that has changed; otherwise, and in a dry run, a changed server is a
    /// problem. What it allows is recorded by [`Self::record_allowances`].
    fn settle_grants(
        &mut self,
        cx: &Context,
        agent: &Identity,
        mode: PreflightMode,
    ) -> Result<(), OpError> {
        let before = self.mcp.problems.len();
        let asks = mode == PreflightMode::Run && self.only_missing_inputs();
        allow_first_use(cx, &mut self.mcp, agent);
        if asks {
            check_grants(cx, &mut self.mcp, agent)?;
        } else {
            grant_problems(cx, &mut self.mcp, agent);
        }
        self.problems
            .extend(self.mcp.problems[before..].iter().cloned());
        if inputs_changed(&self.mcp) {
            self.problems.omit_rerun();
        }
        Ok(())
    }

    /// After the last question: a run that goes on records the servers it allowed, in one edit;
    /// one that stops, and a dry run, record nothing.
    async fn record_allowances(
        &mut self,
        cx: &Context,
        agent: &Identity,
        mode: PreflightMode,
    ) -> Result<(), OpError> {
        if mode == PreflightMode::Run && self.problems.is_empty() {
            record_allowances(cx, &mut self.mcp, agent).await?;
        }
        Ok(())
    }

    /// Whether the only problems left are required inputs without a value, which a run asks for
    /// on a terminal.
    fn only_missing_inputs(&self) -> bool {
        self.problems
            .found()
            .iter()
            .all(|(issue, _)| issue.code == IssueCode::InputMissing)
    }

    /// The last step before any secret is read: a run on a terminal asks for the required inputs
    /// without a value once nothing else stops it; otherwise, and in a dry run, they stay
    /// problems.
    async fn settle_inputs(
        &mut self,
        cx: &Context,
        agent: &Identity,
        config: Option<&Configuration>,
        mode: PreflightMode,
    ) -> Result<(), OpError> {
        if mode != PreflightMode::Run || self.problems.is_empty() || !self.only_missing_inputs() {
            return Ok(());
        }
        ask_missing_inputs(cx, &mut self.mcp, agent, config).await?;
        let left = &self.mcp.problems;
        self.problems.retain(|found| left.contains(found));
        Ok(())
    }
}

/// What a run or a resume asks for: the resolved settings, and `--harness-version`, which the
/// configuration does not resolve.
pub(super) struct Requested<'a> {
    pub(super) settings: &'a RunSettings,
    pub(super) harness_version: Option<&'a ReleaseVersion>,
    /// No harness is installed, and the settings' harness only stands in for the checks.
    pub(super) harness_missing: bool,
    /// The person picked the harness to install, which the run then installs without asking.
    pub(super) install_chosen: bool,
}

impl<'a> Requested<'a> {
    pub(super) fn new(
        settings: &'a RunSettings,
        harness_version: Option<&'a ReleaseVersion>,
    ) -> Self {
        Self {
            settings,
            harness_version,
            harness_missing: false,
            install_chosen: false,
        }
    }

    /// With the harness the run chose because nothing selected one: missing, or picked to
    /// install.
    pub(super) fn implicit(self, found: Option<Implicit>) -> Self {
        Self {
            harness_missing: found.is_some_and(|found| found.missing),
            install_chosen: found.is_some_and(|found| found.install),
            ..self
        }
    }
}

/// What the preflight of a run or a resume decided on its own, to make the plan from.
pub(super) struct PlanParts {
    pub(super) settings: RunSettings,
    /// What the sources add to the run.
    pub(super) added: Added,
    pub(super) config: Option<Configuration>,
    pub(super) identity: String,
    pub(super) agent: Agent,
    pub(super) session: SessionId,
    /// `None` after a problem with it was reported.
    pub(super) workspace: Option<PlannedWorkspace>,
    pub(super) name: Option<SessionName>,
    /// `None` after a problem with it was reported.
    pub(super) prompt: Option<String>,
    /// `None` when no schema was given, or after a problem with it was reported.
    pub(super) output_schema: Option<PlannedSchema>,
    /// The pinned command.
    pub(super) pinned: PinnedCommand,
    /// The description of the pinned rerun when it changes the workspace the request asked for.
    pub(super) pinned_description: Option<&'static str>,
    /// The pinned command with every option and the permission mode as the caller gave them: a
    /// pinned command that differs from it changes the command, so it is a step.
    pub(super) unchanged: CommandLine,
    /// The command as the caller wrote it, reference included, which the pinned command after an
    /// approval must differ from; `None` for a resume, whose session records its package.
    pub(super) asked: Option<CommandLine>,
    /// What the error names as unable to start.
    pub(super) subject: String,
    /// Whether the package is approved, which a dry run shows.
    pub(super) approval: ApprovalDetail,
    /// What approves the package when a new session of it is resumed.
    pub(super) package_approval: PackageApproval,
    /// How the run talks to the harness.
    pub(super) interaction: InteractionMode,
    /// Where the harness runs.
    pub(super) backend: PlannedBackend,
    /// What a VM run's start would fetch.
    pub(super) vm_at_start: Vec<String>,
}

impl Checked<'_> {
    /// The last steps of a failed preflight: on a harness without the requested mode, the run in
    /// each mode [`Self::offered`] holds; otherwise the pinned step, when it is needed.
    fn pinned_steps(&self, parts: &PlanParts) -> Vec<Remediation> {
        let Some(harness) = self.pinned_harness else {
            return self.pinned_step(parts).into_iter().collect();
        };
        let pinned = self.pinned_base(parts);
        self.offered
            .iter()
            .map(|&mode| {
                let run = match mode {
                    PermissionMode::Bypass => {
                        format!("run on {harness} with its permission checks skipped")
                    }
                    other => format!("run on {harness} in {}", other.as_str()),
                };
                Remediation {
                    command: pinned.with_permission(Some(mode)),
                    // Skipping the harness's permission checks is the user's step, never an
                    // agent's.
                    needs_user: mode == PermissionMode::Bypass,
                    description: parts.pinned.describe(&run),
                }
            })
            .collect()
    }

    /// The run pinned to what was checked, when it is needed: when it changes the command, such
    /// as replacing the workspace, or when an earlier step approves or allows what was checked,
    /// since the reference as given could then run content other than what was approved.
    /// Otherwise the caller runs its own command again once the steps are taken.
    fn pinned_step(&self, parts: &PlanParts) -> Option<Remediation> {
        let command = self.pinned_base(parts).command();
        let changes = command != parts.unchanged;
        let approves = self.problems.records_checked_content()
            && parts.asked.as_ref().is_some_and(|asked| command != *asked);
        if !changes && !approves {
            return None;
        }
        let description = match parts.pinned_description {
            Some(description) => description.to_owned(),
            None if approves => "run exactly the checked package".to_owned(),
            None => "run it without the options the checks refused".to_owned(),
        };
        Some(Remediation {
            command,
            needs_user: false,
            description: parts.pinned.describe(&description),
        })
    }

    /// The `--permission-mode` of a step that resumes another session in place of the run: the
    /// mode the checks put in the pinned command, such as `auto` after the root rule refused
    /// `bypass`, else the option `given`.
    pub(super) fn step_permission(&self, given: Option<PermissionMode>) -> Option<PermissionMode> {
        match self.pinned_permission {
            PinnedPermission::AsGiven => given,
            PinnedPermission::Replaced(mode) => mode,
        }
    }

    /// The pinned command the steps are built from: on the harness the run refused a mode of,
    /// with the permission mode the checks put in place of the option given.
    fn pinned_base(&self, parts: &PlanParts) -> PinnedCommand {
        let pinned = parts.pinned.clone().on_harness(self.pinned_harness);
        match self.pinned_permission {
            PinnedPermission::AsGiven => pinned,
            PinnedPermission::Replaced(mode) => pinned.on_permission(mode),
        }
    }

    /// The preflight's last steps, in the order a run takes them, once the plan's `parts` are
    /// assembled: the grants, the questions for missing inputs, the pending install, and the
    /// allowances, then the plan or the `preflight_failed` error as `into_outcome` says.
    pub(super) async fn finish(
        mut self,
        cx: &Context,
        config: Option<&Configuration>,
        parts: PlanParts,
        mode: PreflightMode,
    ) -> Result<Preflighted, OpError> {
        let agent = parts.agent.config_identity();
        self.settle_grants(cx, agent, mode)?;
        self.settle_inputs(cx, agent, config, mode).await?;
        self.install_pending(cx, mode).await?;
        self.record_allowances(cx, agent, mode).await?;
        self.into_outcome(cx, parts, mode)
    }

    /// The plan when no problem was found, else the `preflight_failed` error; in a dry run,
    /// what was planned with every problem.
    fn into_outcome(
        mut self,
        cx: &Context,
        parts: PlanParts,
        mode: PreflightMode,
    ) -> Result<Preflighted, OpError> {
        let pinned = self.pinned_base(&parts);
        self.problems
            .resolve_pinned(|step| pinned.takes(step.change).then(|| step.resolve(&pinned)));
        if mode == PreflightMode::DryRun {
            let pinned = if self.problems.rerun_works() {
                self.pinned_steps(&parts)
            } else {
                Vec::new()
            };
            let mut problems = self.problems.into_found();
            // A plan has no rerun, so a problem carries the pinned steps, unless they would fail
            // again. A harness's missing mode moves last with the runs in the modes it has, as
            // they end a run's error; otherwise the workspace inside the data directory carries
            // its pinned rerun, which already says `--workspace new`.
            let carrier = if self.pinned_harness.is_some() {
                if let Some(at) = problems
                    .iter()
                    .position(|(issue, _)| issue.code == IssueCode::PermissionModeUnavailable)
                {
                    let problem = problems.remove(at);
                    problems.push(problem);
                }
                IssueCode::PermissionModeUnavailable
            } else {
                IssueCode::WorkspaceInsideDataDir
            };
            if let Some((_, steps)) = problems.iter_mut().find(|(issue, _)| issue.code == carrier) {
                steps.extend(pinned);
            }
            return Ok(Preflighted::Dry(Box::new(DryPlan {
                instructions: instructions_of(parts.agent.package(), &parts.settings, &parts.added),
                added: parts.added,
                config: parts.config,
                digest: parts.agent.digest(),
                approval: parts.approval,
                workspace: parts.workspace,
                settings: parts.settings,
                identity: parts.identity,
                problems,
                interaction: parts.interaction,
                installation: self.installation,
                at_start: self.at_start,
                chosen_by: self.chosen_by,
                mcp: self.mcp,
                package: parts.agent.into_package(),
                harness: self.harness,
                backend: parts.backend,
                vm_at_start: parts.vm_at_start,
            })));
        }
        if self.problems.is_empty() {
            const FOUND: &str = "a check that finds no problem has found what it looked for";
            let harness = self.harness.expect(FOUND);
            let prompt = parts.prompt.expect(FOUND);
            refuse_command(Some(&harness), parts.interaction, Some(&prompt))?;
            let settings = parts.settings;
            let (ancestry, nested) = self.ancestry.expect(FOUND);
            let login_steps = LoginSteps::new(cx, harness.adapter, &settings);
            return Ok(Preflighted::Run(Box::new(RunPlan {
                agent: parts.agent,
                package_approval: parts.package_approval,
                harness,
                interaction: parts.interaction,
                permission: settings.permission.value,
                ancestry,
                nested,
                session: parts.session,
                workspace: parts.workspace.expect(FOUND),
                name: parts.name,
                prompt,
                model: settings.model.as_ref().map(|m| m.value.clone()),
                effort: settings.effort.as_ref().map(|e| e.value),
                provider: settings.provider.as_ref().map(|p| p.value.clone()),
                harness_args: settings
                    .harness_args
                    .iter()
                    .map(|arg| arg.value.clone())
                    .collect(),
                output_schema: parts.output_schema,
                config_file: self.config_file.map(Path::to_path_buf),
                env_remove: settings.removals.clone(),
                pinned: parts.pinned,
                config: parts.config,
                settings,
                added: parts.added,
                mcp: self.mcp,
                backend: parts.backend,
                login_steps,
            })));
        }
        let pinned = self.pinned_steps(&parts);
        Err(self.problems.into_error(&parts.subject, pinned))
    }
}
