// SPDX-License-Identifier: AGPL-3.0-or-later

//! Items in the stash answer only while the player has it open, those in the cube while the cube or the stash is open.

use d2_gs::d2gs_messages::{ClientMessage, ServerMessage, c2s};

use super::{native_roots, npc_guard::{PEER, talking_to}};
use crate::{
    character::live_world::{LiveWorld, operate_world_object},
    item::{cube::PAGE_CUBE, generate::{Item, PAGE_NONE, flag, mode}, item_save_replenish_tests::make_item, save::PAGE_STASH},
    npc::packets::result,
};

const AKARA: i32 = 0x94;
const STASH: i32 = 0x10b;
const ORIFICE: i32 = 0x98;
const RING: u32 = 901;
const POTION: u32 = 902;
const UNKNOWN: u32 = 903;
const HEART: u32 = 904;
const SCROLL: u32 = 905;
const CUBE: u32 = 906;

/// A cube and a scroll of identify in the bag, and four items on `page`.
fn fill(world: &mut LiveWorld, page: u8, cursor: bool) {
    let loot = world.area.st.loot.as_mut().unwrap();
    let tables = std::sync::Arc::clone(&loot.data);
    let at = |guid, code, page, pos| {
        let mut item = make_item(&tables.tables, guid, code, mode::CONTAINER, page, 0);
        item.pos = pos;
        item
    };
    let mut unknown = at(UNKNOWN, b"cap ", page, (1, 0));
    unknown.flags &= !flag::IDENTIFIED;
    let mut scroll = at(SCROLL, b"isc ", 0, (4, 0));
    scroll.suffixes[0] = 1; // books.txt line 1 -> Scroll of Identify
    let mut items = vec![
        at(CUBE, b"box ", 0, (0, 0)), scroll,
        at(POTION, b"hp1 ", page, (0, 0)), unknown, at(HEART, b"hrt ", page, (0, 1)),
    ];
    if cursor {
        items.push(make_item(&tables.tables, RING, b"rin ", mode::CURSOR, PAGE_NONE, 0));
    }
    let inventory = loot.inventory(0);
    inventory.items = items;
    inventory.interact = None;
}

fn state(world: &mut LiveWorld) -> Vec<(u32, u8, u8, (i32, i32), bool)> {
    let describe = |i: &Item| (i.guid, i.mode, i.page, i.pos, i.flags & flag::IDENTIFIED != 0);
    let mut items: Vec<_> = world.area.st.loot.as_mut().unwrap().inventory(0).items.iter().map(describe).collect();
    items.sort_unstable();
    items
}

fn use_item(world: &LiveWorld, item_id: u32) -> Vec<u8> {
    let [x, y] = world.slots[0].as_ref().unwrap().walker.path.subtile().map(u32::from);
    ClientMessage::UseItem(c2s::UseItem { item_id, x, y }).encode()
}

/// Sends `packet`; the scroll of identify is chosen before it is pointed at an item.
fn send(world: &mut LiveWorld, packet: &[u8]) {
    if packet[0] == 0x27 {
        let choose = use_item(world, SCROLL);
        world.apply(PEER, &choose);
    }
    world.apply(PEER, packet);
}

/// Every request that reaches an item or a cell of `page`, and whether it needs an item on the cursor.
fn requests(world: &LiveWorld, page: u8) -> Vec<(bool, Vec<u8>)> {
    vec![
        (true, ClientMessage::ItemToBuffer(c2s::ItemToBuffer { item_id: RING, x: 2, y: 2, page: u32::from(page) }).encode()),
        (true, ClientMessage::SwitchInventoryItem(c2s::SwitchInventoryItem { cursor_item_id: RING, item_id: POTION, x: 0, y: 0 }).encode()),
        (false, ClientMessage::PickupBufferItem(c2s::PickupBufferItem { item_id: POTION }).encode()),
        (false, use_item(world, POTION)),
        (false, ClientMessage::IdentifyItem(c2s::IdentifyItem { item_id: UNKNOWN, tool_id: SCROLL }).encode()),
        (false, ClientMessage::Transmogrify(c2s::Transmogrify { item_id: HEART }).encode()),
    ]
}

