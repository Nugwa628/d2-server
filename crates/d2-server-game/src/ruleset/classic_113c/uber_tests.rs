//! Uber scenarios on the exported extended package; every test returns early unless the package and the retail install are named.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::data_source::{DataRoot, DataSource};
use crate::item::cube::{CubeHost, CubeInput, CubePlayer, LocalDate, PAGE_CUBE, Recipe, SpecialOutput, StatRead, Transmute, input_flag};
use crate::item::generate::{Item, mode};
use crate::item::ground::{Loot, LootData};
use crate::item::item_save_replenish_tests::make_item;
use crate::{DataProfile, GameRules, RuntimeProfile};

const GOLD: i32 = 14;
const KILL_CHECK: i32 = 538;
const WINDOW_FLAG: i32 = 313;
const TROPHY_FLAG: i32 = 522;

pub(crate) fn profile() -> RuntimeProfile {
    RuntimeProfile::new(DataProfile::D2r34Extended, GameRules::Classic113cExtended)
}

pub(crate) fn open_package() -> Option<DataSource> {
    let (package, game) = (std::env::var_os("D2_SERVER_EXTENDED_MOD_DIR")?, std::env::var_os("D2_SERVER_TEST_DATA_D2R")?);
    let root = DataRoot::native_d2r(PathBuf::from(game)).with_data_profile(DataProfile::D2r34Extended).expect("extended profile");
    Some(root.with_mod_dir(Some(PathBuf::from(package))).open(true).expect("open the package"))
}

fn load_data() -> Option<Arc<LootData>> {
    let mut source = open_package()?;
    Some(Arc::new(LootData::load(&mut source).expect("load the package tables").with_runtime_profile(profile())))
}

/// Player stat reads answered from a fixed map.
#[derive(Default)]
struct Host(HashMap<i32, i32>);

impl CubeHost for Host {
    fn local_date(&mut self) -> LocalDate {
        LocalDate::default()
    }
    fn player_stat(&mut self, _read: StatRead, stat: i32) -> i32 {
        self.0.get(&stat).copied().unwrap_or(0)
    }
    fn special_output(&mut self, _output: SpecialOutput) -> bool {
        false
    }
}

fn host(stats: &[(i32, i32)]) -> Host {
    Host(stats.iter().copied().collect())
}

struct Rig {
    loot: Loot,
    next_guid: u32,
    player: CubePlayer,
}

impl Rig {
    fn new(data: &Arc<LootData>, class_id: i32) -> Self {
        let mut loot = Loot::new(Arc::clone(data), 1);
        let inventory = loot.inventory(0);
        inventory.class_id = Some(class_id);
        inventory.expansion = true;
        inventory.player_guid = 1;
        let player = CubePlayer { guid: 1, class_id, level: 50, difficulty: 0, expansion: true, item_format: 0x65, ladder_excluded: false };
        Self { loot, next_guid: 100, player }
    }

    /// An item the recipe input slot accepts, placed in the cube.
    fn put(&mut self, input: &CubeInput) -> u32 {
        let tables = self.loot.data.tables.clone();
        let code = tables.item(i32::from(input.class)).expect("input class").code_bytes();
        self.next_guid += 1;
        let mut item = make_item(&tables, self.next_guid, &code, mode::CONTAINER, PAGE_CUBE, 0);
        if input.flags & input_flag::NAMED != 0 {
            item.file_index = i32::from(input.unique_id) - 1;
        }
        item.quality = i32::from(input.quality);
        let inventory = self.loot.inventory(0);
        item.pos = ((inventory.items.len() % 3) as i32, (inventory.items.len() / 3) as i32);
        let guid = item.guid;
        inventory.items.push(item);
        guid
    }

    fn put_inputs(&mut self, recipe: &Recipe) -> Vec<u32> {
        recipe.inputs.iter().take(usize::from(recipe.num_inputs)).filter(|i| i.flags & input_flag::ITEM != 0).map(|i| self.put(i)).collect()
    }

    fn transmute(&mut self, host: &mut Host) -> Transmute {
        let player = self.player;
        self.loot.transmute(0, &player, host)
    }

