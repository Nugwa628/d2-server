//! Classic 1.13c owner leash: a leashed pet more than `warp_beyond` sub-tiles from its owner is warped to the owner, unless it
//! is fighting within `hard_beyond`, where it is held for at most `hold_max_ms`. Checked once every 25 frames. The pettypes
//! come from `[config.owner_leash] pettypes`; none are configured by default.

use std::io::{Error, ErrorKind, Result};

use d2_mod::ModConfig;

use super::pet_spread::pet_types;

const WARP_BEYOND: i32 = 20;
const HARD_BEYOND: i32 = 40;
const HOLD_MAX_MS: u64 = 4000;
/// A pet fights when its live target stands within this many sub-tiles of the owner and of the pet.
pub(crate) const FIGHT_NEAR: i32 = 25;
/// The check runs once a second at 25 frames a second.
const CHECK_EVERY_FRAMES: u32 = 25;
/// Milliseconds in one server frame.
pub(crate) const FRAME_MS: u64 = 40;
const SLOT_COUNT: usize = 16;
const MODE_DEATH: u32 = 0;
const MODE_DEAD: u32 = 12;

/// What the check does with a leashed pet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Stay,
    Held,
    Warp,
}

/// The leashed pettypes and the distances and hold time of the leash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnerLeash {
    pet_types: Vec<usize>,
    warp_beyond: i32,
    hard_beyond: i32,
    hold_max_ms: u64,
}

impl Default for OwnerLeash {
    fn default() -> Self {
        Self { pet_types: Vec::new(), warp_beyond: WARP_BEYOND, hard_beyond: HARD_BEYOND, hold_max_ms: HOLD_MAX_MS }
    }
}

impl OwnerLeash {
    pub(crate) fn from_mod_config(config: &ModConfig) -> Result<Self> {
        let default = Self::default();
        let number = |key: &str, default: i64| -> Result<i64> {
            let key = format!("owner_leash.{key}");
            match config.get(&key) {
                None => Ok(default),
                Some(value) => value
                    .as_integer()
                    .filter(|&n| n > 0 && n <= i64::from(i32::MAX))
                    .ok_or_else(|| Error::new(ErrorKind::InvalidData, format!("[config] {key}: expected an integer of at least 1"))),
            }
        };
        let leash = Self {
            pet_types: pet_types(config, "owner_leash.pettypes")?,
            warp_beyond: number("warp_beyond", i64::from(default.warp_beyond))? as i32,
            hard_beyond: number("hard_beyond", i64::from(default.hard_beyond))? as i32,
            hold_max_ms: number("hold_max_ms", default.hold_max_ms as i64)? as u64,
        };
        if leash.hard_beyond < leash.warp_beyond {
            return Err(Error::new(ErrorKind::InvalidData, "[config.owner_leash] hard_beyond is below warp_beyond"));
        }
        Ok(leash)
    }

    pub(crate) fn pet_types(&self) -> &[usize] {
        &self.pet_types
    }

    /// The check is due on this frame; false for every frame when no pettype is leashed.
    pub(crate) fn due(&self, frame: u32) -> bool {
        !self.pet_types.is_empty() && frame.is_multiple_of(CHECK_EVERY_FRAMES)
    }

    /// Farther than the warp distance and fighting within the hard distance: this check is part of a hold.
    pub(crate) fn would_hold(&self, distance_sq: i64, fighting: bool) -> bool {
        fighting && distance_sq > sq(self.warp_beyond) && distance_sq <= sq(self.hard_beyond)
    }

    /// `held_ms` is the time since the first check of this hold, from [`HoldTable::hold_for`].
    pub(crate) fn decide(&self, distance_sq: i64, fighting: bool, held_ms: u64) -> Verdict {
        if distance_sq <= sq(self.warp_beyond) {
            Verdict::Stay
        } else if self.would_hold(distance_sq, fighting) && held_ms < self.hold_max_ms {
            Verdict::Held
        } else {
            Verdict::Warp
        }
    }
}

fn sq(distance: i32) -> i64 {
    i64::from(distance) * i64::from(distance)
}

pub(crate) fn distance_sq(a: (i32, i32), b: (i32, i32)) -> i64 {
    let (dx, dy) = (i64::from(a.0) - i64::from(b.0), i64::from(a.1) - i64::from(b.1));
    dx * dx + dy * dy
}

/// A target that is not in death or dead mode.
pub(crate) fn alive(mode: u32) -> bool {
    mode != MODE_DEATH && mode != MODE_DEAD
}

