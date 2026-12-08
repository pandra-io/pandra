//! `pandra init`, `build`, `add`, `remove`, and `lock`: the arguments and the requests they make;
//! [`text`] shows the results.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::builder::{OsStringValueParser, TypedValueParser as _};
use clap::error::ErrorKind;
use clap::{Args, CommandFactory as _, ValueHint};
use pandra_ops::{
    AddHookRequest, AddRequest, AddSource, BuildOutput, BuildRequest, ComponentSelector, GitRef,
    LockMode, LockRequest, LockRequestMode, LockfileMode, McpAdd, OpError, RemoveComponentsRequest,
    parse_mcp_input,
};
use pandra_package::{AgentName, ShownCommand, UnknownHookEvent};
use pandra_protocol::{CommandLine, ComponentKind, ErrorCode, LocalName};

use crate::args::{Cli, output_file};

mod text;

pub(crate) use pandra_ops::short_commit;
pub(crate) use text::{render_add, render_build, render_init, render_lock, render_remove};

/// The arguments of `pandra init`.
#[derive(Debug, Args)]
pub(crate) struct InitArgs {
    /// The agent name; derived from the directory's name by default.
    // A value that starts with `-` is taken as the name, so `--name --json` is an invalid name
    // rather than a missing value followed by the flag.
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) name: Option<AgentName>,
}

/// The arguments of `pandra build`.
#[derive(Debug, Args)]
pub(crate) struct BuildArgs {
    /// The project directory to build; the current directory when left out.
    #[arg(value_name = "PATH", value_hint = ValueHint::DirPath)]
    pub(crate) path: Option<PathBuf>,

    /// Set the agent's name; the agent's old name goes, and a package that had NAME loses it.
    #[arg(long, value_name = "NAME", conflicts_with = "output")]
    pub(crate) name: Option<LocalName>,

    /// Write the package to FILE instead of the store, replacing an existing file atomically.
    #[arg(
        short = 'o',
        long,
        value_name = "FILE",
        allow_hyphen_values = true,
        value_parser = OsStringValueParser::new().try_map(output_file),
    )]
    pub(crate) output: Option<PathBuf>,

    /// Bring pandra.lock up to date first.
    #[arg(long)]
    pub(crate) lock_update: bool,
}

