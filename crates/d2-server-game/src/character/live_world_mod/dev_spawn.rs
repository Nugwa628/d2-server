//! Dev menu item spawns: explicit unique and set rows, sockets and runeword kits.

use std::sync::Arc;

use crate::{
    builtins::dev_menu::SocketPlan,
    item::{
        drop::quality,
        generate::{self, Item, flag, mode, stat},
        pickup::{PAGE_INVENTORY, Picker, UPDATE_PUT_IN_CONTAINER, find_grid_position, grid_cells},
    },
};

use super::super::LiveWorld;

/// The item level a named row or a socket request takes when the caller names none, so no level gate refuses it.
const EXPLICIT_REQUEST_LEVEL: i32 = 99;
/// Most sockets an item holds.
pub(super) const MAX_SOCKETS: u32 = 6;

/// One item the dev menu asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItemRequest {
    pub(crate) code: [u8; 4],
    pub(crate) quality: u8,
    /// Item level; 0 takes the monster level of the player's area, or [`EXPLICIT_REQUEST_LEVEL`] for a named row or sockets.
    pub(crate) level: i32,
    /// The unique or set row to create, `None` for the generator's own pick.
    pub(crate) row: Option<u32>,
    pub(crate) sockets: Option<SocketPlan>,
}

/// An item the spawn created and where it went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlacedItem {
    pub(crate) guid: u32,
    pub(crate) pos: (i32, i32),
    pub(crate) backpack: bool,
}

/// Where a spawn lands: the player's picker inputs and the room they stand in.
struct Landing {
    picker: Picker,
    room: u32,
}

impl LiveWorld {
    /// Create `request` and drop it on the ground next to the player.
    pub(crate) fn dev_spawn_on_ground(&mut self, index: usize, request: &ItemRequest) -> Result<PlacedItem, String> {
        let landing = self.dev_landing(index)?;
        let level = self.dev_item_level(&landing, request);
        let item = self.dev_create_item(request, level, landing.picker.pos)?;
        self.dev_drop_item(&landing, item)
    }

    /// Create the normal `base` with `sockets` sockets and each of `runes`, into the backpack or else onto the ground.
    pub(crate) fn dev_spawn_runeword_kit(&mut self, index: usize, base: [u8; 4], sockets: u32, runes: &[[u8; 4]]) -> Result<Vec<PlacedItem>, String> {
        if sockets > MAX_SOCKETS || runes.len() > MAX_SOCKETS as usize {
            return Err(format!("a kit holds at most {MAX_SOCKETS} sockets and runes"));
        }
        let landing = self.dev_landing(index)?;
        let data = self.dev_tables()?;
        let normal = u8::try_from(quality::NORMAL).unwrap_or(2);
        let plan = (sockets > 0).then_some(SocketPlan { socket_count: sockets, property_id: -1, property_value: 0 });
        let requests: Vec<ItemRequest> = std::iter::once(ItemRequest { code: base, quality: normal, level: 0, row: None, sockets: plan })
            .chain(runes.iter().map(|&code| ItemRequest { code, quality: normal, level: 0, row: None, sockets: None }))
            .collect();
        if let Some(unknown) = requests.iter().find(|request| data.tables.class_from_code(u32::from_le_bytes(request.code)).is_none()) {
            return Err(unknown_item(unknown.code));
        }
        let mut placed = Vec::with_capacity(requests.len());
        for request in &requests {
            let level = self.dev_item_level(&landing, request);
            let item = self.dev_create_item(request, level, landing.picker.pos)?;
            placed.push(self.dev_place_item(index, &landing, item)?);
        }
        Ok(placed)
    }

    fn dev_tables(&self) -> Result<Arc<crate::item::ground::LootData>, String> {
        self.area.st.loot.as_ref().map(|loot| Arc::clone(&loot.data)).ok_or_else(|| "the world has no item tables".to_owned())
    }

    fn dev_landing(&self, index: usize) -> Result<Landing, String> {
        let (_, picker) = self.area.picker(&self.game, index).ok_or("the player has no unit")?;
        let (_, _, room) = self.debug_player_unit(index)?;
        Ok(Landing { picker, room })
    }

