//! Items that no save can hold: what is left out, and what refuses to move them.
use std::num::NonZeroU32;

use d2_gs::{
    d2gs_messages::{ClientMessage, c2s},
    stash::{Action, Slot as Cell, Tab},
};
use d2_save::{d2r::D2rSave, stash::Stash};

use super::*;
use crate::{
    character::{
        native_items,
        native_load::{NativeAdmission, NativeTables, tests::native_paths},
        native_starter,
        native_write::write_native,
    },
    item::{generate::{Item, mode}, ground::Loot, trade::PAGE_TRADE_OWN},
    multi_peer::{ConnectionId, PeerIdentity},
    save_transfer::UploadGameSpec,
    session::{ApplicationLoad, queue_load_into},
};

const AXE: [u8; 4] = *b"hax ";
const SHIELD: [u8; 4] = *b"buc ";

pub(super) struct Pair {
    pub(super) world: LiveWorld,
    pub(super) peers: [Peer; 2],
    pub(super) admissions: Vec<NativeAdmission>,
    originals: Vec<LiveSave>,
    pub(super) tables: NativeTables,
}

impl Pair {
    fn items(&mut self, client: usize) -> &mut Vec<Item> {
        &mut self.world.area.st.loot.as_mut().unwrap().inventory(client).items
    }

    fn item(&mut self, client: usize, code: [u8; 4]) -> Option<&mut Item> {
        self.items(client).iter_mut().find(|item| item.code.to_le_bytes() == code)
    }

    /// Put a worn item in the backpack.
    fn stow(&mut self, client: usize, code: [u8; 4], x: i32) {
        let item = self.item(client, code).unwrap();
        (item.mode, item.page, item.pos, item.body_loc) = (mode::CONTAINER, 0, (x, 0), 0);
    }

    fn save(&mut self, client: usize) -> D2rSave {
        let live = self.world.save_state(self.peers[client]);
        let bytes = write_native(self.admissions[client].save(), &self.originals[client], &live, 0, self.tables.save_tables()).unwrap();
        let save = D2rSave::parse_native(&bytes, self.tables.save_tables()).unwrap();
        let data = Arc::clone(&self.world.area.st.loot.as_ref().unwrap().data);
        let loaded = native_items::load(&save, self.tables.save_tables()).unwrap();
        loaded.restore_player(&mut Loot::new(data, 1), 0, 0, 1).expect("the next load places every item");
        save
    }

    pub(super) fn step(&mut self, frames: u32) {
        for _ in 0..frames {
            let next = self.world.game.frame + 1;
            self.world.frame(next, BTreeMap::new()).unwrap();
        }
    }
}

/// Two native characters who own their starting items, in one world per installation.
pub(super) fn pairs() -> impl Iterator<Item = Pair> {
    native_paths().into_iter().map(|path| {
        let root = DataRoot::native_d2r(path);
        root.share_reads();
        let mut source = root.open(true).unwrap();
        let tables = NativeTables::read(&mut source).unwrap();
        let peers = [1, 2].map(|id| Peer { identity: PeerIdentity(id), connection: ConnectionId(u64::from(id)) });
        let mut world = LiveWorld::create_game_with_profile(None, &root, crate::RuntimeProfile::d2r34_vanilla(), true, 0, false, 1).unwrap();
        let (mut admissions, mut originals) = (Vec::new(), Vec::new());
        for (peer, name) in peers.into_iter().zip(["Hero", "Mate"]) {
            let bytes = native_starter::create_for_edition(&mut source, name, 4, 3, false, false, 1, 1).unwrap();
            let game = UploadGameSpec { char_name: name, expansion: true, hardcore: false, difficulty: 0, ladder: false, is_bnet: false };
            let mut admission = NativeAdmission::from_network_save(&bytes, &game, 3, &tables).unwrap().unwrap();
            admission.enable_shared_stash(&tables).unwrap();
            let unit = NonZeroU32::new(u32::from(peer.identity.0)).unwrap();
            let ApplicationLoad::ReadyGrouped(load) = admission.load_for_peer(unit).unwrap() else { panic!("native load") };
            let player = admission.live_player(unit).unwrap();
            world.admit(peer, player.client.clone(), &player, &load, admission.load_priming_at(), &queue_load_into).unwrap();
            originals.push(world.save_state(peer));
            admissions.push(admission);
        }
        for original in &originals {
            native_items::validate(original).unwrap();
        }
        let mut pair = Pair { world, peers, admissions, originals, tables };
        pair.step(50);
        assert!(pair.world.game.clients.iter().all(|client| client.connection_state == STATE_IN_GAME));
        pair
    })
}

