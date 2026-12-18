//! Classic 1.13c item guards: item-event skills without `ItemEffect`, summon skill grants at level 0 and the 0x3E durability wire value.

#[cfg(test)]
mod tests {
    use d2_gs::layout::item_stat_update::{ItemStatUpdate, SizedValue};

    use crate::item::stack::update_item_stats as stack_update_item_stats;
    use crate::monster::ai::{UNIT_MONSTER, UnitId};
    use crate::monster::live::Area;
    use crate::monster::live::combat::item_events::event_skill_row;
    use crate::monster::live::combat::{CombatRules, SkillRow, update_item_stats};

    const STAT_DURABILITY: u32 = 0x48;
    const WITH_EFFECT: i32 = 36;
    const WITHOUT_EFFECT: i32 = 37;
    const SUMMON: i32 = 5;
    const GRANTED: i32 = 6;

    /// An area whose combat rows hold one skill with and one without `ItemEffect`, plus a summon skill that grants skill 6.
    fn area(skills: usize) -> (Area, UnitId) {
        let mut rows = vec![SkillRow::default(); skills];
        rows[WITH_EFFECT as usize] = SkillRow { srvdofunc: 2, item_effect: 1, ..Default::default() };
        rows[WITHOUT_EFFECT as usize] = SkillRow { srvdofunc: 2, item_effect: 0, ..Default::default() };
        rows[SUMMON as usize] = SkillRow { srvdofunc: 119, sumskill: [GRANTED, 0, 0, 0, 0], ..Default::default() };
        let mut area = crate::monster::live_tests::kill_award_area();
        area.st.combat.rules = Some(CombatRules { skills: rows.into(), ..Default::default() });
        let pet = area.st.units.iter().position(|u| u.kind == UNIT_MONSTER).unwrap() as UnitId;
        (area, pet)
    }

    #[test]
    fn event_skill_without_item_effect_casts_nothing() {
        let (mut area, _) = area(40);
        for skill in [0, -1, WITHOUT_EFFECT, 40, 9999, i32::MAX, i32::MIN] {
            assert!(!area.with_ctx(|ctx| ctx.cast_on_target_unit(0, skill, 3, 0, 0)), "skill {skill}");
        }
        assert!(area.with_ctx(|ctx| ctx.cast_on_target_unit(0, WITH_EFFECT, 3, 0, 0)));
    }

    #[test]
    fn event_skill_row_keeps_only_rows_with_item_effect() {
        let (area, _) = area(40);
        let skills = area.st.combat.rules.as_ref().unwrap().skills.clone();
        assert!(event_skill_row(&skills, WITH_EFFECT).is_some());
        for skill in [0, -1, WITHOUT_EFFECT, 40, i32::MAX, i32::MIN] {
            assert!(event_skill_row(&skills, skill).is_none(), "skill {skill}");
        }
    }

    #[test]
    fn summon_grant_at_level_zero_is_a_no_op_for_a_pet_without_skills() {
        let (mut area, pet) = area(40);
        let row = area.st.combat.rules.as_ref().unwrap().skills[SUMMON as usize];
        assert!(!area.st.combat.skill_levels.contains_key(&pet));
        area.with_ctx(|ctx| ctx.summon_skills(0, pet, SUMMON, 0, &row));
        assert!(!area.st.combat.skill_levels.contains_key(&pet));
        assert!(area.st.combat.druid.log.is_empty());
        area.st.combat.set_player_skill(pet, GRANTED, 0);
        assert!(!area.st.combat.skill_levels.contains_key(&pet));
    }

    #[test]
    fn level_zero_grant_keeps_an_existing_skill_list() {
        let (mut area, pet) = area(40);
        area.st.combat.set_player_skill(pet, GRANTED, 2);
        area.st.combat.set_player_skill(pet, 7, 0);
        assert_eq!(area.st.combat.skill_levels[&pet].get(&GRANTED), Some(&2));
    }

    fn sized(value: &SizedValue) -> u32 {
        match (&value.narrow, &value.wide_value) {
            (Some(narrow), None) => u32::from(*narrow),
            (None, Some(wide)) => wide.word.map(u32::from).or(wide.dword).unwrap(),
            other => panic!("not one width: {other:?}"),
        }
    }

    #[test]
    fn durability_update_carries_the_server_value_in_its_wire_width() {
        for (before, after, wide) in [(255_i32, 254_i32, false), (300, 299, true), (65_535, 65_534, true)] {
            let packets = [
                update_item_stats(crate::DataProfile::D2r34Vanilla, 0x2A, true, STAT_DURABILITY, after as u32, 0),
                stack_update_item_stats(crate::DataProfile::D2r34Vanilla, 0x2A, true, STAT_DURABILITY, after as u32, 0),
            ];
            for packet in packets {
                assert_eq!((packet.len(), packet[0]), (34, 0x3E), "{before} -> {after}");
                let update = ItemStatUpdate::decode(&packet[2..]).unwrap();
                assert_eq!((sized(&update.item), update.equipped, u32::from(update.stat)), (0x2A, true, STAT_DURABILITY));
                assert_eq!(sized(&update.value), after as u32, "{before} -> {after}");
                assert_eq!(update.value.wide, wide, "{before} -> {after}");
                if wide {
                    assert_ne!(sized(&update.value), (after & 0xFF) as u32, "8-bit truncation {before} -> {after}");
                }
            }
        }
    }
}