    /// The caller's level, else the monster level of the player's area ([`EXPLICIT_REQUEST_LEVEL`] for a named row or sockets).
    fn dev_item_level(&self, landing: &Landing, request: &ItemRequest) -> i32 {
        if request.level > 0 {
            return request.level;
        }
        if request.row.is_some() || request.sockets.is_some() {
            return EXPLICIT_REQUEST_LEVEL;
        }
        let rules = &self.area.st.rules;
        let level_id = self
            .act_of_global_room(landing.room as usize)
            .and_then(|act| self.acts[usize::from(act)].as_ref())
            .map(|slot| (&slot.world, slot.world.local_room(landing.room as usize).map_or(1, |room| slot.world.rooms[room].level)));
        level_id.map_or(1, |(world, level)| world.population.monster_level_for_difficulty(level, rules.difficulty, rules.expansion).max(1))
    }

    /// Run the drop generator for `request` and apply its sockets; the item is not placed yet.
    fn dev_create_item(&mut self, request: &ItemRequest, level: i32, pos: (i32, i32)) -> Result<Item, String> {
        let (expansion, difficulty) = (self.area.st.rules.expansion, self.area.st.rules.difficulty);
        let loot = self.area.st.loot.as_mut().ok_or("the world has no item tables")?;
        let data = Arc::clone(&loot.data);
        let tables = &data.tables;
        let code = u32::from_le_bytes(request.code);
        let class_id = tables.class_from_code(code).ok_or_else(|| unknown_item(request.code))?;
        let wanted = i32::from(request.quality).max(quality::NORMAL);
        let named = request.row.is_some();
        if named && wanted != quality::UNIQUE && wanted != quality::SET {
            return Err("a unique or set row needs a unique or set quality".to_owned());
        }
        // The generator forces row `file_index - 1` when it is eligible; 0 or less leaves the pick to its seed.
        let file_index = request.row.map_or(-1, |row| i32::try_from(row).map_or(i32::MAX, |row| row.saturating_add(1)));
        if let (Some(row), true) = (request.row, wanted == quality::UNIQUE) {
            // A dev spawn ignores which uniques already dropped this game.
            let (word, bit) = ((row >> 5) as usize, 1u32 << (row & 31));
            if let Some(spawned) = loot.unique_spawn.get_mut(word) {
                *spawned &= !bit;
            }
        }
        let ctx = generate::drop_context(class_id, wanted, file_index, 0, -1, level, pos, expansion, difficulty);
        let mut item = loot.generate_ground_item(&ctx).ok_or_else(|| format!("no item {:?} was created", String::from_utf8_lossy(&request.code)))?;
        if let Some(row) = request.row
            && (item.quality != wanted || u32::try_from(item.file_index).ok() != Some(row))
        {
            return Err(format!("row {row} of {} is not eligible: the generator made quality {} row {}", String::from_utf8_lossy(&request.code).trim_end(), item.quality, item.file_index));
        }
        if let Some(plan) = request.sockets {
            apply_sockets(tables, &mut item, plan).map_err(|why| format!("{} {why}", String::from_utf8_lossy(&request.code).trim_end()))?;
        }
        Ok(item)
    }

    /// Put `item` in the first free backpack cells, or else on the ground next to the player.
    fn dev_place_item(&mut self, index: usize, landing: &Landing, item: Item) -> Result<PlacedItem, String> {
        match self.dev_place_backpack(index, &landing.picker, item) {
            Ok(placed) => Ok(placed),
            Err(item) => self.dev_drop_item(landing, item),
        }
    }

