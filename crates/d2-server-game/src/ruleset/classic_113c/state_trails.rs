//! Classic 1.13c state trails: state 13 takes 1.14d's exit and state 22 lays the fixed melt trail.

#[cfg(test)]
mod tests {
    use crate::monster::live::combat::mon_skill::{plan_walk_trails, MeltTrail, WalkTrails, MELT_MISSILE, MELT_SKILL};

    const AT: (i32, i32) = (5000, 6000);
    /// Step offsets per octant: the oracle's step table slots through the composite offset tables.
    const STEPS: [(i32, i32); 8] = [(-2, -2), (0, -2), (2, -2), (2, 0), (2, 2), (0, 2), (-2, 2), (-2, 0)];

    /// One step on, then two more: x + dx, target x + 3 dx.
    fn spot_from(at: (i32, i32), (dx, dy): (i32, i32)) -> MeltTrail {
        MeltTrail { origin: (at.0 + dx, at.1 + dy), aim: (at.0 + 3 * dx, at.1 + 3 * dy) }
    }

    #[test]
    fn melt_trail_ids_match_the_oracle() {
        assert_eq!((MELT_MISSILE, MELT_SKILL), (143, 173));
    }

    #[test]
    fn state_13_takes_the_exit_under_classic_rules() {
        for direction in 0..=u8::MAX {
            let plan = plan_walk_trails(true, true, false, true, direction, AT);
            assert_eq!(plan, WalkTrails { blaze: false, melt: None }, "direction {direction}");
        }
    }

    #[test]
    fn state_13_keeps_its_list_trail_under_other_rules() {
        assert!(plan_walk_trails(false, true, false, true, 0, AT).blaze);
        assert!(!plan_walk_trails(false, true, false, false, 0, AT).blaze, "no cell change");
        assert!(!plan_walk_trails(false, false, false, true, 0, AT).blaze, "no state");
    }

    #[test]
    fn state_22_lays_the_fixed_trail_in_every_octant() {
        for (octant, step) in STEPS.into_iter().enumerate() {
            for classic in [true, false] {
                let direction = (octant * 8) as u8;
                let plan = plan_walk_trails(classic, false, true, true, direction, AT);
                assert_eq!(plan.melt, Some(spot_from(AT, step)), "octant {octant} classic {classic}");
                assert!(!plan.blaze);
            }
        }
    }

    #[test]
    fn state_22_octant_edges_and_wrap() {
        let melt = |direction| plan_walk_trails(true, false, true, true, direction, AT).melt;
        assert_eq!(melt(3), Some(spot_from(AT, STEPS[0])));
        assert_eq!(melt(4), Some(spot_from(AT, STEPS[1])));
        assert_eq!(melt(60), Some(spot_from(AT, STEPS[0])));
        assert_eq!(melt(63), Some(spot_from(AT, STEPS[0])));
        assert_eq!(melt(0x40 + 8), Some(spot_from(AT, STEPS[1])), "masked to six bits");
        assert_eq!(melt(255), Some(spot_from(AT, STEPS[0])));
    }

    #[test]
    fn state_22_needs_a_cell_change_and_ignores_the_blaze_state() {
        assert_eq!(plan_walk_trails(true, false, true, false, 0, AT).melt, None);
        assert_eq!(plan_walk_trails(true, false, false, true, 0, AT).melt, None);
        let both = plan_walk_trails(true, true, true, true, 16, AT);
        assert_eq!(both, WalkTrails { blaze: false, melt: Some(spot_from(AT, STEPS[2])) });
    }

    #[test]
    fn state_22_trail_survives_extreme_positions_without_panicking() {
        for at in [(0, 0), (-5, -5), (65_535, 65_535), (i16::MAX as i32, i16::MIN as i32)] {
            for direction in [0u8, 17, 40, 255] {
                assert!(plan_walk_trails(true, true, true, true, direction, at).melt.is_some());
            }
        }
    }
}
