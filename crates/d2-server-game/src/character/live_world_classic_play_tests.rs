// SPDX-License-Identifier: AGPL-3.0-or-later
//! A 1.14d seat plays a shared hero: whatever it sends, the save keeps every field of every item.

use std::{collections::BTreeMap, hash::{DefaultHasher, Hash, Hasher}, num::NonZeroU32, sync::Arc};

use d2_gs::d2gs_messages::{ClientMessage, c2s};
use d2_items::item_codec::Quality;
use d2_save::{character::SavedItem, d2r::D2rSave};

use super::{classic_guard::{STASH, object, open_storage}, native_roots, npc_guard::PEER};
use crate::{
    character::{
        live_world::{LiveData, LiveWorld, live_world_mod::dev_spawn::ItemRequest},
        native_items::{read_record, unstorable},
        native_load::{NativeAdmission, NativeTables},
        native_starter,
        native_write::write_native,
    },
    data_source::DataRoot,
    item::{
        bridge_move::LocalPlace,
        cube::PAGE_CUBE,
        drop::quality,
        generate::{GenContext, Item, create_item_instance, mode},
        ground::Loot,
        inventory_grid::{ExtraPage, GridRect},
        pickup::PAGE_INVENTORY,
        save::PAGE_STASH,
        tables::item_type,
    },
    multi_peer::LiveDeparture,
    save_transfer::UploadGameSpec,
    session::{ApplicationLoad, egress_frames::queue_load_into},
};

const EXTRA_PAGE: u8 = 6;
/// The first rows of page 6 hold charms only; other items lie outside them.
const CHARM_ROWS: u8 = 6;
/// The first stat id that 1.14d does not have.
const FIRST_D2R_STAT: u32 = 359;
const REPAIRS_ITSELF: u32 = 252;
const REFILLS_ITSELF: u32 = 253;
const ATTACK: u16 = 0;
const THROW: u16 = 2;
const CUBE: [u8; 4] = *b"box ";

struct Realm {
    root: DataRoot,
    data: LiveData,
    tables: NativeTables,
}

impl Realm {
    fn new(root: DataRoot) -> Self {
        let mut data = LiveData::load(&root, true, 0).unwrap();
        let mut loot = Arc::unwrap_or_clone(data.loot);
        let page = ExtraPage::new(EXTRA_PAGE, 16, 16, vec![GridRect::new(0, 0, 10, CHARM_ROWS)]).unwrap();
        loot.tables.inventory_grids = std::mem::take(&mut loot.tables.inventory_grids).with_extra_pages(vec![page]).unwrap();
        data.loot = Arc::new(loot);
        let tables = NativeTables::read(&mut root.open(true).unwrap()).unwrap();
        Self { root, data, tables }
    }

    /// One session with the save `bytes`, ended by a lost connection. Returns the save the server writes.
    fn session(&self, bytes: &[u8], classic: bool, play: impl FnOnce(&mut LiveWorld)) -> Vec<u8> {
        let spec = UploadGameSpec { char_name: "Shared", expansion: true, hardcore: false, difficulty: 0, ladder: false, is_bnet: false };
        let mut admission = NativeAdmission::from_network_save(bytes, &spec, 3, &self.tables).unwrap().unwrap();
        let ApplicationLoad::ReadyGrouped(load) = admission.load_for_peer(NonZeroU32::MIN).unwrap() else { panic!("native load") };
        let player = admission.live_player(NonZeroU32::MIN).unwrap();
        let mut client = player.client.clone();
        client.classic = classic;
        let mut world = LiveWorld::create_from(Some(self.data.clone()), &self.root, &player, 1).unwrap();
        world.admit(PEER, client, &player, &load, admission.load_priming_at(), &queue_load_into).unwrap();
        let original = world.save_state(PEER);
        assert!((1..=25).any(|frame| world.frame(frame, Default::default()).unwrap().contains(&PEER)));
        assert_eq!(world.game.clients[0].classic, classic);
        play(&mut world);
        world.depart(PEER, LiveDeparture::Dropped);
        write_native(admission.save(), &original, &world.save_state(PEER), 0, self.tables.save_tables()).unwrap()
    }

    fn read(&self, bytes: &[u8]) -> D2rSave {
        D2rSave::parse_native(bytes, self.tables.save_tables()).unwrap()
    }

    fn items(&self, bytes: &[u8]) -> Vec<SavedItem> {
        let save = self.read(bytes);
        save.items.player.items.iter().map(|record| read_record(record, false, self.tables.save_tables()).unwrap()).collect()
    }

