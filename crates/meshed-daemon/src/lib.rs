// Share the disposable integration fixtures with unit tests.
#[cfg(test)]
extern crate self as meshed_daemon;

pub mod ipc;
pub mod registry;

pub mod status;

pub mod queue;

pub mod scheduler;

pub mod operations;

pub mod actor;

pub mod migration;

pub mod recovery;

pub mod backup;
pub mod ownership;

pub mod provider;

pub mod activation;

pub mod provision;

pub mod enrollment;

pub mod delivery;

mod sync_cycle;
pub mod watch;

pub mod history;
pub mod recovery_export;

pub mod restore;

pub mod isolation;