    fn item(&mut self, guid: u32) -> Option<&mut Item> {
        self.loot.inventory(0).items.iter_mut().find(|i| i.guid == guid)
    }

    fn stat(&mut self, guid: u32, id: u32) -> i32 {
        self.item(guid).map_or(0, |item| crate::item::affix::mod_total(item, id) + item.stat(id))
    }

    fn clear(&mut self) {
        self.loot.inventory(0).items.clear();
    }
}

fn find(data: &LootData, op: u8, param: i32, value: i32) -> Vec<usize> {
    data.cube_recipes.iter().enumerate().filter(|(_, r)| (r.op, r.param, r.value) == (op, param, value)).map(|(k, _)| k).collect()
}

/// The recipe with the same first input and class, one op after the given one.
fn sibling(data: &LootData, of: usize, op: u8, param: i32, value: i32) -> usize {
    let base = &data.cube_recipes[of];
    find(data, op, param, value).into_iter().find(|&k| {
        let other = &data.cube_recipes[k];
        other.class == base.class && other.inputs[0] == base.inputs[0] && other.num_inputs == base.num_inputs
    }).expect("sibling recipe")
}

/// Every class row of a recipe family, as (decoy-free) indices in table order.
fn class_rows(data: &LootData, op: u8, param: i32, value: i32, count: usize) -> Vec<usize> {
    let rows = find(data, op, param, value);
    assert_eq!(rows.len(), count, "op {op} param {param} value {value}");
    rows
}

#[test]
fn gold_threshold_op3_passes_at_666666_and_refuses_at_666665() {
    let Some(data) = load_data() else { return };
    for index in class_rows(&data, 3, GOLD, 666_666, 7) {
        let (recipe, catch_all) = (&data.cube_recipes[index], &data.cube_recipes[index + 1]);
        assert!(catch_all.op == 0 && catch_all.outputs[0].mods.iter().all(|m| m.code < 0), "recipe {} is the no-op catch-all", index + 1);
        let mut rig = Rig::new(&data, i32::from(recipe.class));
        for (gold, passes) in [(666_666, true), (666_667, true), (999_999, true), (666_665, false), (1, false), (0, false)] {
            rig.clear();
            rig.put_inputs(recipe);
            let result = rig.transmute(&mut host(&[(GOLD, gold)]));
            let expected = if passes { index } else { index + 1 };
            assert_eq!(result.recipe, Some(expected), "recipe {index} gold {gold}");
            let output = *result.outputs.first().expect("the input is returned");
            assert_eq!(!rig.item(output).expect("output").mods.is_empty(), passes, "recipe {index} gold {gold}: the challenge mod");
        }
    }
}

#[test]
fn kill_flag_op6_needs_the_exact_counter_and_the_class_row() {
    let Some(data) = load_data() else { return };
    for index in class_rows(&data, 6, KILL_CHECK, 2240, 7) {
        let recipe = &data.cube_recipes[index];
        let mut rig = Rig::new(&data, i32::from(recipe.class));
        for (flag, passes) in [(2240, true), (0, false), (2239, false), (2241, false), (2021, false)] {
            rig.clear();
            rig.put_inputs(recipe);
            let result = rig.transmute(&mut host(&[(KILL_CHECK, flag)]));
            assert_eq!(result.recipe, passes.then_some(index), "recipe {index} flag {flag}");
        }
        // The first use stamps the single-use stat on the output; a second use meets the decoy row first.
        rig.clear();
        rig.put_inputs(recipe);
        let mut open = host(&[(KILL_CHECK, 2240)]);
        let first = rig.transmute(&mut open);
        assert_eq!(first.recipe, Some(index));
        let stamped = *first.outputs.first().expect("stamped item");
        assert_eq!(rig.stat(stamped, WINDOW_FLAG as u32), 1, "recipe {index}");
        rig.put(&recipe.inputs[1]);
        assert_eq!(rig.transmute(&mut open).recipe, Some(sibling(&data, index, 18, WINDOW_FLAG, 1)), "second use of {index}");
        // The same inputs under another class never match this row.
        let other = (i32::from(recipe.class) + 1) % 7;
        let mut rig = Rig::new(&data, other);
        rig.put_inputs(recipe);
        assert_ne!(rig.transmute(&mut host(&[(KILL_CHECK, 2240)])).recipe, Some(index), "recipe {index} class {other}");
    }
}