/// A live target in the pet's reach and within [`FIGHT_NEAR`] of the owner.
pub(crate) fn fighting(live_target: bool, target_in_reach: bool, target_owner_sq: i64) -> bool {
    live_target && target_in_reach && target_owner_sq <= sq(FIGHT_NEAR)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Hold {
    pet: u32,
    since_ms: u64,
}

/// The first check of each pet's current hold, 16 pets by id; a new pet takes a free slot or else the oldest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HoldTable([Hold; SLOT_COUNT]);

impl HoldTable {
    /// With `would_hold`: milliseconds since the pet's first holding check (0 at that check). Without: ends the hold and gives 0.
    pub(crate) fn hold_for(&mut self, pet: u32, would_hold: bool, now_ms: u64) -> u64 {
        let (mut free, mut oldest) = (None, 0);
        for i in 0..SLOT_COUNT {
            let hold = self.0[i];
            if hold.since_ms != 0 && hold.pet == pet {
                if would_hold {
                    return now_ms.wrapping_sub(hold.since_ms);
                }
                self.0[i].since_ms = 0;
                return 0;
            }
            if hold.since_ms == 0 && free.is_none() {
                free = Some(i);
            }
            if hold.since_ms < self.0[oldest].since_ms {
                oldest = i;
            }
        }
        if would_hold {
            // A hold starting at time 0 is stored as 1 so a slot never reads as free.
            self.0[free.unwrap_or(oldest)] = Hold { pet, since_ms: now_ms.max(1) };
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ruleset::classic_113c::golden::Golden;
    use crate::ruleset::classic_113c::pet_spread::tests::config;

    const GOLDEN: &str = include_str!("golden/spirit_warp.tsv");

    fn rows(kind: i64) -> Vec<Vec<i64>> {
        let table = Golden::parse(GOLDEN).unwrap();
        assert_eq!(table.oracle.as_ref().map(|(_, path)| path.as_str()), Some("plugin/src/spirit_warp_logic.h"));
        assert_eq!(table.header, ["kind", "a", "b", "c", "d", "e", "r0"]);
        table.rows.iter().filter(|r| r[0] == kind).map(|r| r[1..].to_vec()).collect()
    }

    fn defaults() -> OwnerLeash {
        OwnerLeash { pet_types: vec![1], ..Default::default() }
    }

    #[test]
    fn golden_table_covers_every_function() {
        assert_eq!([0, 1, 2, 3, 4, 5, 6].map(|k| rows(k).len()), [6, 49, 18, 20, 64, 77, 33]);
    }

    #[test]
    fn constants_match_the_golden_table() {
        let want: Vec<i64> = rows(0).iter().map(|r| r[5]).collect();
        let leash = defaults();
        let got = [leash.warp_beyond, leash.hard_beyond, leash.hold_max_ms as i32, FIGHT_NEAR, CHECK_EVERY_FRAMES as i32, SLOT_COUNT as i32];
        assert_eq!(got.map(i64::from).to_vec(), want);
        assert_eq!(FRAME_MS * u64::from(CHECK_EVERY_FRAMES), 1000);
    }

    #[test]
    fn distance_alive_and_fighting_match_the_golden_table() {
        for r in rows(1) {
            assert_eq!(distance_sq((r[0] as i32, r[1] as i32), (r[2] as i32, r[3] as i32)), r[5], "{r:?}");
        }
        for r in rows(2) {
            assert_eq!(alive(r[0] as u32), r[5] == 1, "mode {}", r[0]);
        }
        for r in rows(3) {
            assert_eq!(fighting(r[0] == 1, r[1] == 1, r[2]), r[5] == 1, "{r:?}");
        }
    }

    #[test]
    fn verdict_and_frame_check_match_the_golden_table() {
        let leash = defaults();
        for r in rows(4) {
            let want = [Verdict::Stay, Verdict::Held, Verdict::Warp][r[5] as usize];
            assert_eq!(leash.decide(r[0], r[1] == 1, r[2] as u64), want, "{r:?}");
        }
        for r in rows(5) {
            assert_eq!(leash.due(r[0] as u32), r[5] == 1, "frame {}", r[0]);
        }
    }

    #[test]
    fn hold_table_replays_the_golden_scripts() {
        let mut table = HoldTable::default();
        let mut scenario = -1;
        for r in rows(6) {
            if r[0] != scenario {
                (scenario, table) = (r[0], HoldTable::default());
            }
            assert_eq!(table.hold_for(r[2] as u32, r[3] == 1, r[4] as u64) as i64, r[5], "{r:?}");
        }
    }

    #[test]
    fn nothing_is_leashed_by_default() {
        let leash = OwnerLeash::from_mod_config(&ModConfig::default()).unwrap();
        assert_eq!(leash, OwnerLeash::default());
        assert!(leash.pet_types().is_empty());
        assert!((0..100).all(|frame| !leash.due(frame)));
    }

    #[test]
    fn config_sets_pettypes_and_thresholds() {
        let leash = OwnerLeash::from_mod_config(&config(
            "[config.owner_leash]\npettypes = [30, 31]\nwarp_beyond = 10\nhard_beyond = 12\nhold_max_ms = 500",
        ))
        .unwrap();
        assert_eq!(leash.pet_types(), [30, 31]);
        assert!(leash.due(25) && leash.due(50) && !leash.due(30));
        assert_eq!(leash.decide(100, true, 0), Verdict::Stay);
        assert_eq!(leash.decide(101, true, 499), Verdict::Held);
        assert_eq!(leash.decide(101, true, 500), Verdict::Warp);
        assert_eq!(leash.decide(145, true, 0), Verdict::Warp);
        assert_eq!(leash.decide(101, false, 0), Verdict::Warp);
    }

    #[test]
    fn bad_config_is_refused() {
        for bad in ["warp_beyond = 0", "warp_beyond = \"x\"", "hold_max_ms = -1", "pettypes = 3", "warp_beyond = 30\nhard_beyond = 29"] {
            let error = OwnerLeash::from_mod_config(&config(&format!("[config.owner_leash]\n{bad}"))).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{bad}");
        }
    }
}
