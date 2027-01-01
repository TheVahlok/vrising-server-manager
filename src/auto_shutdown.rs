mod clock;
mod health;
mod scheduler;
mod spec;
#[cfg(test)]
mod tests;

use crate::manager::ManagerError;

pub(crate) fn invalid(message: impl Into<String>) -> ManagerError {
    ManagerError::Invalid(message.into())
}

pub use health::{RconFixOutcome, check_rcon_now, prepare_rcon_fix, rcon_health_info};
pub use scheduler::{cancel, cancel_all_for_exit, schedule, spawn_scheduler};
pub use spec::{Entry, RconHealth, entry_info, load_entries, persist_entries};