    /// How often the save holds each item, whatever its place. What an item repairs or refills by itself is left out.
    fn contents(&self, bytes: &[u8]) -> BTreeMap<String, usize> {
        let mut contents = BTreeMap::new();
        for mut saved in self.items(bytes) {
            let item = &mut saved.item;
            (item.mode, item.page, item.body_loc, item.x, item.y) = (0, 0, 0, 0, 0);
            if let Some(ext) = &mut item.ext {
                let has = |id| ext.lists.iter().flatten().any(|stat| stat.id == id);
                let (repairs, refills) = (has(REPAIRS_ITSELF), has(REFILLS_ITSELF));
                ext.cur_dur = ext.cur_dur.filter(|_| !repairs);
                ext.quantity = ext.quantity.filter(|_| !refills);
            }
            *contents.entry(format!("{saved:?}")).or_default() += 1;
        }
        contents
    }

    /// Heroes who together carry every base item and every unique and set item the server can make, but no part of a
    /// monster's body: the save has no value for a part of no monster, and nothing drops or makes one.
    fn heroes(&self) -> Vec<Vec<u8>> {
        let mut source = self.root.open(true).unwrap();
        let starter = native_starter::create_for_edition(&mut source, "Shared", 4, 3, false, false, 1, 1).unwrap();
        let mut wanted = self.every_item();
        wanted.reverse();
        let mut heroes = Vec::new();
        while !wanted.is_empty() {
            let left = wanted.len();
            heroes.push(self.session(&starter, false, |world| fill(self, world, &mut wanted)));
            assert!(wanted.len() < left, "no room for {:?}", wanted.last());
        }
        heroes
    }

    fn every_item(&self) -> Vec<ItemRequest> {
        let tables = &self.data.loot.tables;
        let request = |code: u32, quality: i32, row| ItemRequest { code: code.to_le_bytes(), quality: quality as u8, level: 99, row, sockets: None };
        let qualities = [quality::NORMAL, quality::MAGIC, quality::RARE, quality::SUPERIOR, quality::LOW, quality::CRAFTED];
        let bases = (0..).map_while(|class| tables.item(class).map(|row| (class, row))).filter(|&(class, _)| !tables.is_a(class, item_type::BODY_PART));
        let bases = bases.enumerate().map(|(n, (_, row))| request(row.code(), qualities[(n + n / qualities.len()) % qualities.len()] as i32, None));
        let named = [(quality::UNIQUE, &tables.uniques), (quality::SET, &tables.sets)]
            .into_iter()
            .flat_map(|(quality, rows)| rows.iter().enumerate().map(move |(row, named)| request(named.code, quality as i32, Some(row as u32))));
        bases.chain(named).filter(|request| request.code != CUBE && request.code != [0; 4] && request.code != *b"    ").collect()
    }
}

/// Fill the extra page, the backpack, the cube and the stash with the next items; what cannot be made is left out.
fn fill(realm: &Realm, world: &mut LiveWorld, wanted: &mut Vec<ItemRequest>) {
    world.dev_spawn_to_containers(0, &ItemRequest { code: CUBE, quality: 2, level: 1, row: None, sockets: None }).unwrap();
    for moved in [true, false] {
        while let Some(request) = wanted.last() {
            match world.dev_spawn_to_containers(0, request) {
                Err(why) if why.starts_with("no room") => break,
                Err(why) => eprintln!("left out {request:?}: {why}"),
                Ok(placed) if moved && placed.page != PAGE_INVENTORY => {
                    world.area.st.loot.as_mut().unwrap().inventory(0).items.retain(|item| item.guid != placed.guid);
                    break;
                }
                Ok(placed) => {
                    let loot = world.area.st.loot.as_mut().unwrap();
                    let at = loot.inventory(0).items.iter().position(|item| item.guid == placed.guid).unwrap();
                    if request.quality == quality::LOW as u8 {
                        let normal = loot.inventory(0).items[at].clone();
                        let low = low_quality(loot, normal);
                        loot.inventory(0).items[at] = low;
                    }
                    let inventory = loot.inventory(0);
                    if let Some(why) = unstorable(&realm.data.loot, realm.tables.save_tables(), &inventory.items[at]) {
                        eprintln!("left out {request:?}: {why}");
                        inventory.items.remove(at);
                    }
                }
            }
            wanted.pop();
        }
        if moved {
            for item in &mut world.area.st.loot.as_mut().unwrap().inventory(0).items {
                if item.mode == mode::CONTAINER && item.page == PAGE_INVENTORY && item.code != u32::from_le_bytes(CUBE) {
                    item.page = EXTRA_PAGE;
                    if !realm.data.loot.tables.is_charm(item.class_id) {
                        item.pos.1 += i32::from(CHARM_ROWS);
                    }
                }
            }
        }
    }
}

