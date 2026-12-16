use serde_json::{json, Value};

use super::plan::MigrationPlan;

/// What the plan cannot see, printed with every result.
pub const NOT_READ: &str = "Read: each profile's config.yaml and .env. Not read: service units, \
the environment a gateway starts in and a .env in the folder it starts from, so a credential set \
only there is not compared.";

/// How the plan ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanStatus {
    /// No blockers and nothing unresolved in the files read.
    Clean,
    /// No blockers, but a credential could not be checked.
    Unresolved,
    /// At least one blocker.
    Blocked,
}

impl PlanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Unresolved => "unresolved",
            Self::Blocked => "blocked",
        }
    }

    /// The command's exit status: 0 clean, 3 unresolved, 4 blocked.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Clean => 0,
            Self::Unresolved => 3,
            Self::Blocked => 4,
        }
    }
}

impl MigrationPlan {
    pub fn status(&self) -> PlanStatus {
        if !self.blockers.is_empty() {
            PlanStatus::Blocked
        } else if !self.unresolved.is_empty() {
            PlanStatus::Unresolved
        } else {
            PlanStatus::Clean
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "dry_run": true,
            "status": self.status().as_str(),
            "multiplex_profiles": self.multiplex_profiles,
            "served": self.served,
            "standalone": self.standalone,
            "parked": self.parked,
            "blockers": self.blockers,
            "unresolved": self.unresolved,
            "notices": self.notices,
            "not_read": NOT_READ,
        })
    }

    pub fn render(&self) -> String {
        let names = |list: &[String]| {
            if list.is_empty() {
                "none".to_string()
            } else {
                list.join(", ")
            }
        };
        let mut out = format!(
            "Multi-profile gateway plan (dry run: nothing was changed)\n\
             gateway.multiplex_profiles: {}\n\
             Served by the default profile's gateway: {}\n\
             Standalone (keep their own gateway): {}\n\
             Parked: {}\n",
            if self.multiplex_profiles { "on" } else { "off" },
            names(&self.served),
            names(&self.standalone),
            names(&self.parked),
        );
        for (title, items) in [
            ("Blockers", &self.blockers),
            ("Unresolved", &self.unresolved),
            ("Notices", &self.notices),
        ] {
            if !items.is_empty() {
                out.push_str(&format!("\n{title}:\n"));
                for item in items {
                    out.push_str(&format!("  - {item}\n"));
                }
            }
        }
        let status = self.status();
        out.push_str(&format!(
            "\nResult: {} (exit {})\n{NOT_READ}\n",
            status.as_str(),
            status.exit_code()
        ));
        out
    }
}