fn codes(save: &D2rSave) -> Vec<[u8; 4]> {
    save.items.player.items.iter().map(|record| d2_save::stash::item_code(&record.item).unwrap()).collect()
}

#[test]
fn a_save_leaves_out_an_unsaveable_item_and_keeps_every_other_reference() {
    for mut pair in pairs() {
        let peer = pair.peers[0];
        let scroll = pair.item(0, *b"tsc ").unwrap().guid;
        let hand = &mut pair.world.area.st.loot.as_mut().unwrap().inventory(0).hands.right;
        (hand.skill, hand.owner) = (219, scroll);
        let whole = pair.save(0);
        let bound = |save: &D2rSave| {
            let hand = save.head.header.selected_skills.iter().find(|hand| hand.item_index != 0).unwrap();
            codes(save)[usize::from(hand.item_index) - 1]
        };
        assert_eq!(bound(&whole), *b"tsc ");

        let spoiled = pair.world.spoil_item(peer).unwrap();
        let gone = pair.items(0).iter().find(|item| item.guid == spoiled).unwrap().code.to_le_bytes();
        for _ in 0..3 {
            let save = pair.save(0);
            let mut expected = codes(&whole);
            expected.remove(expected.iter().position(|&code| code == gone).unwrap());
            assert_eq!(codes(&save), expected);
            assert_eq!(bound(&save), *b"tsc ", "the selected skill follows its item");
        }
        assert_eq!(pair.world.unsaved_items.iter().copied().collect::<Vec<_>>(), [spoiled], "reported once");
        assert!(native_items::validate(&pair.world.save_state(peer)).is_err(), "such a snapshot is no baseline");
        assert_eq!(codes(&pair.save(1)), codes(&whole));

        pair.items(0).iter_mut().find(|item| item.guid == spoiled).unwrap().item_level = 1;
        assert_eq!(codes(&pair.save(0)), codes(&whole), "it is saved again once a save can hold it");
    }
}

#[test]
fn the_shared_stash_refuses_an_unsaveable_item_and_still_takes_the_others() {
    for mut pair in pairs() {
        let peer = pair.peers[0];
        pair.items(0).retain(|item| item.mode != mode::CONTAINER);
        pair.stow(0, AXE, 6);
        pair.stow(0, SHIELD, 2);
        let act = &mut pair.world.act_slot_mut(0).world;
        let object = act.objects.iter().find(|object| object.class == 0x10b).expect("town stash");
        let (guid, pos) = (object.guid, object.position);
        act.interact.resize(2, None);
        act.interact[0] = Some(guid);
        pair.world.area.st.units.iter_mut().find(|unit| unit.client == Some(0)).unwrap().pos = (pos[0], pos[1]);
        pair.item(0, AXE).unwrap().item_level = 1000;

        let mut stash = Stash::empty();
        let shared = |x| Cell { tab: Tab::Shared(0), x, y: 0 };
        let pack = |x| Cell { tab: Tab::Backpack, x, y: 0 };
        let mut apply = |pair: &mut Pair, action| pair.world.apply_shared_stash(peer, &mut stash, action).map(|accepted| (accepted, stash.clone()));
        let go = |from, to| Action::Move { from, to, count: 0 };

        let (accepted, after) = apply(&mut pair, go(pack(6), shared(0))).unwrap();
        assert!(!accepted && after == Stash::empty());
        assert_eq!(pair.item(0, AXE).unwrap().pos, (6, 0));

        let (accepted, after) = apply(&mut pair, go(pack(2), shared(0))).unwrap();
        assert!(accepted && after.pages[0].items.len() == 1);
        assert!(pair.item(0, SHIELD).is_none());
        let (accepted, after) = apply(&mut pair, go(shared(0), pack(6))).unwrap();
        assert!(!accepted && after.pages[0].items.len() == 1, "the unsaveable item's cells are taken");
        assert!(apply(&mut pair, go(shared(0), pack(2))).unwrap().0);
        assert!(apply(&mut pair, Action::Sort { tab: Tab::Backpack }).unwrap().0);
        assert_eq!((pair.item(0, AXE).unwrap().pos, pair.item(0, SHIELD).unwrap().pos), ((6, 0), (0, 0)));
        let saved = codes(&pair.save(0));
        assert!(saved.contains(&SHIELD) && !saved.contains(&AXE));
    }
}

fn system_chats(world: &mut LiveWorld, peer: Peer) -> Vec<String> {
    world
        .flush(peer, false)
        .into_iter()
        .filter_map(|pkt| match d2_gs::d2gs_messages::ServerMessage::decode(&pkt).ok()? {
            d2_gs::d2gs_messages::ServerMessage::Chat(chat) if chat.chat_type == 0x04 => {
                String::from_utf8(chat.message).ok()
            }
            _ => None,
        })
        .collect()
}

