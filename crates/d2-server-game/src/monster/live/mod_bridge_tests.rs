//! The live bridge on a real area and item store: moves, belt, stash and two-peer isolation.

use std::sync::Arc;

use d2_mod::{BridgeError, ItemLocation, MoveItemOutcome, MoveItemRequest, SessionPolicy};
use d2_save::stash::Stash;

use super::*;
use crate::egress::frame::{Client, Game};
use crate::item::{
    generate::mode,
    ground::LootData,
    inventory_grid::{
        ExtraPage,
        extra_page_tests::{BIG, CHARM, PLAIN, extra_config, extra_grids},
    },
    item_save_replenish_tests::make_item,
    tables::{ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTables, ItemTypeRow},
};
use crate::monster::live::PlayerSpec;

const ALICE: u32 = 7;
const BOB: u32 = 8;
const CHARM_TYPE: i16 = 13;

fn tables(pages: Vec<ExtraPage>) -> ItemTables {
    let item = |code: &[u8; 4], w: u8, h: u8, kind: i16| {
        let mut row = vec![0; ITEMS_STRIDE];
        row[0x80..0x84].copy_from_slice(code);
        row[0x10f..=0x110].copy_from_slice(&[w, h]);
        row[0x11e..0x120].copy_from_slice(&kind.to_le_bytes());
        ItemRow(row)
    };
    let rows = vec![item(PLAIN, 1, 1, 0), item(BIG, 2, 2, 0), item(CHARM, 1, 1, CHARM_TYPE)];
    let mut types = vec![ItemTypeRow(vec![0; ITEMTYPES_STRIDE]); usize::try_from(CHARM_TYPE).unwrap() + 1];
    types[0].0[0x19] = 1;
    types[usize::try_from(CHARM_TYPE).unwrap()].0[..4].copy_from_slice(b"char");
    let mut tables = ItemTables::synthetic(rows, types, vec![]);
    tables.inventory_grids = extra_grids(pages);
    tables.belt_boxes = vec![0, 0, 4];
    tables
}

fn put(loot: &mut Loot, client: usize, guid: u32, code: &[u8; 4], page: u8, pos: (i32, i32)) {
    let mut item = make_item(&loot.data.tables, guid, code, mode::CONTAINER, page, 0);
    item.pos = pos;
    loot.inventory(client).items.push(item);
}

/// A loot store and area for `guids`, one client each; every owner is a class-7 edition-3 character.
fn world(pages: Vec<ExtraPage>, guids: &[u32]) -> (Area, Game) {
    let mut loot = Loot::new(Arc::new(LootData::new(tables(pages))), 42);
    let mut game = Game::default();
    let vitals = crate::egress::vitals::PlayerVitals { hitpoints: 4 << 8, max_life: 4 << 8, position: (100, 100), ..Default::default() };
    let mut specs = Vec::new();
    for (client, &guid) in guids.iter().enumerate() {
        loot.set_native_inventory_owner(client, 7, 3).unwrap();
        game.clients.push(Client { guid, room: Some(1), unit: Some(vitals.clone()), ..Default::default() });
        specs.push(PlayerSpec {
            client, strength: 20, dexterity: 20, armor_class: 0, tohit: 0, tohit_factor: 5, seed: (1, 2), vitality: 20, energy: 15, stats: &[],
        });
    }
    let mut area = Area::new(crate::monster::live_tests::fixture_rules(), &game, &specs, &[]);
    area.st.loot = Some(loot);
    (area, game)
}

fn host() -> BridgeHost {
    BridgeHost { policy: SessionPolicy::SinglePlayer, ..BridgeHost::default() }
}

fn request(player: u32, item: u32, to: ItemLocation, x: u8, y: u8) -> MoveItemRequest {
    MoveItemRequest { player_unit_id: player, item_unit_id: item, to, x, y }
}

fn held(area: &Area, client: usize, guid: u32) -> (u8, u8, (i32, i32)) {
    let inv = area.st.loot.as_ref().unwrap().inventories.iter().find(|inv| inv.client == client).unwrap();
    let item = inv.items.iter().find(|i| i.guid == guid).unwrap();
    (item.mode, item.page, item.pos)
}

