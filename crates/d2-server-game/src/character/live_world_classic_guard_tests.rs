// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the server refuses a seat of the 1.14d client, and that a D2R seat keeps it.

use d2_gs::d2gs_messages::{ClientMessage, c2s};

use super::{native_roots, npc_guard::{PEER, talking_to}};
use crate::{
    character::live_world::{LiveWorld, operate_portal},
    data_source::DataRoot,
    quest::qs,
};

const AKARA: i32 = 0x94;
pub(super) const STASH: i32 = 0x10b;
const ORIFICE: i32 = 0x98;
const OBELISK: i32 = 0x50;
const SUMMIT: i32 = 137;

fn classic(root: &DataRoot) -> (LiveWorld, u32) {
    let (mut world, npc) = talking_to(root, AKARA);
    world.game.clients[0].classic = true;
    (world, npc)
}

/// A new object of `class` three subtiles from the player.
pub(super) fn object(world: &mut LiveWorld, class: i32) -> u32 {
    let path = &world.slots[0].as_ref().unwrap().walker.path;
    let (room, [x, y]) = (path.room.unwrap(), path.subtile().map(i32::from));
    world.acts[0].as_mut().unwrap().world.create_object(world.area.map_mut(), class, [x, y + 3], room, 0).unwrap()
}

/// Open the object of the act and the NPC or cube for the first player, or close them.
pub(super) fn open_storage(world: &mut LiveWorld, object: Option<u32>, inventory: Option<(u8, u32)>) {
    let open = &mut world.acts[0].as_mut().unwrap().world.interact;
    if open.is_empty() {
        open.push(None);
    }
    open[0] = object;
    world.area.st.loot.as_mut().unwrap().inventory(0).interact = inventory;
}

/// Whether the packet is dropped from a 1.14d seat. A D2R seat is never asked.
fn refused(world: &mut LiveWorld, packet: &[u8]) -> bool {
    world.game.clients[0].classic = false;
    assert!(!world.classic_refuses(0, packet), "{packet:02x?} from a D2R seat");
    world.game.clients[0].classic = true;
    world.classic_refuses(0, packet)
}

#[test]
fn only_a_d2r_seat_sets_the_player_count() {
    for root in native_roots() {
        let (mut world, _) = classic(&root);
        for (text, value) in [("/players 8", 8), (" /PLAYERS 3", 3)] {
            let chat = [&[0x15, 1, 0][..], text.as_bytes(), &[0, 0, 0]].concat();
            world.game.clients[0].classic = true;
            world.area.st.custom_players = None;
            world.apply(PEER, &chat);
            assert_eq!(world.area.st.custom_players, None, "{text}");
            world.game.clients[0].classic = false;
            world.apply(PEER, &chat);
            assert_eq!(world.area.st.custom_players, Some(value), "{text}");
        }
    }
}

#[test]
fn an_npc_serves_only_the_player_it_talks_to() {
    for root in native_roots() {
        let (mut world, npc_id) = classic(&root);
        let menu = ClientMessage::NpcTrade(c2s::NpcTrade { action: 1, npc_id, item_id: 0 }).encode();
        let gossip = |npc: u32| [&[0x31][..], &npc.to_le_bytes(), &[1, 0, 0, 0]].concat();
        assert!(!refused(&mut world, &menu));
        assert!(!refused(&mut world, &gossip(npc_id)));
        assert!(refused(&mut world, &gossip(npc_id + 1)));
        world.apply(PEER, &[&[0x30][..], &1u32.to_le_bytes(), &npc_id.to_le_bytes()].concat());
        assert!(refused(&mut world, &menu));
        assert!(refused(&mut world, &gossip(npc_id)));
        let points = |npc_id| ClientMessage::NpcTrade(c2s::NpcTrade { action: 0, npc_id, item_id: 0 }).encode();
        assert!(!refused(&mut world, &points(npc_id)), "Akara gives the points back after the dialogue");
        assert!(refused(&mut world, &points(npc_id + 1)));
        assert!(!refused(&mut world, &gossip(u32::MAX)), "a text of the journal");
    }
}