/// `item` in low quality, which the spawn helper raises to normal.
fn low_quality(loot: &mut Loot, item: Item) -> Item {
    let ctx = GenContext {
        class_id: item.class_id,
        quality: quality::LOW,
        file_index: -1,
        flags: 0,
        item_level: 1,
        pos: (0, 0),
        item_format: 0x65,
        expansion: true,
        difficulty: 0,
        closed_non_ladder: false,
        source_class: None,
        source_is_player: false,
    };
    let data = Arc::clone(&loot.data);
    let low = create_item_instance(&data.tables, loot, &ctx).unwrap();
    Item { guid: item.guid, mode: item.mode, page: item.page, pos: item.pos, ..low }
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as u32) % n
    }
}

/// A 1.14d seat that moves its items about, honestly and not. Returns how many items lie on the ground at the end,
/// and a hash of every packet the seat was sent.
fn move_items(world: &mut LiveWorld, seed: u64, moves: u32) -> (usize, u64) {
    let dice = &mut Dice(seed);
    let stash = object(world, STASH);
    let before = world.area.st.loot.as_ref().unwrap().items.len();
    let (mut frame, mut sent) = (world.game.frame, DefaultHasher::new());
    for step in 0..moves {
        let inventory = world.area.st.loot.as_mut().unwrap().inventory(0);
        let cube = inventory.items.iter().find(|item| item.code == u32::from_le_bytes(CUBE)).map(|item| item.guid);
        let guids: Vec<u32> = inventory.items.iter().map(|item| item.guid).collect();
        let cursor = inventory.items.iter().find(|item| item.mode == mode::CURSOR).map(|item| item.guid);
        if step % 10 == 0 {
            match dice.below(3) {
                0 => open_storage(world, Some(stash), None),
                1 => open_storage(world, None, cube.map(|cube| (4, cube))),
                _ => open_storage(world, None, None),
            }
        }
        let any = |dice: &mut Dice| guids[dice.below(guids.len() as u32) as usize];
        // Mostly the item in hand, sometimes another one.
        let held = cursor.filter(|_| dice.below(8) != 0).unwrap_or_else(|| any(dice));
        let other = any(dice);
        let (x, y) = (dice.below(17), dice.below(17));
        // The Move of the page 6 channel, between the backpack and page 6 only.
        let pages = [PAGE_INVENTORY, EXTRA_PAGE];
        let loot = world.area.st.loot.as_mut().unwrap();
        if dice.below(5) == 0 && loot.inventory(0).items.iter().any(|item| item.guid == other && pages.contains(&item.page)) {
            let to = LocalPlace::Grid { page: pages[dice.below(2) as usize], x: x as u8, y: y as u8 };
            let _ = loot.bridge_move(0, 1, other, to);
            continue;
        }
        let page = [PAGE_INVENTORY, PAGE_CUBE, PAGE_STASH, EXTRA_PAGE, 2, 5, 9][dice.below(7) as usize];
        let packet = match dice.below(12) {
            _ if cursor.is_none() && dice.below(3) != 0 => ClientMessage::PickupBufferItem(c2s::PickupBufferItem { item_id: other }),
            0 => ClientMessage::PickupBufferItem(c2s::PickupBufferItem { item_id: other }),
            1..=5 => ClientMessage::ItemToBuffer(c2s::ItemToBuffer { item_id: held, x, y, page: page.into() }),
            6 => ClientMessage::ItemToBody(c2s::ItemToBody { item_id: held, body_loc: dice.below(15) }),
            7 => ClientMessage::PickupBodyItem(c2s::PickupBodyItem { body_loc: dice.below(15) as u16 }),
            8 => ClientMessage::SwitchBodyItem(c2s::SwitchBodyItem { item_id: held, body_loc: dice.below(15) }),
            9 => ClientMessage::SwitchInventoryItem(c2s::SwitchInventoryItem { cursor_item_id: held, item_id: other, x, y }),
            10 => ClientMessage::ItemToBelt(c2s::ItemToBelt { cursor_item_id: held, slot: dice.below(16) }),
            _ if dice.below(6) == 0 => ClientMessage::DropItem(c2s::DropItem { item_id: held }),
            _ => ClientMessage::ItemToCube(c2s::ItemToCube { item_id: held, cube_id: cube.unwrap_or(other) }),
        };
        world.apply(PEER, &packet.encode());
        if step % 5 == 0 {
            frame += 1;
            world.frame(frame, Default::default()).unwrap();
            world.flush(PEER, false).hash(&mut sent);
        }
    }
    (world.area.st.loot.as_ref().unwrap().items.len() - before, sent.finish())
}