#[test]
fn backpack_and_extra_pages_exchange_items_after_full_validation() {
    let (mut area, _) = world(extra_config(), &[ALICE]);
    let loot = area.st.loot.as_mut().unwrap();
    put(loot, 0, 10, PLAIN, 0, (0, 0));
    put(loot, 0, 11, PLAIN, 5, (2, 1));
    put(loot, 0, 12, CHARM, 0, (3, 0));
    put(loot, 0, 13, BIG, 0, (5, 0));
    let (outcomes, _) = area.with_live_world_bridge(host(), |b| {
        let moves = [
            // An occupied cell, then a footprint leaving the 8x4 page, a page that does not exist, and the stash id.
            b.move_item(request(ALICE, 10, ItemLocation::ExtraPage { page: 5 }, 2, 1)),
            b.move_item(request(ALICE, 13, ItemLocation::ExtraPage { page: 5 }, 7, 0)),
            b.move_item(request(ALICE, 10, ItemLocation::ExtraPage { page: 3 }, 0, 0)),
            b.move_item(request(ALICE, 10, ItemLocation::ExtraPage { page: 4 }, 0, 0)),
            // A plain item into page 6's charm rect, then outside it; a charm inside it.
            b.move_item(request(ALICE, 10, ItemLocation::ExtraPage { page: 6 }, 0, 0)),
            b.move_item(request(ALICE, 12, ItemLocation::ExtraPage { page: 6 }, 0, 0)),
            b.move_item(request(ALICE, 10, ItemLocation::ExtraPage { page: 5 }, 3, 1)),
            b.move_item(request(ALICE, 10, ItemLocation::ExtraPage { page: 6 }, 10, 0)),
            b.move_item(request(ALICE, 10, ItemLocation::Inventory, 9, 3)),
        ];
        let listed = b.player_items(ALICE).unwrap();
        (moves, listed)
    });
    let (moves, listed) = outcomes;
    assert!(matches!(moves[0], Err(BridgeError::Denied(_))), "{:?}", moves[0]);
    assert!(matches!(moves[1], Err(BridgeError::InvalidRequest(_))), "{:?}", moves[1]);
    assert!(matches!(moves[2], Err(BridgeError::InvalidRequest(_))), "{:?}", moves[2]);
    assert!(matches!(moves[3], Err(BridgeError::InvalidRequest(_))), "{:?}", moves[3]);
    assert!(matches!(moves[4], Err(BridgeError::Denied(_))), "{:?}", moves[4]);
    assert_eq!(moves[5], Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::ExtraPage { page: 6 } }));
    assert_eq!(moves[6], Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::ExtraPage { page: 5 } }));
    assert_eq!(moves[7], Ok(MoveItemOutcome::Moved { from: ItemLocation::ExtraPage { page: 5 }, to: ItemLocation::ExtraPage { page: 6 } }));
    assert_eq!(moves[8], Ok(MoveItemOutcome::Moved { from: ItemLocation::ExtraPage { page: 6 }, to: ItemLocation::Inventory }));
    let charm = listed.iter().find(|i| i.unit_id == 12).unwrap();
    assert_eq!((charm.location, charm.x, charm.y), (ItemLocation::ExtraPage { page: 6 }, 0, 0));
    assert_eq!(listed.iter().find(|i| i.unit_id == 10).unwrap().location, ItemLocation::Inventory);
    assert_eq!(held(&area, 0, 12), (mode::CONTAINER, 6, (0, 0)));
    assert_eq!(held(&area, 0, 10), (mode::CONTAINER, 0, (9, 3)));
    assert_eq!(held(&area, 0, 11), (mode::CONTAINER, 5, (2, 1)));
    assert_eq!(held(&area, 0, 13), (mode::CONTAINER, 0, (5, 0)), "refused moves leave items where they were");
}

