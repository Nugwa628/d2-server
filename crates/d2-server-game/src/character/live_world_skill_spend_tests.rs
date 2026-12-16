//! Purchase, extended save, reload and respec: the exact points paid survive the round trip.

use std::{collections::BTreeMap, num::NonZeroU32};

use d2_save::d2r::D2rSave;

use super::{admit_player, created_player, install_fire_bolt_skpoints, newskills, test_data};
use crate::character::{
    live_world::LiveSave,
    native_load::{
        NativeAdmission,
        tests::{extended_tables, extended_upload, extended_warlock, game},
    },
    native_write::write_native,
};

const FIRE_BOLT: i32 = 36;
const VARIABLE: &str = "(stat('newskills'.base) >= 10) ? 4 : 2";
const FREE_FORMULA: &str = "(ulvl >= 5) ? 0 : 1";

/// Buy `buys` Fire Bolt ranks above `loaded` ranks, write them into an extended save and return the points
/// paid with the save reloaded through admission.
fn purchase_and_save(formula: &str, loaded: i32, buys: usize) -> (i32, D2rSave) {
    let (mut world, peer, _, _) = super::created_session(&test_data(), 1);
    let player = world.player_unit_id(0).unwrap();
    world.area.st.units[player as usize].set(super::super::STAT_LEVEL, 10);
    world.area.st.units[player as usize].set(super::super::STAT_NEWSKILLS, 10);
    install_fire_bolt_skpoints(&mut world, formula);
    if loaded > 0 {
        world.area.st.combat.set_player_skill(player, FIRE_BOLT, loaded);
    }
    for _ in 0..buys {
        world.alloc_skill_point(0, &[0x3B, FIRE_BOLT as u8, 0]);
    }
    let paid = 10 - newskills(&world, player);
    let snapshot = world.save_state(peer);
    let live = LiveSave { skills: snapshot.skills, skill_spends: snapshot.skill_spends, ..Default::default() };
    let tables = extended_tables();
    let bytes = write_native(&extended_warlock(), &LiveSave::default(), &live, 1, tables.save_tables()).unwrap();
    (paid, D2rSave::parse_extended(&bytes, tables.save_tables()).unwrap())
}

/// Admit `save` through the extended loader, join a fresh world holding `ranks` Fire Bolt ranks and respec.
fn reload_and_respec(save: &D2rSave, formula: &str, ranks: i32) -> i32 {
    let tables = extended_tables();
    let bytes = save.encode_extended(tables.save_tables()).unwrap();
    let admission = NativeAdmission::from_network_save(&bytes, &game(), 3, &tables).unwrap().unwrap();
    let loaded = admission.live_player(NonZeroU32::MIN).unwrap().skill_spends;
    let (_, mut player) = created_player(&test_data(), 1);
    player.skill_spends = loaded;
    let (mut world, peer, _) = admit_player(&test_data(), &player);
    let unit = world.player_unit_id(0).unwrap();
    world.area.st.units[unit as usize].set(super::super::STAT_LEVEL, 10);
    world.area.st.units[unit as usize].set(super::super::STAT_NEWSKILLS, 0);
    install_fire_bolt_skpoints(&mut world, formula);
    world.area.st.combat.set_player_skill(unit, FIRE_BOLT, ranks);
    world.respec_player(0);
    let refunded = newskills(&world, unit);
    let after = world.save_state(peer);
    assert_eq!(after.skill_spends, Some(BTreeMap::new()), "a respec leaves nothing recorded");
    let live = LiveSave { skills: after.skills, skill_spends: after.skill_spends, ..Default::default() };
    let stripped = write_native(save, &LiveSave::default(), &live, 1, tables.save_tables()).unwrap();
    assert_eq!(D2rSave::parse_extended(&stripped, tables.save_tables()).unwrap().skill_spends().unwrap(), None);
    refunded
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn variable_cost_ranks_refund_the_exact_points_after_save_and_reload() {
    let (paid, save) = purchase_and_save(VARIABLE, 0, 2);
    assert_eq!(paid, 6);
    assert_eq!(save.skill_spends().unwrap(), Some(BTreeMap::from([(FIRE_BOLT as u16, vec![4, 2])])));
    assert_eq!(reload_and_respec(&save, VARIABLE, 2), 6, "not one point per loaded rank");
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn free_formula_ranks_refund_nothing_after_save_and_reload() {
    let (paid, save) = purchase_and_save(FREE_FORMULA, 0, 2);
    assert_eq!(paid, 0);
    assert_eq!(save.skill_spends().unwrap(), Some(BTreeMap::from([(FIRE_BOLT as u16, vec![0, 0])])));
    assert_eq!(reload_and_respec(&save, FREE_FORMULA, 2), 0, "free ranks must not gain a point");
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn a_rank_bought_on_top_of_legacy_ranks_keeps_its_cost_and_the_rest_fall_back() {
    let (paid, save) = purchase_and_save(VARIABLE, 2, 1);
    assert_eq!(paid, 4);
    assert_eq!(save.skill_spends().unwrap(), Some(BTreeMap::from([(FIRE_BOLT as u16, vec![4])])));
    assert_eq!(reload_and_respec(&save, VARIABLE, 3), 6, "four points paid plus one per loaded formula rank");
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn a_legacy_extended_save_without_spends_refunds_the_fixed_cost_or_one() {
    let tables = extended_tables();
    let legacy = D2rSave::parse_extended(&extended_upload(), tables.save_tables()).unwrap();
    assert_eq!(legacy.skill_spends().unwrap(), None);
    assert_eq!(reload_and_respec(&legacy, "2", 3), 6, "a constant cost refunds per loaded rank");
    assert_eq!(reload_and_respec(&legacy, "(ulvl >= 5) ? 4 : 2", 3), 3, "a formula refunds one per loaded rank");
}
