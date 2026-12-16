//! Classic 1.13c dodge rules: passive dodge, avoid and evade work as plain stats without their states.

#[cfg(test)]
mod tests {
    use crate::monster::ai::{UnitId, UNIT_MONSTER, UNIT_PLAYER};
    use crate::monster::hit::{check_block_and_evasion, stat, HitHost, StateArgs};
    use crate::seed::Seed;

    const DEFENDER: UnitId = 1;
    const MODE_NEUTRAL: u32 = 1;
    const MODE_WALK: u32 = 2;
    const MODE_RUN: u32 = 3;
    const MODE_SKILL3: u32 = 15;
    const STATES_65_66_68: [u32; 3] = [65, 66, 68];

    /// A defender whose only stats are the plain ones an item grants; any other host query fails the test.
    struct ItemHost {
        kind: u32,
        mode: u32,
        stats: Vec<(u32, i32)>,
        seed: Seed,
    }

    impl ItemHost {
        fn new(kind: u32, mode: u32, stats: &[(u32, i32)]) -> Self {
            Self { kind, mode, stats: stats.to_vec(), seed: Seed::from_words(0x1234, 666) }
        }
        fn check(&mut self, missile: bool) -> u32 {
            check_block_and_evasion(self, 0, DEFENDER, missile, false, 1)
        }
    }

    impl HitHost for ItemHost {
        fn unit_type(&self, _: UnitId) -> u32 { self.kind }
        fn unit_mode(&self, _: UnitId) -> u32 { self.mode }
        fn seed_mut(&mut self, _: UnitId) -> &mut Seed { &mut self.seed }
        fn current_stat(&self, _: UnitId, stat: u32) -> i32 {
            self.stats.iter().find(|(s, _)| *s == stat).map_or(0, |(_, v)| *v)
        }
        fn passive_weapon_block(&self, _: UnitId) -> i32 { 0 }
        fn unit_state(&self, _: UnitId, state: u32) -> bool {
            assert!(!STATES_65_66_68.contains(&state), "dodge must not need state {state}");
            false
        }
        fn prevent_heal_exempt(&self, _: UnitId) -> bool { unimplemented!() }
        fn can_attack(&self, _: UnitId, _: UnitId) -> bool { unimplemented!() }
        fn is_monster_unit(&self, _: UnitId) -> bool { unimplemented!() }
        fn melee_range(&self, _: UnitId) -> i32 { unimplemented!() }
        fn in_melee_range(&mut self, _: UnitId, _: UnitId, _: i32) -> bool { unimplemented!() }
        fn stat_unchecked(&self, _: UnitId, _: u32) -> i32 { unimplemented!() }
        fn defense(&mut self, _: UnitId) -> i32 { unimplemented!() }
        fn attack_rate(&self, _: UnitId) -> i32 { unimplemented!() }
        fn block_rate(&mut self, _: UnitId, _: i32) -> i32 { unimplemented!() }
        fn in_moving_mode(&self, _: UnitId) -> bool { unimplemented!() }
        fn active_weapon_tohit_bonus(&self, _: UnitId) -> Option<i32> { unimplemented!() }
        fn item_stat_bonus_values(&self, _: UnitId, _: u16) -> Vec<(i16, i32)> { unimplemented!() }
        fn weapon_class(&mut self, _: UnitId, _: i32, _: i32) -> u32 { unimplemented!() }
        fn mon_type_equiv(&self, _: u32, _: i32) -> bool { unimplemented!() }
        fn monstats_mon_type(&self, _: UnitId) -> Option<i32> { unimplemented!() }
        fn check_monster_type(&mut self, _: UnitId, _: u16) -> bool { unimplemented!() }
        fn unit_is_marked_boss(&self, _: UnitId) -> bool { unimplemented!() }
        fn merc_type(&self, _: UnitId) -> i32 { unimplemented!() }
        fn is_demon(&self, _: UnitId) -> bool { unimplemented!() }
        fn is_undead(&self, _: UnitId) -> bool { unimplemented!() }
        fn set_state_with_expiry(&mut self, _: StateArgs) { unimplemented!() }
    }

