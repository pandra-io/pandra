//! MCP servers outside the package: the MCP Registry client and its newest-version rule, the
//! npm and `PyPI` version lookups, and the compiler from Pandra's own server forms to the package
//! specification's `server.json` structures.

mod error;
mod native;
mod packages;
mod registry;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    error::RegistryError,
    native::command::{CommandServer, ExpandedCommand, compile_command},
    native::compile::{
        CompileError, MethodChoice, choose_method, compile_bundled, compile_native,
        compile_registry,
    },
    native::forms::{
        InputAdjustment, NativeForm, NativeInput, NativeServer, PackageKind, RemoteKind,
        check_package_version, is_input_name,
    },
    packages::{NPM_REGISTRY, PYPI_URL, PackageError, PackageLookup},
    registry::client::{
        DEFAULT_REGISTRY_URL, ListedServer, RegistryClient, RegistryEntry, SearchPage,
        VersionStatus, VersionSummary, is_registry_name, normalize_registry_url,
    },
    registry::newest::pick_newest,
};
