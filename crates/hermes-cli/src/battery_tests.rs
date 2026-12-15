use super::*;
use crate::test_env_lock::{lock, EnvGuard};

fn supply(root: &std::path::Path, name: &str, fields: &[(&str, &str)]) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for (field, value) in fields {
        std::fs::write(dir.join(field), format!("{value}\n")).unwrap();
    }
}

#[test]
fn the_label_shows_a_bolt_on_mains_power_and_a_battery_otherwise() {
    let reading = |plugged| Reading {
        percent: 82,
        plugged,
    };
    assert_eq!(format(reading(true)), "\u{26a1} 82%");
    assert_eq!(format(reading(false)), "\u{1f50b} 82%");
}

#[test]
fn a_windows_power_status_reads_only_a_known_battery() {
    let _ = read();
    assert_eq!(windows_reading(false, 1, 8, 50), None);
    assert_eq!(
        windows_reading(true, 1, 8, 50),
        Some(Reading {
            percent: 50,
            plugged: true
        })
    );
    assert_eq!(
        windows_reading(true, 0, 0, 100),
        Some(Reading {
            percent: 100,
            plugged: false
        })
    );
    assert_eq!(
        windows_reading(true, 255, 1, 0),
        Some(Reading {
            percent: 0,
            plugged: false
        })
    );
    assert_eq!(windows_reading(true, 1, 128, 50), None);
    assert_eq!(windows_reading(true, 1, 255, 50), None);
    assert_eq!(windows_reading(true, 1, 0, 101), None);
    assert_eq!(windows_reading(true, 1, 0, 255), None);
}

#[test]
fn sysfs_gives_the_first_system_battery() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(read_sysfs(&root.path().join("missing")), None);
    assert_eq!(read_sysfs(root.path()), None);
    supply(root.path(), "AC", &[("type", "Mains"), ("online", "1")]);
    supply(
        root.path(),
        "BAT0",
        &[("type", "Battery"), ("capacity", "many")],
    );
    supply(
        root.path(),
        "BAT1",
        &[("type", "Battery"), ("status", "Charging")],
    );
    supply(
        root.path(),
        "BAT2",
        &[("type", "Battery"), ("scope", "Device"), ("capacity", "7")],
    );
    assert_eq!(read_sysfs(root.path()), None);
    supply(
        root.path(),
        "BAT3",
        &[
            ("type", "Battery"),
            ("scope", "System"),
            ("capacity", "64"),
            ("status", "Discharging"),
        ],
    );
    supply(
        root.path(),
        "BAT4",
        &[("type", "Battery"), ("capacity", "90")],
    );
    assert_eq!(
        read_sysfs(root.path()),
        Some(Reading {
            percent: 64,
            plugged: false
        })
    );
}

#[test]
fn sysfs_reads_mains_power_from_the_battery_status() {
    for (status, plugged) in [
        ("Charging", true),
        ("Full", true),
        ("Not charging", true),
        ("Discharging", false),
        ("Unknown", false),
    ] {
        let root = tempfile::tempdir().unwrap();
        supply(
            root.path(),
            "BAT0",
            &[("type", "Battery"), ("capacity", "250"), ("status", status)],
        );
        assert_eq!(
            read_sysfs(root.path()),
            Some(Reading {
                percent: 100,
                plugged
            }),
            "{status}"
        );
    }
}

#[test]
fn battery_cache_refreshes_at_the_expiry_instant() {
    let now = Instant::now();
    let mut cache = None;
    let reading = Reading {
        percent: 16,
        plugged: true,
    };
    assert_eq!(
        cached_reading(&mut cache, now, || Some(reading)),
        Some(reading)
    );
    let just_before = now + CACHE_TTL - Duration::from_millis(1);
    assert_eq!(
        cached_reading(&mut cache, just_before, || panic!(
            "recent reading should be reused"
        )),
        Some(reading)
    );
    assert_eq!(cached_reading(&mut cache, now + CACHE_TTL, || None), None);
    assert_eq!(
        cached_reading(&mut cache, now + CACHE_TTL, || panic!(
            "absence should be cached"
        )),
        None
    );
}

#[test]
fn the_status_bar_shows_the_battery_only_when_on_and_reuses_a_recent_reading() {
    let _lock = lock();
    let _env = EnvGuard::capture(&["HERMES_HOME", "HERMES_IGNORE_USER_CONFIG"]);
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    std::env::remove_var("HERMES_IGNORE_USER_CONFIG");

    VISIBLE.store(UNREAD, Ordering::Relaxed);
    assert!(!visible());
    assert_eq!(status_label(), None);

    std::fs::write(
        home.path().join("config.yaml"),
        "display:\n  battery: true\n",
    )
    .unwrap();
    VISIBLE.store(UNREAD, Ordering::Relaxed);
    assert!(visible());
    // Read once: a later edit waits for `/battery` or the next start.
    std::fs::write(
        home.path().join("config.yaml"),
        "display:\n  battery: false\n",
    )
    .unwrap();
    assert!(visible());

    let kept = Reading {
        percent: 42,
        plugged: false,
    };
    *CACHE.lock().unwrap() = Some((Instant::now(), Some(kept)));
    assert_eq!(status_label(), Some(format(kept)));
    assert_eq!(in_status_line("model".into()), "\u{1f50b} 42% | model");
    let stale = Instant::now().checked_sub(CACHE_TTL + Duration::from_secs(1));
    if let Some(stale) = stale {
        *CACHE.lock().unwrap() = Some((stale, Some(kept)));
        assert_eq!(status_label(), read().map(format));
    }

    set_visible(false);
    assert!(!visible());
    assert_eq!(status_label(), None);
    assert_eq!(in_status_line("model".into()), "model");
    assert_eq!(SUPPORTED, cfg!(any(target_os = "linux", windows)));
}