#[test]
fn a_game_without_extra_pages_refuses_them() {
    let (mut area, _) = world(Vec::new(), &[ALICE]);
    put(area.st.loot.as_mut().unwrap(), 0, 10, PLAIN, 0, (0, 0));
    let (result, _) = area.with_live_world_bridge(host(), |b| b.move_item(request(ALICE, 10, ItemLocation::ExtraPage { page: 5 }, 0, 0)));
    assert!(matches!(result, Err(BridgeError::InvalidRequest(_))), "{result:?}");
    assert_eq!(held(&area, 0, 10), (mode::CONTAINER, 0, (0, 0)));
}

#[test]
fn belt_refill_moves_fill_the_equipped_belt_only() {
    let (mut area, _) = world(Vec::new(), &[ALICE]);
    let loot = area.st.loot.as_mut().unwrap();
    put(loot, 0, 10, PLAIN, 0, (0, 0));
    put(loot, 0, 11, PLAIN, 0, (1, 0));
    put(loot, 0, 13, BIG, 0, (5, 0));
    put(loot, 0, 14, CHARM, 0, (7, 0));
    let ((moves, belt, items), _) = area.with_live_world_bridge(host(), |b| {
        let moves = [
            b.move_item(request(ALICE, 10, ItemLocation::Belt { slot: 1 }, 0, 0)),
            b.move_item(request(ALICE, 11, ItemLocation::Belt { slot: 1 }, 0, 0)),
            b.move_item(request(ALICE, 11, ItemLocation::Belt { slot: 4 }, 0, 0)),
            b.move_item(request(ALICE, 13, ItemLocation::Belt { slot: 2 }, 0, 0)),
            b.move_item(request(ALICE, 14, ItemLocation::Belt { slot: 2 }, 0, 0)),
            b.move_item(request(ALICE, 99, ItemLocation::Belt { slot: 2 }, 0, 0)),
        ];
        (moves, b.belt_slots(ALICE).unwrap(), b.player_items(ALICE).unwrap())
    });
    assert_eq!(moves[0], Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::Belt { slot: 1 } }));
    assert!(matches!(moves[1], Err(BridgeError::Denied(_))), "{:?}", moves[1]);
    assert!(matches!(moves[2], Err(BridgeError::InvalidRequest(_))), "{:?}", moves[2]);
    assert!(matches!(moves[3], Err(BridgeError::Denied(_))), "a 2x2 item does not fit a belt cell");
    assert!(matches!(moves[4], Err(BridgeError::Denied(_))), "the charm item type is not beltable");
    assert_eq!(moves[5], Err(BridgeError::UnknownUnit(99)));
    assert_eq!(belt.len(), 4);
    assert_eq!((belt[1].item_unit_id, belt[1].code.as_deref()), (Some(10), Some("qpt")));
    assert!(belt[0].item_unit_id.is_none());
    assert_eq!(items.iter().find(|i| i.unit_id == 10).unwrap().location, ItemLocation::Belt { slot: 1 });
    assert_eq!(held(&area, 0, 10).0, mode::BELT);
    assert_eq!(held(&area, 0, 10).2, (1, 0));
    assert_eq!(held(&area, 0, 11), (mode::CONTAINER, 0, (1, 0)));
}

#[test]
fn the_personal_stash_needs_an_open_stash() {
    let (mut area, _) = world(Vec::new(), &[ALICE]);
    put(area.st.loot.as_mut().unwrap(), 0, 10, PLAIN, 0, (0, 0));
    let (closed, _) = area.with_live_world_bridge(host(), |b| b.move_item(request(ALICE, 10, ItemLocation::Stash, 1, 1)));
    assert!(matches!(closed, Err(BridgeError::Denied(_))), "{closed:?}");
    let mut open = host();
    open.stash_access.insert(ALICE);
    let ((to, back), _) = area.with_live_world_bridge(open, |b| {
        (b.move_item(request(ALICE, 10, ItemLocation::Stash, 1, 1)), b.move_item(request(ALICE, 10, ItemLocation::Inventory, 4, 2)))
    });
    assert_eq!(to, Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::Stash }));
    assert_eq!(back, Ok(MoveItemOutcome::Moved { from: ItemLocation::Stash, to: ItemLocation::Inventory }));
    assert_eq!(held(&area, 0, 10), (mode::CONTAINER, 0, (4, 2)));
}

