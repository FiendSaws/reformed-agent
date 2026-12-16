use std::path::{Path, PathBuf};

/// The default profile's home: the current home, or its grandparent when the current home is
/// itself a profile's folder `<root>/profiles/<name>`.
pub fn profiles_root() -> PathBuf {
    let current = hermes_config::hermes_home();
    match current.parent() {
        Some(parent) if parent.file_name() == Some("profiles".as_ref()) => {
            parent.parent().unwrap_or(parent).to_path_buf()
        }
        _ => current,
    }
}

/// The home `--profile <name>` selects, as upstream Hermes resolves it (`resolve_profile_env`):
/// the root home ([`profiles_root`]) for `default`, else the existing folder
/// `<root>/profiles/<name>`.
pub fn profile_home(name: &str) -> Result<PathBuf, String> {
    let root = profiles_root();
    let canon = name.trim().to_ascii_lowercase();
    if canon == "default" {
        return Ok(root);
    }
    if !hermes_config::paths::is_profile_name(&canon) {
        return Err(format!(
            "Invalid profile name '{name}': use up to 64 lowercase letters, digits, '_' and '-', starting with a letter or digit"
        ));
    }
    let home = root.join("profiles").join(&canon);
    if home.is_dir() {
        Ok(home)
    } else {
        Err(format!(
            "Profile '{canon}' does not exist: no folder {}",
            home.display()
        ))
    }
}

pub fn list_profiles(config_dir: &Path) -> Vec<String> {
    let profiles = config_dir.join("profiles");
    let Ok(entries) = std::fs::read_dir(profiles) else {
        return vec![];
    };
    entries
        .flatten()
        .filter_map(|e| {
            e.path()
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{list_profiles, profile_home};

    #[test]
    fn list_profiles_returns_saved_names_after_profiles_are_created() {
        let home = tempfile::tempdir().unwrap();
        assert!(list_profiles(home.path()).is_empty());

        let profiles = home.path().join("profiles");
        std::fs::create_dir_all(profiles.join("review")).unwrap();
        std::fs::create_dir(profiles.join("work")).unwrap();

        let mut names = list_profiles(home.path());
        names.sort_unstable();
        assert_eq!(names, ["review", "work"]);
    }

    #[test]
    fn profile_home_resolves_root_when_current_home_is_nested_under_profiles() {
        let _guard = crate::test_env_lock::lock();
        let prev = std::env::var_os("HERMES_HOME");
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("profiles").join("work");
        std::fs::create_dir_all(&nested).unwrap();
        std::env::set_var("HERMES_HOME", &nested);
        let resolved = profile_home("default");
        crate::test_env_lock::restore_var("HERMES_HOME", prev);
        assert_eq!(resolved.unwrap(), root.path());
    }
}
