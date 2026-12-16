use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::credentials::{
    accepts_env_token, credentials, read_profile, Fingerprints, ProfileFiles, BOT_CREDENTIALS,
};
use super::routes::parse_route;
use super::served::{profile_is_parked, profiles_to_serve, ServedSet, PARKED_MARKER};

/// `reformed gateway migrate --multiplex --dry-run`: what serving every profile from the default
/// profile's gateway would do. Profiles are named and credentials are named by key, never value.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MigrationPlan {
    /// `gateway.multiplex_profiles` in the default profile's `config.yaml`.
    pub multiplex_profiles: bool,
    pub served: Vec<String>,
    pub standalone: Vec<String>,
    pub parked: Vec<String>,
    /// Faults that would break a profile's bots after migrating.
    pub blockers: Vec<String>,
    /// Credentials the plan could not compare.
    pub unresolved: Vec<String>,
    pub notices: Vec<String>,
}

/// Which profile first held each `(platform, credential fingerprint)`.
type Holders<'a> = BTreeMap<(&'static str, u64), &'a str>;

/// Plans migrating the profiles under `root` (the default profile's home), writing nothing.
///
/// `launch_keys` names the [`super::BOT_CREDENTIALS`] keys set in the environment the caller runs in,
/// and `managed` the administrator-managed settings folder, if there is one. The plan reads
/// neither, so each is listed as unresolved. An error is returned only when `profiles/` exists
/// but cannot be listed.
pub fn plan_migration(
    root: &Path,
    launch_keys: &[&str],
    managed: Option<&Path>,
) -> std::io::Result<MigrationPlan> {
    let set = profiles_to_serve(root)?;
    let mut plan = new_plan(&set);
    let (default, named) = set.served.split_first().expect("default is always served");
    let mut named: Vec<&(String, PathBuf)> = named
        .iter()
        .chain(&set.standalone)
        .chain(&set.parked)
        .collect();
    named.sort();
    let fingerprints = Fingerprints::random();
    let mut holders = Holders::new();
    for (name, home) in std::iter::once(default).chain(named) {
        note_unread_files(name, home, &mut plan.unresolved);
        let Some(files) = read_profile(name, home, &mut plan.blockers) else {
            continue;
        };
        check_profile(name, home, &files, launch_keys, &mut plan);
        claim_credentials(name, &files, &fingerprints, &mut holders, &mut plan);
    }
    if let Some(managed) = managed {
        plan.unresolved.push(format!(
            "administrator-managed settings in {} can set credentials for every profile, and \
             the dry run does not read them",
            managed.display()
        ));
    }
    Ok(plan)
}

/// The plan's profile lists, with a notice for each folder that is not a profile name.
fn new_plan(set: &ServedSet) -> MigrationPlan {
    let names = |list: &[(String, PathBuf)]| -> Vec<String> {
        list.iter().map(|(name, _)| name.clone()).collect()
    };
    let mut plan = MigrationPlan {
        served: names(&set.served),
        standalone: names(&set.standalone),
        parked: names(&set.parked),
        ..MigrationPlan::default()
    };
    plan.notices.extend(set.invalid.iter().map(|name| {
        format!("profiles/{name} is not a name --profile can select, so it is not served")
    }));
    plan
}

/// A line in `unresolved` for each file in `home` that can set credentials and is not read.
fn note_unread_files(name: &str, home: &Path, unresolved: &mut Vec<String>) {
    for other in ["cli-config.yaml", "gateway.json"] {
        match home.join(other).try_exists() {
            Ok(false) => {}
            Ok(true) => unresolved.push(format!(
                "{name}: {other} can set credentials, and the dry run does not read it"
            )),
            Err(_) => unresolved.push(format!("{name}: cannot check {other} for credentials")),
        }
    }
}

