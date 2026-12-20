//! Classic 1.13c apple use rules: item spell 10 casts skill 47 for every item but the Book of Skill.

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::RuntimeProfile;
    use crate::egress::vitals::PlayerVitals;
    use crate::item::belt_use::{BeltUse, CLASSIC_ITEM_SKILL, CLASSIC_ITEM_SKILL_LEVEL, Drinker};
    use crate::item::generate::mode;
    use crate::item::ground::{Loot, LootData};
    use crate::item::item_save_replenish_tests::make_item;
    use crate::item::pickable::quest;
    use crate::item::pickup::PAGE_INVENTORY;
    use crate::item::tables::{ITEMS_STRIDE, ItemRow, ItemTables};
    use crate::monster::states::{StateRules, UnitStates};
    use crate::seed::Seed;

    const APPLE: u32 = 11;
    const BOOK: u32 = 12;

    fn row(code: &[u8; 4], spell: i32) -> ItemRow {
        let mut bytes = vec![0u8; ITEMS_STRIDE];
        bytes[0x80..0x84].copy_from_slice(code);
        bytes[0x94..0x98].copy_from_slice(&spell.to_le_bytes());
        bytes[0x11D] = 1;
        ItemRow(bytes)
    }

    fn use_item(profile: RuntimeProfile, code: &[u8; 4], quest_record: &[u16]) -> (BeltUse, bool) {
        let mut tables = ItemTables::synthetic(vec![row(b"dog ", 10), row(b"ass ", 10)], vec![], vec![]);
        tables.set_runtime_profile(profile);
        let mut loot = Loot::new(Arc::new(LootData::new(tables)), 1);
        let item = make_item(&loot.data.tables, if code == b"dog " { APPLE } else { BOOK }, code, mode::CONTAINER, PAGE_INVENTORY, 0);
        loot.inventory(0).items.push(item);
        let mut vitals = PlayerVitals::default();
        let mut seed = Seed::from_words(1, 2);
        let mut states = UnitStates::default();
        let rules = StateRules::default();
        let mut drinker = Drinker {
            guid: 1,
            class_id: 1,
            stats: std::collections::BTreeMap::from([(0, 20), (1, 20), (2, 20), (3, 20), (12, 10)]),
            base_stats: std::collections::BTreeMap::from([(0, 20), (1, 20), (2, 20), (3, 20), (12, 10)]),
            experience_cap: 0,
            expansion: true,
            seed: &mut seed,
            vitals: &mut vitals,
            frame: 100,
            in_town: false,
            trade_blocks_use: false,
            states: &mut states,
            state_rules: &rules,
            merc: None,
            blood_golem: None,
            quest_record,
            other_scroll_bonus: 0,
            town_portal: None,
        };
        let guid = if code == b"dog " { APPLE } else { BOOK };
        let out = loot.use_stored_item(0, &mut drinker, guid);
        (out, loot.inventory(0).items.iter().any(|i| i.guid == guid))
    }

    #[test]
    fn classic_apple_is_always_usable_and_casts_skill_47() {
        let (out, kept) = use_item(RuntimeProfile::d2r34_classic_113c(), b"dog ", &[]);
        assert_eq!(out.cast_skill, Some((47, 1)));
        assert_eq!((CLASSIC_ITEM_SKILL, CLASSIC_ITEM_SKILL_LEVEL), (47, 1));
        assert!(!kept, "the apple is consumed without a Radament gate");
    }

    #[test]
    fn classic_book_of_skill_keeps_the_radament_gate() {
        let (out, kept) = use_item(RuntimeProfile::d2r34_classic_113c(), b"ass ", &[0; 48]);
        assert_eq!((out.cast_skill, kept, out.base_stat_adds.is_empty()), (None, true, true));
        let mut record = vec![0u16; 48];
        record[quest::RADAMENTS_LAIR] = 1 << 5;
        let (out, kept) = use_item(RuntimeProfile::d2r34_classic_113c(), b"ass ", &record);
        assert_eq!((out.cast_skill, kept, out.base_stat_adds.clone()), (None, false, vec![(5, 1)]));
    }

    #[test]
    fn other_rule_sets_keep_the_d2r_path() {
        for profile in [RuntimeProfile::d2r34_vanilla(), RuntimeProfile::legacy_114d()] {
            let (out, kept) = use_item(profile, b"dog ", &[]);
            assert_eq!((out.cast_skill, kept), (None, true));
        }
    }
}