#[test]
fn save_item_omission_sends_owner_system_chat_once_per_count_change() {
    for mut pair in pairs() {
        let (owner, other) = (pair.peers[0], pair.peers[1]);
        let _ = system_chats(&mut pair.world, owner);
        let _ = system_chats(&mut pair.world, other);

        let spoiled = pair.world.spoil_item(owner).unwrap();
        let _ = pair.save(0);
        let _ = pair.save(0);
        assert_eq!(
            system_chats(&mut pair.world, owner),
            vec!["1 item could not be saved and was left out of your character save."],
        );
        assert!(system_chats(&mut pair.world, other).is_empty(), "only owner is notified");

        let second = pair.items(0).iter_mut().find(|item| item.guid != spoiled).unwrap();
        second.item_level = 1000;
        let second_guid = second.guid;
        let _ = pair.save(0);
        let _ = pair.save(0);
        assert_eq!(
            system_chats(&mut pair.world, owner),
            vec!["2 items could not be saved and were left out of your character save."],
        );

        for guid in [spoiled, second_guid] {
            pair.items(0).iter_mut().find(|item| item.guid == guid).unwrap().item_level = 1;
        }
        let _ = pair.save(0);
        assert!(system_chats(&mut pair.world, owner).is_empty());

        pair.items(0).iter_mut().find(|item| item.guid == spoiled).unwrap().item_level = 1000;
        let _ = pair.save(0);
        assert_eq!(
            system_chats(&mut pair.world, owner),
            vec!["1 item could not be saved and was left out of your character save."],
        );
    }
}

#[test]
fn load_item_omission_notice_reports_count_and_save_preservation_accurately() {
    for mut pair in pairs() {
        let (owner, other) = (pair.peers[0], pair.peers[1]);
        let _ = system_chats(&mut pair.world, owner);
        let _ = system_chats(&mut pair.world, other);

        for (kept, dropped, expected) in [
            (1, 0, "1 item could not be loaded; it is still kept in your save file."),
            (3, 0, "3 items could not be loaded; they are still kept in your save file."),
            (0, 1, "1 item could not be loaded."),
            (2, 1, "3 items could not be loaded."),
        ] {
            pair.world.notify_load_items_omitted(0, kept, dropped);
            assert_eq!(system_chats(&mut pair.world, owner), vec![expected]);
            assert!(system_chats(&mut pair.world, other).is_empty(), "only owner is notified");
        }
        pair.world.notify_load_items_omitted(0, 0, 0);
        assert!(system_chats(&mut pair.world, owner).is_empty());
    }
}

#[test]
fn a_trade_refuses_an_unsaveable_item_and_moves_nothing() {
    for mut pair in pairs() {
        let peers = pair.peers;
        let click = |button| ClientMessage::UiButton(c2s::UiButton { button, param_high: 0, param_low: 0 }).encode();
        for client in 0..2 {
            pair.items(client).retain(|item| item.mode != mode::CONTAINER);
        }
        pair.items(1).retain(|item| item.code.to_le_bytes() != AXE);
        pair.stow(0, AXE, 6);
        pair.item(0, AXE).unwrap().item_level = 1000;
        let place = pair.world.area.st.units.iter().find(|unit| unit.client == Some(1)).unwrap().pos;
        pair.world.area.st.units.iter_mut().find(|unit| unit.client == Some(0)).unwrap().pos = place;
        let other = pair.world.game.clients[1].guid;
        pair.world.apply(peers[0], &ClientMessage::Interact(c2s::Interact { unit_type: 0, unit_id: other }).encode());
        pair.step(1);
        pair.world.apply(peers[1], &click(3));
        pair.step(1);
        for (level, traded) in [(1000, false), (1, true)] {
            let axe = pair.item(0, AXE).unwrap();
            (axe.item_level, axe.page, axe.pos) = (level, PAGE_TRADE_OWN, (0, 0));
            let guid = axe.guid;
            let frame = pair.world.game.frame;
            pair.world.with_trade(|trade, traders, replies, items| trade.add_item(0, guid, frame, traders, replies, items));
            pair.step(300);
            pair.world.apply(peers[0], &click(4));
            pair.step(1);
            pair.world.apply(peers[1], &click(4));
            assert_eq!(pair.world.take_link_capture_triggers().0, traded);
            pair.step(300);
            let held = [0, 1].map(|client| pair.item(client, AXE).map(|item| item.page));
            assert_eq!(held, if traded { [None, Some(0)] } else { [Some(0), None] });
            assert_eq!([0, 1].map(|client| codes(&pair.save(client)).contains(&AXE)), [false, traded]);
        }
    }
}