#[test]
fn stash_and_cube_items_answer_only_while_their_page_is_open() {
    for root in native_roots() {
        let (mut world, npc_id) = talking_to(&root, AKARA);
        let room = world.slots[0].as_ref().unwrap().walker.path.room.unwrap();
        let [x, y] = world.slots[0].as_ref().unwrap().walker.path.subtile().map(i32::from);
        let act = &mut world.acts[0].as_mut().unwrap().world;
        let stash = act.create_object(world.area.map_mut(), STASH, [x, y + 3], room, 0).unwrap();
        for page in [PAGE_STASH, PAGE_CUBE] {
            for (cursor, packet) in requests(&world, page) {
                let opcode = packet[0];
                // Both closed, with and without an NPC as the partner.
                for partner in [None, Some((1, npc_id))] {
                    fill(&mut world, page, cursor);
                    world.area.st.loot.as_mut().unwrap().inventory(0).interact = partner;
                    let before = state(&mut world);
                    send(&mut world, &packet);
                    assert_eq!(state(&mut world), before, "{opcode:#x} reached closed page {page} with {partner:?}");
                }
                // The stash is open.
                fill(&mut world, page, cursor);
                let before = state(&mut world);
                world.with_frame_state(|s, a, g| operate_world_object(s, a, g, 0, stash)).unwrap().unwrap();
                assert_eq!(world.interaction_target(0), Some((2, stash)));
                send(&mut world, &packet);
                assert_ne!(state(&mut world), before, "{opcode:#x} on page {page} with the stash open");
                world.acts[0].as_mut().unwrap().world.clear_interact_info(0);
                // The cube is open, then closed again.
                fill(&mut world, page, cursor);
                world.area.st.loot.as_mut().unwrap().inventory(0).interact = Some((4, CUBE));
                send(&mut world, &packet);
                assert_eq!(state(&mut world) != before, page == PAGE_CUBE, "{opcode:#x} on page {page} with the cube open");
            }
            // The cube opens from the bag, and from the open stash.
            fill(&mut world, page, false);
            let open = use_item(&world, CUBE);
            world.apply(PEER, &open);
            assert_eq!(world.interaction_target(0), Some((4, CUBE)));
            world.apply(PEER, &ClientMessage::UiButton(c2s::UiButton { button: 0x17, ..Default::default() }).encode());
            assert_eq!(world.interaction_target(0), None);
            // Selling takes from the bag only.
            fill(&mut world, page, false);
            world.area.st.loot.as_mut().unwrap().inventory(0).interact = Some((1, npc_id));
            for (item_id, item_mode, sold) in [(POTION, mode::CONTAINER, false), (SCROLL, mode::CONTAINER, true)] {
                let before = state(&mut world);
                world.flush(PEER, false);
                let sale = c2s::NpcSell { npc_id, item_id, item_mode: u16::from(item_mode), ..Default::default() };
                world.apply(PEER, &ClientMessage::NpcSell(sale).encode());
                assert_eq!(state(&mut world) == before, !sold);
                let results: Vec<_> = world.flush(PEER, false).iter()
                    .filter_map(|bytes| match ServerMessage::decode(bytes) {
                        Ok(ServerMessage::NpcTransaction(message)) => Some(message.result),
                        _ => None,
                    })
                    .collect();
                if !sold {
                    assert_eq!(results, [result::NOT_ALLOWED]);
                }
            }
        }
        // The cube also opens from inside the open stash.
        fill(&mut world, PAGE_STASH, false);
        for item in &mut world.area.st.loot.as_mut().unwrap().inventory(0).items {
            if item.guid == CUBE {
                (item.page, item.pos) = (PAGE_STASH, (4, 4));
            }
        }
        let open = use_item(&world, CUBE);
        world.apply(PEER, &open);
        assert_eq!(world.interaction_target(0), None, "a cube in the closed stash");
        world.with_frame_state(|s, a, g| operate_world_object(s, a, g, 0, stash)).unwrap().unwrap();
        world.flush(PEER, false);
        world.apply(PEER, &open);
        assert_eq!(world.area.st.loot.as_mut().unwrap().inventory(0).interact, Some((4, CUBE)));
    }
}