    /// Place `item` in the first free grid cell of the inventory page; the cursor and body stay as they are.
    fn dev_place_backpack(&mut self, index: usize, picker: &Picker, mut item: Item) -> Result<PlacedItem, Item> {
        let frame = self.game.frame;
        let Some(loot) = self.area.st.loot.as_mut() else { return Err(item) };
        let data = Arc::clone(&loot.data);
        let tables = &data.tables;
        let inventory = loot.inventory(index);
        let Some((width, height)) = inventory.page_grid(tables, picker.class_id, PAGE_INVENTORY) else { return Err(item) };
        let (width, height) = (usize::from(width), usize::from(height));
        let Some(row) = tables.item(item.class_id) else { return Err(item) };
        let cells = grid_cells(tables, inventory, width, height);
        let Some((x, y)) = find_grid_position(&cells, width, height, usize::from(row.inv_width()), usize::from(row.inv_height())) else { return Err(item) };
        item.mode = mode::CONTAINER;
        item.page = PAGE_INVENTORY;
        item.pos = (x as i32, y as i32);
        item.flags |= flag::RELOAD;
        let (guid, pos) = (item.guid, item.pos);
        let placed = item.clone();
        let mut unported = Vec::new();
        inventory.update_item_skill(tables, &data.skill_rules, picker.guid, true, &placed, &mut unported);
        inventory.items.push(item);
        inventory.class_id = Some(picker.class_id);
        inventory.upsert(guid, UPDATE_PUT_IN_CONTAINER);
        loot.unported.extend(unported);
        loot.refresh_item_and_fillers_replenish(&placed, frame);
        Ok(PlacedItem { guid, pos, backpack: true })
    }

    /// Drop `item` on the clear cell nearest the player.
    fn dev_drop_item(&mut self, landing: &Landing, item: Item) -> Result<PlacedItem, String> {
        let frame = self.game.frame;
        let guid = item.guid;
        let loot = self.area.st.loot.as_mut().ok_or("the world has no item tables")?;
        let spot = loot
            .find_best_spot(&self.area.st.map, Some(landing.room), landing.picker.pos)
            .ok_or_else(|| "no free cell next to the player".to_owned())?;
        loot.refresh_item_and_fillers_replenish(&item, frame);
        let pos = loot.drop_item_at(&mut self.area.st.map, None, item, spot, frame);
        loot.link_treasure(guid, Some(crate::egress::frame::link_mark(&self.game)));
        Ok(PlacedItem { guid, pos, backpack: false })
    }
}

fn unknown_item(code: [u8; 4]) -> String {
    format!("no item {:?} exists", String::from_utf8_lossy(&code).trim_end())
}