fn stash_host(access: bool, filters: Vec<(&str, &str)>) -> BridgeHost {
    let mut host = BridgeHost { policy: SessionPolicy::SinglePlayer, ..BridgeHost::default() };
    host.stash_players.insert(ALICE);
    if access {
        host.stash_access.insert(ALICE);
    }
    let filters = filters.into_iter().map(|(allow, deny)| ItemFilter::parse(allow, deny).unwrap()).collect();
    host.shared = Some(SharedStashView { owner: ALICE, stash: Stash::empty(), filters });
    host
}

#[test]
fn shared_stash_deposits_validate_now_and_queue_for_the_account() {
    let (mut area, _) = world(Vec::new(), &[ALICE]);
    let loot = area.st.loot.as_mut().unwrap();
    put(loot, 0, 10, PLAIN, 0, (0, 0));
    put(loot, 0, 12, CHARM, 0, (3, 0));
    put(loot, 0, 13, BIG, 0, (5, 0));
    let filters = vec![("", ""), ("", ""), ("", "char")];
    let ((results, info), effects) = area.with_live_world_bridge(stash_host(true, filters), |b| {
        let results = [
            b.move_item(request(ALICE, 12, ItemLocation::SharedStash { page: 2 }, 0, 0)),
            b.move_item(request(ALICE, 13, ItemLocation::SharedStash { page: 5 }, 0, 0)),
            b.move_item(request(ALICE, 13, ItemLocation::SharedStash { page: 1 }, 9, 9)),
            b.move_item(request(ALICE, 10, ItemLocation::SharedStash { page: 2 }, 3, 3)),
            b.move_item(request(ALICE, 13, ItemLocation::SharedStash { page: 0 }, 0, 0)),
            b.move_item(request(ALICE, shared_stash::shared_unit_id(0, 9, 9), ItemLocation::Inventory, 0, 1)),
        ];
        (results, b.stash_page_info(ALICE).unwrap())
    });
    assert!(matches!(results[0], Err(BridgeError::Denied(_))), "the deny filter refuses the charm: {:?}", results[0]);
    assert!(matches!(results[1], Err(BridgeError::InvalidRequest(_))), "{:?}", results[1]);
    assert!(matches!(results[2], Err(BridgeError::InvalidRequest(_))), "{:?}", results[2]);
    assert_eq!(results[3], Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::SharedStash { page: 2 } }));
    assert!(matches!(results[4], Err(BridgeError::Denied(_))), "one transfer per dispatch: {:?}", results[4]);
    assert!(matches!(results[5], Err(BridgeError::Denied(_) | BridgeError::UnknownUnit(_))), "{:?}", results[5]);
    assert_eq!(info.page_count, 5);
    assert_eq!(effects.stash_moves.len(), 1);
    assert_eq!(held(&area, 0, 10), (mode::CONTAINER, 0, (0, 0)), "the item moves when the world applies the transfer");
}

