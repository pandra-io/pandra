//! The crate's integration tests, one module per area, built as one test binary.

mod archive_read;
mod archive_write;
mod bundle;
mod conformance;
mod hex;
mod hooks;
mod layout;
mod manifest;
mod mcp_identity;
mod oci;
mod package;
#[path = "common/raw_tar.rs"]
mod raw_tar;
mod skill;
mod tree_from_directory;
#[path = "common/ustar.rs"]
mod ustar;