#[test]
fn trophy_and_charm_op18_second_use_is_absorbed_by_the_decoy_row() {
    let Some(data) = load_data() else { return };
    for decoy in class_rows(&data, 18, TROPHY_FLAG, 1, 7) {
        let real = sibling(&data, decoy, 6, KILL_CHECK, 2021);
        assert!(decoy < real, "the decoy is matched first");
        let recipe = &data.cube_recipes[real];
        let mut rig = Rig::new(&data, i32::from(recipe.class));
        let mut flag = host(&[(KILL_CHECK, 2021)]);
        rig.put_inputs(recipe);
        let first = rig.transmute(&mut flag);
        assert_eq!(first.recipe, Some(real), "first use of {real}");
        let trophy = *first.outputs.first().expect("upgraded trophy");
        let marked = rig.stat(trophy, TROPHY_FLAG as u32);
        assert_eq!(marked, 1, "the first use sets the single-use stat");
        let mods = rig.item(trophy).expect("trophy").mods.clone();
        rig.put(&recipe.inputs[1]);
        let second = rig.transmute(&mut flag);
        assert_eq!(second.recipe, Some(decoy), "second use of {real}");
        let after = second.outputs.first().copied().unwrap_or(trophy);
        assert_eq!(rig.stat(after, TROPHY_FLAG as u32), 1, "recipe {real}: the stat is not stacked");
        assert_eq!(rig.item(after).expect("trophy").mods, mods, "recipe {real}: no second upgrade");
    }
}

const MANA_STAT: u32 = 8;
const SLOT_71_SKILL: usize = 1110;
const BOOK_SKILL: usize = 596;
const FIREBALL_LIKE_SKILL: usize = 47;

fn installed_rules() -> Option<crate::monster::live::combat::CombatRules> {
    let mut source = open_package()?;
    let (mut rules, _) = crate::world::generated::installed_combat_rules(&mut source, 0).expect("combat rules of the package");
    rules.runtime_profile = profile();
    Some(rules)
}

/// An item-effect cast of `skill` level 1 by a full-mana player in a town or field room: (started, mana left).
fn item_cast(rules: &crate::monster::live::combat::CombatRules, skill: usize, town: bool) -> (bool, i32) {
    use crate::item::belt_use::AreaUse;
    let mut area = crate::monster::live_tests::kill_award_area();
    area.st.rules.runtime_profile = profile();
    area.st.combat.rules = Some(rules.clone());
    area.st.combat.set_player_skill(0, skill as i32, 1);
    area.st.units[0].set(MANA_STAT, 100 << 8);
    for room in &mut area.st.map.rooms {
        room.town = town;
    }
    let used = AreaUse { status: None, player: 0, merc: None, state_event: None, merc_state_event: None, merc_regen: None, respec: false, cast_skill: Some((skill as i32, 1)), experience: 0 };
    let started = area.cast_area_use_skill(&used);
    (started, area.st.units[0].stat(MANA_STAT) >> 8)
}

#[test]
fn start_slot_71_refuses_in_every_level_and_only_one_row_uses_it() {
    let Some(rules) = installed_rules() else { return };
    crate::ruleset::classic_113c::slot_contract::validate(&rules).expect("no unported function id in the package");
    let users: Vec<usize> = rules.skills.iter().enumerate().filter(|(_, row)| row.srvstfunc == 71).map(|(k, _)| k).collect();
    assert_eq!(users, [SLOT_71_SKILL]);
    assert!(crate::ruleset::classic_113c::skill_gates::refuses_start(&rules.skills[SLOT_71_SKILL]));
    assert_eq!(rules.skills[SLOT_71_SKILL].item_effect, 0, "as shipped the row is not an item-effect skill at all");
    // The real row made item-castable with a do function: only the start slot differs between the two variants.
    let variant = |srvstfunc: i32| {
        let mut variant = rules.clone();
        let row = &mut std::sync::Arc::make_mut(&mut variant.skills)[SLOT_71_SKILL];
        (row.item_effect, row.flags_hi, row.srvdofunc, row.srvstfunc) = (1, row.flags_hi | 2, rules.skills[FIREBALL_LIKE_SKILL].srvdofunc, srvstfunc);
        variant
    };
    for town in [false, true] {
        assert_eq!(item_cast(&variant(71), SLOT_71_SKILL, town), (false, 100), "slot 71, town {town}");
        assert!(item_cast(&variant(0), SLOT_71_SKILL, town).0, "slot 0 control, town {town}");
    }
}