#[test]
fn shared_stash_needs_a_bound_stash_and_allows_closed_chest_backpack_deposits() {
    let (mut area, _) = world(Vec::new(), &[ALICE, BOB]);
    let loot = area.st.loot.as_mut().unwrap();
    put(loot, 0, 10, PLAIN, 0, (0, 0));
    put(loot, 0, 11, PLAIN, 4, (0, 0));
    put(loot, 1, 20, PLAIN, 0, (0, 0));
    let (results, effects) = area.with_live_world_bridge(stash_host(false, Vec::new()), |b| {
        [
            b.move_item(request(ALICE, 11, ItemLocation::SharedStash { page: 0 }, 0, 0)),
            b.move_item(request(ALICE, shared_stash::shared_unit_id(0, 0, 0), ItemLocation::Inventory, 1, 0)),
            b.move_item(request(ALICE, 10, ItemLocation::SharedStash { page: 0 }, 0, 0)),
            b.move_item(request(BOB, 20, ItemLocation::SharedStash { page: 0 }, 0, 0)),
            b.stash_page_info(BOB).map(|_| MoveItemOutcome::Moved { from: ItemLocation::Cursor, to: ItemLocation::Cursor }),
        ]
    });
    assert!(matches!(results[0], Err(BridgeError::Denied(_))), "personal stash needs an open chest: {:?}", results[0]);
    assert!(matches!(results[1], Err(BridgeError::Denied(_))), "withdrawals need an open chest: {:?}", results[1]);
    assert_eq!(results[2], Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::SharedStash { page: 0 } }));
    assert!(matches!(results[3], Err(BridgeError::Denied(_))), "Bob has no stash bound: {:?}", results[3]);
    assert!(matches!(results[4], Err(BridgeError::Denied(_))));
    assert_eq!(effects.stash_moves.len(), 1);
}

#[test]
fn two_peers_move_only_their_own_items_and_pages() {
    let (mut area, _) = world(extra_config(), &[ALICE, BOB]);
    let loot = area.st.loot.as_mut().unwrap();
    put(loot, 0, 10, PLAIN, 0, (0, 0));
    put(loot, 1, 20, PLAIN, 0, (0, 0));
    put(loot, 1, 21, PLAIN, 5, (4, 2));
    let (results, _) = area.with_live_world_bridge(host(), |b| {
        let results = [
            b.move_item(request(ALICE, 10, ItemLocation::ExtraPage { page: 5 }, 4, 2)),
            b.move_item(request(ALICE, 20, ItemLocation::ExtraPage { page: 5 }, 0, 0)),
            b.move_item(request(ALICE, 21, ItemLocation::Inventory, 6, 3)),
            b.move_item(request(BOB, 10, ItemLocation::Inventory, 6, 3)),
            b.move_item(request(BOB, 20, ItemLocation::Belt { slot: 0 }, 0, 0)),
        ];
        let bob = b.player_items(BOB).unwrap();
        let alice = b.player_items(ALICE).unwrap();
        (results, (alice, bob))
    });
    let (alice, bob) = results.1;
    let results = results.0;
    assert_eq!(results[0], Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::ExtraPage { page: 5 } }));
    assert_eq!(results[1], Err(BridgeError::UnknownUnit(20)));
    assert_eq!(results[2], Err(BridgeError::UnknownUnit(21)));
    assert_eq!(results[3], Err(BridgeError::UnknownUnit(10)));
    assert!(results[4].is_ok());
    assert_eq!(alice.iter().map(|i| i.unit_id).collect::<Vec<_>>(), [10]);
    let mut bob_ids: Vec<u32> = bob.iter().map(|i| i.unit_id).collect();
    bob_ids.sort_unstable();
    assert_eq!(bob_ids, [20, 21]);
    assert_eq!(held(&area, 0, 10), (mode::CONTAINER, 5, (4, 2)), "Alice's move lands on Alice's own page 5");
    assert_eq!(held(&area, 1, 21), (mode::CONTAINER, 5, (4, 2)), "Bob's extra page is untouched");
    assert_eq!(held(&area, 1, 20), (mode::BELT, 0xFF, (0, 0)));
}

#[test]
fn a_trade_in_progress_locks_the_inventory() {
    let (mut area, _) = world(Vec::new(), &[ALICE]);
    put(area.st.loot.as_mut().unwrap(), 0, 10, PLAIN, 0, (0, 0));
    area.st.loot.as_mut().unwrap().inventory(0).trade.gate.settling = true;
    let (result, _) = area.with_live_world_bridge(host(), |b| b.move_item(request(ALICE, 10, ItemLocation::Inventory, 3, 3)));
    assert!(matches!(result, Err(BridgeError::Denied(_))), "{result:?}");
    assert_eq!(held(&area, 0, 10), (mode::CONTAINER, 0, (0, 0)));
}

