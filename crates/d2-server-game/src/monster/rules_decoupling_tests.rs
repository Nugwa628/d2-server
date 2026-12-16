//! The D2R table layout (`DataProfile`) and the game mechanics (`GameRules`) are chosen independently.

use super::*;
use super::skills::SkillUnit;
use crate::RuntimeProfile;
use crate::item::ground::{Loot, LootData};
use crate::item::inventory_grid::{InventoryGrids, Layout};
use crate::item::tables::{ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTables, ItemTypeRow};
use skill_bar::{BarbSkill, sflag};
use std::sync::Arc;

const WHIRLWIND: i32 = 151;
const IMPALE: i32 = 19;

fn extended_classic() -> RuntimeProfile {
    RuntimeProfile::d2r34_classic_113c()
}

fn profiles() -> [(RuntimeProfile, bool); 2] {
    [(RuntimeProfile::d2r34_vanilla(), true), (extended_classic(), false)]
}

fn field_with(rules: CombatRules, profile: RuntimeProfile, spawns: &[SpawnSpec]) -> Area {
    let mut client = placed_archer();
    client.room = Some(0);
    let game = Game { clients: vec![client], ..Default::default() };
    let mut fixture = crate::monster::live_tests::fixture_rules();
    fixture.states.flags.resize(186, 0);
    fixture.runtime_profile = profile;
    let mut area = Area::new(fixture, &game, &[archer_spec()], spawns);
    area.st.combat.rules = Some(rules);
    area
}

fn field(rules: CombatRules, profile: RuntimeProfile) -> Area {
    field_with(rules, profile, &[])
}

#[test]
fn extended_classic_profile_splits_the_data_layout_from_the_mechanics() {
    let profile = extended_classic();
    assert_eq!(profile, RuntimeProfile::new(crate::DataProfile::D2r34Extended, crate::GameRules::Classic113cExtended));
    assert!(profile.uses_d2r_data());
    assert!(!profile.uses_d2r34_rules());
    assert!(profile.uses_classic_113c_rules());
    let vanilla = RuntimeProfile::d2r34_vanilla();
    assert!(vanilla.uses_d2r_data() && vanilla.uses_d2r34_rules());
    let legacy = RuntimeProfile::legacy_114d();
    assert!(!legacy.uses_d2r_data() && !legacy.uses_d2r34_rules());

    for (profile, d2r34) in profiles() {
        let rules = field(CombatRules::default(), profile).st.rules.clone();
        assert_eq!((rules.data_profile(), rules.game_rules()), (profile.data_profile, profile.game_rules));
        assert!(rules.uses_d2r_data());
        assert_eq!(rules.uses_d2r34_rules(), d2r34);
        assert_eq!(rules.uses_classic_rules(), !d2r34);
    }
}

#[test]
fn extended_classic_reads_the_d2r_skill_and_missile_schema() {
    let native = SkillRow {
        native: true,
        param: { let mut p = [0; 20]; p[8] = 7; p[9] = 3; p },
        calc: { let mut c = [0; 10]; c[4] = 3; c },
        ..Default::default()
    };
    let legacy = SkillRow { native: false, ..native };
    assert!(native.uses_d2r_schema() && !legacy.uses_d2r_schema());
    assert!(MissileRow { native: true, ..Default::default() }.uses_d2r_schema());
    assert!(!MissileRow::default().uses_d2r_schema());

    for (profile, _) in profiles() {
        let mut area = field(CombatRules { skills: vec![native, legacy].into(), skill_code: vec![7, 1, 0, 7, 11, 0].into(), ..Default::default() }, profile);
        area.with_ctx(|ctx| ctx.skill_calc(0, |calc| {
            // The D2R-only parameter groups follow the row schema, not the mechanics; calc[4] points at the formula `11`.
            assert_eq!([0x50, 0x51, 0x58].map(|code| calc.param(code, 0, 2)), [7, 3, 11]);
            assert_eq!([0x50, 0x58].map(|code| calc.param(code, 1, 2)), [0, 0]);
        }));
    }
}

#[test]
fn d2r_missile_formula_opcodes_follow_the_row_schema() {
    let code = [7, 5, 0, 7, 20, 0, 7, 33, 0];
    let native = MissileRow { native: true, clt_calc1: 0, srv_calc1: 3, radius_calc: Some(6), ..Default::default() };
    let legacy = MissileRow { native: false, ..native };
    let param = |row: &MissileRow, id| skill_cast::missile_special_param_with(&code, row, id, 1, None, None);
    assert_eq!([0x2B, 0x2C, 0x2D, 0x2E].map(|id| param(&native, id)), [5, 20, 33, 0]);
    assert_eq!([0x2B, 0x2C, 0x2E].map(|id| param(&legacy, id)), [0; 3]);
    let ranged = MissileRow { range_calc: Some(0), ..native };
    let combat = CombatRules { missiles: vec![ranged].into(), miss_code: code.to_vec().into(), ..Default::default() };
    assert_eq!(combat.missile_base_range(0), Some(5));
}

