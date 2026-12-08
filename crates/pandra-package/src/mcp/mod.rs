//! MCP server definitions: methods, their ids, their inputs, and the rules that decide whether a
//! method can run (specification section 4).

pub mod bundle;
pub(crate) mod identity;
pub(crate) mod input;
pub(crate) mod method;
pub(crate) mod registry;
#[cfg(test)]
mod schema;
pub(crate) mod support;
pub(crate) mod template;
pub(crate) mod version;

pub(crate) use method::{McpError, McpServer};
pub(crate) use registry::{RegistryEntryError, verify_registry_entry};
pub(crate) use support::{
    Argument, Execution, InputFields, KeyValue, PackageExecution, RemoteExecution,
    is_oci_path_component, is_oci_tag,
};
pub(crate) use template::expand::{expand_package, expand_remote};
pub(crate) use template::{Expanded, Template};
pub(crate) use version::is_semver;
