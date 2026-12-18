use super::super::{
    DataKind, DataRoot, apply_realm_runtime_profile, apply_runtime_profile,
    apply_tcpip_runtime_profile, parse_realm_config, parse_tcpip_config,
};
use d2_server::runtime_profile::{ProfileOverrides, extract_profile_flags, read_mod_declarations, resolve_runtime_profile};
use d2_server::{DataProfile, GameRules, RuntimeProfile};
use std::ffi::OsString;

fn startup(args: &[&str]) -> Result<(RuntimeProfile, Vec<OsString>), String> {
    let (overrides, mut remaining) =
        extract_profile_flags(args.iter().map(OsString::from)).map_err(|error| error.to_string())?;
    let profile = apply_runtime_profile(overrides, None, None, &mut remaining)?;
    Ok((profile, remaining))
}

fn strings(args: &[OsString]) -> Vec<&str> {
    args.iter().map(|arg| arg.to_str().unwrap()).collect()
}

#[test]
fn default_startup_stays_legacy_and_unchanged() {
    let (profile, remaining) = startup(&["serve-tcpip", "-ip", "127.0.0.1"]).unwrap();
    assert_eq!(profile, RuntimeProfile::legacy_114d());
    assert_eq!(strings(&remaining), ["serve-tcpip", "-ip", "127.0.0.1"]);
}

#[test]
fn d2r_flag_resolves_to_vanilla_without_rewriting_arguments() {
    let (profile, remaining) = startup(&["serve-tcpip", "--d2r", "-ip", "127.0.0.1"]).unwrap();
    assert_eq!(profile, RuntimeProfile::d2r34_vanilla());
    assert_eq!(strings(&remaining), ["serve-tcpip", "--d2r", "-ip", "127.0.0.1"]);
}

#[test]
fn a_d2r_data_profile_reaches_the_host_parsers_as_native() {
    let (profile, remaining) =
        startup(&["serve-tcpip", "--data-profile", "d2r34-extended", "--game-rules", "1.13c", "-ip", "127.0.0.1"])
            .unwrap();
    assert_eq!(profile, RuntimeProfile::new(DataProfile::D2r34Extended, GameRules::Classic113cExtended));
    assert_eq!(strings(&remaining), ["serve-tcpip", "--d2r", "-ip", "127.0.0.1"]);
    let tmp = tempfile::tempdir().unwrap();
    let mut parse_args = remaining.into_iter().skip(1).collect::<Vec<_>>();
    parse_args.extend(["--data-dir".into(), tmp.path().as_os_str().to_owned()]);
    let (config, _, _, _) = parse_tcpip_config(parse_args.into_iter()).unwrap();
    assert_eq!(config.data_root, DataRoot::native_d2r(tmp.path()));
    assert_eq!(DataRoot::native_d2r(tmp.path()).kind, DataKind::D2rNative);
}

#[test]
fn modes_without_a_native_switch_are_left_alone() {
    let (profile, remaining) = startup(&["check-data", "--data-profile", "d2r34-vanilla"]).unwrap();
    assert_eq!(profile, RuntimeProfile::d2r34_vanilla());
    assert_eq!(strings(&remaining), ["check-data"]);
}

#[test]
fn legacy_profile_conflicts_with_d2r() {
    assert!(startup(&["serve-control", "--d2r", "--data-profile", "legacy-114d"]).is_err());
    let legacy = startup(&["serve-control", "--data-profile", "1.14d"]).unwrap().0;
    assert_eq!(legacy, RuntimeProfile::legacy_114d());
}

