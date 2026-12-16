//! Startup selection of the [`RuntimeProfile`]: CLI flags, enabled mod manifests, then `--d2r`.

use d2_mod::ModManifest;
use d2_server_game::{DataProfile, GameRules, RuntimeProfile};
use std::ffi::OsString;
use std::path::Path;

/// `--data-profile` and `--game-rules` as given on the command line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProfileOverrides {
    pub data_profile: Option<DataProfile>,
    pub game_rules: Option<GameRules>,
}

/// What one enabled mod's `mod.toml` declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModProfileDeclaration {
    pub mod_id: String,
    pub data_profile: Option<DataProfile>,
    pub game_rules: Option<String>,
}

impl From<&ModManifest> for ModProfileDeclaration {
    fn from(manifest: &ModManifest) -> Self {
        Self {
            mod_id: manifest.id.clone(),
            data_profile: manifest.data_profile,
            game_rules: manifest.game_rules.clone(),
        }
    }
}

/// Removes `--data-profile SLUG` and `--game-rules SLUG` from `args` and returns their values.
pub fn extract_profile_flags(
    args: impl Iterator<Item = OsString>,
) -> Result<(ProfileOverrides, Vec<OsString>), String> {
    let mut overrides = ProfileOverrides::default();
    let mut remaining = Vec::new();
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--data-profile") => {
                if overrides.data_profile.is_some() {
                    return Err("duplicate --data-profile option".into());
                }
                let value = args.next().ok_or("missing --data-profile value")?;
                let value = value.to_str().ok_or("--data-profile value is not valid UTF-8")?;
                overrides.data_profile = Some(value.parse::<DataProfile>()?);
            }
            Some("--game-rules") => {
                if overrides.game_rules.is_some() {
                    return Err("duplicate --game-rules option".into());
                }
                let value = args.next().ok_or("missing --game-rules value")?;
                let value = value.to_str().ok_or("--game-rules value is not valid UTF-8")?;
                overrides.game_rules = Some(value.parse::<GameRules>()?);
            }
            _ => remaining.push(arg),
        }
    }
    Ok((overrides, remaining))
}

/// Reads the `<mods_dir>/<mod>/mod.toml` of every mod in `enabled_ids` that declares a profile or rules.
pub fn read_mod_declarations(
    mods_dir: &Path,
    enabled_ids: &[String],
) -> Result<Vec<ModProfileDeclaration>, String> {
    let mut dirs: Vec<_> = std::fs::read_dir(mods_dir)
        .map_err(|error| format!("cannot read mods directory {}: {error}", mods_dir.display()))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.join("mod.toml").is_file())
        .collect();
    dirs.sort();
    let mut declarations = Vec::new();
    for dir in dirs {
        let manifest_path = dir.join("mod.toml");
        let manifest = ModManifest::load_from_file(&manifest_path)
            .map_err(|error| format!("cannot read {}: {error}", manifest_path.display()))?;
        if !enabled_ids.contains(&manifest.id) {
            continue;
        }
        let declaration = ModProfileDeclaration::from(&manifest);
        if declaration.data_profile.is_some() || declaration.game_rules.is_some() {
            declarations.push(declaration);
        }
    }
    Ok(declarations)
}

fn single_declared<T: Copy + PartialEq + std::fmt::Display>(
    what: &str,
    declared: impl Iterator<Item = (String, T)>,
) -> Result<Option<T>, String> {
    let mut chosen: Option<(String, T)> = None;
    for (mod_id, value) in declared {
        match &chosen {
            Some((first_id, first)) if *first != value => {
                return Err(format!(
                    "enabled mods declare conflicting {what}: {first_id} declares {first}, {mod_id} declares {value}"
                ));
            }
            Some(_) => {}
            None => chosen = Some((mod_id, value)),
        }
    }
    Ok(chosen.map(|(_, value)| value))
}

