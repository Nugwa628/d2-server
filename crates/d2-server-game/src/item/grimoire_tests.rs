use std::collections::BTreeMap;
use std::sync::Arc;

use super::affix::ModList;
use super::corpse_pickup::resolve_equip_conflict;
use super::drop::quality;
use super::equip::{Wearer, body, equip_action, equip_action_skip_requirements, find_best_body_loc};
use super::generate::{Item, PAGE_NONE, flag, mode};
use super::ground::{Loot, LootData};
use super::pickup::Status;
use super::statlist::build_stat_costs;
use super::stats::{COMPONENT_DUAL_WIELD, can_dual_wield, item_component, player_item_stats, update_primary_weapon};
use super::tables::{ITEMS_STRIDE, ITEMSTATCOST_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTables, ItemTypeRow, StatSave, item_type};
use crate::monster::live::combat::{WeaponProfile, weapon_handedness};
use crate::seed::Seed;

const CLASS_SORCERESS: i32 = 1;
const CLASS_BARBARIAN: i32 = 4;
const CLASS_WARLOCK: i32 = 7;

const TYPE_SHIELD: i32 = 2;
const TYPE_STAFF: i32 = 26;
const TYPE_AXE: i32 = 28;
const TYPE_SWORD: i32 = 30;
const TYPE_HAMMER: i32 = 31;
const TYPE_SPEAR: i32 = 33;
const TYPE_POLEARM: i32 = 34;
const TYPE_WARLOCK_ITEM: i32 = 67;
const TYPE_GRIMOIRE: i32 = 106;
const TYPE_SACRED_GRIMOIRE: i32 = 107;

fn make_type_row(code: &[u8; 4], equiv1: i16, equiv2: i16, loc1: u8, loc2: u8, class: u8) -> ItemTypeRow {
    let mut row = vec![0u8; ITEMTYPES_STRIDE];
    row[0..4].copy_from_slice(code);
    row[4..6].copy_from_slice(&equiv1.to_le_bytes());
    row[6..8].copy_from_slice(&equiv2.to_le_bytes());
    row[0x09] = u8::from(loc1 != 0 || loc2 != 0);
    row[0x0A] = loc1;
    row[0x0B] = loc2;
    row[0x21] = class;
    ItemTypeRow(row)
}

fn make_item_row(code: &[u8; 4], item_type: i16, two_handed: bool, one_or_two: bool, component: u8) -> ItemRow {
    let mut row = vec![0u8; ITEMS_STRIDE];
    row[0x80..0x84].copy_from_slice(code);
    row[0x10F] = 2;
    row[0x110] = 2;
    row[0x115] = component;
    row[0x11C] = u8::from(two_handed);
    row[0x11E..0x120].copy_from_slice(&item_type.to_le_bytes());
    row[0x13D] = u8::from(one_or_two);
    ItemRow(row)
}

