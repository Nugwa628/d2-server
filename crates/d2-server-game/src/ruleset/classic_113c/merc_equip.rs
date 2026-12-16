//! Classic 1.13c merc equip rules: weapon and shield item types per hire class, checked against the golden table.

#[cfg(test)]
mod tests {
    use crate::RuntimeProfile;
    use crate::item::generate::mode;
    use crate::item::hireling::{classic_may_wear, classic_wtypes, merc_can_equip_type, merc_class};
    use crate::item::item_save_replenish_tests::make_item;
    use crate::item::tables::{ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTables, ItemTypeRow};
    use crate::ruleset::classic_113c::golden::Golden;

    const TABLE: &str = include_str!("golden/merc_equip.tsv");
    const PRIMAL_TYPE: usize = 71;

    fn table() -> Golden {
        Golden::parse(TABLE).expect("merc_equip golden table")
    }

    #[test]
    fn golden_table_names_its_oracle() {
        let (sha, path) = table().oracle.expect("oracle comment");
        assert_eq!(path, "plugin/src/merc_equip_logic.h");
        assert_eq!(sha.len(), 8);
    }

    #[test]
    fn every_golden_row_matches_the_item_type_rule() {
        let golden = table();
        assert_eq!(golden.rows.len(), 60);
        for row in golden.records() {
            let (class, known, type1, type2) = (row["class"] as i32, row["known"], row["type1"] as i32, row["type2"] as i32);
            let wtypes = classic_wtypes(class);
            assert_eq!(wtypes.is_some(), known == 1, "class {class} is a hire class");
            let Some(wtypes) = wtypes else { continue };
            let wear = classic_may_wear(wtypes, |ty| ty >= 0 && (ty == type1 || ty == type2));
            assert_eq!(i64::from(wear), row["wear"], "class {class} types {type1}/{type2}");
        }
    }

    /// Item types 2 (shield), 27 to 35 (weapons), 37 (helm), 3 (armor) and a barbarian class helm below `helm`.
    fn tables(profile: RuntimeProfile) -> ItemTables {
        let mut types = vec![ItemTypeRow(vec![0; ITEMTYPES_STRIDE]); 80];
        for row in &mut types {
            row.0[0x21] = 0xFF;
        }
        let parent = |types: &mut Vec<ItemTypeRow>, ty: usize, parent: i16| types[ty].0[4..6].copy_from_slice(&parent.to_le_bytes());
        for weapon in [27, 28, 30, 33, 34, 35] {
            parent(&mut types, weapon, 45);
        }
        parent(&mut types, 2, 51);
        parent(&mut types, PRIMAL_TYPE, 37);
        types[PRIMAL_TYPE].0[0x21] = 1;
        let items = [27i16, 28, 30, 33, 34, 35, 2, 37, 3, PRIMAL_TYPE as i16]
            .iter()
            .enumerate()
            .map(|(index, ty)| {
                let mut row = ItemRow(vec![0; ITEMS_STRIDE]);
                row.0[0x80..0x84].copy_from_slice(&(0x2030_3061 + index as u32).to_le_bytes());
                row.0[0x11E..0x120].copy_from_slice(&ty.to_le_bytes());
                row
            })
            .collect();
        let mut tables = ItemTables::synthetic(items, types, vec![]);
        tables.set_runtime_profile(profile);
        tables
    }

    /// Item order of [`tables`]: bow, axe, sword, spear, polearm, crossbow, shield, helm, armor, primal helm.
    fn wearable(tables: &ItemTables, merc: i32) -> [bool; 10] {
        std::array::from_fn(|class| {
            let code = (0x2030_3061 + class as u32).to_le_bytes();
            merc_can_equip_type(tables, merc, &make_item(tables, 1, &code, mode::CURSOR, 0, 0))
        })
    }

    #[test]
    fn classic_rules_limit_weapons_and_shields_and_refuse_class_items() {
        let t = tables(RuntimeProfile::d2r34_classic_113c());
        let (any, none) = (true, false);
        assert_eq!(wearable(&t, merc_class::ROGUE), [any, none, none, none, none, none, none, any, any, none]);
        assert_eq!(wearable(&t, merc_class::DESERT), [none, none, none, any, any, none, none, any, any, none]);
        assert_eq!(wearable(&t, merc_class::IRON_WOLF), [none, none, any, none, none, none, any, any, any, none]);
        assert_eq!(wearable(&t, merc_class::BARB_SWORD), [none, none, any, none, none, none, none, any, any, none]);
        assert_eq!(wearable(&t, merc_class::BARB_AXE), [none, none, none, none, none, none, none, any, any, none]);
    }

    #[test]
    fn other_profiles_keep_their_own_merc_rules() {
        let vanilla = tables(RuntimeProfile::d2r34_vanilla());
        assert!(wearable(&vanilla, merc_class::BARB_AXE)[1], "one-handed axes stay with the 0x230 barbarian");
        assert!(wearable(&vanilla, merc_class::ROGUE)[9], "a primal helm passes the type check");
        let legacy = tables(RuntimeProfile::legacy_114d());
        assert!(wearable(&legacy, merc_class::BARB_AXE)[1]);
    }
}
