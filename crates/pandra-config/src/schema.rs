//! The JSON Schema of `config.toml`, for editors and agents that validate the file.
//!
//! It is generated from a model of the file as TOML writes it, not from the parsed
//! [`Configuration`](crate::Configuration), which carries locations and resolved paths. The model's
//! comments are the descriptions editors show, so each is one line.

use schemars::Schema;
use serde_json::Value;

use crate::CONFIG_TOML_SCHEMA_URL;

/// The model of the file as TOML writes it.
mod file {
    #![expect(
        dead_code,
        reason = "the model only describes the file to schemars and is never built"
    )]

    use std::collections::BTreeMap;

    use pandra_protocol::{MemorySize, NetworkPreset};
    use schemars::JsonSchema;

    use serde_json::Value;

    use super::one_of;

    /// The user's configuration file.
    #[derive(JsonSchema)]
    #[schemars(title = "config.toml", rename_all = "kebab-case", deny_unknown_fields)]
    pub(super) struct ConfigFile {
        /// Values for every run that nothing narrower sets.
        defaults: Option<DefaultsFile>,
        /// Named choices of a harness with its provider, model, effort, arguments, and credential.
        #[schemars(extend("propertyNames" = {"pattern": "^[a-z0-9][a-z0-9-]{0,63}$"}))]
        targets: Option<BTreeMap<String, TargetFile>>,
        /// Settings of each harness, and whether missing versions are downloaded.
        harnesses: Option<HarnessesFile>,
        /// The program that starts MCP servers of each kind, by its name.
        runners: Option<BTreeMap<String, String>>,
        /// How the console behaves.
        console: Option<ConsoleFile>,
        /// Limits of runs started by agents.
        nested: Option<NestedFile>,
        /// The fnox program Pandra runs for 1Password, Bitwarden, and AWS Secrets Manager.
        fnox: Option<FnoxFile>,
        /// Logical secrets, by name: where each value comes from.
        #[schemars(extend("propertyNames" = {"pattern": "^[a-z0-9][a-z0-9-]{0,63}$"}))]
        secrets: Option<BTreeMap<String, SecretFile>>,
        /// MCP configurations, by name.
        #[schemars(extend("propertyNames" = {"pattern": "^[a-z0-9][a-z0-9-]{0,63}$"}))]
        mcp: Option<BTreeMap<String, McpFile>>,
        /// The VM of every run on the VM backend.
        vm: Option<VmFile>,
        /// The network rules of every agent's runs on the VM backend.
        policy: Option<PolicyFile>,
        /// Settings of each agent, by its identity.
        agents: Option<BTreeMap<String, AgentFile>>,
        /// Written by Pandra: what each agent's servers were allowed to receive, and where it goes.
        allowed_servers: Option<BTreeMap<String, ServerRecords>>,
    }

    /// One agent's server records, by server name, each kept as written.
    type ServerRecords = BTreeMap<String, BTreeMap<String, Value>>;

    /// Values for every run that nothing narrower sets.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct DefaultsFile {
        /// The target of runs that name none.
        target: Option<String>,
        /// How much the harness may do without asking.
        permission_mode: Option<PermissionMode>,
        /// Whether agents' hooks run; `true` when unset.
        hooks: Option<bool>,
        /// Where runs run: on the host as the user by default, or in a microVM.
        backend: Option<Backend>,
        /// Variables for every run on every harness, literal values only.
        #[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"}))]
        env: Option<BTreeMap<String, String>>,
        /// The sources of instructions added to every agent's runs; none by default.
        instruction_sources: Option<InstructionSources>,
        /// The sources of skills added to every agent's runs; none by default.
        skill_sources: Option<SkillSources>,
        /// The skills whose whole `SKILL.md` goes into every agent's instructions, each a skill's
        /// name or `namespace:name`; none by default.
        preload_skills: Option<Vec<String>>,
    }

    /// The sources of the instructions Pandra adds to runs, each at most once; `[]` for none.
    #[derive(JsonSchema)]
    #[schemars(extend("uniqueItems" = true))]
    struct InstructionSources(Vec<InstructionSource>);

    /// A source of the instructions Pandra adds to runs.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    enum InstructionSource {
        /// The `AGENTS.md` beside the configuration file.
        Pandra,
        /// The harness's user-level instruction files in the home directory.
        Home,
        /// The instruction files of the repository the workspace is in.
        Repo,
        /// Pandra's built-in text on when to load skills.
        #[schemars(rename = "skill-guide")]
        SkillGuide,
    }

    /// The sources of the skills Pandra adds to runs, each at most once; `[]` for none.
    #[derive(JsonSchema)]
    #[schemars(extend("uniqueItems" = true))]
    struct SkillSources(Vec<SkillSource>);

    /// A source of the skills Pandra adds to runs; a repository's skills are not a source.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    enum SkillSource {
        /// The `skills/` beside the configuration file.
        Pandra,
        /// The harness's user-level skills in the home directory.
        Home,
    }

    /// How much the harness may do without asking.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case")]
    enum PermissionMode {
        /// The harness's own automatic mode.
        Auto,
        /// Every permission check is skipped.
        Bypass,
        /// Only what the harness counts as changing nothing runs; anything else is denied without
        /// asking.
        ReadOnly,
    }

    /// How an agent's instructions reach the harness.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    enum InstructionsMode {
        /// Added to the harness's built-in instructions.
        Append,
        /// In place of the harness's built-in instructions.
        Replace,
    }

    /// A harness.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case")]
    enum Harness {
        /// Claude Code.
        ClaudeCode,
        /// Codex.
        Codex,
        /// Pi.
        Pi,
        /// Antigravity CLI.
        Antigravity,
    }

    /// How much reasoning a run asks the model for.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    enum Effort {
        /// The least reasoning.
        Low,
        /// A moderate amount.
        Medium,
        /// More than the harness's default.
        High,
        /// Nearly the most.
        Xhigh,
        /// The most the model offers.
        Max,
    }

    /// A harness with its provider, model, effort, arguments, and credential.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct TargetFile {
        /// The harness the target runs.
        harness: Harness,
        /// The model provider, one the harness offers.
        provider: Option<String>,
        /// The model.
        model: Option<String>,
        /// The reasoning effort.
        effort: Option<Effort>,
        /// Arguments added to the harness's command line.
        args: Option<Vec<String>>,
        /// Variables for runs with this target; a secret in one of the harness's credential
        /// variables is the target's credential.
        #[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"}))]
        env: Option<BTreeMap<String, ValueSourceFile>>,
        /// What the harness may reach outside the run, by Pandra's names.
        harness_features: Option<Vec<String>>,
    }

    /// A logical secret by name.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct SecretRef {
        /// The name of a secret under `[secrets]`.
        #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9-]{0,63}$"))]
        secret: String,
    }

    /// A value: the text itself, or a logical secret.
    #[derive(JsonSchema)]
    #[schemars(untagged, transform = one_of)]
    enum ValueSourceFile {
        /// The text itself.
        Literal(String),
        /// A logical secret.
        Secret(SecretRef),
    }

    /// An MCP configuration: input values, another method, or a replacement of the server by a
    /// package (`package`, `name`, `version`), a remote (`url`), or a program (`command`).
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct McpFile {
        /// The value of each input: the text itself, or a logical secret.
        inputs: Option<BTreeMap<String, McpInputFile>>,
        /// Another execution method of the server, by identifier or short form.
        method: Option<String>,
        /// The package type of a replacement.
        package: Option<PackageKind>,
        /// The package name of a replacement.
        name: Option<String>,
        /// The exact version of a package replacement.
        version: Option<String>,
        /// Arguments of a package or command replacement, with `{input}` placeholders.
        args: Option<Vec<String>>,
        /// Variables of a package or command replacement, with `{input}` placeholders.
        #[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"}))]
        env: Option<BTreeMap<String, String>>,
        /// The URL of a remote replacement.
        url: Option<String>,
        /// The transport of a remote replacement.
        transport: Option<Transport>,
        /// Headers of a remote replacement, with `{input}` placeholders.
        headers: Option<BTreeMap<String, String>>,
        /// The program of a command replacement: a name on `PATH` or a path.
        #[schemars(length(min = 1))]
        command: Option<String>,
    }

    /// The value of an MCP input: the text itself, or a logical secret with an optional header
    /// template.
    #[derive(JsonSchema)]
    #[schemars(untagged, transform = one_of)]
    enum McpInputFile {
        /// The text itself.
        Literal(String),
        /// A logical secret.
        Secret(SecretWithFormat),
    }

    /// A logical secret by name, with the template of a whole header value.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct SecretWithFormat {
        /// The name of a secret under `[secrets]`.
        #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9-]{0,63}$"))]
        secret: String,
        /// The header value with `{}` where the secret goes, such as `Bearer {}`.
        #[schemars(regex(pattern = r"^[^{}]*\{\}[^{}]*$"))]
        format: Option<String>,
    }

    /// The package type of a replacement.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    enum PackageKind {
        /// An npm package.
        Npm,
        /// A `PyPI` project.
        Pypi,
        /// An OCI image.
        Oci,
    }

    /// The transport of a remote replacement.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case")]
    enum Transport {
        /// Streamable HTTP, the default.
        StreamableHttp,
        /// Server-sent events.
        Sse,
    }

    /// Settings of each harness.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct HarnessesFile {
        /// Whether a missing harness version is downloaded when a run needs it.
        downloads: Option<Downloads>,
        /// Claude Code.
        claude_code: Option<HarnessFile>,
        /// Codex.
        codex: Option<HarnessFile>,
        /// Pi.
        pi: Option<HarnessFile>,
        /// Antigravity CLI.
        antigravity: Option<HarnessFile>,
    }

    /// Whether a missing harness version is downloaded.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    enum Downloads {
        /// When a run needs it.
        Automatic,
        /// Only by `pandra harness install`.
        Manual,
    }

    /// Settings of one harness.
    #[derive(JsonSchema)]
    #[schemars(
        rename_all = "kebab-case",
        deny_unknown_fields,
        extend("not" = {"required": ["version", "path"]})
    )]
    struct HarnessFile {
        /// The pinned version Pandra installs and runs.
        version: Option<String>,
        /// The program to run instead of an installed version.
        path: Option<String>,
        /// Variables for every run of the harness, literal values only.
        #[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"}))]
        env: Option<BTreeMap<String, String>>,
        /// Settings merged into the harness's own settings file.
        settings: Option<BTreeMap<String, Value>>,
        /// Whether credentials reach the harness as placeholders the secret proxy replaces.
        secret_proxy: Option<bool>,
        /// The permission mode of the harness's runs, under an agent's and over the defaults'.
        permission_mode: Option<PermissionMode>,
    }

    /// How the console behaves.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct ConsoleFile {
        /// Whether the console reads the mouse.
        mouse: Option<bool>,
    }

    /// Where runs run.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    enum Backend {
        /// On the host, as the user.
        Host,
        /// In a Linux microVM of the run's own.
        Vm,
    }

    /// The VM of every run on the VM backend.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct VmFile {
        /// The OCI reference of the image the VM's disk is made from, with a tag or a digest.
        image: Option<String>,
        /// The VM's CPUs.
        #[schemars(range(min = 1, max = 1000))]
        cpus: Option<u32>,
        /// The VM's memory, in MiB or GiB, such as `"8GiB"`.
        memory: Option<MemorySize>,
        /// A local kernel image to boot instead of the pinned download.
        kernel: Option<String>,
        /// A local Linux build of Pandra to run in the guest instead of the one downloaded from Pandra's release.
        guest: Option<String>,
        /// Guest ports published on the host's 127.0.0.1, each `[HOST_PORT:]GUEST_PORT`.
        ports: Option<Vec<Port>>,
        /// Tokens for named hosts, by name, which the run's proxy injects on the host.
        tokens: Option<BTreeMap<String, TokenFile>>,
    }

    /// A token for named hosts: the guest holds a placeholder, which the run's proxy replaces
    /// with the secret's value in an `Authorization` header sent to one of the hosts.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct TokenFile {
        /// The logical secret that holds the token.
        secret: String,
        /// The host names it goes to, on port 443, each without a port.
        #[schemars(length(min = 1))]
        hosts: Vec<String>,
        /// A variable of the guest that holds the placeholder.
        env: Option<String>,
    }

    /// A guest port published on the host's loopback, `[HOST_PORT:]GUEST_PORT`.
    #[derive(JsonSchema)]
    #[schemars(transparent)]
    struct Port(#[schemars(regex(pattern = "^([0-9]{1,5}:)?[0-9]{1,5}$"))] String);

    /// The network rules of VM runs.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct PolicyFile {
        /// The preset the rules start from.
        network_preset: Option<NetworkPreset>,
        /// Destinations added to the preset, each `HOST[:PORT]`, `*.DOMAIN[:PORT]`, or `localhost:PORT`.
        allow_hosts: Option<Vec<String>>,
    }

    /// The VM of one agent's runs on the VM backend.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct AgentVmFile {
        /// The OCI reference of the image the VM's disk is made from, with a tag or a digest.
        image: Option<String>,
        /// The VM's CPUs.
        #[schemars(range(min = 1, max = 1000))]
        cpus: Option<u32>,
        /// The VM's memory, in MiB or GiB, such as `"8GiB"`.
        memory: Option<MemorySize>,
        /// Guest ports published on the host's 127.0.0.1, after those of `[vm]`.
        ports: Option<Vec<Port>>,
        /// Tokens for named hosts, by name, beside those of `[vm]`; a name in both is this one.
        tokens: Option<BTreeMap<String, TokenFile>>,
    }

    /// Limits of runs started by agents.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct NestedFile {
        /// How deep agents may start agents.
        #[schemars(range(min = 0, max = 1000))]
        max_depth: Option<u32>,
    }

    /// The fnox program.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct FnoxFile {
        /// The program to run instead of the pinned download.
        path: Option<String>,
    }

    /// Where a logical secret's value comes from: exactly one source.
    #[derive(JsonSchema)]
    #[schemars(untagged, transform = one_of)]
    enum SecretFile {
        /// A 1Password field.
        OnePassword(OnePasswordSecret),
        /// A Bitwarden item, or one field of it.
        Bitwarden(BitwardenSecret),
        /// An item of the OS keychain.
        Keychain(KeychainSecret),
        /// An environment variable.
        Env(EnvSecret),
        /// A file, read whole.
        File(FileSecret),
        /// An AWS Secrets Manager secret.
        Aws(AwsSecret),
        /// A shell command whose standard output is the value.
        Command(CommandSecret),
    }

    /// A 1Password field.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct OnePasswordSecret {
        /// An `op://` secret reference, or a table with it and the account.
        #[schemars(rename = "1password")]
        one_password: OnePasswordRef,
    }

    /// An `op://` secret reference, alone or with its account.
    #[derive(JsonSchema)]
    #[schemars(untagged, transform = one_of)]
    enum OnePasswordRef {
        /// The reference.
        Reference(String),
        /// The reference and the account.
        WithAccount(OnePasswordAccount),
    }

    /// An `op://` secret reference and the account it is in.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct OnePasswordAccount {
        /// The `op://` secret reference.
        reference: String,
        /// The 1Password account, when not the default.
        account: Option<String>,
    }

    /// A Bitwarden item, or one field of it.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct BitwardenSecret {
        /// `ITEM`, or `ITEM/FIELD`.
        bitwarden: String,
    }

    /// An item of the OS keychain.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct KeychainSecret {
        /// The item's service and account.
        keychain: KeychainItem,
    }

    /// The service and account of a keychain item that Pandra stored.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct KeychainItem {
        /// The service: always `pandra`, since Pandra reads only the items it stores; another
        /// program's item is read with a `command` source.
        service: String,
        /// The account.
        account: String,
    }

    /// An environment variable.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct EnvSecret {
        /// The variable's name.
        env: String,
    }

    /// A file, read whole.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct FileSecret {
        /// The path, relative to this file's directory or starting with `~/`.
        file: String,
    }

    /// An AWS Secrets Manager secret.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct AwsSecret {
        /// The secret's ARN, or a table with its name and region.
        aws_secrets_manager: AwsRef,
        /// The AWS profile, when not the default.
        profile: Option<String>,
        /// The key of the secret's JSON object whose value is the value.
        json_key: Option<String>,
    }

    /// An AWS secret's ARN, or its name and region.
    #[derive(JsonSchema)]
    #[schemars(untagged, transform = one_of)]
    enum AwsRef {
        /// The ARN.
        Arn(#[schemars(regex(pattern = "^arn:"))] String),
        /// The name and region.
        Named(AwsNamed),
    }

    /// An AWS secret's name and region.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct AwsNamed {
        /// The secret's name.
        name: String,
        /// The region it is in.
        region: String,
    }

    /// A shell command whose standard output is the value.
    #[derive(JsonSchema)]
    #[schemars(deny_unknown_fields)]
    struct CommandSecret {
        /// The command line `/bin/sh -c` runs.
        command: String,
    }

    /// Settings of one agent.
    #[derive(JsonSchema)]
    #[schemars(rename_all = "kebab-case", deny_unknown_fields)]
    struct AgentFile {
        /// The target the agent runs with.
        target: Option<String>,
        /// How much the harness may do without asking.
        permission_mode: Option<PermissionMode>,
        /// Whether the agent's hooks run, instead of `hooks` in `[defaults]`.
        hooks: Option<bool>,
        /// Whether the agent's instructions replace the harness's built-in instructions.
        instructions_mode: Option<InstructionsMode>,
        /// Where the agent's runs run, instead of the backend in `[defaults]`.
        backend: Option<Backend>,
        /// The VM of the agent's runs on the VM backend, each key over the one in `[vm]`.
        vm: Option<AgentVmFile>,
        /// The agent's network rules: `network-preset` over the one in `[policy]`, `allow-hosts` after.
        policy: Option<PolicyFile>,
        /// Variables for the agent's runs.
        #[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"}))]
        env: Option<BTreeMap<String, ValueSourceFile>>,
        /// The MCP configuration each of the agent's servers uses.
        mcp: Option<BTreeMap<String, String>>,
        /// The sources of instructions added to the agent's runs, instead of those in `[defaults]`.
        instruction_sources: Option<InstructionSources>,
        /// The sources of skills added to the agent's runs, instead of those in `[defaults]`.
        skill_sources: Option<SkillSources>,
        /// The skills whose whole `SKILL.md` goes into the agent's instructions, instead of those in
        /// `[defaults]`.
        preload_skills: Option<Vec<String>>,
    }
}

/// Says that exactly one variant matches: the variants of the file's alternatives never overlap.
fn one_of(schema: &mut Schema) {
    if let Some(variants) = schema.remove("anyOf") {
        schema.insert("oneOf".into(), variants);
    }
}

/// Returns the JSON Schema of `config.toml`, draft 2020-12, identified by its `v0` URL.
///
/// # Panics
///
/// Never in practice: a generated schema is always JSON.
pub fn configuration_schema() -> Value {
    pandra_protocol::toml_schema::<file::ConfigFile>(CONFIG_TOML_SCHEMA_URL)
}