#[test]
fn linked_missile_skill_level_follows_the_game_rules_not_the_table_layout() {
    let row = SkillRow {
        native: true,
        param: { let mut p = [0; 20]; p[8] = 10; p[9] = 2; p },
        ..Default::default()
    };
    for (profile, d2r34) in profiles() {
        let mut area = field(CombatRules { skills: vec![row].into(), ..Default::default() }, profile);
        area.st.combat.set_player_skill(0, 0, 3);
        let rules = area.st.combat.rules.clone().unwrap();
        let enabled = area.st.rules.uses_d2r34_rules();
        assert_eq!(enabled, d2r34);
        let mut view = skill_cast::UnitView::new(&mut area.st, 0);
        let own = view.total_level(0);
        let mut calc = skills::SkillCalc::new(&rules.skills, &rules.skill_code, &mut view).with_d2r34_rules(enabled);
        // Linear parameter 0x54 reads (level - 1) * p[9] + p[8].
        let kept = calc.missile_skill_param(0, 9, 0, 0x54);
        let owner = calc.missile_skill_param(0, 9, 0, 0x54);
        assert_eq!(kept, owner);
        let charged = |level: i32| if level <= 0 { 0 } else { (level - 1) * 2 + 10 };
        assert_eq!(kept, charged(if d2r34 { 9 } else { own }));
        // A skill that is not the linked one always uses the owner's ranks.
        assert_eq!(calc.missile_skill_param(1, 9, 0, 0x54), charged(own));
    }
}

#[test]
fn per_skill_cooldown_only_gates_under_the_d2r34_rules() {
    let row = SkillRow { flags: 0x400, native: true, delay: 0, global_delay: -1, srvmissile: [-1; 4], ..Default::default() };
    for (profile, d2r34) in profiles() {
        let mut area = field(CombatRules { skills: vec![row].into(), ..Default::default() }, profile);
        area.st.combat.set_player_skill(0, 0, 1);
        area.st.units[0].set(layer(0, STAT_SKILL_COOLDOWN), 112);
        let usable = area.with_ctx(|ctx| ctx.can_use_skill(0, 0));
        assert_eq!(usable, if d2r34 { can_use::CANUSE_DELAY } else { can_use::CANUSE_OK }, "{profile}");
    }
}

#[test]
fn whirlwind_spacing_follows_the_game_rules_for_a_d2r_row() {
    let mut row = SkillRow { flags: 0x400, native: true, srvdofunc: 76, srvmissile: [-1; 4], ..Default::default() };
    row.flags_hi = 0;
    let mut skills = vec![SkillRow::default(); WHIRLWIND as usize + 1];
    skills[WHIRLWIND as usize] = row;
    for (profile, d2r34) in profiles() {
        let mut area = field(CombatRules { skills: skills.clone().into(), ..Default::default() }, profile);
        assert!(area.st.rules.expansion);
        area.st.frame = 40;
        area.st.units[0].class = 4;
        area.st.units[0].class_id = 4;
        area.st.combat.barb.skills.insert((0, WHIRLWIND), BarbSkill { params: [100, 100, -1, 0], flags: sflag::MOVE });
        area.with_ctx(|ctx| {
            ctx.st.combat.current_skill.insert(0, WHIRLWIND);
            assert!(ctx.bar_do(0, WHIRLWIND, 1));
        });
        let next = area.st.combat.barb.skills[&(0, WHIRLWIND)].params[3];
        // D2R spacing: unarmed hands take the ten-frame default; classic expansion waits four frames first.
        assert_eq!(next, 40 + if d2r34 { 10 } else { 4 }, "{profile}");
    }
}

#[test]
fn always_hit_only_applies_under_the_d2r34_rules() {
    let row = SkillRow { native: true, always_hit: true, srvmissile: [-1; 4], ..Default::default() };
    let mut skills = vec![SkillRow::default(); IMPALE as usize + 1];
    skills[IMPALE as usize] = row;
    let mut classic_misses = 0;
    for seed in 0..200_u32 {
        for (profile, d2r34) in profiles() {
            let zombie = SpawnSpec { guid: ZOMBIE_GUID, x: 102, y: 100, seed: (1, 2), room: 0, class: None, creation_level: None };
            let mut area = field_with(CombatRules { skills: skills.clone().into(), ..Default::default() }, profile, &[zombie]);
            area.st.combat.current_skill.insert(0, IMPALE);
            area.st.units[0].pos = (101, 100);
            area.st.units[0].target = Some(1);
            area.st.units[0].seed = Seed::from_words(0x0150_0000 + seed, 666);
            assert!(area.with_ctx(|ctx| ctx.impale(0, IMPALE, 1)));
            let hit = area.st.units[0].combat_queue[0].damage.result_flags & 1 != 0;
            if d2r34 {
                assert!(hit, "seed {seed}");
            } else {
                classic_misses += usize::from(!hit);
            }
        }
    }
    assert!(classic_misses > 0, "the classic attack roll never missed in 200 seeds");
}

