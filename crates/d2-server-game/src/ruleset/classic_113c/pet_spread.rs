//! Classic 1.13c pet-warp spread: an immobile warp pet that a warp leaves on its owner's own sub-tile goes to the first
//! free ring spot instead. The pettypes come from `[config.pet_spread] pettypes`; none are configured by default.

use std::io::{Error, ErrorKind, Result};

use d2_mod::ModConfig;

/// Ring spots as sub-tile offsets from the owner: 8 at 3, then rings of 16 at 5 and 7.
pub(crate) const RING: [(i8, i8); 40] = [
    (3, 0), (0, 3), (-3, 0), (0, -3), (3, 3), (-3, 3), (-3, -3), (3, -3),
    (5, 0), (0, 5), (-5, 0), (0, -5), (5, 5), (-5, 5), (-5, -5), (5, -5),
    (5, 2), (2, 5), (-2, 5), (-5, 2), (-5, -2), (-2, -5), (2, -5), (5, -2),
    (7, 0), (0, 7), (-7, 0), (0, -7), (7, 7), (-7, 7), (-7, -7), (7, -7),
    (7, 3), (3, 7), (-3, 7), (-7, 3), (-7, -3), (-3, -7), (3, -7), (7, -3),
];

/// Collision bits a ring spot must be free of: wall, leap, object, door, unit related, player, monster and pet.
pub(crate) const SPOT_MASK: u16 = 0x1c09 | 0x0080 | 0x0100 | 0x2000;

/// A spot is taken when a pet placed in the same gather stands within this many sub-tiles (Chebyshev).
const TAKEN_WITHIN: i32 = 2;

/// The pettypes that are spread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PetSpread {
    pet_types: Vec<usize>,
}

impl PetSpread {
    pub(crate) fn from_mod_config(config: &ModConfig) -> Result<Self> {
        Ok(Self { pet_types: pet_types(config, "pet_spread.pettypes")? })
    }

    pub(crate) fn covers(&self, pet_type: usize) -> bool {
        self.pet_types.contains(&pet_type)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pet_types.is_empty()
    }
}

/// The pettype ids of a config array; an absent key is an empty list. Pettype 0 is no pet type.
pub(crate) fn pet_types(config: &ModConfig, key: &str) -> Result<Vec<usize>> {
    let bad = |what: &str| Error::new(ErrorKind::InvalidData, format!("[config] {key}: {what}"));
    let Some(value) = config.get(key) else { return Ok(Vec::new()) };
    let list = value.as_array().ok_or_else(|| bad("expected an array of pettype ids"))?;
    list.iter()
        .map(|id| id.as_integer().and_then(|id| usize::try_from(id).ok()).filter(|&id| id > 0).ok_or_else(|| bad("ids are integers of at least 1")))
        .collect()
}

/// The warp left the pet on its owner's spot (within one sub-tile).
pub(crate) fn on_owner(pet: (i32, i32), owner: (i32, i32)) -> bool {
    (pet.0 - owner.0).abs() <= 1 && (pet.1 - owner.1).abs() <= 1
}

/// A pet already placed stands within two sub-tiles of the spot.
pub(crate) fn taken(spot: (i32, i32), placed: &[(i32, i32)]) -> bool {
    placed.iter().any(|p| (spot.0 - p.0).abs() <= TAKEN_WITHIN && (spot.1 - p.1).abs() <= TAKEN_WITHIN)
}

/// The first ring spot around `owner` that no placed pet holds and `free` accepts.
pub(crate) fn first_free_spot(owner: (i32, i32), placed: &[(i32, i32)], mut free: impl FnMut((i32, i32)) -> bool) -> Option<(i32, i32)> {
    RING.iter()
        .map(|&(dx, dy)| (owner.0 + i32::from(dx), owner.1 + i32::from(dy)))
        .find(|&spot| !taken(spot, placed) && free(spot))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ruleset::classic_113c::golden::Golden;

    const GOLDEN: &str = include_str!("golden/pet_spread.tsv");
    const SPOT_SETS: [&[(i32, i32)]; 3] = [&[], &[(50, 50)], &[(50, 50), (60, 52)]];

    pub(crate) fn config(toml: &str) -> ModConfig {
        d2_mod::ModManifest::parse_toml(&format!("id = \"t\"\nname = \"t\"\n{toml}")).unwrap().config
    }

    fn rows(kind: i64) -> Vec<Vec<i64>> {
        let table = Golden::parse(GOLDEN).unwrap();
        assert_eq!(table.oracle.as_ref().map(|(_, path)| path.as_str()), Some("plugin/src/pet_spread_logic.h"));
        assert_eq!(table.header, ["kind", "a", "b", "c", "d", "e", "r0", "r1"]);
        table.rows.iter().filter(|r| r[0] == kind).map(|r| r[1..].to_vec()).collect()
    }

    #[test]
    fn golden_table_covers_every_function() {
        assert_eq!([0, 1, 2, 3].map(|k| rows(k).len()), [40, 2, 81, 693]);
    }

    #[test]
    fn ring_and_mask_match_the_golden_table() {
        for r in rows(0) {
            assert_eq!(RING[r[0] as usize], (r[5] as i8, r[6] as i8), "ring {}", r[0]);
        }
        let constants = rows(1);
        assert_eq!(i64::from(SPOT_MASK), constants[0][5]);
        assert_eq!(RING.len() as i64, constants[1][5]);
    }

    #[test]
    fn on_owner_matches_the_golden_table() {
        for r in rows(2) {
            assert_eq!(on_owner((r[0] as i32, r[1] as i32), (r[2] as i32, r[3] as i32)), r[5] == 1, "{r:?}");
        }
    }

    #[test]
    fn taken_matches_the_golden_table() {
        for r in rows(3) {
            assert_eq!(taken((r[0] as i32, r[1] as i32), SPOT_SETS[r[2] as usize]), r[5] == 1, "{r:?}");
        }
    }

    #[test]
    fn first_free_spot_walks_the_ring_in_order() {
        let owner = (100, 200);
        assert_eq!(first_free_spot(owner, &[], |_| true), Some((103, 200)));
        assert_eq!(first_free_spot(owner, &[(103, 200)], |_| true), Some((100, 203)));
        let blocked = |spot: (i32, i32)| spot.0 - owner.0 != 3 && spot.0 - owner.0 != -3;
        assert_eq!(first_free_spot(owner, &[], blocked), Some((100, 203)));
        let eight_placed: Vec<_> = RING[..8].iter().map(|&(dx, dy)| (owner.0 + i32::from(dx), owner.1 + i32::from(dy))).collect();
        // Every spot of the rings at 5 is within 2 sub-tiles of a placed spot at 3, so the ring at 7 is next.
        assert_eq!(first_free_spot(owner, &eight_placed, |_| true), Some((107, 200)));
        assert_eq!(first_free_spot(owner, &[], |_| false), None);
    }

    #[test]
    fn config_lists_pettypes_and_defaults_to_none() {
        assert!(PetSpread::from_mod_config(&ModConfig::default()).unwrap().is_empty());
        let spread = PetSpread::from_mod_config(&config("[config.pet_spread]\npettypes = [34, 40]")).unwrap();
        assert!(spread.covers(34) && spread.covers(40) && !spread.covers(33) && !spread.is_empty());
        for bad in ["pettypes = 34", "pettypes = [0]", "pettypes = [-3]", "pettypes = [\"a\"]", "pettypes = [3.5]"] {
            let error = PetSpread::from_mod_config(&config(&format!("[config.pet_spread]\n{bad}"))).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{bad}");
        }
    }
}
