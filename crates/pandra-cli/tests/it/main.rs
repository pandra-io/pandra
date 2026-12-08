//! The crate's integration tests, one module per area, built as one test binary.

// Cargo's lint table holds one level for all of a crate's targets, so the test binary sets its
// own: its commands clear their environment only through the shared builder.
#![warn(clippy::disallowed_methods)]

mod acp;
mod add_mcp;
mod agent;
mod agent_remove;
mod answer_tool;
mod background;
mod base;
mod common;
mod completion;
mod config;
mod config_add;
mod config_file;
mod config_mcp;
mod config_terminal;
mod config_unuse;
mod console;
// The Console key is read from a file on Linux only.
#[cfg(target_os = "linux")]
mod console_key;
mod detach;
mod dist;
mod distribution;
mod dry_run;
mod dry_run_fetch;
mod dry_run_mcp;
mod guest;
mod guild;
mod guild_preload;
mod guild_profile;
// Downloads come from a fake release bucket, which only builds with failure points accept.
#[cfg(feature = "failpoints")]
mod harness;
mod logs;
mod nested_detach;
mod plugins;
mod policy;
mod project;
mod project_hooks;
mod prune;
mod quest;
mod real_claude;
mod resume;
mod run;
mod run_hooks;
mod run_mcp;
#[path = "common/runs.rs"]
mod runs;
mod schema;
// Its fake MCP Registry is reached only through `PANDRA_TEST_MCP_REGISTRY`, which only builds with
// failure points read: without them the tests would query the real registry.
#[cfg(feature = "failpoints")]
mod search;
mod serve_mcp;
mod sessions;
mod show_agent;
mod skill;
mod sources;
mod sync;
mod system_prune;
mod tui;
mod tui_hook;
mod version;
mod vm_flags;
mod worktree;
