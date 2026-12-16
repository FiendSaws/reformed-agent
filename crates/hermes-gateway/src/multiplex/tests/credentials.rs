use std::collections::BTreeMap;

use super::*;
use crate::multiplex::credentials::expand_env_refs;
use crate::multiplex::Fingerprints;

#[test]
fn fingerprints_are_keyed_one_way_and_keep_platform_and_secret_apart() {
    let one = Fingerprints { key: [7; 32] };
    let other = Fingerprints { key: [8; 32] };
    assert_eq!(one.of("telegram", TOKEN), one.of("telegram", TOKEN));
    assert_ne!(one.of("telegram", TOKEN), one.of("discord", TOKEN));
    assert_ne!(one.of("telegram", TOKEN), one.of("telegram", "another"));
    assert_ne!(one.of("ab", "c"), one.of("a", "bc"));
    assert_ne!(one.of("telegram", TOKEN), other.of("telegram", TOKEN));
    assert_ne!(
        Fingerprints::random().of("telegram", TOKEN),
        Fingerprints::random().of("telegram", TOKEN)
    );
}

#[test]
fn env_references_expand_from_the_profiles_own_env_only() {
    let env: BTreeMap<String, String> = [
        ("A".to_string(), "1".to_string()),
        ("B".to_string(), "2".to_string()),
    ]
    .into();
    assert_eq!(expand_env_refs("plain", &env), Some("plain".into()));
    assert_eq!(expand_env_refs("${A}:${B}!", &env), Some("1:2!".into()));
    assert_eq!(expand_env_refs("x${A}y${C", &env), Some("x1y${C".into()));
    assert_eq!(expand_env_refs("${A}${MISSING}", &env), None);
}
