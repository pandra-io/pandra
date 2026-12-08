//! The Agent Package Specification: package content, archives, manifests, and distribution forms.

mod archive;
mod digest;
mod display;
mod hex;
mod hook;
mod jcs;
mod layout;
mod manifest;
mod mcp;
mod names;
mod oci;
mod package;
mod path;
mod plugin_view;
mod skill;
mod source;
mod tree;
mod uri;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    archive::MAX_LINK_TARGET_BYTES,
    archive::read::{ArchiveError, Limits, MAX_BYTES, MAX_ENTRIES, PaxProblem},
    digest::{Digest, DigestError},
    display::{
        Escaped, LinkList, LogText, ShellCommand, ShownCommand, Untrusted, needs_escape,
        shell_command_escapes,
    },
    hex::{decode_lower_hex, is_full_commit, is_lower_hex, to_lower_hex},
    hook::{
        HOOKS_DIR, Hook, HookEvent, HookRun, MAX_HOOKS, MAX_MATCHER_BYTES, MAX_TIMEOUT_SECONDS,
        Matcher, MatcherError, UnknownHookEvent, check_matchers, hook_dir, hook_dir_digests,
    },
    jcs::{JcsError, MAX_JSON_BYTES, parse_canonical, to_canonical_vec},
    layout::{
        LayoutError, PackageFile, max_package_file_bytes, read_package_file, write_package_file,
    },
    manifest::{
        BaseProvenance, Component, Dependency, EnvDeclaration, FieldProblem, Manifest,
        ManifestError, Provenance, SCHEMA_0_1_0, SchemaVersion, SourceProvenance, UriKind,
        check_license, check_provenance_uri, check_version, is_relative_path, is_url_with_host,
    },
    mcp::bundle,
    mcp::identity::{Destination, Origin, ServerIdentity},
    mcp::input::{InputDecl, InputFormat, InputProblem},
    mcp::method::{
        BUNDLE_METHOD, BodyProblem, McpError, McpServer, Method, MethodBody, MethodId, RegistryRef,
    },
    mcp::registry::{RegistryEntryError, verify_registry_entry},
    mcp::support::{
        Argument, Execution, InputFields, KeyValue, PackageExecution, RegistryType,
        RemoteExecution, RemoteTransport, Support, Unsupported, is_oci_path_component, is_oci_tag,
        support,
    },
    mcp::template::expand::{
        bundle_command_line, bundle_fixed_arguments, check_bundle_fixed_arguments,
        check_fixed_arguments, expand_bundle, expand_package, expand_remote, fixed_arguments,
        shown_command_line, shown_url,
    },
    mcp::template::{
        ExpandError, Expanded, ExpandedPackage, ExpandedRemote, InputValue, MAX_EXPANDED_BYTES,
        Piece, Template, TemplateError, expand_together, is_header_text, is_https_or_loopback_http,
        matches_format, percent_encode,
    },
    mcp::version::{is_npm_version, is_pep440, is_semver},
    names::{
        AgentName, EnvVarName, NameError, NameKind, Namespace, ServerName, SkillName, SkillRef,
        qualified_skill_name,
    },
    oci::{
        ARTIFACT_TYPE, CONFIG_MEDIA_TYPE, Descriptor, LAYER_MEDIA_TYPE, MANIFEST_MEDIA_TYPE,
        MAX_OCI_MANIFEST_BYTES, OciArtifact, OciError, OciManifest, RECOGNIZED_GIT_HOSTS,
        parse_manifest, verify,
    },
    package::{
        INSTRUCTIONS, Package, PackageError, is_license_file_name, is_license_text_name,
        namespaced_path,
    },
    path::{PackagePath, PathError, PathProblem, file_system_key, hfs_key},
    plugin_view::{mcp_json, plugin_json},
    skill::{
        SkillError, SkillFrontMatter, front_matter_has_key, front_matter_string,
        skill_front_matter, skill_name, strip_hooks,
    },
    source::{ListedEntry, ListedKind, Listing, Materialized},
    tree::{EntryKind, File, FileMode, MAX_FILE_BYTES, Node, Tree, TreeError},
    uri::{is_dns_label, is_scheme, oci_uri},
};

/// The JSON Schema of `agent.json` for specification version 0.1.0, exactly the committed
/// `schema/0.1.0/agent.schema.json`; its URL is [`SCHEMA_0_1_0`].
pub const SCHEMA_0_1_0_JSON: &str = include_str!("../schema/0.1.0/agent.schema.json");
