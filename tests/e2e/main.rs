//! End to end: real `drover hub` process, raw HTTP, fake Herdr fixture.

mod agents;
mod artifacts;
mod authentication;
mod common;
mod doctor;
mod github;
mod history;
mod launch;
mod maps;
mod priority_workflows;
mod remote;
mod snapshot;
mod startup;
mod workspaces;
use remote::{cut_relays, launched_snapshot, remote, remote_launch, start_remote_hub, wait_host};
