//! Helpers shared by the tests of several crates. Nothing here is shipped.

mod acp;
mod archive;
mod bins;
mod child;
mod fake_harness;
mod fake_registry;
mod fake_tool;
mod git;
mod guest_net;
mod harness_fixture;
mod layer;
mod missing_packages;
mod quest_file;
mod registry;
mod release_server;
mod root;
mod scenarios;
mod secret_absent;
mod store_tools;
mod temp_dir;
mod tls;
mod unknown_fields;
mod upload_pack;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    acp::{AcpClient, assert_valid_acp, assert_valid_acp_as, assert_valid_acp_response},
    archive::{TarEntry, tar_gz, zip_file},
    bins::workspace_bin,
    child::{CHILD_ENV, ChildTest, FileSizeLimit, limit_file_size},
    fake_harness::{
        Branch, Invocation, RECORD_SUFFIX, Record, SCENARIO_SUFFIX, Scenario, Step,
        SubstitutionError, Substitutions, matches,
    },
    fake_registry::{FakeRegistry, RegistryScenario, ScenarioEntry, github_server, slack_server},
    fake_tool::{FakeTool, ToolAnswer, ToolCall, ToolScenario},
    git::{GitFixture, git_command, git_env, git_vars, hermetic_env, link_git},
    guest_net::{DnsAnswer, GuestListener, GuestNet, GuestStream, socket_pair},
    harness_fixture::{HarnessFixture, INITIALIZED_ACK, MESSAGE_ACK, PROMPT_ACK},
    layer::{
        FifoLayer, LayerEntry, LayerKind, fifo_layer, gzip, layer_file, pax_record, tar_layer,
        zstd_frame,
    },
    missing_packages::MissingPackages,
    quest_file::{one_command_step, one_step, one_step_with_prompt, write_quest},
    registry::{FakeOciRegistry, RegistryAuth, TokenRequest},
    release_server::{FakeGithubRelease, FakeManifestRelease, FakeRelease, FakeReleaseServer},
    root::skip_as_root,
    secret_absent::{assert_secret_absent, files_holding},
    store_tools::{BW_VALUE, OP_VALUE, store_tool_scenario},
    temp_dir::TempDir,
    tls::{
        ConnectProxy, HttpRequest, HttpResponse, PlainServer, TEST_CA_PEM, TEST_SERVER_CERT_PEM,
        TlsServer, named_ca_pem, test_ca_file, test_server_config, tls_exchange,
    },
    unknown_fields::add_unknown_fields,
    upload_pack::UploadPack,
};
// `scenarios` names each builder it exports, so a new one is listed there alone.
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "re-exports the scenario builders' own list, so a new builder is listed there alone"
)]
pub use scenarios::*;