/// The arguments of `pandra add`.
#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is a command-line flag that clap sets"
)]
pub(crate) struct AddArgs {
    /// A local path, a browser URL, a Git reference or URL, or an HTTPS URL.
    #[arg(
        value_name = "SOURCE",
        required_unless_present_any = ["git", "url", "mcp", "hook"],
        conflicts_with_all = ["git", "url", "mcp"]
    )]
    pub(crate) source: Option<String>,

    /// The member of an archive, or the path in a repository.
    #[arg(long, value_name = "PATH", conflicts_with = "mcp")]
    pub(crate) path: Option<String>,

    /// The skill to add from a source with several, by name or path; repeatable; '*' for all. With
    /// --plugin, a skill of the plugin to take, and no others.
    #[arg(long = "skill", value_name = "NAME", conflicts_with = "mcp")]
    pub(crate) skills: Vec<String>,

    /// Add the source as instructions, at the end of the list.
    #[arg(long, conflicts_with_all = ["prompt", "mcp", "skills"])]
    pub(crate) instructions: bool,

    /// Add the source as the prompt.
    #[arg(long, conflicts_with_all = ["mcp", "skills"])]
    pub(crate) prompt: bool,

    /// Add the source as a plugin, under the plugin's name, with every skill it has, only the skills --skill names, all but those --exclude-skill names, or the skills chosen on a terminal.
    #[arg(long, conflicts_with_all = ["instructions", "prompt", "mcp"])]
    pub(crate) plugin: bool,

    /// Build on this agent: a project by path or Git reference, or a package by OCI reference.
    #[arg(long, conflicts_with_all = ["plugin", "skills", "instructions", "prompt", "mcp"])]
    pub(crate) base: bool,

    /// A skill of the plugin to leave out; repeatable, or several separated by commas.
    #[arg(
        long = "exclude-skill",
        value_name = "NAME",
        requires = "plugin",
        conflicts_with_all = ["skills", "instructions", "prompt", "base", "mcp"],
        value_delimiter = ','
    )]
    pub(crate) exclude_skill: Vec<String>,

    /// Take none of the plugin's hooks, now or after an upgrade: write hooks = false.
    #[arg(long = "no-hooks", requires = "plugin")]
    pub(crate) no_hooks: bool,

    /// Add an MCP server: an MCP Registry name or a word to search for, npm:, pypi:, or oci: and a
    /// package, a URL, or the path of an MCP Bundle file ending in .mcpb.
    #[arg(long, value_name = "SERVER", conflicts_with_all = ["git", "url"])]
    pub(crate) mcp: Option<String>,

    /// The default execution method of an MCP Registry entry: a method id or its short form.
    #[arg(long, value_name = "ID", requires = "mcp", conflicts_with_all = ["source", "git", "url"])]
    pub(crate) method: Option<String>,

    /// The table name of the MCP server in pandra.toml.
    #[arg(long, value_name = "NAME", requires = "mcp", conflicts_with_all = ["source", "git", "url"])]
    pub(crate) name: Option<String>,

    /// A Git repository, written as the explicit form.
    #[arg(long, value_name = "URL", conflicts_with = "url")]
    pub(crate) git: Option<String>,

    /// The tag of --git.
    #[arg(long, value_name = "TAG", conflicts_with_all = ["branch", "rev", "url", "mcp"])]
    pub(crate) tag: Option<String>,

    /// The branch of --git.
    #[arg(long, value_name = "BRANCH", conflicts_with_all = ["rev", "url", "mcp"])]
    pub(crate) branch: Option<String>,

    /// The full commit of --git.
    #[arg(long, value_name = "COMMIT", conflicts_with_all = ["url", "mcp"])]
    pub(crate) rev: Option<String>,

    /// An HTTPS file or archive, written as the explicit form.
    #[arg(long, value_name = "URL")]
    pub(crate) url: Option<String>,

    /// The SHA-256 the download of --url must have.
    #[arg(long, value_name = "HEX", requires = "url", conflicts_with_all = ["source", "git", "mcp"])]
    pub(crate) sha256: Option<String>,

    /// Add a hook that runs FILE, a file of the project's hooks/ directory.
    #[arg(
        long,
        value_name = "FILE",
        requires = "event",
        conflicts_with_all = [
            "source", "path", "skills", "instructions", "prompt", "plugin", "base",
            "exclude_skill", "mcp", "git", "url"
        ]
    )]
    pub(crate) hook: Option<PathBuf>,

    /// The event the hook of --hook runs on, such as PostToolUse.
    #[expect(
        clippy::doc_markdown,
        reason = "the doc comment is the help text, which would show backticks as they are"
    )]
    #[arg(long, value_name = "EVENT", requires = "hook")]
    pub(crate) event: Option<String>,

    /// Which tools or sources run the hook of --hook, such as 'Edit|Write'.
    #[arg(long, value_name = "MATCHER", requires = "hook")]
    pub(crate) matcher: Option<String>,

    /// How long the hook of --hook may run, in seconds.
    #[arg(long, value_name = "SECONDS", requires = "hook")]
    pub(crate) timeout: Option<u32>,
}

/// The arguments of `pandra remove`.
#[derive(Debug, Args)]
pub(crate) struct RemoveArgs {
    /// The skill, by its SKILL.md name or the source it was added from, or a plugin by its key.
    #[arg(value_name = "NAME|SOURCE", conflicts_with_all = ["instructions", "prompt", "mcp", "plugin", "base"])]
    pub(crate) target: Option<String>,

    #[command(flatten)]
    pub(crate) component: ComponentArgs,

    /// The hooks that run FILE, a file of the project's hooks/ directory.
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = ["target", "instructions", "prompt", "mcp", "plugin", "base"]
    )]
    pub(crate) hook: Option<PathBuf>,
}

/// How a component other than a skill is selected, by `pandra remove` and by
/// `pandra lock --upgrade` alike.
#[derive(Debug, Args)]
pub(crate) struct ComponentArgs {
    /// Instructions, by their source or path.
    #[arg(long, value_name = "SOURCE", conflicts_with_all = ["prompt", "mcp", "plugin", "base"])]
    pub(crate) instructions: Option<String>,

    /// The prompt.
    #[arg(long, conflicts_with_all = ["mcp", "plugin", "base"])]
    pub(crate) prompt: bool,

    /// An MCP server, by its key in pandra.toml.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["plugin", "base"])]
    pub(crate) mcp: Option<String>,

