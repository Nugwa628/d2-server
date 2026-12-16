//! Classic 1.13c block rate: `(toblock + BlockFactor) * (dexterity - 15) / (2 * max(level, 1))`, capped at 75.
//! The rules live in `monster::live::combat::{block_rate, player_block_rate}`; this module pins them to the
//! oracle's golden table.

#[cfg(test)]
mod tests {
    use crate::monster::live::{
        combat::{ClassLevel, CombatRules, block_rate},
        stat,
    };
    use crate::monster::live_tests::kill_award_area;
    use crate::ruleset::classic_113c::golden::Golden;

    const GOLDEN: &str = include_str!("golden/block_rate.tsv");

    struct Row {
        shield: bool,
        toblock: i32,
        factor: i32,
        dex: i32,
        level: i32,
        expansion: i32,
        rate: i32,
    }

    fn rows() -> Vec<Row> {
        let table = Golden::parse(GOLDEN).unwrap();
        assert_eq!(table.oracle.as_ref().map(|(_, path)| path.as_str()), Some("plugin/src/block_rate_logic.h"));
        table
            .records()
            .map(|r| Row {
                shield: r["shield"] != 0,
                toblock: r["toblock"] as i32,
                factor: r["factor"] as i32,
                dex: r["dex"] as i32,
                level: r["level"] as i32,
                expansion: r["expansion"] as i32,
                rate: r["rate"] as i32,
            })
            .collect()
    }

    #[test]
    fn golden_table_covers_the_grid() {
        let rows = rows();
        assert_eq!(rows.len(), 590);
        assert_eq!(rows.iter().filter(|r| !r.shield).count(), 2);
        assert!(rows.iter().any(|r| r.rate == 75 && r.expansion == 0), "classic cap");
        assert!(rows.iter().any(|r| r.rate < 0), "negative rates are not floored");
    }

    #[test]
    fn block_rate_matches_the_golden_table() {
        for r in rows().iter().filter(|r| r.shield) {
            let got = block_rate(r.toblock, r.factor, r.dex, r.level, r.expansion != 0);
            assert_eq!(got, r.rate, "toblock {} factor {} dex {} level {} expansion {}", r.toblock, r.factor, r.dex, r.level, r.expansion);
        }
    }

    #[test]
    fn player_block_rate_matches_the_golden_table() {
        let mut area = kill_award_area();
        for r in rows() {
            area.st.combat.rules =
                Some(CombatRules { classes: vec![ClassLevel { block_factor: r.factor, ..Default::default() }], ..Default::default() });
            area.st.combat.shields.clear();
            if r.shield {
                area.st.combat.shields.push(0);
            }
            let unit = &mut area.st.units[0];
            unit.class = 0;
            unit.set(stat::TOBLOCK, r.toblock);
            unit.set(stat::DEXTERITY, r.dex);
            unit.set(stat::LEVEL, r.level);
            let got = area.with_ctx(|ctx| ctx.player_block_rate(0, r.expansion));
            assert_eq!(got, r.rate, "toblock {} factor {} dex {} level {} expansion {}", r.toblock, r.factor, r.dex, r.level, r.expansion);
        }
    }
}
