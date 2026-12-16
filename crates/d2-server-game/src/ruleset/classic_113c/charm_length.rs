//! Classic 1.13c conversion length (bug #527): srvdo 51 converts for Param3 + rand(Param4) frames and never reads calc2.

/// The base conversion length in frames: Param3 of the skill record, or 0 when the record is missing.
pub(crate) const fn classic_length(have_record: bool, param3: i32) -> i32 {
    if have_record { param3 } else { 0 }
}

/// The frame a conversion ends: the roll in `0..Param4`, the current frame and the base length, wrapping like the game's int math.
pub(crate) const fn conversion_end(frame: u32, base: i32, roll: i32) -> i32 {
    roll.wrapping_add(frame as i32).wrapping_add(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ruleset::classic_113c::golden::Golden;

    const TABLE: &str = include_str!("golden/charm_length.tsv");

    #[test]
    fn matches_golden_table() {
        let golden = Golden::parse(TABLE).expect("golden parses");
        assert_eq!(golden.oracle.as_ref().map(|(_, path)| path.as_str()), Some("plugin/src/charm_length_logic.h"));
        assert_eq!(golden.header, ["have_record", "param3", "length"]);
        assert_eq!(golden.rows.len(), 16);
        for row in golden.records() {
            let param3 = i32::try_from(row["param3"]).expect("i32 param3");
            assert_eq!(i64::from(classic_length(row["have_record"] != 0, param3)), row["length"], "row {row:?}");
        }
    }

    #[test]
    fn conversion_end_adds_frame_roll_and_length() {
        assert_eq!(conversion_end(1000, 250, 7), 1257);
        assert_eq!(conversion_end(10, 0, 0), 10);
        assert_eq!(conversion_end(5, i32::MAX, 0), i32::MIN + 4);
    }
}