fn weapon_tables(profile: RuntimeProfile) -> ItemTables {
    let mut weapon = vec![0; ITEMTYPES_STRIDE];
    weapon[..4].copy_from_slice(b"weap");
    let mut axe = vec![0; ITEMS_STRIDE];
    axe[0x80..0x84].copy_from_slice(b"axe ");
    axe[0x10A..0x10C].copy_from_slice(&10u16.to_le_bytes());
    axe[0x11E..0x120].copy_from_slice(&1i16.to_le_bytes());
    let mut tables = ItemTables::synthetic(
        vec![ItemRow(axe)],
        vec![ItemTypeRow(vec![0; ITEMTYPES_STRIDE]), ItemTypeRow(weapon)],
        vec![],
    );
    tables.load_native_items(&[0; 4]).unwrap();
    tables.set_runtime_profile(profile);
    tables
}

#[test]
fn item_tables_keep_the_d2r_schema_and_select_mechanics_by_profile() {
    use crate::item::equip::{Wearer, check_equip_requirements};
    use crate::item::item_save_replenish_tests::make_item;

    for (profile, d2r34) in profiles() {
        let tables = weapon_tables(profile);
        assert!(tables.uses_d2r_schema());
        assert_eq!(tables.uses_d2r34_rules(), d2r34);
        assert_eq!((tables.data_profile(), tables.game_rules()), (profile.data_profile, profile.game_rules));
        let axe = make_item(&tables, 1, b"axe ", crate::item::generate::mode::CONTAINER, 0, 0);
        // The passive weapon requirement scaling is a D2R 3.4 mechanic: 10 strength becomes 20.
        let wearer = Wearer { class_id: 0, level: 1, strength: 15, dexterity: 99, weapon_req_percent: 100, expansion: true };
        assert_eq!(check_equip_requirements(&tables, &axe, &[], &wearer, false), !d2r34, "{profile}");
    }
}

#[test]
fn inventory_grids_use_the_d2r_layout_whatever_the_mechanics() {
    let layout = Layout::for_data(true);
    let mut bytes = vec![0; 4 + 30 * 0xf0];
    bytes[..4].copy_from_slice(&30u32.to_le_bytes());
    let grids = InventoryGrids::from_bin(&bytes, layout).unwrap();
    assert!(grids.uses_d2r_layout());
    assert!(!InventoryGrids::default().uses_d2r_layout());
}

#[test]
fn loot_and_inventories_take_the_game_profile_over_the_shared_bank() {
    for (profile, d2r34) in profiles() {
        let shared = Arc::new(LootData::new(weapon_tables(RuntimeProfile::d2r34_vanilla())));
        assert_eq!(shared.tables.runtime_profile(), RuntimeProfile::d2r34_vanilla());
        // The preloaded bank stays untouched: each game gets its own copy when the profile differs.
        let data = if shared.tables.runtime_profile() == profile {
            Arc::clone(&shared)
        } else {
            Arc::new((*shared).clone().with_runtime_profile(profile))
        };
        assert_eq!(shared.tables.runtime_profile(), RuntimeProfile::d2r34_vanilla());
        assert_eq!(data.tables.runtime_profile(), profile);
        let mut loot = Loot::new(data, 1);
        loot.set_runtime_profile(profile);
        assert_eq!(loot.runtime_profile(), profile);
        let inventory = loot.inventory(0);
        assert!(inventory.uses_d2r_data());
        assert_eq!(inventory.uses_d2r34_rules(), d2r34);
        assert_eq!(inventory.runtime_profile(), profile);
    }
}

#[test]
fn trade_use_restriction_follows_the_game_rules_not_the_table_layout() {
    use crate::item::belt_use::trade_blocks_use;
    use crate::item::pickup::UNIT_PLAYER;
    for (profile, d2r34) in profiles() {
        let area = field(CombatRules::default(), profile);
        let rules = area.st.rules.clone();
        let player = area.st.units.iter().find(|u| u.client.is_some()).expect("a connected player");
        assert_eq!(player.kind, u32::from(UNIT_PLAYER));
        let partner = Some((UNIT_PLAYER, player.guid));
        assert!(rules.uses_d2r_data());
        assert_eq!(trade_blocks_use(&rules, &area.st.units, partner), !d2r34, "{profile}");
        assert!(!trade_blocks_use(&rules, &area.st.units, None), "{profile}");
        assert!(!trade_blocks_use(&rules, &area.st.units, Some((UNIT_PLAYER, player.guid.wrapping_add(1)))), "{profile}");
    }
}

#[test]
fn point_cast_coordinate_validation_follows_the_game_rules_not_the_table_layout() {
    use crate::character::live_world::point_cast_needs_coordinate_check;
    for (profile, d2r34) in profiles() {
        let rules = field(CombatRules::default(), profile).st.rules.clone();
        assert!(rules.uses_d2r_data());
        assert_eq!(point_cast_needs_coordinate_check(&rules), !d2r34, "{profile}");
    }
}