#[test]
fn d2r_flag_conflicts_with_a_legacy_profile_declared_by_an_enabled_mod() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("old")).unwrap();
    std::fs::write(
        tmp.path().join("old").join("mod.toml"),
        "id = 'old'\nname = 'Old'\nversion = '1.0.0'\ndata_profile = 'legacy-114d'\n",
    )
    .unwrap();
    let declarations = read_mod_declarations(tmp.path(), &["old".to_owned()]).unwrap();
    let (overrides, _) = extract_profile_flags(["serve-tcpip", "--d2r"].map(OsString::from).into_iter()).unwrap();
    let error = resolve_runtime_profile(overrides, &declarations, true).unwrap_err();
    assert!(error.contains("--d2r cannot be combined with data profile legacy-114d declared by mod old"), "{error}");
    // An explicit D2R profile on the command line outranks the mod, so the conflict is gone.
    let cli = ProfileOverrides { data_profile: Some(DataProfile::D2r34Extended), game_rules: None };
    assert_eq!(resolve_runtime_profile(cli, &declarations, true), Ok(RuntimeProfile::d2r34_classic_113c()));
}

#[test]
fn a_data_root_refuses_a_profile_its_layout_cannot_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let parse = || {
        let args = ["-ip", "127.0.0.1", "--data", "legacy", "--data-dir"].map(OsString::from);
        parse_tcpip_config(args.into_iter().chain([tmp.path().as_os_str().to_owned()])).unwrap().0
    };
    let config = parse();
    assert_eq!(config.data_root.kind, DataKind::Legacy);
    let error = apply_tcpip_runtime_profile(config, RuntimeProfile::d2r34_classic_113c()).err().unwrap();
    assert_eq!((error.kind, error.data_profile), (DataKind::Legacy, DataProfile::D2r34Extended));
    let mut config = parse();
    config.data_root = DataRoot::native_d2r(tmp.path());
    assert!(apply_tcpip_runtime_profile(config, RuntimeProfile::legacy_114d()).is_err());
}

#[test]
fn extended_profile_with_classic_rules_propagates_into_host_configs_and_data_root() {
    let (profile, remaining) = startup(&[
        "serve-tcpip",
        "--data-profile",
        "d2r34-extended",
        "--game-rules",
        "classic-113c",
        "-ip",
        "127.0.0.1",
    ])
    .unwrap();
    assert_eq!(profile, RuntimeProfile::new(DataProfile::D2r34Extended, GameRules::Classic113cExtended));
    let tmp = tempfile::tempdir().unwrap();
    let mut parse_args = remaining.into_iter().skip(1).collect::<Vec<_>>();
    parse_args.extend(["--data-dir".into(), tmp.path().as_os_str().to_owned()]);
    let (config, _, _, _) = parse_tcpip_config(parse_args.into_iter()).unwrap();
    let config = apply_tcpip_runtime_profile(config, profile).unwrap();
    assert_eq!(config.runtime_profile, profile);
    assert_eq!(config.data_root.data_profile(), DataProfile::D2r34Extended);
    assert_eq!(
        config.data_root,
        DataRoot::native_d2r(tmp.path()).with_data_profile(DataProfile::D2r34Extended).unwrap()
    );

    let (realm_profile, realm_remaining) = startup(&[
        "serve-realm",
        "--data-profile",
        "d2r34-extended",
        "--game-rules",
        "classic-113c",
        "--store",
        "127.0.0.1:6380",
        "--gsid",
        "7",
        "--game-id",
        "40001",
    ])
    .unwrap();
    assert_eq!(realm_profile, profile);
    let mut realm_args = realm_remaining.into_iter().skip(1).collect::<Vec<_>>();
    realm_args.extend(["--data-dir".into(), tmp.path().as_os_str().to_owned()]);
    let realm_config = parse_realm_config(realm_args.into_iter()).unwrap();
    let realm_config = apply_realm_runtime_profile(realm_config, realm_profile).unwrap();
    assert_eq!(realm_config.runtime_profile, profile);
    assert_eq!(realm_config.data_root.data_profile(), DataProfile::D2r34Extended);
    assert_eq!(
        realm_config.data_root,
        DataRoot::native_d2r(tmp.path()).with_data_profile(DataProfile::D2r34Extended).unwrap()
    );
}

#[test]
fn bad_slugs_are_rejected() {
    assert!(startup(&["serve-tcpip", "--data-profile", "nope"]).is_err());
    assert!(startup(&["serve-tcpip", "--game-rules"]).is_err());
    assert_eq!(ProfileOverrides::default().data_profile, None);
}