    /// A plugin, by its key in pandra.toml.
    #[arg(long, value_name = "NAME", conflicts_with = "base")]
    pub(crate) plugin: Option<String>,

    /// The base.
    #[arg(long)]
    pub(crate) base: bool,
}

impl ComponentArgs {
    /// The component these options select, if any; clap lets at most one through.
    fn selector(&self) -> Option<ComponentSelector> {
        if self.base {
            Some(ComponentSelector::Base)
        } else if self.prompt {
            Some(ComponentSelector::Prompt)
        } else if let Some(plugin) = &self.plugin {
            Some(ComponentSelector::Plugin(plugin.clone()))
        } else if let Some(mcp) = &self.mcp {
            Some(ComponentSelector::McpServer(mcp.clone()))
        } else {
            self.instructions
                .clone()
                .map(ComponentSelector::Instructions)
        }
    }
}

/// The arguments of `pandra lock`.
#[derive(Debug, Args)]
pub(crate) struct LockArgs {
    /// Resolve every source again, or only the skill or plugin NAME or the component the options select.
    #[arg(
        long,
        value_name = "NAME",
        num_args = 0..=1,
        default_missing_value = "",
        conflicts_with = "check"
    )]
    pub(crate) upgrade: Option<String>,

    /// Change nothing; exit 1 when pandra.lock is stale or missing although required.
    #[arg(long)]
    pub(crate) check: bool,

    #[command(flatten)]
    pub(crate) component: ComponentArgs,
}

/// The request of `pandra build`: the store under the given name, or the file of `--output`, and
/// whether `pandra.lock` may change.
pub(crate) fn build_request(args: &BuildArgs) -> BuildRequest {
    let output = match &args.output {
        Some(file) => BuildOutput::File(file.clone()),
        None => BuildOutput::Store {
            name: args.name.clone(),
        },
    };
    BuildRequest {
        project: args.path.clone(),
        output,
        lockfile: if args.lock_update {
            LockfileMode::Update
        } else {
            LockfileMode::Frozen
        },
    }
}

/// Whether the value of `--mcp` names an MCP Bundle file: it ends in `.mcpb` in any letter case.
fn is_mcp_bundle(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes.len() >= ".mcpb".len()
        && bytes[bytes.len() - ".mcpb".len()..].eq_ignore_ascii_case(b".mcpb")
}

