use super::*;
use crate::multiplex::{
    profile_is_parked, profile_is_standalone, profiles_to_serve, ServedSet, PARKED_MARKER,
};

#[test]
fn served_set_takes_valid_profile_folders_and_sorts_out_parked_and_standalone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    profile(root, "zeta", "model: {}\n", "");
    profile(root, "alpha", "", "TELEGRAM_BOT_TOKEN=x\n");
    let parked = profile(root, "parked", "model: {}\n", "");
    fs::write(parked.join(PARKED_MARKER), "").unwrap();
    profile(root, "solo", "gateway:\n  standalone: true\n", "");
    let both = profile(root, "both", "gateway: {standalone: yes}\n", "");
    fs::write(both.join(PARKED_MARKER), "").unwrap();
    fs::create_dir_all(root.join("profiles/empty")).unwrap();
    profile(root, "Upper", "model: {}\n", "");
    profile(root, "default", "model: {}\n", "");
    profile(root, "dot.ted", "model: {}\n", "");

    let set = profiles_to_serve(root).unwrap();
    assert_eq!(names(&set.served), ["default", "alpha", "zeta"]);
    assert_eq!(set.served[0].1, root);
    assert_eq!(set.served[1].1, root.join("profiles").join("alpha"));
    assert_eq!(names(&set.standalone), ["both", "solo"]);
    assert_eq!(names(&set.parked), ["parked"]);
    assert_eq!(set.invalid, ["Upper", "default", "dot.ted"]);
}

#[test]
fn overlay_files_such_as_aliases_json_are_not_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    profile(root, "work", "model: {}\n", "");
    fs::write(root.join("profiles/aliases.json"), "{}").unwrap();
    fs::write(root.join("profiles/work.yaml"), "model: {}\n").unwrap();
    fs::write(root.join("profiles/review.yaml"), "model: {}\n").unwrap();

    let set = profiles_to_serve(root).unwrap();
    assert_eq!(names(&set.served), ["default", "work"]);
    assert!(set.invalid.is_empty());
    assert!(set.standalone.is_empty() && set.parked.is_empty());
}

#[test]
fn a_missing_profiles_folder_serves_default_alone_and_an_unreadable_one_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert_eq!(
        profiles_to_serve(root).unwrap(),
        ServedSet {
            served: vec![("default".into(), root.to_path_buf())],
            ..ServedSet::default()
        }
    );
    fs::write(root.join("profiles"), "not a folder").unwrap();
    assert!(profiles_to_serve(root).is_err());
    assert!(plan_migration(root, &[], None).is_err());
}

#[test]
#[cfg(unix)]
fn unreadable_profile_metadata_is_never_treated_as_absence() {
    for file in ["config.yaml", ".env", PARKED_MARKER] {
        let tmp = tempfile::tempdir().unwrap();
        let config = if matches!(file, "config.yaml" | ".env") {
            ""
        } else {
            "model: {}\n"
        };
        let home = profile(tmp.path(), "work", config, "");
        std::os::unix::fs::symlink(file, home.join(file)).unwrap();
        assert!(plan_migration(tmp.path(), &[], None).is_err(), "{file}");
    }
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join("profiles")).unwrap();
    std::os::unix::fs::symlink("loop", tmp.path().join("profiles/loop")).unwrap();
    assert!(profiles_to_serve(tmp.path()).is_err());
}

#[test]
#[cfg(unix)]
fn broken_overlays_are_ignored_but_unreadable_settings_are_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let home = profile(root, "work", "model: {}\n", "");
    let symlink = std::os::unix::fs::symlink;
    symlink("absent", root.join("profiles/aliases.json")).unwrap();
    assert_eq!(plan(root).served, ["default", "work"]);
    symlink("gateway.json", root.join("gateway.json")).unwrap();
    symlink("cli-config.yaml", home.join("cli-config.yaml")).unwrap();
    let p = plan(root);
    assert_eq!(
        p.unresolved,
        [
            "default: cannot check gateway.json for credentials",
            "work: cannot check cli-config.yaml for credentials",
        ]
    );
    symlink("config.yaml", root.join("config.yaml")).unwrap();
    assert_eq!(
        plan(root).blockers,
        ["default: config.yaml does not load, so its settings cannot be checked"]
    );
}

#[test]
fn markers_come_from_the_profiles_own_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    assert!(!profile_is_standalone(home));
    assert!(!profile_is_parked(home));
    fs::write(home.join("config.yaml"), "gateway: {standalone: true}\n").unwrap();
    assert!(profile_is_standalone(home));
    fs::write(home.join("config.yaml"), "gateway: {standalone: false}\n").unwrap();
    assert!(!profile_is_standalone(home));
    // A config that does not load keeps the profile served, where the plan reports it.
    fs::write(
        home.join("config.yaml"),
        "gateway: {standalone: true}\nmax_turns: 0\n",
    )
    .unwrap();
    assert!(!profile_is_standalone(home));
    fs::write(home.join(PARKED_MARKER), "").unwrap();
    assert!(profile_is_parked(home));
}