#[test]
fn a_shared_hero_keeps_every_item_a_1_14d_seat_does_not_drop() {
    for root in native_roots() {
        let realm = Realm::new(root);
        let heroes = realm.heroes();
        let made: usize = heroes.iter().map(|hero| realm.items(hero).len()).sum();
        assert!(made + 20 >= realm.every_item().len(), "only {made} items were made");
        let (mut pages, mut qualities, mut newer) = (BTreeMap::new(), BTreeMap::new(), 0);
        let (mut dropped, mut moved) = (0, 0);
        for (n, hero) in heroes.iter().enumerate() {
            for saved in realm.items(hero) {
                *pages.entry(saved.item.page).or_insert(0) += 1;
                let Some(ext) = &saved.item.ext else { continue };
                *qualities.entry(Quality::number(&ext.quality)).or_insert(0) += 1;
                newer += usize::from(ext.lists.iter().flatten().any(|stat| stat.id >= FIRST_D2R_STAT));
            }

            // A login notes the quest items a hero carries, whatever client it is. Otherwise nothing changes, and the
            // 1.14d seat leaves the same save as the D2R seat.
            let idle = |world: &mut LiveWorld| {
                for frame in 26..60 {
                    world.frame(frame, Default::default()).unwrap();
                    world.flush(PEER, false);
                }
            };
            let settled = realm.session(hero, false, idle);
            assert_eq!(realm.read(&settled).items, realm.read(hero).items, "hero {n}: an idle D2R session");
            let hero = &settled;
            assert!(realm.session(hero, false, idle) == *hero, "hero {n}: a second idle D2R session");
            assert!(realm.session(hero, true, idle) == *hero, "hero {n}: an idle 1.14d session");

            let mut on_the_ground = 0;
            let played = realm.session(hero, true, |world| on_the_ground = move_items(world, n as u64, 900).0);
            let (before, after) = (realm.contents(hero), realm.contents(&played));
            for (item, count) in &after {
                assert!(before.get(item).is_some_and(|had| had >= count), "hero {n}: changed or doubled: {item}");
            }
            let total = |contents: &BTreeMap<String, usize>| contents.values().sum::<usize>();
            assert_eq!(total(&after) + on_the_ground, total(&before), "hero {n}: items lost or doubled");
            dropped += on_the_ground;
            let places = |bytes: &[u8]| -> Vec<_> { realm.items(bytes).iter().map(|s| (s.item.code, s.item.mode, s.item.page, s.item.x, s.item.y)).collect() };
            let old = places(hero);
            let hidden = |place: &&(_, u32, u32, u32, u32)| place.2 == u32::from(EXTRA_PAGE) + 1 && (place.3 >= 10 || place.4 >= CHARM_ROWS.into());
            assert_eq!(places(&played).iter().filter(hidden).find(|place| !old.contains(place)), None, "hero {n}: put out of sight");
            moved += places(&played).iter().filter(|place| !old.contains(place)).count();
            let (mut before, mut after) = (realm.read(hero), realm.read(&played));
            before.items.player = Default::default();
            after.items.player = Default::default();
            (after.head.header.size, after.head.header.checksum) = (before.head.header.size, before.head.header.checksum);
            // Who takes a throwing weapon in hand throws, and who puts it away does not.
            for (now, had) in after.head.header.selected_skills.iter_mut().zip(&before.head.header.selected_skills) {
                if [ATTACK, THROW].contains(&now.skill) {
                    *now = had.clone();
                }
            }
            assert_eq!(after.head, before.head, "hero {n}");
            assert_eq!((after.stats, after.skills, after.items), (before.stats, before.skills, before.items), "hero {n}");

            // The next session starts where this one ended.
            let again = realm.session(&played, true, |_| {});
            assert_eq!(realm.contents(&again), realm.contents(&played), "hero {n}: rejoined");
        }
        eprintln!("{} heroes, items per stored page {pages:?}, per quality {qualities:?}, {newer} with stats 1.14d lacks, {moved} moved, {dropped} dropped", heroes.len());
        assert!([1, 4, 5, 7].iter().all(|page| pages.get(page).is_some_and(|&items| items > 0)));
        assert!((1..=8).all(|quality| qualities.contains_key(&quality)));
        assert!(newer > 0 && moved > 100 && dropped > 0);
    }
}

/// The hash names what a D2R seat gets: it must not change with a change made for 1.14d seats only.
#[test]
fn the_packets_of_a_d2r_seat_are_the_same_every_time() {
    for root in native_roots() {
        let realm = Realm::new(root);
        let hero = realm.heroes().swap_remove(0);
        let sent = [(); 2].map(|()| {
            let mut sent = Default::default();
            realm.session(&hero, false, |world| sent = move_items(world, 7, 1500));
            sent
        });
        assert_eq!(sent[0], sent[1]);
        eprintln!("packets of the D2R seat: {:016x}", sent[0].1);
    }
}