#[test]
fn book_skill_596_has_no_server_function_so_no_level_starts_it() {
    let Some(rules) = installed_rules() else { return };
    let row = rules.skills[BOOK_SKILL];
    assert_eq!((row.srvstfunc, row.srvdofunc, row.in_town()), (0, 0, false));
    for town in [false, true] {
        assert_eq!(item_cast(&rules, BOOK_SKILL, town), (false, 100), "town {town}");
    }
}

#[test]
fn kill_flag_stat_538_round_trips_on_a_live_player_unit() {
    let mut area = crate::monster::live_tests::kill_award_area();
    area.st.rules.runtime_profile = profile();
    let before = area.st.units[0].stat(KILL_CHECK as u32);
    area.st.units[0].set(KILL_CHECK as u32, 2240);
    assert_eq!((before, area.st.units[0].stat(KILL_CHECK as u32)), (0, 2240));
}

#[cfg(unix)]
const AREA_CHILD: &str = "UBER_AREA_CHILD";
#[cfg(unix)]
const AREA_CHILD_TEST: &str = "ruleset::classic_113c::uber_tests::area_entry_world_generation_child";
const UBER_LEVELS: [i32; 7] = [1, 40, 75, 103, 109, 136, 137];
const LEVEL_COUNT: usize = 138;

#[test]
fn area_entry_level_tables_cover_the_uber_levels_and_block_portals_into_them() {
    let Some(rules) = installed_rules() else { return };
    assert_eq!(rules.prevent_town_portal.len(), LEVEL_COUNT);
    let blocked: Vec<i32> = rules.prevent_town_portal.iter().enumerate().filter(|(_, b)| **b).map(|(k, _)| k as i32).collect();
    assert_eq!(blocked, UBER_LEVELS);
    assert!(rules.prevent_town_portal.get(LEVEL_COUNT).is_none(), "level 138 is out of bounds");
}

#[cfg(unix)]
#[test]
fn area_entry_world_generation_places_markers_in_a_child_process_with_the_mod_overlay() {
    let Some(package) = std::env::var_os("D2_SERVER_EXTENDED_MOD_DIR") else { return };
    if std::env::var_os("D2_SERVER_TEST_DATA_D2R").is_none() {
        return;
    }
    // The mod overlay is process-wide, so the generation runs in its own process.
    let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", AREA_CHILD_TEST, "--test-threads=1"])
        .env(AREA_CHILD, package)
        .status()
        .expect("spawn the child");
    assert!(status.success(), "{status}");
}

#[cfg(unix)]
#[test]
fn area_entry_world_generation_child() {
    use crate::world::generated::WorldSource;
    let Some(package) = std::env::var_os(AREA_CHILD) else { return };
    let mods = tempfile::tempdir().expect("scratch dir");
    std::os::unix::fs::symlink(std::fs::canonicalize(package).expect("package"), mods.path().join("package")).expect("link");
    let _runtime = crate::mods::init_server_mods(Some(mods.path()), false, None).expect("install the overlay");
    let mut source = open_package().expect("package env");
    for difficulty in 0..3u8 {
        let (world, _) = WorldSource::generate_act5_for_difficulty(&mut source, 1, difficulty).expect("generate act 5");
        assert!(world.plains_error.is_none(), "difficulty {difficulty}");
        for (level, marker) in [(134, [4038, 1738, 11]), (135, [4027, 2912, 11]), (136, [5034, 1016, 11]), (137, [5010, 2025, 11])] {
            let (points, _) = world.level_spawn_points.get(&level).unwrap_or_else(|| panic!("no marker for level {level} at difficulty {difficulty}"));
            assert_eq!(points.as_slice(), &[marker], "level {level} difficulty {difficulty}");
        }
    }
}