#[test]
fn a_seat_closes_panels_ends_quests_and_sends_npcs_within_reason() {
    for root in native_roots() {
        let (mut world, npc_id) = classic(&root);
        let [stash, orifice, obelisk] = [STASH, ORIFICE, OBELISK].map(|class| object(&mut world, class));
        let panel = |object: u32, state: u8| {
            [&[0x44][..], &1u32.to_le_bytes(), &object.to_le_bytes(), &0u32.to_le_bytes(), &[state, 0, 0, 0]].concat()
        };
        for state in [2, 3] {
            for (open, asked, refuses) in [
                (None, orifice, true),
                (Some(orifice), orifice, false),
                (Some(obelisk), obelisk, false),
                (Some(obelisk), orifice, true),
                (Some(stash), stash, true),
                (Some(0xDEAD), 0xDEAD, true),
            ] {
                open_storage(&mut world, open, None);
                assert_eq!(refused(&mut world, &panel(asked, state)), refuses, "state {state} of {asked} with {open:?} open");
            }
        }
        open_storage(&mut world, None, None);

        let seen = |quest: u8| [0x58, quest, 0];
        assert!(refused(&mut world, &seen(1)));
        assert!(refused(&mut world, &[0x58, 1, 1]));
        world
            .area
            .with_quests_queued(&mut world.game, |quests, _| {
                let player = quests.player_by_client(0).unwrap();
                quests.qset(player, 1, qs::COMPLETED);
            })
            .unwrap();
        assert!(!refused(&mut world, &seen(1)));
        assert!(refused(&mut world, &seen(2)));

        let at = world.area.st.units.iter().find(|unit| unit.guid == npc_id && unit.kind == 1).unwrap().pos;
        let send = |guid: u32, x: i32, y: i32| {
            [&[0x59][..], &1u32.to_le_bytes(), &guid.to_le_bytes(), &(x as u32).to_le_bytes(), &(y as u32).to_le_bytes()].concat()
        };
        assert!(!refused(&mut world, &send(npc_id, at.0 + 50, at.1 - 50)));
        assert!(refused(&mut world, &send(npc_id, at.0 + 51, at.1)));
        assert!(refused(&mut world, &send(npc_id, at.0, -1)));
        assert!(refused(&mut world, &send(0xDEAD, at.0, at.1)));
    }
}

#[test]
fn a_seat_reports_its_position_near_and_rarely() {
    for root in native_roots() {
        let (mut world, _) = classic(&root);
        let [x, y] = world.slots[0].as_ref().unwrap().walker.path.subtile();
        let claim = |dx: u16| {
            let ([a, b], [c, d]) = ((x + dx).to_le_bytes(), y.to_le_bytes());
            [0x5F, a, b, c, d]
        };
        assert!(refused(&mut world, &claim(46)));
        assert!(!refused(&mut world, &claim(45)));
        assert!(refused(&mut world, &claim(1)), "twice in one frame");
        world.game.frame += 24;
        assert!(refused(&mut world, &claim(1)));
        world.game.frame += 1;
        assert!(!refused(&mut world, &claim(1)));
    }
}

#[test]
fn a_seat_never_enters_the_area_its_client_lacks() {
    const RED_PORTAL: i32 = 0x3c;
    for root in native_roots() {
        let (mut world, _) = classic(&root);
        let portal = object(&mut world, RED_PORTAL);
        world.acts[0].as_mut().unwrap().world.object_mut(portal).unwrap().shrine = SUMMIT as u8;
        let place = |world: &LiveWorld| {
            let path = &world.slots[0].as_ref().unwrap().walker.path;
            (world.client_act(0), path.room, path.subtile())
        };
        let before = place(&world);
        world.host_init_level(0, SUMMIT, 0).unwrap();
        assert!(world.warp_to_act(0, SUMMIT, 0).is_err());
        world.take_waypoint(0, portal, SUMMIT as u16).unwrap();
        world.with_frame_state(|state, area, game| operate_portal(state, area, game, 0, portal)).unwrap().unwrap();
        for frame in 2..60 {
            world.frame(frame, Default::default()).unwrap();
        }
        assert_eq!(place(&world), before);
        assert!(world.acts[4].is_none());
        // Every other area is open to it, and that one to a D2R seat.
        assert!((0..SUMMIT).all(|level| !crate::character::live_world::area_missing(&world.game, 0, level)));
        world.game.clients[0].classic = false;
        assert!(!crate::character::live_world::area_missing(&world.game, 0, SUMMIT));
    }
}
