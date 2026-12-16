//! Classic 1.13c aimed lob skills: a missile on the lob path flies for the distance to the target point over
//! its speed, not for its table range. The pure arithmetic is pinned to the oracle's golden table.

/// D2R's unit-to-point distance: the longer axis plus half the shorter.
pub(crate) fn distance(dx: i32, dy: i32) -> i32 {
    let (ax, ay) = (dx.wrapping_abs(), dy.wrapping_abs());
    let (hi, lo) = (ax.max(ay), ax.min(ay));
    hi.wrapping_mul(2).wrapping_add(lo) / 2
}

/// Frames for a distance at a speed: zero counts as one, `distance << 16` over `speed << 4`, no numeric cap.
pub(crate) fn frames(distance: i32, velocity: i32) -> u32 {
    let d = (if distance == 0 { 1 } else { distance as u32 }) << 16;
    let v = (velocity as u32) << 4;
    d.checked_div(v).unwrap_or(0)
}

/// The `Flight::remaining` of a lob launch from `origin` toward `aim` (world sub-tiles), clamped to its 16-bit field.
pub(crate) fn remaining_frames(origin: (i32, i32), aim: (i32, i32), velocity: i32) -> i32 {
    let d = distance(aim.0.wrapping_sub(origin.0), aim.1.wrapping_sub(origin.1));
    (frames(d, velocity) as i32).clamp(-0x8000, 0x7FFF)
}

#[cfg(test)]
pub(crate) mod oracle {
    pub(crate) const FLAG_REL_TARGET: u32 = 0x2;
    pub(crate) const FLAG_OWN_VELOCITY: u32 = 0x4;
    pub(crate) const FLAG_RAW_VELOCITY: u32 = 0x10;
    pub(crate) const FLAG_ABS_TARGET: u32 = 0x20;

    /// The missile speed: the params speed (`<< 8` unless raw) or `(Vel + VelLev * level / 8) << 8`, then 75 %.
    pub(crate) fn velocity(flags: u32, own: i32, vel: i32, vel_lev: i32, level: i32) -> i32 {
        let v = if flags & FLAG_OWN_VELOCITY == 0 {
            vel.wrapping_add(vel_lev.wrapping_mul(level) / 8).wrapping_shl(8)
        } else if flags & FLAG_RAW_VELOCITY != 0 {
            own
        } else {
            own.wrapping_shl(8)
        };
        v.wrapping_mul(75) / 100
    }

    /// The target in world sub-tiles: relative ones are added to the start; `None` when the flags name no point.
    pub(crate) fn resolve_point(flags: u32, start: (i32, i32), target: (i32, i32)) -> Option<(i32, i32)> {
        if flags & FLAG_REL_TARGET != 0 {
            Some((target.0.wrapping_add(start.0), target.1.wrapping_add(start.1)))
        } else {
            (flags & FLAG_ABS_TARGET != 0).then_some(target)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{distance, frames, oracle, remaining_frames};
    use crate::ruleset::classic_113c::golden::Golden;

    const GOLDEN: &str = include_str!("golden/lob_aim.tsv");

    fn rows(kind: i64) -> Vec<[i64; 8]> {
        let table = Golden::parse(GOLDEN).unwrap();
        assert_eq!(table.oracle.as_ref().map(|(_, path)| path.as_str()), Some("plugin/src/lob_aim_logic.h"));
        assert_eq!(table.header, ["kind", "a", "b", "c", "d", "e", "r0", "r1", "r2"]);
        table.rows.iter().filter(|r| r[0] == kind).map(|r| r[1..].try_into().unwrap()).collect()
    }

    #[test]
    fn golden_table_covers_every_function() {
        assert_eq!([0, 1, 2, 3].map(|k| rows(k).len()), [1440, 225, 96, 48]);
    }

    #[test]
    fn velocity_matches_the_golden_table() {
        for [f, own, vel, vel_lev, level, want, ..] in rows(0) {
            let got = oracle::velocity(f as u32, own as i32, vel as i32, vel_lev as i32, level as i32);
            assert_eq!(i64::from(got), want, "flags {f:#x} own {own} vel {vel} vel_lev {vel_lev} level {level}");
        }
    }

    #[test]
    fn distance_matches_the_golden_table() {
        for [dx, dy, _, _, _, want, ..] in rows(1) {
            assert_eq!(i64::from(distance(dx as i32, dy as i32)), want, "dx {dx} dy {dy}");
        }
    }

    #[test]
    fn frames_match_the_golden_table() {
        for [d, v, _, _, _, want, ..] in rows(2) {
            assert_eq!(i64::from(frames(d as i32, v as i32)), want, "distance {d} velocity {v}");
        }
    }

    #[test]
    fn target_point_matches_the_golden_table() {
        for [f, ox, oy, tx, ty, ok, rx, ry] in rows(3) {
            let got = oracle::resolve_point(f as u32, (ox as i32, oy as i32), (tx as i32, ty as i32));
            let want = (ok != 0).then_some((rx as i32, ry as i32));
            assert_eq!(got, want, "flags {f:#x} start ({ox},{oy}) target ({tx},{ty})");
        }
    }

    #[test]
    fn a_far_aim_flies_longer_than_the_table_range() {
        let speed = oracle::velocity(0x420, 0, 24, 0, 20);
        assert_eq!(speed, 4608);
        assert_eq!(remaining_frames((0, 0), (14, 0), speed), 12);
        assert_eq!(remaining_frames((100, 50), (100, 50), speed), 0);
        assert!(remaining_frames((0, 0), (60, 0), speed) > 12);
        assert_eq!(remaining_frames((0, 0), (60, 0), 0), 0);
    }
}