#[test]
fn unsupported_places_stay_unsupported_and_the_area_gets_its_state_back() {
    let (mut area, _) = world(Vec::new(), &[ALICE]);
    put(area.st.loot.as_mut().unwrap(), 0, 10, PLAIN, 0, (0, 0));
    let (results, _) = area.with_live_world_bridge(host(), |b| {
        [ItemLocation::Cube, ItemLocation::Cursor, ItemLocation::Equipped { slot: 3 }].map(|to| b.move_item(request(ALICE, 10, to, 0, 0)))
    });
    assert!(results.iter().all(|r| *r == Err(BridgeError::Unsupported)), "{results:?}");
    assert!(area.st.loot.is_some(), "the item store returns to the area");
}

mod vendor {
    use super::*;
    use crate::item::ground::LootData;
    use crate::monster::live::SpawnSpec;
    use crate::npc::{NpcTables, store::{GameNpc, PAGE_TRADE1}};

    const CHARSI: i32 = 0x9a;
    const CHARSI_UNIT: u32 = 900;

    /// Installed data, an area with Alice and a Charsi unit, and a stocked Charsi that Alice has open.
    fn fixture(policy: RerollPolicy, gold: i32) -> Option<(Area, VendorServices)> {
        let dir = std::env::var("D2_SERVER_TEST_DATA").ok()?;
        let mut archives = crate::data_source::DataSource::open_legacy(std::path::Path::new(&dir), true).unwrap();
        let data = Arc::new(LootData::load(&mut archives).unwrap());
        let strings = archives.load_strings().unwrap();
        let npc_tables = NpcTables::load(&mut archives, &data.tables, &strings).unwrap();
        let mut loot = Loot::new(Arc::clone(&data), 77);
        let inv = loot.inventory(0);
        inv.class_id = Some(0);
        inv.gold = gold;
        inv.interact = Some((UNIT_MONSTER as u8, CHARSI_UNIT));
        let mut game = Game::default();
        let vitals = crate::egress::vitals::PlayerVitals { hitpoints: 4 << 8, max_life: 4 << 8, position: (100, 100), ..Default::default() };
        game.clients.push(Client { guid: ALICE, room: Some(1), unit: Some(vitals), ..Default::default() });
        let player = PlayerSpec {
            client: 0, strength: 20, dexterity: 20, armor_class: 0, tohit: 0, tohit_factor: 5, seed: (1, 2), vitality: 20, energy: 15, stats: &[],
        };
        let spawn = SpawnSpec { guid: CHARSI_UNIT, x: 110, y: 110, seed: (3, 4), room: 0, class: None, creation_level: None };
        let mut area = Area::new(crate::monster::live_tests::fixture_rules(), &game, &[player], &[spawn]);
        area.st.units.iter_mut().find(|u| u.guid == CHARSI_UNIT).unwrap().class_id = CHARSI;
        let mut services = VendorServices {
            control: NpcControl::new(),
            seed: Seed::from_words(0xabcd, 0x1234),
            tables: Arc::new(npc_tables),
            difficulty: 0,
            host_tick: 5_000,
            policy,
            unpaid_sales: BTreeSet::new(),
        };
        let mut world = StockWorld { seed: &mut services.seed, loot: &mut loot, tables: &services.tables, difficulty: 0, expansion: true, closed_non_ladder: false };
        let npc: &mut GameNpc = services.control.npc(CHARSI).unwrap();
        stock::fill_shared_stock(&mut world, npc, 12, 8);
        assert!(!npc.generated.is_empty(), "the installed Charsi store rolls stock");
        npc.store_filled = true;
        npc.interaction(ALICE).1 = false;
        let mut sold = make_item(&data.tables, 5_000, b"hp1 ", mode::CONTAINER, PAGE_TRADE1, 0);
        sold.pos = (9, 3);
        npc.items.push(sold);
        area.st.loot = Some(loot);
        Some((area, services))
    }