/// A socket count is capped by the base and its item level, a `sock` property value only by grid area and six.
fn apply_sockets(tables: &crate::item::tables::ItemTables, item: &mut Item, plan: SocketPlan) -> Result<(), &'static str> {
    if plan.property_id >= 0 {
        let row = tables.item(item.class_id).ok_or("has no base row")?;
        let area = i32::from(row.inv_width()) * i32::from(row.inv_height());
        let sockets = plan.property_value.min(area).min(MAX_SOCKETS as i32);
        if sockets > 0 {
            item.flags |= flag::SOCKETED;
            item.set(stat::ITEM_NUMSOCKETS, sockets);
        }
    } else if plan.socket_count > 0 {
        generate::set_socket_count(tables, item, i32::try_from(plan.socket_count).unwrap_or(i32::MAX));
    }
    if item.stat(stat::ITEM_NUMSOCKETS) == 0 {
        return Err("cannot hold sockets");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use d2_mod::{
        HookRegistry, LifecycleFrameTick, LifecycleFrameTickPayload, ModManager, ModManifest, ModNetSender, ModNetTarget, ModWorldBridge,
        OutboundModMessage, SessionPolicy,
    };

    use super::*;
    use crate::{
        builtins::{
            BuiltinConfigStore, register_all,
            dev_menu::{CATALOG_PATH, DevMenuHost, OP_REPLY, OP_SPAWN, PlayerProgress, STATUS_NOT_HOST, STATUS_OK, SpawnSpec, bind_dev_menu_host, make_code},
        },
    };
    use super::super::{DevOp, DevState, LiveDevHost};

    const HOST_SEAT: u32 = 1;
    const JOINER: u32 = 2;
    const CATALOG: &str = "#devmenu\t4\tabc\t133\nI\tU\thax\t7\t0\t0\tUnique Axe\nI\tS\tlrg\t5\t0\t4\tSet Shield\nI\tB\thax\t0\t-1\t3\tSocketed Axe\nK\tcrs\t2\tr01,r02\tKit\nL\t1\t0\t0\t0\tCamp\n";

    fn host(seat: Option<u32>) -> Arc<LiveDevHost> {
        let players = BTreeMap::from([(HOST_SEAT, PlayerProgress::default()), (JOINER, PlayerProgress::default())]);
        Arc::new(LiveDevHost { state: Mutex::new(DevState { seat, players, ops: Vec::new() }) })
    }

    fn plan(socket_count: u32, property_id: i32, property_value: i32) -> SocketPlan {
        SocketPlan { socket_count, property_id, property_value }
    }

    struct Bridge(SessionPolicy);

    impl ModWorldBridge for Bridge {
        fn query_monsters_and_corpses(&self) -> Result<Vec<d2_mod::WorldUnitSnapshot>, String> {
            Ok(Vec::new())
        }

        fn set_corpse_airborne(&self, _: u32, _: bool) -> Result<bool, String> {
            Ok(false)
        }

        fn land_corpse(&self, _: u32, _: i32, _: i32) -> Result<Option<(i32, i32)>, String> {
            Ok(None)
        }

        fn session_policy(&self) -> SessionPolicy {
            self.0
        }
    }

    struct Sender(Arc<Mutex<Vec<OutboundModMessage>>>);

    impl ModNetSender for Sender {
        fn channel_for_mod(&self, _: &str) -> Option<u16> {
            Some(1)
        }

        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push(OutboundModMessage { target, channel_id, payload: payload.to_vec() });
            Ok(())
        }
    }

    /// The real `dev-menu` builtin over `host`, as a player of `policy` games reaches it.
    struct Rig {
        manager: ModManager,
        hooks: Arc<HookRegistry>,
        sent: Arc<Mutex<Vec<OutboundModMessage>>>,
        host: Arc<LiveDevHost>,
        frame: u64,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        fn new(policy: SessionPolicy, host: Arc<LiveDevHost>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let catalog = dir.path().join(CATALOG_PATH);
            std::fs::create_dir_all(catalog.parent().unwrap()).unwrap();
            std::fs::write(catalog, CATALOG).unwrap();
            let manifest = ModManifest::parse_toml("id = 'dev'\nname = 'Dev'\nbuiltin_plugin = 'dev-menu'\n[config.dev-menu]\nenabled = true").unwrap();
            let store = BuiltinConfigStore::new();
            store.set("dev", manifest.config.clone());
            let hooks = Arc::new(HookRegistry::new());
            let mut manager = ModManager::new(Arc::clone(&hooks));
            manager.set_server_mode(true);
            register_all(manager.builtins_mut(), &store);
            let sent = Arc::new(Mutex::new(Vec::new()));
            manager.set_net_sender(Arc::new(Sender(Arc::clone(&sent))));
            manager.set_world_bridge(Arc::new(Bridge(policy)));
            manager.register_manifest(manifest, Some(dir.path().to_path_buf())).unwrap();
            manager.enable_all().unwrap();
            Self { manager, hooks, sent, host, frame: 0, _dir: dir }
        }

        /// Ask for spawn entry `index` of `kind` as `sender` and return the reply status.
        fn spawn(&mut self, sender: u32, kind: u8, index: u16) -> u8 {
            self.frame += 100;
            self.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: self.frame, dt_seconds: 0.04 });
            let before = self.sent.lock().unwrap().len();
            let payload = [&[OP_SPAWN, kind][..], &index.to_le_bytes()].concat();
            let _bound = bind_dev_menu_host(Arc::clone(&self.host) as Arc<dyn DevMenuHost>);
            self.manager.dispatch_net_message("dev", sender, 1, &payload).unwrap();
            let sent = self.sent.lock().unwrap();
            assert_eq!(sent.len(), before + 1);
            let reply = &sent[before].payload;
            assert_eq!((reply[0], reply[1]), (OP_REPLY, OP_SPAWN));
            reply[2]
        }
    }

    #[test]
    fn the_host_seat_queues_unique_set_socketed_and_kit_spawns() {
        for policy in [SessionPolicy::SinglePlayer, SessionPolicy::LanHost] {
            let mut rig = Rig::new(policy, host(Some(HOST_SEAT)));
            assert_eq!(rig.spawn(HOST_SEAT, 0, 0), STATUS_OK, "{policy:?}");
            assert_eq!(rig.spawn(HOST_SEAT, 0, 1), STATUS_OK, "{policy:?}");
            assert_eq!(rig.spawn(HOST_SEAT, 0, 2), STATUS_OK, "{policy:?}");
            assert_eq!(rig.spawn(HOST_SEAT, 1, 0), STATUS_OK, "{policy:?}");
            let ops = rig.host.take_ops();
            let code = |text: &[u8; 3]| make_code(text).to_le_bytes();
            assert_eq!(
                ops,
                [
                    DevOp::Spawn { player: HOST_SEAT, code: code(b"hax"), quality: 7, row: Some(0), sockets: None },
                    DevOp::Spawn { player: HOST_SEAT, code: code(b"lrg"), quality: 5, row: Some(0), sockets: Some(plan(0, 133, 4)) },
                    DevOp::Spawn { player: HOST_SEAT, code: code(b"hax"), quality: 2, row: None, sockets: Some(plan(3, -1, 0)) },
                    DevOp::SpawnKit { player: HOST_SEAT, base: code(b"crs"), sockets: 2, runes: vec![code(b"r01"), code(b"r02")] },
                ],
                "{policy:?}"
            );
        }
    }

    #[test]
    fn a_lan_joiner_and_a_server_managed_game_are_refused() {
        let mut lan = Rig::new(SessionPolicy::LanHost, host(Some(HOST_SEAT)));
        for (kind, index) in [(0, 0), (0, 1), (0, 2), (1, 0)] {
            assert_eq!(lan.spawn(JOINER, kind, index), STATUS_NOT_HOST);
        }
        assert!(lan.host.take_ops().is_empty());
        let mut managed = Rig::new(SessionPolicy::ServerManaged, host(None));
        for seat in [HOST_SEAT, JOINER] {
            assert_ne!(managed.spawn(seat, 1, 0), STATUS_OK);
        }
        assert!(managed.host.take_ops().is_empty());
    }

    #[test]
    fn the_host_refuses_what_it_cannot_make() {
        let host = host(Some(HOST_SEAT));
        let item = |quality, row| SpawnSpec::Item { code: 1, quality, row, sockets: SocketPlan { socket_count: 0, property_id: -1, property_value: 0 } };
        assert!(host.spawn_item(HOST_SEAT, &item(300, -1)).is_err());
        assert!(host.spawn_item(9, &item(2, -1)).is_err());
        assert!(host.spawn_item(HOST_SEAT, &SpawnSpec::Runeword { base: 1, sockets: 7, runes: Vec::new() }).is_err());
        assert!(host.spawn_item(HOST_SEAT, &SpawnSpec::Runeword { base: 1, sockets: 6, runes: vec![2; 7] }).is_err());
        assert!(host.take_ops().is_empty());
        host.spawn_item(HOST_SEAT, &item(2, -1)).unwrap();
        assert_eq!(host.take_ops(), [DevOp::Spawn { player: HOST_SEAT, code: 1u32.to_le_bytes(), quality: 2, row: None, sockets: None }]);
    }
}