/// The default profile's own checks, or a notice for routes a named profile sets in vain.
fn check_profile(
    name: &str,
    home: &Path,
    files: &ProfileFiles,
    launch_keys: &[&str],
    plan: &mut MigrationPlan,
) {
    if name == "default" {
        check_default(home, files, launch_keys, plan);
    } else if files
        .config
        .gateway
        .profile_routes
        .as_ref()
        .is_some_and(|v| !v.as_sequence().is_some_and(Vec::is_empty))
    {
        plan.notices.push(format!(
            "{name}: gateway.profile_routes is read only from the default profile's \
             config.yaml, so these routes are ignored"
        ));
    }
}

/// Records `name`'s credentials, with a blocker for each one another profile already holds.
fn claim_credentials<'a>(
    name: &'a str,
    files: &ProfileFiles,
    fingerprints: &Fingerprints,
    holders: &mut Holders<'a>,
    plan: &mut MigrationPlan,
) {
    for (bot, secret) in credentials(name, files, &mut plan.unresolved) {
        match holders.entry((bot.platform, fingerprints.of(bot.platform, &secret))) {
            Entry::Vacant(slot) => {
                slot.insert(name);
            }
            Entry::Occupied(owner) => plan.blockers.push(format!(
                "profiles '{}' and '{name}' hold the same {} credential ({}). One bot \
                 answers one gateway: give '{name}' its own bot, or remove {} from the \
                 profile that should not answer",
                owner.get(),
                bot.platform,
                bot.env_key,
                bot.env_key,
            )),
        }
    }
}

/// What only the default profile can say: markers it ignores, its routes, and launch
/// credentials its `.env` does not set.
fn check_default(
    home: &Path,
    files: &ProfileFiles,
    launch_keys: &[&str],
    plan: &mut MigrationPlan,
) {
    if profile_is_parked(home) {
        plan.notices.push(format!(
            "default: {PARKED_MARKER} is ignored on the default profile; stop its gateway instead"
        ));
    }
    let hosting = &files.config.gateway;
    plan.multiplex_profiles = hosting.multiplex_profiles;
    if hosting.standalone {
        plan.notices.push(
            "default: gateway.standalone is ignored on the default profile, whose gateway is \
             the host"
                .into(),
        );
    }
    if let Some(raw) = &hosting.profile_routes {
        check_routes(raw, plan);
    }
    for key in launch_keys {
        if !files.env.contains_key(*key)
            && ((*key == "NTFY_TOPIC" && accepts_env_token("ntfy", files))
                || BOT_CREDENTIALS
                    .iter()
                    .any(|bot| bot.env_key == *key && accepts_env_token(bot.platform, files)))
        {
            plan.unresolved.push(format!(
                "{key} is set in the environment this command runs in but not in the default \
                 profile's .env; a gateway started from that environment uses it, and the dry \
                 run does not read it"
            ));
        }
    }
}

/// Report the original entry number and field, never config values which can alias secrets.
fn check_routes(raw: &serde_yaml::Value, plan: &mut MigrationPlan) {
    let Some(entries) = raw.as_sequence() else {
        plan.blockers
            .push("gateway.profile_routes must be a list of rules".into());
        return;
    };
    for (index, entry) in entries.iter().enumerate() {
        let route = serde_json::to_value(entry)
            .map_err(|_| "it contains an unsupported mapping key".to_owned())
            .and_then(|entry| parse_route(&entry));
        let issue = match route {
            Err(why) => format!("{why}, so it is skipped"),
            Ok(route) if !route.enabled => continue,
            Ok(route)
                if route
                    .bot_profile
                    .as_ref()
                    .is_some_and(|bot| !plan.served.contains(bot)) =>
            {
                "bot_profile would not be served".into()
            }
            Ok(route) if !plan.served.contains(&route.profile) => {
                "profile would not be served".into()
            }
            Ok(_) => continue,
        };
        plan.blockers.push(format!(
            "gateway.profile_routes entry {}: {issue}",
            index + 1
        ));
    }
}
