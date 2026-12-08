//! The crate's integration tests, one module per area, built as one test binary.

// Cargo's lint table holds one level for all of a crate's targets, so the test binary sets its
// own: its commands clear their environment only through the shared builder.
#![warn(clippy::disallowed_methods)]

mod add_mcp;
mod add_mcp_choose;
mod add_mcpb;
mod added_in_runs;
mod agent;
mod agent_holders;
mod agent_ls;
mod agent_names;
mod agent_remote;
mod agent_sessions;
mod agent_settings;
mod answer_tool;
mod approval;
mod auth;
mod base;
mod build;
mod common;
mod config_agent_store;
mod config_apply;
mod config_common;
mod config_console;
mod config_edit;
mod config_list;
mod config_load;
mod config_mcp;
mod config_secret;
mod config_set;
mod config_show;
mod config_show_agent;
mod config_target;
mod config_unset;
mod config_writers;
// The Console key is read from a file on Linux only.
#[cfg(target_os = "linux")]
mod console_key;
mod control;
mod conversation;
mod detach;
mod diff;
mod dry_run;
mod edit;
mod edit_hook;
mod guild;
mod harness;
mod harness_select;
mod headless;
mod input_prompt_run;
mod inspect;
mod lock;
mod lock_format;
mod logs;
mod mcp_grants;
mod mcp_search;
mod nested_detach;
mod nested_secrets;
mod owners;
mod plugin;
// Starts the test guest, a real `sshd -i`, which runs on Linux only.
#[cfg(target_os = "linux")]
mod policy;
mod preflight;
mod preflight_settings;
mod project;
mod prune;
mod pull;
mod pull_git;
mod pull_oci;
mod push;
mod quest;
mod quest_workspace;
mod remote;
mod remove;
mod remove_unreadable;
mod remove_vm;
mod resume;
mod run;
mod run_antigravity;
mod run_approval;
mod run_codex;
mod run_pi;
mod schema;
mod scripted_prompter;
mod secrets_in_runs;
mod server_block;
mod session_commands;
mod session_send;
mod session_stop;
mod session_wait;
mod setup;
mod setup_common;
mod skill;
mod skill_in_runs;
mod skill_report;
mod store;
mod sync;
mod system_prune;
mod target_credentials;
mod target_secret_question;
mod tui;
mod unreadable;
// Starts the test guest, a real `sshd -i`, which runs on Linux only.
#[cfg(target_os = "linux")]
mod vm_canary;
// Starts the test guest, a real `sshd -i`, which runs on Linux only.
#[cfg(target_os = "linux")]
mod vm_credentials;
mod vm_disk;
// Starts the test guest, a real `sshd -i`, which runs on Linux only.
#[cfg(target_os = "linux")]
mod vm_git;
// Starts the test guest, a real `sshd -i`, which runs on Linux only.
#[cfg(target_os = "linux")]
mod vm_login;
// Starts the test guest, a real `sshd -i`, which runs on Linux only.
#[cfg(target_os = "linux")]
mod vm_network;
mod vm_plan;
mod vm_preflight;
mod vm_run;
// Starts the test guest, a real `sshd -i`, which runs on Linux only.
#[cfg(target_os = "linux")]
mod vm_skills;
// Starts the test guest, a real `sshd -i`, which runs on Linux only.
#[cfg(target_os = "linux")]
mod vm_tokens;
mod vm_tui;
mod worktree;
mod worktree_identity;