#[cfg(test)]
mod world_tests {
    use d2_mod::SessionPolicy;

    use super::*;
    use crate::{
        character::live_world::{
            DebugCommand, DebugReply, DebugValue, Peer,
            quest_admission_tests::{admit, load, save},
        },
        data_source::DataRoot,
        item::item_save_replenish_tests::installed,
    };

    fn world() -> (LiveWorld, Peer) {
        let (_, tables) = installed();
        let host = load(&tables, "Host", &save(&tables, "Host", b"JM\0\0"), 1).1;
        let data = std::path::PathBuf::from(std::env::var_os("D2_SERVER_TEST_DATA").unwrap());
        let mut world = LiveWorld::create(&DataRoot::legacy(&data), &host, 1).unwrap();
        world.set_session_policy(SessionPolicy::SinglePlayer);
        let peer = admit(&mut world, &host);
        (world, peer)
    }

    fn number(reply: &DebugReply, key: &str) -> i64 {
        match reply.iter().find(|(name, _)| *name == key) {
            Some((_, DebugValue::Number(value))) => *value,
            other => panic!("{key} is {other:?}"),
        }
    }

    fn spawn(world: &mut LiveWorld, peer: Peer, code: &[u8; 4], quality: u8, row: Option<u32>, sockets: Option<SocketPlan>) -> Result<DebugReply, String> {
        world.debug_command(peer, &DebugCommand::SpawnItem { code: *code, quality, level: 0, row, sockets })
    }

