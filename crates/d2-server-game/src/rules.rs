//! Game rules selection: which mechanics the host runs, independent of the table data layout.

use d2_tables::DataProfile;
use std::{fmt, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GameRules {
    #[default]
    Legacy114d,
    D2r34,
    Classic113cExtended,
}

impl GameRules {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Legacy114d => "legacy-114d",
            Self::D2r34 => "d2r34",
            Self::Classic113cExtended => "classic-113c",
        }
    }

    pub const fn is_d2r34(&self) -> bool {
        matches!(self, Self::D2r34)
    }

    pub const fn is_classic_mechanics(&self) -> bool {
        matches!(self, Self::Legacy114d | Self::Classic113cExtended)
    }

    pub const fn is_classic_113c_extended(&self) -> bool {
        matches!(self, Self::Classic113cExtended)
    }

    pub const fn default_for_profile(profile: DataProfile) -> Self {
        match profile {
            DataProfile::Legacy114d => Self::Legacy114d,
            DataProfile::D2r34Vanilla => Self::D2r34,
            DataProfile::D2r34Extended => Self::Classic113cExtended,
        }
    }
}

impl fmt::Display for GameRules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GameRules {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "legacy-114d" | "114d" | "1.14d" => Ok(Self::Legacy114d),
            "d2r34" | "d2r-3.4" => Ok(Self::D2r34),
            "classic-113c" | "classic-113c-extended" | "113c" | "1.13c" => Ok(Self::Classic113cExtended),
            _ => Err(format!("unknown game rules {raw:?}")),
        }
    }
}

/// The table layout and the mechanics a host process runs with, resolved once at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RuntimeProfile {
    pub data_profile: DataProfile,
    pub game_rules: GameRules,
}

impl RuntimeProfile {
    pub const fn new(data_profile: DataProfile, game_rules: GameRules) -> Self {
        Self { data_profile, game_rules }
    }

    /// The profile with the rules that normally go with its data.
    pub const fn from_data_profile(data_profile: DataProfile) -> Self {
        Self::new(data_profile, GameRules::default_for_profile(data_profile))
    }

    pub const fn legacy_114d() -> Self {
        Self::from_data_profile(DataProfile::Legacy114d)
    }

    pub const fn d2r34_vanilla() -> Self {
        Self::from_data_profile(DataProfile::D2r34Vanilla)
    }

    pub const fn d2r34_classic_113c() -> Self {
        Self::from_data_profile(DataProfile::D2r34Extended)
    }

    /// The profile of the legacy `--d2r` switch: native D2R data and rules when set, else 1.14d.
    pub const fn from_native_flag(native: bool) -> Self {
        if native { Self::d2r34_vanilla() } else { Self::legacy_114d() }
    }

    pub const fn with_data_profile(mut self, data_profile: DataProfile) -> Self {
        self.data_profile = data_profile;
        self
    }

    pub const fn with_game_rules(mut self, game_rules: GameRules) -> Self {
        self.game_rules = game_rules;
        self
    }

    pub const fn uses_d2r_data(&self) -> bool {
        self.data_profile.is_d2r_schema()
    }

    pub const fn uses_d2r34_rules(&self) -> bool {
        self.game_rules.is_d2r34()
    }

    pub const fn uses_classic_113c_rules(&self) -> bool {
        self.game_rules.is_classic_113c_extended()
    }
}

impl Default for RuntimeProfile {
    fn default() -> Self {
        Self::legacy_114d()
    }
}

impl fmt::Display for RuntimeProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "data-profile={} game-rules={}", self.data_profile, self.game_rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_round_trip_and_accept_aliases() {
        for rules in [GameRules::Legacy114d, GameRules::D2r34, GameRules::Classic113cExtended] {
            assert_eq!(rules.as_str().parse::<GameRules>(), Ok(rules));
            assert_eq!(rules.to_string(), rules.as_str());
        }
        for (alias, rules) in [
            ("1.14D", GameRules::Legacy114d),
            (" D2R-3.4 ", GameRules::D2r34),
            ("Classic-113c-Extended", GameRules::Classic113cExtended),
            ("1.13c", GameRules::Classic113cExtended),
        ] {
            assert_eq!(alias.parse::<GameRules>(), Ok(rules));
        }
        assert!("custom".parse::<GameRules>().is_err());
        assert!("".parse::<GameRules>().is_err());
    }

    #[test]
    fn rules_semantic_helpers() {
        assert_eq!(GameRules::default(), GameRules::Legacy114d);
        assert!(GameRules::D2r34.is_d2r34());
        assert!(!GameRules::Legacy114d.is_d2r34());
        assert!(!GameRules::Classic113cExtended.is_d2r34());
        assert!(GameRules::Legacy114d.is_classic_mechanics());
        assert!(GameRules::Classic113cExtended.is_classic_mechanics());
        assert!(!GameRules::D2r34.is_classic_mechanics());
        assert!(GameRules::Classic113cExtended.is_classic_113c_extended());
        assert!(!GameRules::Legacy114d.is_classic_113c_extended());
        assert!(!GameRules::D2r34.is_classic_113c_extended());
    }

    #[test]
    fn default_rules_follow_the_data_profile() {
        assert_eq!(GameRules::default_for_profile(DataProfile::Legacy114d), GameRules::Legacy114d);
        assert_eq!(GameRules::default_for_profile(DataProfile::D2r34Vanilla), GameRules::D2r34);
        assert_eq!(
            GameRules::default_for_profile(DataProfile::D2r34Extended),
            GameRules::Classic113cExtended
        );
    }

    #[test]
    fn runtime_profile_constructors_and_flags() {
        let legacy = RuntimeProfile::legacy_114d();
        assert_eq!(RuntimeProfile::default(), legacy);
        assert_eq!(legacy, RuntimeProfile::from_native_flag(false));
        assert!(!legacy.uses_d2r_data() && !legacy.uses_d2r34_rules() && !legacy.uses_classic_113c_rules());

        let custom = legacy.with_data_profile(DataProfile::D2r34Extended).with_game_rules(GameRules::D2r34);
        assert_eq!(custom, RuntimeProfile::new(DataProfile::D2r34Extended, GameRules::D2r34));

        let vanilla = RuntimeProfile::d2r34_vanilla();
        assert_eq!(vanilla, RuntimeProfile::from_native_flag(true));
        assert_eq!(vanilla, RuntimeProfile::new(DataProfile::D2r34Vanilla, GameRules::D2r34));
        assert!(vanilla.uses_d2r_data() && vanilla.uses_d2r34_rules() && !vanilla.uses_classic_113c_rules());

        let extended = RuntimeProfile::d2r34_classic_113c();
        assert_eq!(extended.data_profile, DataProfile::D2r34Extended);
        assert_eq!(extended.game_rules, GameRules::Classic113cExtended);
        assert!(extended.uses_d2r_data() && !extended.uses_d2r34_rules() && extended.uses_classic_113c_rules());
        assert_eq!(extended.to_string(), "data-profile=d2r34-extended game-rules=classic-113c");
    }
}
