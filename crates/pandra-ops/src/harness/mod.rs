//! `pandra harness`: managed harnesses, which Pandra downloads, checks, and
//! keeps under its data directory, and the pin that makes runs use one.

pub(crate) mod install;
pub(crate) mod login;
pub(crate) mod ls;
pub(crate) mod models;
pub(crate) mod offer;
pub(crate) mod pin;
pub(crate) mod registry;
pub(crate) mod rm;
pub(crate) mod select;

pub(crate) use install::configured_selection;
pub(crate) use install::{install_newest, install_version, newest_stable};
pub(crate) use offer::{InstallAnswer, InstallWhen, Offer, ask_install, may_offer, offer_install};
pub(crate) use registry::{
    RESERVED_ENV, adapter_for, credential_method, expanding_adapter, harness_defaults,
    harness_rules,
};
pub(crate) use rm::stop_pinning;
pub(crate) use select::{Ask, HARNESS_PLACEHOLDER, Implicit, installable, label, none_installed};
pub(crate) use select::{implicit_run_harness, listed_harness, missing_problem};
