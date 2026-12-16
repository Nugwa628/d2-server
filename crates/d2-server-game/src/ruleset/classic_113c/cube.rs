//! Classic 1.13c cube rules: the `useitem` dupe pair, output item levels up to 127, and the stat and quest ops.

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::super::golden::Golden;
    use crate::RuntimeProfile;
    use crate::item::cube::{
        CubeHost, CubeInput, CubeMod, CubeOutput, CubePlayer, CubeStep, ITEM_LEVEL_FIELD_MAX,
        LocalDate, PAGE_CUBE, Recipe, SpecialOutput, StatRead, Transmute, clamp_output_level,
        input_flag, kind, output_flag, output_level_cap,
    };
    use crate::item::generate::{mode, stat};
    use crate::item::ground::{Loot, LootData};
    use crate::item::item_save_replenish_tests::make_item;
    use crate::item::tables::ItemTables;

    const GOLDEN: &str = include_str!("golden/cube_dupe.tsv");
    const TABLE_COPIES: i64 = 0;
    const TABLE_WRITTEN: i64 = 1;
    const TABLE_READ: i64 = 2;
    /// Strength: a plain stat no fresh test item carries, written by a func 1 property row.
    const STAT_MARK: u32 = 0;

    fn golden_rows(table: i64) -> Vec<std::collections::HashMap<&'static str, i64>> {
        let golden: &'static Golden =
            Box::leak(Box::new(Golden::parse(GOLDEN).expect("cube_dupe.tsv")));
        golden
            .records()
            .filter(|row| row["table"] == table)
            .collect()
    }

    #[test]
    fn golden_table_is_pinned_to_the_oracle_and_covers_every_table() {
        let golden = Golden::parse(GOLDEN).unwrap();
        let (sha, path) = golden.oracle.clone().expect("oracle line");
        assert_eq!(
            (sha.len(), path.as_str()),
            (8, "plugin/src/cube_dupe_logic.h")
        );
        assert_eq!(golden.header, ["table", "a", "b", "c", "expect"]);
        assert_eq!(
            (
                golden_rows(TABLE_COPIES).len(),
                golden_rows(TABLE_WRITTEN).len(),
                golden_rows(TABLE_READ).len()
            ),
            (64, 26, 7)
        );
    }

    #[test]
    fn golden_extra_dupe_copies_match_the_recipe_helper() {
        let slot_kind = |special: i64| special as u8;
        for row in golden_rows(TABLE_COPIES) {
            let mut recipe = Recipe::default();
            for (slot, key) in ["a", "b", "c"].into_iter().enumerate() {
                recipe.outputs[slot].kind = slot_kind(row[key]);
            }
            assert_eq!(
                recipe.extra_dupe_copies() as i64,
                row["expect"],
                "specials {} {} {}",
                row["a"],
                row["b"],
                row["c"]
            );
        }
    }

    #[test]
    fn golden_item_levels_are_kept_to_the_field_maximum_without_the_99_clamp() {
        for row in golden_rows(TABLE_WRITTEN) {
            let (level, cap) = (row["a"] as i32, row["b"] as i32);
            assert_eq!(
                i64::from(clamp_output_level(level, cap)),
                row["expect"],
                "level {level} cap {cap}"
            );
        }
        // The reader takes 7 bits, so every stored level is at most the field maximum and at least 1.
        for row in golden_rows(TABLE_READ) {
            let read = (row["a"] as i32 & ITEM_LEVEL_FIELD_MAX).max(1);
            assert_eq!(i64::from(read), row["expect"], "field {}", row["a"]);
        }
    }

    #[test]
    fn output_level_cap_is_127_only_under_the_classic_extended_rules() {
        let tables = |profile| {
            let mut tables = ItemTables::synthetic(Vec::new(), Vec::new(), Vec::new());
            tables.set_runtime_profile(profile);
            tables
        };
        assert_eq!(
            output_level_cap(&tables(RuntimeProfile::d2r34_classic_113c())),
            127
        );
        assert_eq!(
            output_level_cap(&tables(RuntimeProfile::d2r34_vanilla())),
            99
        );
        assert_eq!(output_level_cap(&tables(RuntimeProfile::legacy_114d())), 99);
    }

    struct Host {
        level: i32,
        base_level: i32,
    }

    impl CubeHost for Host {
        fn local_date(&mut self) -> LocalDate {
            LocalDate::default()
        }
        fn player_stat(&mut self, read: StatRead, _stat: i32) -> i32 {
            if read == StatRead::Base {
                self.base_level
            } else {
                self.level
            }
        }
        fn special_output(&mut self, _output: SpecialOutput) -> bool {
            false
        }
    }

    /// One game on the installed data with only the given recipes.
    struct Rig {
        loot: Loot,
        next_guid: u32,
        player: CubePlayer,
    }

    fn rig(profile: RuntimeProfile, recipes: Vec<Recipe>) -> Option<Rig> {
        let root = PathBuf::from(std::env::var_os("D2_SERVER_TEST_DATA")?);
        let mut archives = crate::data_source::DataSource::open_legacy(&root, true)
            .expect("open the installed archives");
        let mut data = LootData::load(&mut archives)
            .unwrap()
            .with_runtime_profile(profile);
        data.cube_recipes = recipes;
        let mut loot = Loot::new(Arc::new(data), 1);
        let inventory = loot.inventory(0);
        inventory.class_id = Some(1);
        inventory.expansion = true;
        inventory.player_guid = 1;
        let player = CubePlayer {
            guid: 1,
            class_id: 1,
            level: 50,
            difficulty: 0,
            expansion: true,
            item_format: 0x65,
            ladder_excluded: true,
        };
        Some(Rig {
            loot,
            next_guid: 100,
            player,
        })
    }

    impl Rig {
        fn tables(&self) -> ItemTables {
            self.loot.data.tables.clone()
        }

        fn class(&self, code: &[u8; 4]) -> i32 {
            self.tables()
                .class_from_code(u32::from_le_bytes(*code))
                .expect("item code")
        }

        /// Put a cube item with the given item level and stats; returns its guid.
        fn put(&mut self, code: &[u8; 4], item_level: i32, stats: &[(u32, i32)]) -> u32 {
            let tables = self.tables();
            self.next_guid += 1;
            let mut item = make_item(&tables, self.next_guid, code, mode::CONTAINER, PAGE_CUBE, 0);
            item.item_level = item_level;
            item.stats = stats.iter().copied().collect();
            let inventory = self.loot.inventory(0);
            item.pos = (
                (inventory.items.len() % 3) as i32,
                (inventory.items.len() / 3) as i32,
            );
            let guid = item.guid;
            inventory.items.push(item);
            guid
        }

        fn transmute(&mut self, host: &mut Host) -> Transmute {
            let player = self.player;
            self.loot.transmute(0, &player, host)
        }

        fn cube_guids(&mut self) -> Vec<u32> {
            let cube = self.loot.cube_items(0);
            let items = &self.loot.inventory(0).items;
            cube.iter().map(|&k| items[k].guid).collect()
        }
    }

    fn host() -> Host {
        Host {
            level: 50,
            base_level: 50,
        }
    }

    fn input(class: i32) -> CubeInput {
        CubeInput {
            flags: input_flag::ITEM,
            class: class as u16,
            quantity: 1,
            ..CubeInput::default()
        }
    }

    fn output(kind: u8, flags: u16) -> CubeOutput {
        let mut out = CubeOutput {
            kind,
            flags,
            ..CubeOutput::default()
        };
        out.mods = [CubeMod {
            code: -1,
            ..CubeMod::default()
        }; 5];
        out
    }

    fn recipe(
        op: u8,
        param: i32,
        value: i32,
        num_inputs: u8,
        inputs: &[CubeInput],
        outputs: &[CubeOutput],
    ) -> Recipe {
        let mut recipe = Recipe {
            enabled: 1,
            class: 0xFF,
            op,
            param,
            value,
            num_inputs,
            ..Recipe::default()
        };
        recipe.inputs[..inputs.len()].copy_from_slice(inputs);
        recipe.outputs[..outputs.len()].copy_from_slice(outputs);
        recipe
    }

    /// The property row whose first function writes `stat_id` directly.
    fn property_for_stat(tables: &ItemTables, stat_id: u32) -> i32 {
        let rows = &tables.affix.properties;
        rows.iter()
            .position(|row| row.func(0) == 1 && u32::from(row.stat(0)) == stat_id)
            .expect("property row") as i32
    }

    fn extended() -> RuntimeProfile {
        RuntimeProfile::d2r34_classic_113c()
    }

    fn item_mut(rig: &mut Rig, guid: u32) -> &mut crate::item::generate::Item {
        rig.loot
            .inventory(0)
            .items
            .iter_mut()
            .find(|i| i.guid == guid)
            .expect("item")
    }

    #[test]
    fn useitem_pair_copies_input_one_with_both_slot_mods_and_a_second_dupe_is_refused() {
        let Some(mut rig) = rig(extended(), Vec::new()) else {
            return;
        };
        let ring = rig.class(b"rin ");
        let prop = property_for_stat(&rig.tables(), STAT_MARK);
        let mut dupe_out = output(kind::USE_ITEM, output_flag::UNS);
        dupe_out.mods[0] = CubeMod {
            code: prop,
            param: 0,
            min: 7,
            max: 7,
            chance: 0,
        };
        // Two inputs counted, one listed: the rune is eaten with the ring.
        let dupe = recipe(
            18,
            STAT_MARK as i32,
            0,
            2,
            &[input(ring)],
            &[dupe_out, dupe_out],
        );
        let copies_made = 1 + dupe.extra_dupe_copies();
        Arc::get_mut(&mut rig.loot.data)
            .expect("unshared data")
            .cube_recipes = vec![dupe];
        let source = rig.put(b"rin ", 30, &[]);
        let eaten = rig.put(b"r01 ", 10, &[]);
        let result = rig.transmute(&mut host());
        assert_eq!(result.recipe, Some(0));
        assert_eq!(
            result.removed,
            [source, eaten],
            "the extra input is eaten with the source"
        );
        assert_eq!(result.outputs.len(), copies_made);
        assert_eq!(rig.cube_guids(), result.outputs);
        for &guid in &result.outputs {
            let item = item_mut(&mut rig, guid);
            assert_ne!(guid, source);
            assert_eq!((item.class_id, item.item_level), (ring, 30));
            assert_eq!(
                crate::item::affix::mod_total(item, STAT_MARK),
                7,
                "slot mods on every copy"
            );
        }
        // Ring copy plus a fresh rune: op 18 reads the stat of input 1 and refuses; with the stat cleared it matches.
        let (kept, dropped) = (result.outputs[0], result.outputs[1]);
        rig.loot.inventory(0).items.retain(|i| i.guid != dropped);
        rig.put(b"r01 ", 10, &[]);
        assert_eq!(
            rig.transmute(&mut host()).recipe,
            None,
            "item_hasbeenduped-style stat is set on the copy"
        );
        item_mut(&mut rig, kept).mods.clear();
        assert_eq!(
            rig.transmute(&mut host()).recipe,
            Some(0),
            "the same cube passes once the stat is gone"
        );
    }

    #[test]
    fn output_item_level_follows_the_profile_clamp() {
        for (profile, extended_rules) in [
            (extended(), true),
            (RuntimeProfile::d2r34_vanilla(), false),
            (RuntimeProfile::legacy_114d(), false),
        ] {
            for (level, kept) in [(99, 99), (120, 120), (127, 127)] {
                let Some(mut rig) = rig(profile, Vec::new()) else {
                    return;
                };
                let (armor, ring) = (rig.class(b"lea "), rig.class(b"rin "));
                let mut out = output(kind::ITEM, 0);
                (out.class, out.ilvl, out.quality) = (ring as u16, 100, 2);
                Arc::get_mut(&mut rig.loot.data).unwrap().cube_recipes =
                    vec![recipe(0, 0, 0, 1, &[input(armor)], &[out])];
                rig.put(b"lea ", level, &[]);
                let result = rig.transmute(&mut host());
                let created = result.steps.iter().find_map(|s| {
                    if let CubeStep::Create { item_level, .. } = s {
                        Some(*item_level)
                    } else {
                        None
                    }
                });
                assert_eq!(
                    created,
                    Some(if extended_rules { kept } else { kept.min(99) }),
                    "{profile} input level {level}"
                );
            }
        }
    }

    #[test]
    fn player_stat_ops_use_the_read_kind_and_the_value_shift() {
        let Some(mut rig) = rig(extended(), Vec::new()) else {
            return;
        };
        let armor = rig.class(b"lea ");
        let clone = output(kind::USE_ITEM, 0);
        let with_op =
            |op: u8, param: i32, value: i32| recipe(op, param, value, 1, &[input(armor)], &[clone]);
        // Max hit points carry a value shift of 8: the recipe value is compared as `value >> 8`.
        let shifted = rig.tables().stat_costs[7].val_shift;
        assert_eq!(shifted, 8);
        let cases = [
            (with_op(3, 12, 50), 50, 0, true), // current >=
            (with_op(3, 12, 51), 50, 0, false),
            (with_op(6, 12, 50), 50, 0, true), // current ==
            (with_op(6, 12, 50), 51, 0, false),
            (with_op(10, 12, 50), 0, 50, true), // base ==
            (with_op(10, 12, 50), 50, 49, false),
            (with_op(3, 7, 512), 2, 0, true),  // 512 >> 8 = 2
            (with_op(3, 7, 768), 2, 0, false), // 768 >> 8 = 3
        ];
        for (k, (case, level, base_level, passes)) in cases.into_iter().enumerate() {
            Arc::get_mut(&mut rig.loot.data).unwrap().cube_recipes = vec![case];
            rig.loot.inventory(0).items.clear();
            rig.put(b"lea ", 30, &[]);
            let result = rig.transmute(&mut Host { level, base_level });
            assert_eq!(result.recipe.is_some(), passes, "case {k}");
        }
    }

    #[test]
    fn item_stat_ops_read_input_one_only() {
        let Some(mut rig) = rig(extended(), Vec::new()) else {
            return;
        };
        let (armor, rune) = (rig.class(b"lea "), rig.class(b"r01 "));
        let clone = output(kind::USE_ITEM, 0);
        let same = recipe(
            18,
            STAT_MARK as i32,
            0,
            2,
            &[input(armor), input(rune)],
            &[clone],
        );
        Arc::get_mut(&mut rig.loot.data).unwrap().cube_recipes = vec![same];
        let marked = [(STAT_MARK, 5)];
        for (armor_stats, rune_stats, passes) in
            [(&[][..], &marked[..], true), (&marked[..], &[][..], false)]
        {
            rig.loot.inventory(0).items.clear();
            rig.put(b"lea ", 30, armor_stats);
            rig.put(b"r01 ", 10, rune_stats);
            assert_eq!(
                rig.transmute(&mut host()).recipe.is_some(),
                passes,
                "armor {armor_stats:?} rune {rune_stats:?}"
            );
        }
    }

    #[test]
    fn quest_difficulty_op_skips_quest_items_from_a_lower_difficulty() {
        let Some(mut rig) = rig(extended(), Vec::new()) else {
            return;
        };
        let tables = rig.tables();
        let quest_class = (0..tables.items.len() as i32)
            .find(|&c| {
                tables
                    .item(c)
                    .is_some_and(|r| r.quest() && r.quest_diff_check())
            })
            .expect("a quest item with a difficulty check");
        let code = tables.item(quest_class).unwrap().code_bytes();
        let clone = output(kind::USE_ITEM, 0);
        Arc::get_mut(&mut rig.loot.data).unwrap().cube_recipes =
            vec![recipe(28, 0, 0, 1, &[input(quest_class)], &[clone])];
        rig.player.difficulty = 1;
        for (item_difficulty, passes) in [(0, false), (1, true), (2, true)] {
            rig.loot.inventory(0).items.clear();
            rig.put(&code, 10, &[(stat::QUESTITEMDIFFICULTY, item_difficulty)]);
            assert_eq!(
                rig.transmute(&mut host()).recipe.is_some(),
                passes,
                "item difficulty {item_difficulty}"
            );
        }
    }
}