/// Every command that names an item or a cell of the stash or cube, against everything a player can have open.
#[test]
fn only_the_stash_and_the_cube_open_their_pages() {
    for root in native_roots() {
        let (mut world, npc_id) = talking_to(&root, AKARA);
        let room = world.slots[0].as_ref().unwrap().walker.path.room.unwrap();
        let [x, y] = world.slots[0].as_ref().unwrap().walker.path.subtile().map(i32::from);
        let act = &mut world.acts[0].as_mut().unwrap().world;
        let [stash, other] = [STASH, ORIFICE].map(|class| act.create_object(world.area.map_mut(), class, [x, y + 3], room, 0).unwrap());
        let pair = |opcode: u8, a: u32, b: u32| [&[opcode][..], &a.to_le_bytes(), &b.to_le_bytes(), &[0; 8]].concat();
        for (page, cube_page) in [0, PAGE_STASH, PAGE_CUBE].into_iter().flat_map(|page| [None, Some(0), Some(PAGE_STASH)].map(|cube| (page, cube))) {
            let loot = world.area.st.loot.as_mut().unwrap();
            let tables = std::sync::Arc::clone(&loot.data);
            let mut items = vec![make_item(&tables.tables, POTION, b"hp1 ", mode::CONTAINER, page, 0)];
            items.extend(cube_page.map(|page| make_item(&tables.tables, CUBE, b"box ", mode::CONTAINER, page, 0)));
            loot.inventory(0).items = items;
            let mut packets = vec![ClientMessage::ItemToBuffer(c2s::ItemToBuffer { item_id: RING, x: 0, y: 0, page: u32::from(page) }).encode()];
            packets.extend([0x19, 0x20, 0x21, 0x27, 0x4C].map(|opcode| pair(opcode, POTION, RING)));
            packets.extend([0x1F, 0x21, 0x27, 0x28, 0x29, 0x2A].map(|opcode| pair(opcode, RING, POTION)));
            packets.extend([0x33, 0x35].map(|opcode| pair(opcode, npc_id, POTION)));
            for (open, inventory) in [(None, None), (None, Some((1, npc_id))), (Some(other), None), (Some(stash), None), (None, Some((4, CUBE)))] {
                let interact = &mut world.acts[0].as_mut().unwrap().world.interact;
                interact.resize(interact.len().max(1), None);
                interact[0] = open;
                world.area.st.loot.as_mut().unwrap().inventory(0).interact = inventory;
                let allowed = match page {
                    PAGE_STASH => open == Some(stash),
                    // The cube in the bag opens anywhere, one in the stash with the stash only.
                    PAGE_CUBE => open == Some(stash) && cube_page.is_some() || inventory == Some((4, CUBE)) && cube_page == Some(0),
                    _ => true,
                };
                for packet in &packets {
                    assert_eq!(!world.reaches_closed_storage(0, packet), allowed, "{:#x} on page {page}, open {open:?} {inventory:?}, cube {cube_page:?}", packet[0]);
                }
                let everything = [&pair(0x35, npc_id, POTION)[..13], &0x8000_0000u32.to_le_bytes()].concat();
                assert!(!world.reaches_closed_storage(0, &everything));
                // An NPC or a cell with the number of the item is not the item.
                assert!([pair(0x33, POTION, RING), pair(0x35, POTION, RING), pair(0x20, RING, POTION)].iter().all(|packet| !world.reaches_closed_storage(0, packet)));
            }
        }
    }
}