    fn host(services: VendorServices) -> BridgeHost {
        BridgeHost { policy: SessionPolicy::SinglePlayer, vendor: Some(services), ..BridgeHost::default() }
    }

    fn stock_in(services: &VendorServices) -> Vec<(u32, u32)> {
        let mut control = services.control.clone();
        control.npc(CHARSI).unwrap().items.iter().map(|i| (i.guid, i.code)).collect()
    }

    fn stock_of(effects: &BridgeEffects) -> Vec<(u32, u32)> {
        stock_in(effects.vendor.as_ref().unwrap())
    }

    #[test]
    fn a_reroll_regenerates_the_active_vendors_stock_from_the_next_seed() {
        let run = || {
            let Some((mut area, services)) = fixture(RerollPolicy::default(), 500) else { return None };
            let before: Vec<u32> = services.control.clone().npc(CHARSI).unwrap().generated.clone();
            let (outcomes, effects) = area.with_live_world_bridge(host(services), |b| {
                (b.vendor_reroll(ALICE, CHARSI_UNIT), b.vendor_reroll(ALICE, CHARSI_UNIT))
            });
            assert!(area.st.loot.is_some() && area.st.units.iter().any(|u| u.guid == CHARSI_UNIT));
            let stock = stock_of(&effects);
            Some((before, outcomes, stock, effects))
        };
        let (Some((before, (first, second), stock, effects)), Some((_, again, repeated, _))) = (run(), run()) else { return };
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!((first.generation, second.generation), (1, 2));
        assert!(first.item_count > 1 && second.item_count > 1);
        assert_eq!(usize::from(second.item_count), stock.len());
        assert!(stock.iter().any(|&(guid, _)| guid == 5_000), "the sold-back item stays");
        assert!(stock.iter().all(|&(guid, _)| !before.contains(&guid)), "the first generation is gone");
        assert_eq!((again.0.unwrap(), again.1.unwrap()), (first, second));
        assert_eq!(stock, repeated, "the same seed reproduces the same stock");
        let mut control = effects.vendor.unwrap().control;
        assert_eq!(control.npc(CHARSI).unwrap().reroll_generation, 2);
    }

    #[test]
    fn a_reroll_records_the_dropped_and_regenerated_stock_for_the_open_store() {
        let Some((mut area, services)) = fixture(RerollPolicy::default(), 500) else { return };
        let first_stock = {
            let mut control = services.control.clone();
            let npc = control.npc(CHARSI).unwrap();
            npc.items.iter().map(|item| item.guid).filter(|guid| npc.generated.contains(guid)).collect::<Vec<_>>()
        };
        let (outcomes, effects) = area.with_live_world_bridge(host(services), |b| (b.vendor_reroll(ALICE, CHARSI_UNIT), b.vendor_reroll(ALICE, CHARSI_UNIT)));
        assert!(outcomes.0.is_ok() && outcomes.1.is_ok());
        let [first, second] = effects.vendor_refreshes.as_slice() else { panic!("one refresh per reroll") };
        for refresh in [first, second] {
            assert_eq!((refresh.player, refresh.npc_unit_id, refresh.class), (ALICE, CHARSI_UNIT, CHARSI));
            assert!(!refresh.added.is_empty() && !refresh.removed.is_empty());
        }
        let guids = |refresh: &VendorRefresh| refresh.removed.iter().map(|item| item.guid).collect::<Vec<_>>();
        assert_eq!(guids(first), first_stock, "the first reroll drops exactly the generated stock");
        assert_eq!(guids(second), first.added, "the second reroll drops what the first listed");
        assert!(!guids(first).contains(&5_000) && !first.added.contains(&5_000) && !second.added.contains(&5_000), "a sold-back item is never removed or relisted");
        let mut control = effects.vendor.unwrap().control;
        let npc = control.npc(CHARSI).unwrap();
        assert!(second.added.iter().all(|guid| npc.generated.contains(guid)));
        let shelved = npc.items.iter().map(|item| item.guid).filter(|guid| npc.generated.contains(guid)).collect::<Vec<_>>();
        assert_eq!(second.added, shelved);
    }

