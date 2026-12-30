// SPDX-License-Identifier: AGPL-3.0-or-later

//! Requests an NPC must refuse without taking gold, items or a mercenary.

use d2_gs::d2gs_messages::{ClientMessage, ServerMessage, c2s};

use super::{SEEDS, native_roots, tour_player};
use crate::{
    character::live_world::{LiveData, LiveWorld},
    data_source::DataRoot,
    egress::frame::STATE_IN_GAME,
    item::{generate::{PAGE_NONE, flag, mode}, hireling::HirelingInventory, item_save_replenish_tests::make_item, pickup::Inventory},
    multi_peer::{ConnectionId, Peer, PeerIdentity},
    npc::{packets::result, rolls, store::GambleInventory},
};

const KASHYA: i32 = 0x96;
const GHEED: i32 = 0x93;
/// The most a level 70 player carries.
const GOLD: i32 = 700_000;
pub(super) const PEER: Peer = Peer { identity: PeerIdentity(1), connection: ConnectionId(1) };

/// A level 70 player with gold who talks to `class` in the Rogue Encampment.
pub(super) fn talking_to(root: &DataRoot, class: i32) -> (LiveWorld, u32) {
    let data = LiveData::load(root, true, 0).unwrap();
    let (client, player) = tour_player(0);
    let mut world = LiveWorld::create_from(Some(data), root, &player, SEEDS[0]).unwrap();
    world.admit(PEER, client, &player, &[], None, &|_, _, _| Ok(())).unwrap();
    world.game.clients[0].connection_state = STATE_IN_GAME;
    world.frame(1, Default::default()).unwrap();
    let (_, (x, y), room, _) = world.area.npc_player(0).unwrap();
    let unit_id = world.spawn_quest_monster(class, room, x + 3, y).unwrap();
    world.area.st.loot.as_mut().unwrap().inventory(0).gold = GOLD;
    world.apply(PEER, &ClientMessage::Interact(c2s::Interact { unit_type: 1, unit_id }).encode());
    world.apply(PEER, &ClientMessage::NpcInit(c2s::NpcInit { unit_type: 1, unit_id }).encode());
    (world, unit_id)
}

fn gold(world: &mut LiveWorld) -> i32 {
    world.area.st.loot.as_mut().unwrap().inventory(0).gold
}

/// The results of the NPC transactions sent since the last call.
fn results(world: &mut LiveWorld) -> Vec<u8> {
    let sent = world.flush(PEER, false);
    sent.iter()
        .filter_map(|bytes| match ServerMessage::decode(bytes) {
            Ok(ServerMessage::NpcTransaction(message)) => Some(message.result),
            _ => None,
        })
        .collect()
}

#[test]
fn reviving_a_living_mercenary_costs_neither_gold_nor_the_mercenary() {
    for root in native_roots() {
        let (mut world, npc_id) = talking_to(&root, KASHYA);
        world.apply(PEER, &ClientMessage::NpcTrade(c2s::NpcTrade { action: 3, npc_id, item_id: 0 }).encode());
        let name = world.npc.control.npc(KASHYA).unwrap().hire.iter().find(|slot| slot.offered).unwrap().name;
        world.apply(PEER, &ClientMessage::Hire(c2s::Hire { npc_id, hireling_id: u32::from(name) }).encode());
        let (merc, level, dead) = world.area.npc_hireling(0).expect("hired mercenary");
        assert!(!dead);
        let loot = world.area.st.loot.as_mut().unwrap();
        let (cap, _, _) = loot.create_item_unit();
        let mut item = make_item(&loot.data.tables, cap, b"cap ", mode::EQUIPMENT, PAGE_NONE, 1);
        item.flags |= flag::IDENTIFIED;
        loot.remove_hireling_inventories(|h| h.guid == merc);
        let inventory = Inventory { items: vec![item], ..Inventory::default() };
        loot.hirelings.push(HirelingInventory { guid: merc, owner_client: 0, inventory });
        let worn = |world: &LiveWorld| {
            world.area.st.loot.as_ref().unwrap().hireling_items(merc).iter().map(|item| item.guid).collect::<Vec<_>>()
        };
        let revive = ClientMessage::ResurrectMerc(c2s::ResurrectMerc { npc_id }).encode();
        world.area.st.loot.as_mut().unwrap().inventory(0).gold = GOLD;
        let before = GOLD;
        results(&mut world);

        world.apply(PEER, &revive);
        assert_eq!(gold(&mut world), before, "gold taken for a living mercenary");
        assert_eq!(world.area.npc_hireling(0), Some((merc, level, false)));
        assert_eq!(worn(&world), [cap]);
        assert_eq!(results(&mut world), [result::BAD_NPC]);

        // A dead one is revived once. The second click of a double click is free.
        let unit = world.area.st.units.iter().find(|unit| unit.guid == merc && unit.kind == 1).unwrap().id;
        world.area.st.combat.summon.merc_dying.insert(unit);
        world.area.st.combat.summon.set_flag(unit, crate::monster::live::combat::summon::uflag::ISDEAD, true);
        world.area.st.units[unit as usize].mode = crate::monster::ai::mode::DEAD;
        // Hit points.
        world.area.st.units[unit as usize].set(6, 0);
        assert_eq!(world.area.npc_hireling(0), Some((merc, level, true)));
        world.apply(PEER, &revive);
        results(&mut world);
        world.apply(PEER, &revive);
        assert_eq!(results(&mut world), [result::BAD_NPC]);
        assert_eq!(gold(&mut world), before - rolls::revive_cost(level));
        assert_eq!(world.area.npc_hireling(0), Some((merc, level, false)));
        assert_eq!(worn(&world), [cap]);
    }
}

#[test]
fn buying_with_an_unknown_type_reaches_no_stock() {
    const OTHER: u32 = 77;
    for root in native_roots() {
        let (mut world, npc_id) = talking_to(&root, GHEED);
        let loot = world.area.st.loot.as_mut().unwrap();
        let [shared, private, own] = [0; 3].map(|_| {
            let (guid, _, _) = loot.create_item_unit();
            make_item(&loot.data.tables, guid, b"cap ", mode::CONTAINER, 0, 0)
        });
        let guids = [shared.guid, private.guid, own.guid];
        let npc = world.npc.control.npc(GHEED).unwrap();
        npc.items = vec![shared];
        npc.store_filled = true;
        npc.proxies = vec![
            GambleInventory { player: OTHER, items: vec![private], removals: Vec::new() },
            GambleInventory { player: 1, items: vec![own], removals: Vec::new() },
        ];
        results(&mut world);
        let mut buy = |item_id, transaction_type| {
            let message = c2s::NpcBuy { npc_id, item_id, transaction_type, ..Default::default() };
            world.apply(PEER, &ClientMessage::NpcBuy(message).encode());
            let carried = world.area.st.loot.as_mut().unwrap().inventory(0).items.len();
            (results(&mut world), gold(&mut world), carried)
        };
        for transaction_type in [1, 3, 4, 0xFFFF] {
            for item_id in guids {
                assert_eq!(buy(item_id, transaction_type), (vec![result::ITEM_GONE], GOLD, 0), "type {transaction_type}");
            }
        }
        // The two types the client sends still work, each on its own stock.
        assert_eq!(buy(guids[1], 0).0, [result::ITEM_GONE]);
        assert_eq!(buy(guids[1], 2).0, [result::ITEM_GONE]);
        assert_eq!(buy(guids[0], 0).0, [result::BOUGHT]);
        assert_eq!(buy(guids[2], 2).0, [result::BOUGHT]);
    }
}