fn synthetic_grimoire_tables() -> ItemTables {
    let mut types = vec![ItemTypeRow(vec![0u8; ITEMTYPES_STRIDE]); (TYPE_SACRED_GRIMOIRE + 1) as usize];
    types[TYPE_SHIELD as usize] = make_type_row(b"shie", item_type::ANY_SHIELD as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[item_type::BOW as usize] = make_type_row(b"bow ", item_type::WEAPON as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[item_type::CROSSBOW as usize] = make_type_row(b"xbow", item_type::WEAPON as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[item_type::WEAPON as usize] = make_type_row(b"weap", 0, 0, 0, 0, 0xFF);
    types[item_type::MELEE as usize] = make_type_row(b"mele", item_type::WEAPON as i16, 0, 0, 0, 0xFF);
    types[item_type::ANY_SHIELD as usize] = make_type_row(b"shld", item_type::ANY_ARMOR as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[item_type::ANY_ARMOR as usize] = make_type_row(b"armo", 0, 0, 0, 0, 0xFF);
    types[TYPE_STAFF as usize] = make_type_row(b"staf", item_type::MELEE as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[TYPE_AXE as usize] = make_type_row(b"axe ", item_type::MELEE as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[TYPE_SWORD as usize] = make_type_row(b"swor", item_type::MELEE as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[TYPE_HAMMER as usize] = make_type_row(b"hamm", item_type::MELEE as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[TYPE_SPEAR as usize] = make_type_row(b"spea", item_type::MELEE as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[TYPE_POLEARM as usize] = make_type_row(b"pole", item_type::MELEE as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, 0xFF);
    types[TYPE_WARLOCK_ITEM as usize] = make_type_row(b"warl", 0, 0, 0, 0, CLASS_WARLOCK as u8);
    types[TYPE_GRIMOIRE as usize] = make_type_row(b"grim", item_type::ANY_SHIELD as i16, TYPE_WARLOCK_ITEM as i16, body::RIGHT_ARM, body::LEFT_ARM, CLASS_WARLOCK as u8);
    types[TYPE_SACRED_GRIMOIRE as usize] = make_type_row(b"qgrm", TYPE_GRIMOIRE as i16, 0, body::RIGHT_ARM, body::LEFT_ARM, CLASS_WARLOCK as u8);

    let items = vec![
        make_item_row(b"2hs ", TYPE_SWORD as i16, true, true, 5),      // 0: 2H sword
        make_item_row(b"hal ", TYPE_POLEARM as i16, true, false, 5),   // 1: 2H polearm
        make_item_row(b"cst ", TYPE_STAFF as i16, true, false, 5),     // 2: 2H staff
        make_item_row(b"mau ", TYPE_HAMMER as i16, true, false, 5),    // 3: 2H maul
        make_item_row(b"spr ", TYPE_SPEAR as i16, true, false, 5),     // 4: 2H spear
        make_item_row(b"gax ", TYPE_AXE as i16, true, false, 5),       // 5: 2H axe
        make_item_row(b"lbw ", item_type::BOW as i16, true, false, 5), // 6: 2H bow
        make_item_row(b"hxb ", item_type::CROSSBOW as i16, true, false, 5), // 7: 2H crossbow
        make_item_row(b"ssd ", TYPE_SWORD as i16, false, false, 5),    // 8: 1H sword
        make_item_row(b"buc ", TYPE_SHIELD as i16, false, false, 6),   // 9: regular shield
        make_item_row(b"v11 ", TYPE_GRIMOIRE as i16, false, false, 10), // 10: tiered grimoire (grim)
        make_item_row(b"@v1 ", TYPE_SACRED_GRIMOIRE as i16, false, false, 10), // 11: sacred grimoire (qgrm)
    ];

    let mut tables = ItemTables::synthetic(items, types, vec![]);
    tables.affix.class_skills = vec![Vec::new(); 8];
    tables.stat_costs = build_stat_costs(&vec![vec![0u8; ITEMSTATCOST_STRIDE]; 140]);
    tables.stat_save = vec![StatSave {
        val_shift: 0,
        save_bits: 8,
        save_add: 0,
        save_param_bits: 0,
        flags: 0,
        send_bits: 8,
        send_param_bits: 0,
        csv_bits: 8,
        max_stat: 0,
    }; 140];

    let mut charstats = vec![0u8; 8 * 0xC4];
    for class in 0..7 {
        charstats[class * 0xC4 + 0x4A..class * 0xC4 + 0x4C].copy_from_slice(&(-1i16).to_le_bytes());
    }
    charstats[7 * 0xC4 + 0x4A..7 * 0xC4 + 0x4C].copy_from_slice(&(TYPE_GRIMOIRE as i16).to_le_bytes());
    tables.load_two_handed_offhand_restrict(&charstats);
    tables
}

fn make_item(tables: &ItemTables, guid: u32, class_id: i32, item_mode: u8, body_loc: u8) -> Item {
    let row = tables.item(class_id).expect("synthetic item row");
    Item {
        guid,
        class_id,
        code: row.code(),
        item_type: row.item_type(),
        quality: quality::NORMAL,
        file_index: -1,
        item_level: 30,
        version: 100,
        flags: flag::IDENTIFIED,
        mode: item_mode,
        page: PAGE_NONE,
        previous_page: PAGE_NONE,
        body_loc,
        pos: (i32::from(body_loc), 0),
        seed: Seed::from_initial(1),
        item_seed: Seed::from_initial(1),
        init_seed: 0,
        mod_seed: 0,
        stats: BTreeMap::new(),
        variant: 0,
        prefixes: [0; 3],
        suffixes: [0; 3],
        rare_prefix: 0,
        rare_suffix: 0,
        auto_magic: 0,
        mods: Vec::new(),
        action_stamp: 0,
        unported: Vec::new(),
        socketed: Vec::new(),
        native: None,
        named: Default::default(),
    }
}

fn wearer(class_id: i32) -> Wearer {
    Wearer { class_id, level: 80, strength: 200, dexterity: 200, weapon_req_percent: 0, expansion: true }
}

fn packet_u32_u8(op: u8, guid: u32, loc: u8) -> [u8; 9] {
    let mut pkt = [0u8; 9];
    pkt[0] = op;
    pkt[1..5].copy_from_slice(&guid.to_le_bytes());
    pkt[5] = loc;
    pkt
}

#[test]
fn charstats_loads_two_handed_offhand_restrict() {
    let tables = synthetic_grimoire_tables();
    for class in 0..7 {
        assert_eq!(tables.two_handed_offhand_restrict(class), None);
    }
    assert_eq!(tables.two_handed_offhand_restrict(CLASS_WARLOCK), Some(TYPE_GRIMOIRE));
}

#[test]
fn warlock_2h_melee_and_grimoire_equip_swap_and_rejections() {
    let tables = synthetic_grimoire_tables();
    let warlock = wearer(CLASS_WARLOCK);
    let sorc = wearer(CLASS_SORCERESS);
    let barb = wearer(CLASS_BARBARIAN);

    // Every 2H melee weapon pairs with both tiered grim (10) and Sacred qgrm (11) in both arm orderings.
    for weapon_class in 0..=5 {
        for grim_class in [10, 11] {
            for (weapon_arm, grim_arm) in [(body::RIGHT_ARM, body::LEFT_ARM), (body::LEFT_ARM, body::RIGHT_ARM)] {
                let mut loot = Loot::new(Arc::new(LootData::new(tables.clone())), 1);
                let weap = make_item(&tables, 10, weapon_class, mode::CURSOR, 0);
                let grim = make_item(&tables, 20, grim_class, mode::CURSOR, 0);

                loot.inventory(0).items.push(weap.clone());
                assert_eq!(loot.equip_item(0, &warlock, &packet_u32_u8(0x1A, 10, weapon_arm)), Status::Ok);
                assert_eq!(loot.inventory(0).items[0].body_loc, weapon_arm);

                assert_eq!(find_best_body_loc(&tables, &grim, &loot.inventory(0).items, &warlock), grim_arm);

                loot.inventory(0).items.push(grim.clone());
                assert_eq!(loot.equip_item(0, &warlock, &packet_u32_u8(0x1A, 20, grim_arm)), Status::Ok);
                let equipped_grim = loot.inventory(0).items.iter().find(|i| i.guid == 20).unwrap();
                assert_eq!(equipped_grim.mode, mode::EQUIPMENT);
                assert_eq!(equipped_grim.body_loc, grim_arm);

                // Cursor-swap (0x1D) replacing the 2H weapon with a 2H polearm keeps the grimoire.
                let replacement_weap = make_item(&tables, 30, 1, mode::CURSOR, 0);
                loot.inventory(0).items.push(replacement_weap);
                let ex = loot.begin_body_exchange(0, &warlock, &packet_u32_u8(0x1D, 30, weapon_arm)).unwrap();
                assert_eq!(loot.swap_body_item(0, &warlock, ex), Status::Ok);
                assert_eq!(loot.inventory(0).items.iter().find(|i| i.guid == 30).unwrap().body_loc, weapon_arm);
                assert_eq!(loot.inventory(0).items.iter().find(|i| i.guid == 10).unwrap().mode, mode::CURSOR);

                // Clear cursor item, then cursor-swap the grimoire with the other grimoire tier.
                loot.inventory(0).items.retain(|i| i.guid != 10);
                let other_grim = make_item(&tables, 40, if grim_class == 10 { 11 } else { 10 }, mode::CURSOR, 0);
                loot.inventory(0).items.push(other_grim);
                let ex = loot.begin_body_exchange(0, &warlock, &packet_u32_u8(0x1D, 40, grim_arm)).unwrap();
                assert_eq!(loot.swap_body_item(0, &warlock, ex), Status::Ok);
                assert_eq!(loot.inventory(0).items.iter().find(|i| i.guid == 40).unwrap().body_loc, grim_arm);
                loot.inventory(0).items.retain(|i| i.guid != 20);

                // Weapon swap (W / 0x60) moves both hands to swap slots and back cleanly.
                loot.weapon_swap_items(0).unwrap();
                let swap_w = if weapon_arm == body::RIGHT_ARM { body::SWAP_RIGHT } else { body::SWAP_LEFT };
                let swap_g = if grim_arm == body::LEFT_ARM { body::SWAP_LEFT } else { body::SWAP_RIGHT };
                assert_eq!(loot.inventory(0).items.iter().find(|i| i.guid == 30).unwrap().body_loc, swap_w);
                assert_eq!(loot.inventory(0).items.iter().find(|i| i.guid == 40).unwrap().body_loc, swap_g);
                loot.weapon_swap_items(0).unwrap();
                assert_eq!(loot.inventory(0).items.iter().find(|i| i.guid == 30).unwrap().body_loc, weapon_arm);
                assert_eq!(loot.inventory(0).items.iter().find(|i| i.guid == 40).unwrap().body_loc, grim_arm);
            }
        }
    }

    // Reject bow (6) and crossbow (7) + grimoire on Warlock.
    for ranged_class in [6, 7] {
        let ranged = make_item(&tables, 1, ranged_class, mode::EQUIPMENT, body::RIGHT_ARM);
        let grim = make_item(&tables, 2, 10, mode::CURSOR, 0);
        assert_eq!(find_best_body_loc(&tables, &grim, std::slice::from_ref(&ranged), &warlock), 0);
        assert_eq!(equip_action(&tables, body::LEFT_ARM, &grim, std::slice::from_ref(&ranged), &warlock), 2);
    }

    // Reject 2H melee + regular shield (9) and 2H melee + second weapon (8) on Warlock.
    let polearm = make_item(&tables, 1, 1, mode::EQUIPMENT, body::RIGHT_ARM);
    let shield = make_item(&tables, 2, 9, mode::CURSOR, 0);
    let sword1h = make_item(&tables, 3, 8, mode::CURSOR, 0);
    assert_eq!(find_best_body_loc(&tables, &shield, std::slice::from_ref(&polearm), &warlock), 0);
    assert_eq!(equip_action(&tables, body::LEFT_ARM, &shield, std::slice::from_ref(&polearm), &warlock), 2);
    assert_eq!(find_best_body_loc(&tables, &sword1h, std::slice::from_ref(&polearm), &warlock), 0);
    assert_eq!(equip_action(&tables, body::LEFT_ARM, &sword1h, std::slice::from_ref(&polearm), &warlock), 2);

    // Reject cursor-swap of a bow onto RIGHT_ARM when grimoire is in LEFT_ARM (action 7, not 5).
    let grim_eq = make_item(&tables, 4, 10, mode::EQUIPMENT, body::LEFT_ARM);
    let bow_cur = make_item(&tables, 5, 6, mode::CURSOR, 0);
    assert_eq!(equip_action(&tables, body::RIGHT_ARM, &bow_cur, &[polearm.clone(), grim_eq.clone()], &warlock), 7);

    // Reject non-Warlock equipping grimoire or pairing 2H polearm + grimoire.
    let grim_cur = make_item(&tables, 6, 10, mode::CURSOR, 0);
    assert_eq!(equip_action(&tables, body::LEFT_ARM, &grim_cur, std::slice::from_ref(&polearm), &sorc), 0);
    assert_eq!(equip_action(&tables, body::LEFT_ARM, &grim_cur, std::slice::from_ref(&polearm), &barb), 0);
    assert_eq!(equip_action_skip_requirements(&tables, body::LEFT_ARM, &grim_cur, std::slice::from_ref(&polearm), CLASS_SORCERESS), 2);
    assert_eq!(equip_action_skip_requirements(&tables, body::LEFT_ARM, &grim_cur, std::slice::from_ref(&polearm), CLASS_BARBARIAN), 2);
}

#[test]
fn warlock_2h_melee_and_grimoire_preserve_2h_damage_s3_component_and_combined_stats() {
    let tables = synthetic_grimoire_tables();
    let warlock = wearer(CLASS_WARLOCK);

    // 2H damage preserved for Warlock (even on a 1or2handed 2H sword: handedness == 2).
    let two_hand_sword = WeaponProfile { two_handed: true, one_or_two_handed: true, ..WeaponProfile::default() };
    let two_hand_polearm = WeaponProfile { two_handed: true, one_or_two_handed: false, ..WeaponProfile::default() };
    let offhand = WeaponProfile::default();
    assert_eq!(weapon_handedness(CLASS_WARLOCK, Some(&two_hand_sword), None), 2);
    assert_eq!(weapon_handedness(CLASS_WARLOCK, Some(&two_hand_sword), Some(&offhand)), 2);
    assert_eq!(weapon_handedness(CLASS_WARLOCK, Some(&two_hand_polearm), Some(&offhand)), 2);

    let mut weap = make_item(&tables, 10, 1, mode::EQUIPMENT, body::RIGHT_ARM);
    let mut weap_mod = ModList { flags: 0x40, ..Default::default() };
    weap_mod.set(0, 0, 15); // +15 Strength
    weap_mod.set(127, 0, 1); // +1 All Skills
    weap.mods.push(weap_mod);

    let mut grim = make_item(&tables, 20, 11, mode::EQUIPMENT, body::LEFT_ARM);
    let mut grim_mod = ModList { flags: 0x40, ..Default::default() };
    grim_mod.set(0, 0, 10); // +10 Strength
    grim_mod.set(83, CLASS_WARLOCK as u32, 3); // +3 Warlock Skills
    grim_mod.set(105, 0, 35); // +35% FCR
    grim.mods.push(grim_mod);

    let mut inv = super::pickup::Inventory::default();
    inv.items.push(weap.clone());
    update_primary_weapon(&tables, &mut inv, &weap);
    inv.items.push(grim.clone());
    update_primary_weapon(&tables, &mut inv, &grim);
    assert_eq!(inv.primary_weapon, Some(weap.guid));

    // Grimoire always reports component 10 (S3), never COMPONENT_DUAL_WIELD (6).
    let comp = item_component(&tables, &inv.items, inv.primary_weapon, can_dual_wield(CLASS_WARLOCK), &grim);
    assert_eq!(comp, Some(10));
    assert_ne!(comp, Some(COMPONENT_DUAL_WIELD));

    // Active stats aggregate BOTH the 2H weapon and the Grimoire.
    let stats = player_item_stats(&tables, &inv.items, inv.primary_weapon, &warlock);
    assert_eq!(stats.get(&(0 << 16)).copied(), Some(25));
    assert_eq!(stats.get(&(127 << 16)).copied(), Some(1));
    assert_eq!(stats.get(&((83 << 16) | CLASS_WARLOCK as u32)).copied(), Some(3));
    assert_eq!(stats.get(&(105 << 16)).copied(), Some(35));

    // Moving to swap slots detaches both items' stats.
    inv.items[0].body_loc = body::SWAP_RIGHT;
    inv.items[1].body_loc = body::SWAP_LEFT;
    let swapped = player_item_stats(&tables, &inv.items, inv.primary_weapon, &warlock);
    assert!(swapped.is_empty());
}

#[test]
fn warlock_2h_melee_and_grimoire_corpse_pickup_and_save_restore() {
    let tables = synthetic_grimoire_tables();
    let polearm = make_item(&tables, 1, 1, mode::EQUIPMENT, body::RIGHT_ARM);
    let grim = make_item(&tables, 2, 10, mode::EQUIPMENT, body::LEFT_ARM);
    let qgrm = make_item(&tables, 3, 11, mode::EQUIPMENT, body::LEFT_ARM);
    let bow = make_item(&tables, 4, 6, mode::EQUIPMENT, body::RIGHT_ARM);
    let shield = make_item(&tables, 5, 9, mode::EQUIPMENT, body::LEFT_ARM);

    // Corpse pickup allows 2H melee + grim/qgrm in both arm orderings, and rejects bow+grim and 2H+shield.
    assert_eq!(resolve_equip_conflict(&tables, CLASS_WARLOCK, &grim, None, Some(&polearm), body::LEFT_ARM), (true, body::LEFT_ARM));
    assert_eq!(resolve_equip_conflict(&tables, CLASS_WARLOCK, &qgrm, None, Some(&polearm), body::LEFT_ARM), (true, body::LEFT_ARM));
    assert_eq!(resolve_equip_conflict(&tables, CLASS_WARLOCK, &polearm, None, Some(&grim), body::RIGHT_ARM), (true, body::RIGHT_ARM));
    assert_eq!(resolve_equip_conflict(&tables, CLASS_WARLOCK, &grim, Some(&polearm), None, body::RIGHT_ARM), (true, body::LEFT_ARM));
    assert_eq!(resolve_equip_conflict(&tables, CLASS_WARLOCK, &grim, None, Some(&bow), body::LEFT_ARM), (false, body::LEFT_ARM));
    assert_eq!(resolve_equip_conflict(&tables, CLASS_WARLOCK, &shield, None, Some(&polearm), body::LEFT_ARM), (false, body::LEFT_ARM));

    // Save/restore (equip_action_skip_requirements) accepts both items in either load order and on swap slots.
    for (first_loc, second_loc) in [
        (body::RIGHT_ARM, body::LEFT_ARM),
        (body::LEFT_ARM, body::RIGHT_ARM),
        (body::SWAP_RIGHT, body::SWAP_LEFT),
        (body::SWAP_LEFT, body::SWAP_RIGHT),
    ] {
        for grim_class in [10, 11] {
            let first_weap = make_item(&tables, 10, 1, mode::EQUIPMENT, first_loc);
            let second_grim = make_item(&tables, 20, grim_class, mode::EQUIPMENT, second_loc);
            assert_eq!(equip_action_skip_requirements(&tables, first_loc, &first_weap, &[], CLASS_WARLOCK), 1);
            assert_eq!(equip_action_skip_requirements(&tables, second_loc, &second_grim, std::slice::from_ref(&first_weap), CLASS_WARLOCK), 1);
            assert_eq!(equip_action_skip_requirements(&tables, first_loc, &first_weap, std::slice::from_ref(&second_grim), CLASS_WARLOCK), 1);
        }
    }
}