/// Resolves the profile: CLI overrides, then enabled mod declarations, then `--d2r`, then 1.14d.
/// Data profile and game rules each take the first source that names them; rules not named by
/// any source follow the resolved data profile.
pub fn resolve_runtime_profile(
    cli: ProfileOverrides,
    mods: &[ModProfileDeclaration],
    d2r_flag: bool,
) -> Result<RuntimeProfile, String> {
    let mod_profile = single_declared(
        "data profiles",
        mods.iter().filter_map(|decl| decl.data_profile.map(|profile| (decl.mod_id.clone(), profile))),
    )?;
    let mut mod_rules = Vec::new();
    for decl in mods {
        if let Some(raw) = &decl.game_rules {
            let rules = raw.parse::<GameRules>().map_err(|error| format!("mod {}: {error}", decl.mod_id))?;
            mod_rules.push((decl.mod_id.clone(), rules));
        }
    }
    let mod_rules = single_declared("game rules", mod_rules.into_iter())?;

    let base = RuntimeProfile::from_native_flag(d2r_flag);
    let data_profile = cli.data_profile.or(mod_profile).unwrap_or(base.data_profile);
    if d2r_flag && !data_profile.is_d2r_schema() {
        let declaring_mod = mods.iter().find(|decl| decl.data_profile == Some(data_profile));
        return Err(match (cli.data_profile, declaring_mod) {
            (Some(_), _) => format!("--d2r cannot be combined with --data-profile {data_profile}"),
            (None, Some(decl)) => format!(
                "--d2r cannot be combined with data profile {data_profile} declared by mod {}",
                decl.mod_id
            ),
            (None, None) => format!("--d2r cannot be combined with data profile {data_profile}"),
        });
    }
    let game_rules = cli.game_rules.or(mod_rules).unwrap_or(GameRules::default_for_profile(data_profile));
    Ok(RuntimeProfile::new(data_profile, game_rules))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(id: &str, profile: Option<DataProfile>, rules: Option<&str>) -> ModProfileDeclaration {
        ModProfileDeclaration {
            mod_id: id.to_owned(),
            data_profile: profile,
            game_rules: rules.map(str::to_owned),
        }
    }

    fn args(items: &[&str]) -> impl Iterator<Item = OsString> {
        items.iter().map(OsString::from).collect::<Vec<_>>().into_iter()
    }

    #[test]
    fn default_and_d2r_flag_are_backwards_compatible() {
        assert_eq!(
            resolve_runtime_profile(ProfileOverrides::default(), &[], false),
            Ok(RuntimeProfile::legacy_114d())
        );
        let native = resolve_runtime_profile(ProfileOverrides::default(), &[], true).unwrap();
        assert_eq!(native, RuntimeProfile::d2r34_vanilla());
        assert!(native.uses_d2r_data());
    }

    #[test]
    fn mods_declare_profile_and_rules() {
        let mods = [decl("a", Some(DataProfile::D2r34Extended), Some("classic-113c"))];
        assert_eq!(
            resolve_runtime_profile(ProfileOverrides::default(), &mods, false),
            Ok(RuntimeProfile::d2r34_classic_113c())
        );
        let profile_only = [decl("a", Some(DataProfile::D2r34Extended), None)];
        assert_eq!(
            resolve_runtime_profile(ProfileOverrides::default(), &profile_only, false),
            Ok(RuntimeProfile::d2r34_classic_113c())
        );
        let rules_only = [decl("a", None, Some("d2r34"))];
        assert_eq!(
            resolve_runtime_profile(ProfileOverrides::default(), &rules_only, false),
            Ok(RuntimeProfile::new(DataProfile::Legacy114d, GameRules::D2r34))
        );
    }

    #[test]
    fn cli_overrides_mods_and_d2r() {
        let mods = [decl("a", Some(DataProfile::D2r34Extended), Some("classic-113c"))];
        let cli = ProfileOverrides {
            data_profile: Some(DataProfile::D2r34Vanilla),
            game_rules: Some(GameRules::D2r34),
        };
        assert_eq!(resolve_runtime_profile(cli, &mods, false), Ok(RuntimeProfile::d2r34_vanilla()));
        let rules_only = ProfileOverrides { data_profile: None, game_rules: Some(GameRules::Legacy114d) };
        assert_eq!(
            resolve_runtime_profile(rules_only, &mods, true),
            Ok(RuntimeProfile::new(DataProfile::D2r34Extended, GameRules::Legacy114d))
        );
        let extended = ProfileOverrides { data_profile: Some(DataProfile::D2r34Extended), game_rules: None };
        assert_eq!(
            resolve_runtime_profile(extended, &[], true),
            Ok(RuntimeProfile::d2r34_classic_113c())
        );
    }

    #[test]
    fn d2r_flag_conflicts_with_legacy_cli_profile() {
        let cli = ProfileOverrides { data_profile: Some(DataProfile::Legacy114d), game_rules: None };
        let error = resolve_runtime_profile(cli, &[], true).unwrap_err();
        assert!(error.contains("--d2r cannot be combined with --data-profile legacy-114d"), "{error}");
    }

    #[test]
    fn d2r_flag_conflicts_with_a_legacy_profile_declared_by_a_mod() {
        let mods = [decl("m", Some(DataProfile::Legacy114d), None)];
        let error = resolve_runtime_profile(ProfileOverrides::default(), &mods, true).unwrap_err();
        assert!(error.contains("--d2r cannot be combined with data profile legacy-114d declared by mod m"), "{error}");
        assert!(resolve_runtime_profile(ProfileOverrides::default(), &mods, false).is_ok());
        // Rules-only declarations name no data profile and leave --d2r alone.
        let rules_only = [decl("m", None, Some("classic-113c"))];
        assert!(resolve_runtime_profile(ProfileOverrides::default(), &rules_only, true).is_ok());
        // A D2R profile from the command line replaces the mod's legacy one.
        let cli = ProfileOverrides { data_profile: Some(DataProfile::D2r34Vanilla), game_rules: None };
        assert_eq!(resolve_runtime_profile(cli, &mods, true), Ok(RuntimeProfile::d2r34_vanilla()));
    }

    #[test]
    fn conflicting_mods_are_rejected_and_agreeing_mods_are_not() {
        let conflicting_profiles = [
            decl("a", Some(DataProfile::D2r34Extended), None),
            decl("b", Some(DataProfile::D2r34Vanilla), None),
        ];
        let error =
            resolve_runtime_profile(ProfileOverrides::default(), &conflicting_profiles, false).unwrap_err();
        assert!(error.contains("conflicting data profiles") && error.contains('a') && error.contains('b'), "{error}");

        let conflicting_rules = [decl("a", None, Some("d2r34")), decl("b", None, Some("classic-113c"))];
        let error = resolve_runtime_profile(ProfileOverrides::default(), &conflicting_rules, false).unwrap_err();
        assert!(error.contains("conflicting game rules"), "{error}");

        let agreeing = [
            decl("a", Some(DataProfile::D2r34Extended), Some("classic-113c")),
            decl("b", Some(DataProfile::D2r34Extended), Some("classic-113c-extended")),
        ];
        assert_eq!(
            resolve_runtime_profile(ProfileOverrides::default(), &agreeing, false),
            Ok(RuntimeProfile::d2r34_classic_113c())
        );
        // A CLI override does not hide a conflict between the mods themselves.
        let cli = ProfileOverrides { data_profile: Some(DataProfile::Legacy114d), game_rules: None };
        assert!(resolve_runtime_profile(cli, &conflicting_profiles, false).is_err());
    }

    #[test]
    fn unknown_mod_rules_are_rejected() {
        let error = resolve_runtime_profile(ProfileOverrides::default(), &[decl("a", None, Some("custom-1.0"))], false)
            .unwrap_err();
        assert!(error.contains("mod a") && error.contains("custom-1.0"), "{error}");
    }

    #[test]
    fn flags_are_extracted_and_validated() {
        let (overrides, rest) = extract_profile_flags(args(&[
            "serve-tcpip",
            "--data-profile",
            "d2r34-extended",
            "--d2r",
            "--game-rules",
            "1.13c",
        ]))
        .unwrap();
        assert_eq!(overrides.data_profile, Some(DataProfile::D2r34Extended));
        assert_eq!(overrides.game_rules, Some(GameRules::Classic113cExtended));
        assert_eq!(rest, ["serve-tcpip", "--d2r"].map(OsString::from));

        let (none, rest) = extract_profile_flags(args(&["serve-control"])).unwrap();
        assert_eq!(none, ProfileOverrides::default());
        assert_eq!(rest, ["serve-control"].map(OsString::from));

        assert!(extract_profile_flags(args(&["--data-profile"])).is_err());
        assert!(extract_profile_flags(args(&["--game-rules", "bogus"])).is_err());
        assert!(extract_profile_flags(args(&["--data-profile", "extended", "--data-profile", "extended"])).is_err());
    }

    #[test]
    fn declarations_come_from_enabled_mod_manifests_only() {
        let tmp = tempfile::tempdir().unwrap();
        for (dir, body) in [
            ("on", "id = 'on'\nname = 'On'\nversion = '1.0.0'\ndata_profile = 'd2r34-extended'\ngame_rules = 'classic-113c'\n"),
            ("off", "id = 'off'\nname = 'Off'\nversion = '1.0.0'\ndata_profile = 'legacy-114d'\n"),
            ("plain", "id = 'plain'\nname = 'Plain'\nversion = '1.0.0'\n"),
        ] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
            std::fs::write(tmp.path().join(dir).join("mod.toml"), body).unwrap();
        }
        let enabled = ["on".to_owned(), "plain".to_owned()];
        let found = read_mod_declarations(tmp.path(), &enabled).unwrap();
        assert_eq!(found, [decl("on", Some(DataProfile::D2r34Extended), Some("classic-113c"))]);
        assert!(read_mod_declarations(&tmp.path().join("missing"), &enabled).is_err());
    }
}
