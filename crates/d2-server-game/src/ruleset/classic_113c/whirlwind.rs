//! Classic 1.13c whirlwind hit rate: every `srvdofunc == 76` row waits a table delay derived from the weapon's attack frames.

/// Frames between hits without a weapon.
pub(crate) const NO_WEAPON_DELAY: i32 = 10;

/// The delay table: attack frames at 1.13c's speed to frames between hits.
pub(crate) const fn classic_delay(frames: i32) -> i32 {
    match frames {
        ..12 => 4,
        12..15 => 6,
        15..18 => 8,
        18..20 => 10,
        20..23 => 12,
        23..26 => 14,
        _ => 16,
    }
}

#[cfg(test)]
mod oracle {
    //! The D2R-side rescale of the oracle, kept only to check the table against the golden grid.
    use super::{NO_WEAPON_DELAY, classic_delay};

    const SPEED_MIN: i32 = 15;

    pub(super) const fn d2r_speed(rate: i32, ias: i32, speed_max: i32) -> i32 {
        let s = rate + if ias != 0 && ias != -120 { ias * 120 / (ias + 120) } else { 0 };
        if s < SPEED_MIN { SPEED_MIN } else if s > speed_max { speed_max } else { s }
    }

    pub(super) const fn classic_speed(rate: i32, ias: i32) -> i32 {
        (if rate >= 100 { rate } else { rate + 100 }) + ias
    }

    pub(super) const fn hit_delay(d2r_frames: i32, rate: i32, ias: i32, speed_max: i32, have_weapon: bool) -> i32 {
        if !have_weapon {
            return NO_WEAPON_DELAY;
        }
        let classic = classic_speed(rate, ias);
        let frames = if classic > 0 { (d2r_frames as i64 * d2r_speed(rate, ias, speed_max) as i64 / classic as i64) as i32 } else { d2r_frames };
        classic_delay(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::oracle::{classic_speed, d2r_speed, hit_delay};
    use super::*;
    use crate::ruleset::classic_113c::golden::Golden;

    const GOLDEN: &str = include_str!("golden/whirlwind.tsv");

    #[test]
    fn table_edges() {
        let edges = [(0, 4), (11, 4), (12, 6), (14, 6), (15, 8), (17, 8), (18, 10), (19, 10), (20, 12), (22, 12), (23, 14), (25, 14), (26, 16), (200, 16)];
        for (frames, delay) in edges {
            assert_eq!(classic_delay(frames), delay, "frames {frames}");
        }
        assert_eq!(classic_delay(-5), 4);
    }

    #[test]
    fn matches_the_golden_grid() {
        let golden = Golden::parse(GOLDEN).unwrap();
        assert_eq!(golden.header, ["fn", "a", "b", "c", "d", "e", "out"]);
        assert!(golden.oracle.as_ref().is_some_and(|(_, path)| path == "plugin/src/whirlwind_logic.h"));
        let mut seen = [0usize; 4];
        for r in golden.records() {
            let (a, b, c, d, e) = (r["a"] as i32, r["b"] as i32, r["c"] as i32, r["d"] as i32, r["e"] != 0);
            let got = match r["fn"] {
                0 => classic_delay(a),
                1 => d2r_speed(a, b, c),
                2 => classic_speed(a, b),
                3 => hit_delay(a, b, c, d, e),
                other => panic!("unknown function {other}"),
            };
            assert_eq!(i64::from(got), r["out"], "row {r:?}");
            seen[r["fn"] as usize] += 1;
        }
        assert!(seen.iter().all(|&n| n > 0), "every function has rows: {seen:?}");
    }
}
