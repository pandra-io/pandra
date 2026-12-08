//! Command replacements (mcp.md, Command): a program the user names in the configuration, started
//! directly with its arguments and environment.

use std::collections::BTreeMap;
use std::str::FromStr as _;

use pandra_package::{
    EnvVarName, ExpandError, Expanded, InputProblem, InputValue, MAX_EXPANDED_BYTES, Template,
    Unsupported, expand_together,
};

use super::compile::CompileError;

/// A command replacement: a program the user names, started directly with its arguments and
/// environment. It is never a package method, so it never passes `support()` and no package can
/// carry one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandServer {
    /// The program: a name looked up on `PATH`, or an absolute path.
    pub program: String,
    /// The arguments, as templates as written.
    pub args: Vec<String>,
    /// The environment variables: each name and its template as written.
    pub env: Vec<(String, String)>,
}

/// A command replacement with its templates expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedCommand {
    /// The program, as the replacement names it.
    pub program: String,
    /// The arguments, as text.
    pub args: Vec<String>,
    /// The environment variables; a value may hold opaque pieces.
    pub env: Vec<(String, Expanded)>,
}

/// Checks a command replacement: `program` is not empty, and every argument and environment value
/// is a well-formed template, under an environment variable name.
///
/// # Errors
///
/// [`CompileError::Unsupported`] with [`Unsupported::Malformed`] for an empty program, and with an
/// [`InputProblem::MalformedTemplate`] for each malformed template.
pub fn compile_command(
    program: &str,
    args: &[String],
    env: &[(String, String)],
) -> Result<CommandServer, CompileError> {
    let mut problems = Vec::new();
    if program.trim().is_empty() {
        problems.push(Unsupported::Malformed("command".to_owned()));
    }
    for (name, _) in env {
        if EnvVarName::from_str(name).is_err() {
            problems.push(Unsupported::Malformed(format!("env.{name}")));
        }
    }
    for text in args.iter().chain(env.iter().map(|(_, text)| text)) {
        if let Err(error) = Template::parse(text) {
            problems.push(Unsupported::Input(InputProblem::MalformedTemplate {
                text: text.clone(),
                error,
            }));
        }
    }
    if !problems.is_empty() {
        return Err(CompileError::Unsupported(problems));
    }
    Ok(CommandServer {
        program: program.to_owned(),
        args: args.to_vec(),
        env: env.to_vec(),
    })
}

impl CommandServer {
    /// Expands every template with `values` and `workspace`; an argument must be text, while an
    /// environment value may hold an opaque piece. Arguments and environment values share the
    /// 1 MiB text budget, checked before allocation; opaque values are not counted.
    ///
    /// # Errors
    ///
    /// [`ExpandError::OpaqueOutsideEnvOrHeader`] for an opaque value in an argument, and the
    /// errors of [`expand_together`].
    ///
    /// # Panics
    ///
    /// When a template is malformed, which [`compile_command`] refuses.
    pub fn expand(
        &self,
        values: &BTreeMap<String, InputValue>,
        workspace: &str,
    ) -> Result<ExpandedCommand, ExpandError> {
        let templates: Vec<Template> = self
            .args
            .iter()
            .chain(self.env.iter().map(|(_, text)| text))
            .map(|text| Template::parse(text).expect("compile_command checked every template"))
            .collect();
        let mut expanded = expand_together(&templates, values, workspace)?.into_iter();
        let args = expanded
            .by_ref()
            .take(self.args.len())
            .map(Expanded::into_argument)
            .collect::<Result<_, _>>()?;
        let env = self
            .env
            .iter()
            .map(|(name, _)| name.clone())
            .zip(expanded)
            .collect();
        Ok(ExpandedCommand {
            program: self.program.clone(),
            args,
            env,
        })
    }

    /// The arguments written as [`Template::written`] writes them, which an allowed-server record
    /// compares: each value the user supplies is its placeholder `{name}`, a literal brace is
    /// doubled, and `${WORKSPACE}` is kept; together they share the 1 MiB text budget.
    ///
    /// # Errors
    ///
    /// [`ExpandError::TooLarge`] when they would pass the budget.
    ///
    /// # Panics
    ///
    /// When a template is malformed, which [`compile_command`] refuses.
    pub fn fixed_arguments(&self) -> Result<Vec<String>, ExpandError> {
        let mut total = 0_usize;
        self.args
            .iter()
            .map(|text| {
                let written = Template::parse(text)
                    .expect("compile_command checked every template")
                    .written();
                total = total.saturating_add(written.len());
                if total > MAX_EXPANDED_BYTES {
                    return Err(ExpandError::TooLarge {
                        len: total,
                        max: MAX_EXPANDED_BYTES,
                    });
                }
                Ok(written)
            })
            .collect()
    }
}
