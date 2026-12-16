use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hermes_config::load_user_config_file;
use hermes_config::paths::is_profile_name;

/// A named profile's `<home>/gateway.parked`: the default profile's gateway leaves that profile
/// alone. Ignored on the default profile, whose own gateway is the host.
pub const PARKED_MARKER: &str = "gateway.parked";

/// The profiles under a root home, by what the default profile's gateway would do with each.
/// Each list holds `(name, home)` pairs in name order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ServedSet {
    /// `default` first, then the named profiles it would serve.
    pub served: Vec<(String, PathBuf)>,
    /// `gateway.standalone: true`: each keeps its own gateway.
    pub standalone: Vec<(String, PathBuf)>,
    /// Carrying [`PARKED_MARKER`].
    pub parked: Vec<(String, PathBuf)>,
    /// Folders whose name `--profile` cannot select, so they are never served.
    pub invalid: Vec<String>,
}

/// Which profiles under `root` (the default profile's home) its gateway would serve.
///
/// Only folders count: `profiles/` also holds `/profile` overlay files such as `aliases.json`
/// and `<name>.yaml`. A folder counts when it contains a gateway settings file. A missing
/// `profiles/` leaves `default` alone; any other read error is returned, so no caller takes an
/// unreadable folder for an empty one.
pub fn profiles_to_serve(root: &Path) -> std::io::Result<ServedSet> {
    let mut set = ServedSet {
        served: vec![("default".to_string(), root.to_path_buf())],
        ..ServedSet::default()
    };
    let entries = match std::fs::read_dir(root.join("profiles")) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(set),
        Err(err) => return Err(err),
    };
    let mut named = Vec::new();
    for entry in entries {
        let entry = entry?;
        let home = entry.path();
        match std::fs::metadata(&home) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => continue,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "default" || !is_profile_name(&name) {
            set.invalid.push(name);
        } else if home.join("config.yaml").try_exists()?
            || home.join(".env").try_exists()?
            || home.join("cli-config.yaml").try_exists()?
            || home.join("gateway.json").try_exists()?
        {
            named.push((name, home));
        }
    }
    named.sort();
    set.invalid.sort();
    for (name, home) in named {
        let list = if profile_is_standalone(&home) {
            &mut set.standalone
        } else if home.join(PARKED_MARKER).try_exists()? {
            &mut set.parked
        } else {
            &mut set.served
        };
        list.push((name, home));
    }
    Ok(set)
}

/// `gateway.standalone: true` in `home`'s `config.yaml`. A file that does not load reads as
/// not standalone, so the profile stays in the served set, where the plan reports the file.
pub fn profile_is_standalone(home: &Path) -> bool {
    load_user_config_file(&home.join("config.yaml")).is_ok_and(|config| config.gateway.standalone)
}

/// `home` carries [`PARKED_MARKER`].
pub fn profile_is_parked(home: &Path) -> bool {
    home.join(PARKED_MARKER).exists()
}