    fn ground(world: &LiveWorld, guid: i64) -> Item {
        let loot = world.area.st.loot.as_ref().unwrap();
        loot.items.iter().find(|ground| i64::from(ground.item.guid) == guid).expect("the item is on the ground").item.clone()
    }

    #[test]
    #[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
    fn explicit_unique_and_set_rows_are_made() {
        let (mut world, peer) = world();
        for _ in 0..2 {
            let reply = spawn(&mut world, peer, b"hax ", 7, Some(0), None).unwrap();
            let item = ground(&world, number(&reply, "guid"));
            assert_eq!((i32::from(item.quality), item.file_index), (quality::UNIQUE, 0));
        }
        let reply = spawn(&mut world, peer, b"lrg ", 5, Some(0), None).unwrap();
        let item = ground(&world, number(&reply, "guid"));
        assert_eq!((i32::from(item.quality), item.file_index), (quality::SET, 0));
        assert!(spawn(&mut world, peer, b"hax ", 7, Some(0xFFFF), None).is_err());
        assert!(spawn(&mut world, peer, b"hax ", 2, Some(0), None).is_err());
    }

    #[test]
    #[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
    fn a_three_socket_base_has_three_sockets() {
        let (mut world, peer) = world();
        let sockets = SocketPlan { socket_count: 3, property_id: -1, property_value: 0 };
        let reply = spawn(&mut world, peer, b"lsd ", 2, None, Some(sockets)).unwrap();
        let item = ground(&world, number(&reply, "guid"));
        assert_eq!(item.stat(stat::ITEM_NUMSOCKETS), 3);
        assert_ne!(item.flags & flag::SOCKETED, 0);
        assert!(spawn(&mut world, peer, b"gld ", 2, None, Some(sockets)).is_err());
    }

    #[test]
    #[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
    fn a_runeword_kit_fills_the_backpack_then_the_ground() {
        let (mut world, peer) = world();
        let index = world.index(peer).unwrap();
        let kit = DebugCommand::SpawnRunewordKit { base: *b"crs ", sockets: 2, runes: vec![*b"r01 ", *b"r02 "] };
        let first = world.debug_command(peer, &kit).unwrap();
        assert_eq!((number(&first, "count"), number(&first, "backpack"), number(&first, "ground")), (3, 3, 0));
        let inventory = world.area.st.loot.as_mut().unwrap().inventory(index);
        let base = inventory.items.iter().find(|item| i64::from(item.guid) == number(&first, "guid")).unwrap();
        assert_eq!(base.stat(stat::ITEM_NUMSOCKETS), 2);
        assert_eq!(inventory.items.iter().filter(|item| item.mode == mode::CONTAINER && item.page == PAGE_INVENTORY).count(), 3);

        let mut dropped = 0;
        for _ in 0..40 {
            let reply = world.debug_command(peer, &kit).unwrap();
            assert_eq!(number(&reply, "count"), 3);
            dropped += number(&reply, "ground");
            if dropped > 0 {
                break;
            }
        }
        assert!(dropped > 0, "a full backpack sends the rest of the kit to the ground");
        let unknown = DebugCommand::SpawnRunewordKit { base: *b"crs ", sockets: 2, runes: vec![*b"zzzz"] };
        assert!(world.debug_command(peer, &unknown).is_err());
    }
}
