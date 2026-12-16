//! One gateway serving several profiles (`gateway.multiplex_profiles`): which profiles the default
//! profile's gateway would serve, the `gateway.profile_routes` that send chats to another profile,
//! and the read-only plan `reformed gateway migrate --multiplex --dry-run` prints.
//!
//! Nothing here changes how the gateway runs: it still serves one profile a process. Everything
//! reads files only. No `.env` is loaded into the process environment, and credentials are
//! compared by keyed fingerprint and never printed.

mod credentials;
mod output;
mod plan;
mod routes;
mod served;
#[cfg(test)]
mod tests;

pub use credentials::{BotCredential, Fingerprints, BOT_CREDENTIALS};
pub use output::{PlanStatus, NOT_READ};
pub use plan::{plan_migration, MigrationPlan};
pub use routes::{match_profile_route, parse_profile_routes, ProfileRoute};
pub use served::{
    profile_is_parked, profile_is_standalone, profiles_to_serve, ServedSet, PARKED_MARKER,
};
