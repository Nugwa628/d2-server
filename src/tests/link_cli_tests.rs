use super::super::{node_identity, parse_realm_config};
#[cfg(feature = "quic")]
use super::super::realm;
use std::ffi::OsString;

fn args(options: &[&str]) -> std::vec::IntoIter<OsString> {
    options
        .iter()
        .copied()
        .map(OsString::from)
        .collect::<Vec<_>>()
        .into_iter()
}

fn realm_args(options: &[&str]) -> std::vec::IntoIter<OsString> {
    let base = ["--data-dir", "unopened fixture directory", "--gsid", "7", "--game-id", "40001"];
    args(&[&base[..], options].concat())
}

fn refused(options: &[&str]) -> String {
    match parse_realm_config(realm_args(options)) {
        Ok(_) => panic!("{options:?} must be refused"),
        Err(error) => error.to_string(),
    }
}

#[cfg(feature = "quic")]
const LINK: [&str; 7] = ["--d2r", "--quic-only", "--quic-identity", "node", "--realm-proof", "--link-bundle", "hub.bundle"];

#[cfg(feature = "quic")]
fn without(flag: &str, value: bool) -> Vec<&'static str> {
    let at = LINK.iter().position(|option| *option == flag).unwrap();
    LINK.iter()
        .enumerate()
        .filter(|(index, _)| *index != at && !(value && *index == at + 1))
        .map(|(_, option)| *option)
        .collect()
}

#[cfg(not(feature = "quic"))]
#[test]
fn link_bundle_and_node_identity_are_refused_without_the_quic_feature() {
    assert_eq!(refused(&["--link-bundle", "hub.bundle"]), "--link-bundle needs a build with the quic feature");
    assert_eq!(
        refused(&["--link-bundle", "hub.bundle", "--exit-on-drain"]),
        "--link-bundle needs a build with the quic feature"
    );
    let error = node_identity(args(&["--quic-identity", "node", "--print-fp"])).unwrap_err();
    assert_eq!(error.to_string(), "node-identity needs a build with the quic feature");
}

#[cfg(feature = "quic")]
#[test]
fn link_bundle_needs_quic_only_an_identity_the_realm_proof_and_a_d2r_profile() {
    assert_eq!(refused(&without("--quic-only", false)), "--link-bundle requires --quic-only");
    assert_eq!(refused(&without("--quic-identity", true)), "--link-bundle requires --quic-identity BASE");
    // R3(a): a link node without a realm proof profile never starts.
    assert_eq!(refused(&without("--realm-proof", false)), "--link-bundle requires --realm-proof");
    assert_eq!(refused(&without("--d2r", false)), "--link-bundle requires --d2r, the realm proof profile");
    let with_store = [&LINK[..], &["--store", "127.0.0.1:1"]].concat();
    assert_eq!(refused(&with_store), "--link-bundle cannot be combined with --store");
    let twice = [&LINK[..], &["--link-bundle", "other.bundle"]].concat();
    assert_eq!(refused(&twice), "--link-bundle may only be specified once");
}

#[cfg(feature = "quic")]
#[test]
fn a_link_host_takes_stone_of_jordan_sales() {
    let with_sales = parse_realm_config(realm_args(&[&LINK[..], &["--soj-threshold", "3"]].concat())).unwrap();
    assert_eq!(with_sales.soj_threshold.map(std::num::NonZeroU32::get), Some(3));
    assert!(with_sales.link_bundle.is_some() && with_sales.write_saves);
}

#[cfg(feature = "quic")]
#[test]
fn a_link_host_has_no_store_saves_whole_games_and_checkpoints_every_minute() {
    let config = parse_realm_config(realm_args(&LINK)).unwrap();
    assert_eq!(config.store_addr, None);
    assert_eq!(config.link_bundle.as_deref(), Some(std::path::Path::new("hub.bundle")));
    assert!(config.write_saves, "a link node has no other save path");
    assert_eq!(config.periodic_save_frames.get(), 1_500);
    let faster = parse_realm_config(realm_args(&[&LINK[..], &["--periodic-save-frames", "300"]].concat())).unwrap();
    assert_eq!(faster.periodic_save_frames.get(), 300);
}

