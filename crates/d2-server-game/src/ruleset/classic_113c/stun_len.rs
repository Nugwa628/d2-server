//! Stun length of missile server damage function 7 under the classic 1.13c rules.

/// The missile's own `dParam1` wins when positive; otherwise the missile's skill gives
/// `Param1 + (level - 1) * Param2`, and a level of zero or less gives no stun.
pub(crate) fn length(d_param1: i32, param1: i32, param2: i32, level: i32) -> i32 {
    if d_param1 > 0 {
        return d_param1;
    }
    if level <= 0 { 0 } else { (level - 1).wrapping_mul(param2).wrapping_add(param1) }
}

#[cfg(test)]
mod tests {
    use super::length;
    use crate::ruleset::classic_113c::golden::Golden;

    #[test]
    fn matches_the_oracle_table() {
        let table = Golden::parse(include_str!("golden/stun_len.tsv")).unwrap();
        assert!(table.oracle.is_some() && table.rows.len() > 100);
        for row in table.records() {
            let (d, p1, p2, level) = (row["d_param1"] as i32, row["param1"] as i32, row["param2"] as i32, row["level"] as i32);
            let expected = if row["takes_skill"] == 1 { row["skill_len"] } else { i64::from(d) };
            assert_eq!(i64::from(length(d, p1, p2, level)), expected, "{row:?}");
        }
    }

    #[test]
    fn edges() {
        assert_eq!(length(0, 10, 5, 3), 20);
        assert_eq!(length(-1, 10, 5, 1), 10);
        assert_eq!(length(0, 10, 5, 0), 0);
        assert_eq!(length(25, 10, 5, 0), 25);
        assert_eq!(length(0, i32::MAX, 2, 3), i32::MAX.wrapping_add(4));
    }
}
