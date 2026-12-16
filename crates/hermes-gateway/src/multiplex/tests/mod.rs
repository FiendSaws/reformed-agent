use std::fs;
use std::path::{Path, PathBuf};

use super::{plan_migration, MigrationPlan};

mod credentials;
mod plan;
mod routes;
mod served;

/// A Telegram-shaped token whose 6-character pieces appear in no word the plan prints.
const TOKEN: &str = "8841920077:QzXv-KpWj_RtYmLs9";

fn profile(root: &Path, name: &str, config: &str, env: &str) -> PathBuf {
    let home = root.join("profiles").join(name);
    fs::create_dir_all(&home).unwrap();
    if !config.is_empty() {
        fs::write(home.join("config.yaml"), config).unwrap();
    }
    if !env.is_empty() {
        fs::write(home.join(".env"), env).unwrap();
    }
    home
}

fn plan(root: &Path) -> MigrationPlan {
    plan_migration(root, &[], None).unwrap()
}

fn names(list: &[(String, PathBuf)]) -> Vec<&str> {
    list.iter().map(|(name, _)| name.as_str()).collect()
}