    #[test]
    fn item_dodge_stat_dodges_melee_without_its_state() {
        let mut host = ItemHost::new(UNIT_PLAYER, MODE_NEUTRAL, &[(stat::PASSIVE_DODGE, 100)]);
        assert_eq!(host.check(false), 4);
        assert_eq!(host.check(true), 0, "dodge does not stop missiles");
    }

    #[test]
    fn item_avoid_stat_avoids_missiles_without_its_state() {
        let mut host = ItemHost::new(UNIT_PLAYER, MODE_NEUTRAL, &[(stat::PASSIVE_AVOID, 100)]);
        assert_eq!(host.check(true), 2);
        assert_eq!(host.check(false), 0, "avoid does not stop melee");
    }

    #[test]
    fn item_evade_stat_evades_while_walking_without_its_state() {
        for (kind, mode) in [(UNIT_PLAYER, MODE_WALK), (UNIT_PLAYER, MODE_RUN), (UNIT_MONSTER, MODE_WALK), (UNIT_MONSTER, MODE_SKILL3)] {
            let mut host = ItemHost::new(kind, mode, &[(stat::PASSIVE_EVADE, 100)]);
            assert_eq!(host.check(false), 8, "kind {kind} mode {mode}");
            assert_eq!(host.check(true), 8, "kind {kind} mode {mode} missile");
        }
        let mut standing = ItemHost::new(UNIT_PLAYER, MODE_NEUTRAL, &[(stat::PASSIVE_EVADE, 100)]);
        assert_eq!(standing.check(false), 0, "evade needs a moving defender");
    }

    #[test]
    fn all_three_item_stats_together_pick_by_mode() {
        let stats = [(stat::PASSIVE_DODGE, 100), (stat::PASSIVE_AVOID, 100), (stat::PASSIVE_EVADE, 100)];
        assert_eq!(ItemHost::new(UNIT_PLAYER, MODE_NEUTRAL, &stats).check(false), 4);
        assert_eq!(ItemHost::new(UNIT_PLAYER, MODE_NEUTRAL, &stats).check(true), 2);
        assert_eq!(ItemHost::new(UNIT_PLAYER, MODE_WALK, &stats).check(false), 8);
    }

    #[test]
    fn missing_zero_negative_and_huge_stats_never_panic() {
        for chance in [0, -1, i32::MIN, 1, 99, 100, 101, i32::MAX] {
            let stats = [(stat::PASSIVE_DODGE, chance), (stat::PASSIVE_AVOID, chance), (stat::PASSIVE_EVADE, chance)];
            for mode in [MODE_NEUTRAL, MODE_WALK, MODE_RUN, MODE_SKILL3] {
                for missile in [false, true] {
                    let got = ItemHost::new(UNIT_PLAYER, mode, &stats).check(missile);
                    assert!(matches!(got, 0 | 2 | 4 | 8), "chance {chance} mode {mode}: {got}");
                    if chance <= 0 {
                        assert_eq!(got, 0, "chance {chance} never fires");
                    }
                }
            }
        }
        assert_eq!(ItemHost::new(UNIT_PLAYER, MODE_WALK, &[]).check(false), 0);
    }

    #[test]
    fn item_stats_fire_on_the_defenders_seed_below_the_percent() {
        let (mut low, mut high) = (0, 0);
        for k in 0..400u32 {
            let mut host = ItemHost::new(UNIT_PLAYER, MODE_NEUTRAL, &[(stat::PASSIVE_DODGE, 30)]);
            host.seed = Seed::from_words(k, 666);
            match host.check(false) {
                4 => low += 1,
                0 => high += 1,
                other => panic!("unexpected {other}"),
            }
        }
        assert!(low > 60 && high > 200, "30 percent chance spread: {low} dodged, {high} hit");
    }
}