/// The request of `pandra add`.
pub(crate) fn add_request(args: &AddArgs) -> Result<AddRequest, OpError> {
    if let Some(input) = &args.mcp {
        let name = args
            .name
            .as_deref()
            .map(|name| {
                name.parse().map_err(|error: pandra_package::NameError| {
                    OpError::new(ErrorCode::UsageError, format!("--name: {error}"))
                })
            })
            .transpose()?;
        // A value that ends in `.mcpb` is a file before it is anything else.
        let source = if is_mcp_bundle(input) {
            if args.method.is_some() {
                return Err(OpError::new(
                    ErrorCode::UsageError,
                    "--method selects a method of an MCP Registry entry, which an MCP Bundle file is not",
                ));
            }
            AddSource::McpBundle {
                path: PathBuf::from(input),
                name,
            }
        } else {
            AddSource::Mcp(McpAdd {
                input: parse_mcp_input(input)?,
                method: args.method.clone(),
                name,
            })
        };
        return Ok(AddRequest {
            source,
            kind: ComponentKind::McpServer,
            skills: Vec::new(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        });
    }
    let kind = if args.plugin {
        ComponentKind::Plugin
    } else if args.base {
        ComponentKind::Base
    } else if args.instructions {
        ComponentKind::Instructions
    } else if args.prompt {
        ComponentKind::Prompt
    } else {
        ComponentKind::Skill
    };
    let git_ref = match (&args.tag, &args.branch, &args.rev) {
        (Some(tag), _, _) => Some(GitRef::Tag(tag.clone())),
        (_, Some(branch), _) => Some(GitRef::Branch(branch.clone())),
        (_, _, Some(rev)) => Some(GitRef::Rev(rev.clone())),
        _ => None,
    };
    let source = if let Some(url) = &args.git {
        AddSource::Git {
            url: url.clone(),
            path: args.path.clone(),
            git_ref,
        }
    } else if let Some(url) = &args.url {
        AddSource::Url {
            url: url.clone(),
            path: args.path.clone(),
            sha256: args.sha256.clone(),
        }
    } else {
        AddSource::Input {
            text: args.source.clone().unwrap_or_default(),
            path: args.path.clone(),
            git_ref,
        }
    };
    Ok(AddRequest {
        source,
        kind,
        skills: args.skills.clone(),
        exclude_skills: args.exclude_skill.clone(),
        no_hooks: args.no_hooks,
    })
}

/// The usage error of `pandra add --skill SOURCE` without a source, which shows the command that
/// adds the source: `--skill` names a skill inside the source, and skills are the default kind.
///
/// Only a value that holds `/` or `:`, or is `.` or `..`, is taken for a source, because a skill's
/// name has none of them; for a name, the missing source is the error clap reports.
pub(crate) fn skill_given_a_source(raw: &[OsString]) -> Option<clap::Error> {
    let matches = Cli::command()
        .ignore_errors(true)
        .try_get_matches_from(raw)
        .ok()?;
    let ("add", add) = matches.subcommand()? else {
        return None;
    };
    if ["source", "git", "url", "mcp"]
        .into_iter()
        .any(|id| add.contains_id(id))
    {
        return None;
    }
    let [value] = add.get_many::<String>("skills")?.collect::<Vec<_>>()[..] else {
        return None;
    };
    if !(value.contains(['/', ':']) || value == "." || value == "..") {
        return None;
    }
    // The command as given, with the source in place of `--skill SOURCE`.
    let mut line = vec!["pandra".to_owned()];
    let mut words = raw.iter().skip(1);
    while let Some(word) = words.next() {
        let word = word.to_str()?;
        if word == "--skill" {
            words.next();
            line.push(value.clone());
        } else if word.starts_with("--skill=") {
            line.push(value.clone());
        } else {
            line.push(word.to_owned());
        }
    }
    Some(crate::run::usage_error(
        "add",
        ErrorKind::MissingRequiredArgument,
        &format!(
            "--skill names a skill inside SOURCE, and SOURCE is missing\n  Skills are the default kind, so the source is given without --skill:\n    {}",
            ShownCommand(CommandLine::new(line).render())
        ),
    ))
}

/// The request of `pandra remove`.
pub(crate) fn remove_request(args: &RemoveArgs) -> RemoveComponentsRequest {
    let hook = args
        .hook
        .as_ref()
        .map(|file| ComponentSelector::Hook(file.to_string_lossy().into_owned()));
    let selector = hook
        .or_else(|| args.component.selector())
        .or_else(|| args.target.clone().map(ComponentSelector::Skill));
    RemoveComponentsRequest { selector }
}

/// The request of `pandra add --hook`, when `args` has `--hook`.
pub(crate) fn add_hook_request(args: &AddArgs) -> Result<Option<AddHookRequest>, OpError> {
    let Some(file) = &args.hook else {
        return Ok(None);
    };
    let event = args.event.as_deref().unwrap_or_default();
    let event = event.parse().map_err(|error: UnknownHookEvent| {
        OpError::new(ErrorCode::UsageError, format!("--event: {error}"))
    })?;
    Ok(Some(AddHookRequest {
        file: file.clone(),
        event,
        matcher: args.matcher.clone(),
        timeout: args.timeout,
    }))
}

/// The request of `pandra lock`.
pub(crate) fn lock_request(args: &LockArgs) -> Result<LockRequest, OpError> {
    let selector = args.component.selector();
    let mode = match (&args.upgrade, selector) {
        // `--upgrade` conflicts with `--check`, so a selector beside `--check` lands here too.
        (None, Some(_)) => {
            return Err(OpError::usage(
                "--instructions, --prompt, --mcp, --plugin, and --base select what --upgrade re-resolves",
            ));
        }
        _ if args.check => LockRequestMode::Check,
        (None, None) => LockRequestMode::Run(LockMode::Sync),
        (Some(name), Some(_)) if !name.is_empty() => {
            return Err(OpError::usage(
                "--upgrade takes a skill's NAME or one of --instructions, --prompt, --mcp, --plugin, and --base, not both",
            ));
        }
        (Some(_), Some(selector)) => LockRequestMode::Run(LockMode::Upgrade(Some(selector))),
        (Some(name), None) if name.is_empty() => LockRequestMode::Run(LockMode::Upgrade(None)),
        (Some(name), None) => LockRequestMode::Run(LockMode::Upgrade(Some(
            ComponentSelector::Skill(name.clone()),
        ))),
    };
    Ok(LockRequest { mode })
}