#[test]
fn the_periodic_save_cadence_defaults_overrides_and_rejects_zero_and_repeats() {
    let single = parse_realm_config(realm_args(&["--store", "127.0.0.1:1"])).unwrap();
    assert_eq!(single.periodic_save_frames.get(), 8_192);
    assert!(single.link_bundle.is_none() && single.store_addr.is_some());
    let tuned = parse_realm_config(realm_args(&["--store", "127.0.0.1:1", "--periodic-save-frames", "40"])).unwrap();
    assert_eq!(tuned.periodic_save_frames.get(), 40);
    assert_eq!(
        refused(&["--store", "127.0.0.1:1", "--periodic-save-frames", "0"]),
        "--periodic-save-frames requires a positive number"
    );
    assert_eq!(
        refused(&["--store", "127.0.0.1:1", "--periodic-save-frames", "1", "--periodic-save-frames", "2"]),
        "--periodic-save-frames may only be specified once"
    );
}

#[test]
fn a_single_host_realm_still_needs_its_store() {
    assert_eq!(refused(&[]), "serve-realm requires --store ADDR");
}

#[test]
fn exit_on_drain_defaults_false_and_requires_link_bundle() {
    let single = parse_realm_config(realm_args(&["--store", "127.0.0.1:1"])).unwrap();
    assert!(!single.exit_on_drain);
    assert_eq!(refused(&["--exit-on-drain"]), "--exit-on-drain requires --link-bundle");
    assert_eq!(
        refused(&["--store", "127.0.0.1:1", "--exit-on-drain"]),
        "--exit-on-drain requires --link-bundle"
    );
    assert_eq!(
        refused(&["--store", "127.0.0.1:1", "--exit-on-drain", "--exit-on-drain"]),
        "serve-realm accepts --exit-on-drain only once"
    );
}

#[cfg(feature = "quic")]
#[test]
fn exit_on_drain_enables_clean_shutdown_with_link_bundle_and_rejects_repeats() {
    let default_link = parse_realm_config(realm_args(&LINK)).unwrap();
    assert!(!default_link.exit_on_drain);
    let enabled = parse_realm_config(realm_args(&[&LINK[..], &["--exit-on-drain"]].concat())).unwrap();
    assert!(enabled.exit_on_drain);
    let twice = [&LINK[..], &["--exit-on-drain", "--exit-on-drain"]].concat();
    assert_eq!(refused(&twice), "serve-realm accepts --exit-on-drain only once");
}

#[test]
fn classic_seats_are_off_by_default_and_need_a_link_bundle() {
    assert!(!parse_realm_config(realm_args(&["--store", "127.0.0.1:1"])).unwrap().classic_seats);
    assert_eq!(
        refused(&["--store", "127.0.0.1:1", "--classic-seats"]),
        "--classic-seats requires --link-bundle"
    );
    #[cfg(feature = "quic")]
    {
        assert!(!parse_realm_config(realm_args(&LINK)).unwrap().classic_seats);
        assert!(parse_realm_config(realm_args(&[&LINK[..], &["--classic-seats"]].concat())).unwrap().classic_seats);
    }
}

#[cfg(feature = "quic")]
#[test]
fn the_node_fingerprint_is_stable_lowercase_hex_and_the_options_are_checked() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().join("node");
    let first = realm::node_identity_fingerprint(&base).unwrap();
    assert_eq!(first.len(), 64);
    assert!(first.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!(realm::node_identity_fingerprint(&base).unwrap(), first);
    let base = base.to_str().unwrap();
    for (options, expected) in [
        (&["--print-fp"][..], "node-identity requires --quic-identity BASE"),
        (&["--quic-identity", base][..], "node-identity requires --print-fp"),
        (&["--quic-identity", base, "--quic-identity", base, "--print-fp"][..], "--quic-identity may only be specified once"),
        (&["--print-fp", "--print-fp"][..], "--print-fp may only be specified once"),
    ] {
        assert_eq!(node_identity(args(options)).unwrap_err().to_string(), expected, "{options:?}");
    }
}