    #[test]
    fn a_refused_reroll_records_no_refresh() {
        let Some((mut area, services)) = fixture(RerollPolicy { gold_cost: 300 }, 250) else { return };
        let (poor, effects) = area.with_live_world_bridge(host(services), |b| b.vendor_reroll(ALICE, CHARSI_UNIT));
        assert!(poor.is_err());
        assert!(effects.vendor_refreshes.is_empty());
        let Some((mut area, services)) = fixture(RerollPolicy::default(), 500) else { return };
        area.st.loot.as_mut().unwrap().inventory(0).interact = None;
        let (closed, effects) = area.with_live_world_bridge(host(services), |b| b.vendor_reroll(ALICE, CHARSI_UNIT));
        assert!(closed.is_err());
        assert!(effects.vendor_refreshes.is_empty());
    }

    #[test]
    fn a_reroll_charges_the_configured_gold_and_refuses_what_it_cannot_afford() {
        let policy = RerollPolicy { gold_cost: 300 };
        let Some((mut area, services)) = fixture(policy, 250) else { return };
        let stocked = stock_in(&services);
        let (poor, effects) = area.with_live_world_bridge(host(services), |b| b.vendor_reroll(ALICE, CHARSI_UNIT));
        assert!(matches!(poor, Err(BridgeError::Denied(_))), "{poor:?}");
        assert_eq!(stock_of(&effects), stocked, "a refused reroll keeps the stock");
        assert_eq!(area.st.loot.as_mut().unwrap().inventory(0).gold, 250);

        let Some((mut area, services)) = fixture(policy, 1_000) else { return };
        let (rich, _) = area.with_live_world_bridge(host(services), |b| b.vendor_reroll(ALICE, CHARSI_UNIT));
        assert_eq!(rich.unwrap().generation, 1);
        assert_eq!(area.st.loot.as_mut().unwrap().inventory(0).gold, 700);
    }

    fn clone_services(services: &VendorServices) -> VendorServices {
        VendorServices {
            control: services.control.clone(),
            seed: services.seed.clone(),
            tables: Arc::clone(&services.tables),
            difficulty: services.difficulty,
            host_tick: services.host_tick,
            policy: services.policy,
            unpaid_sales: services.unpaid_sales.clone(),
        }
    }

    #[test]
    fn a_reroll_needs_a_known_vendor_an_open_store_and_no_pending_sale() {
        let Some((mut area, services)) = fixture(RerollPolicy::default(), 500) else { return };
        let mut busy = clone_services(&services);
        busy.unpaid_sales.insert(ALICE);
        let (results, _) = area.with_live_world_bridge(host(services), |b| {
            [b.vendor_reroll(ALICE, 901), b.vendor_reroll(BOB, CHARSI_UNIT), b.vendor_reroll(ALICE, ALICE)]
        });
        assert_eq!(results[0], Err(BridgeError::UnknownUnit(901)));
        assert_eq!(results[1], Err(BridgeError::UnknownUnit(BOB)));
        assert_eq!(results[2], Err(BridgeError::UnknownUnit(ALICE)));
        let (pending, _) = area.with_live_world_bridge(host(busy), |b| b.vendor_reroll(ALICE, CHARSI_UNIT));
        assert!(matches!(pending, Err(BridgeError::Denied(_))), "{pending:?}");
        let Some((mut area, services)) = fixture(RerollPolicy::default(), 500) else { return };
        area.st.loot.as_mut().unwrap().inventory(0).interact = None;
        let (closed, _) = area.with_live_world_bridge(host(services), |b| b.vendor_reroll(ALICE, CHARSI_UNIT));
        assert!(matches!(closed, Err(BridgeError::Denied(_))), "{closed:?}");
        let (none, _) = area.with_live_world_bridge(BridgeHost::default(), |b| b.vendor_reroll(ALICE, CHARSI_UNIT));
        assert_eq!(none, Err(BridgeError::UnknownUnit(CHARSI_UNIT)));
    }
}
