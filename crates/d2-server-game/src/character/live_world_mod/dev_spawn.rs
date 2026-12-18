//! Dev menu item spawns: explicit unique and set rows, sockets and runeword kits.

use std::sync::Arc;

use crate::{
    builtins::dev_menu::SocketPlan,
    item::{
        affix::CTX_FORCE_NAMED_ROW,
        cube::PAGE_CUBE,
        drop::quality,
        generate::{self, Item, PAGE_NONE, flag, mode, stat},
        ground::Loot,
        pickup::{Inventory, PAGE_INVENTORY, Picker, UPDATE_PUT_IN_CONTAINER, find_grid_position, grid_cells, page_cells, stored_item_applies},
        save::PAGE_STASH,
        tables::ItemTables,
    },
};

use super::super::LiveWorld;

/// The item level a socket request takes when the caller names none, so no level gate refuses it.
const EXPLICIT_REQUEST_LEVEL: i32 = 99;
/// Highest item level encodable in the seven-bit `.d2s` item level field.
const FORCED_ROW_ITEM_LEVEL: i32 = 127;
/// Horadric Cube item code (`"box "`).
const CUBE_CODE: u32 = u32::from_le_bytes(*b"box ");
/// Most sockets an item holds.
pub(super) const MAX_SOCKETS: u32 = 6;

/// One item the dev menu asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItemRequest {
    pub(crate) code: [u8; 4],
    pub(crate) quality: u8,
    /// Item level; 0 takes the area monster level, [`EXPLICIT_REQUEST_LEVEL`] for sockets, or [`FORCED_ROW_ITEM_LEVEL`] for a named row.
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
    pub(crate) page: u8,
    pub(crate) backpack: bool,
}

impl PlacedItem {
    pub(crate) fn container_name(&self) -> &'static str {
        match self.page {
            PAGE_INVENTORY => "backpack",
            PAGE_CUBE => "Horadric Cube",
            PAGE_STASH => "personal stash",
            _ => "ground",
        }
    }
}

pub(crate) fn container_summary(items: &[PlacedItem]) -> String {
    let mut names = Vec::new();
    for item in items {
        let name = item.container_name();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    match names.as_slice() {
        [] => "backpack".to_owned(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    }
}

/// Where a spawn lands: the player's picker inputs and the room they stand in.
struct Landing {
    picker: Picker,
    room: u32,
}

struct ContainerGrid {
    page: u8,
    width: usize,
    height: usize,
    cells: Vec<bool>,
}

impl ContainerGrid {
    fn claim(&mut self, w: usize, h: usize) -> Option<(usize, usize)> {
        let (x, y) = find_grid_position(&self.cells, self.width, self.height, w, h)?;
        for cy in y..y + h {
            for cx in x..x + w {
                self.cells[cy * self.width + cx] = true;
            }
        }
        Some((x, y))
    }
}

fn player_owns_cube(inventory: &Inventory) -> bool {
    inventory.items.iter().any(|item| {
        item.code == CUBE_CODE
            && (item.mode == mode::EQUIPMENT
                || (item.mode == mode::CONTAINER && matches!(item.page, PAGE_INVENTORY | PAGE_CUBE | PAGE_STASH)))
    })
}

fn container_grids(tables: &ItemTables, inventory: &Inventory, class_id: i32) -> Vec<ContainerGrid> {
    let mut pages = Vec::with_capacity(3);
    pages.push(PAGE_INVENTORY);
    if player_owns_cube(inventory) {
        pages.push(PAGE_CUBE);
    }
    pages.push(PAGE_STASH);
    pages
        .into_iter()
        .filter_map(|page| {
            let (width, height) = inventory.page_grid(tables, class_id, page)?;
            let (width, height) = (usize::from(width), usize::from(height));
            if width == 0 || height == 0 {
                return None;
            }
            let cells = page_cells(tables, inventory, page, width, height);
            Some(ContainerGrid { page, width, height, cells })
        })
        .collect()
}

fn plan_container_slots(
    tables: &ItemTables,
    inventory: &Inventory,
    class_id: i32,
    codes: &[[u8; 4]],
    no_room: &str,
) -> Result<Vec<(u8, (i32, i32))>, String> {
    let mut grids = container_grids(tables, inventory, class_id);
    let mut slots = Vec::with_capacity(codes.len());
    for &raw_code in codes {
        let code = u32::from_le_bytes(raw_code);
        let item_class = tables.class_from_code(code).ok_or_else(|| unknown_item(raw_code))?;
        let row = tables.item(item_class).ok_or_else(|| unknown_item(raw_code))?;
        let (w, h) = (usize::from(row.inv_width()), usize::from(row.inv_height()));
        let mut found = None;
        for grid in &mut grids {
            if grid.page == PAGE_CUBE && code == CUBE_CODE {
                continue;
            }
            if let Some((x, y)) = grid.claim(w, h) {
                found = Some((grid.page, (x as i32, y as i32)));
                break;
            }
        }
        let Some(slot) = found else { return Err(no_room.to_owned()) };
        slots.push(slot);
    }
    Ok(slots)
}

fn create_dev_item(loot: &mut Loot, request: &ItemRequest, level: i32, pos: (i32, i32), expansion: bool, difficulty: u8) -> Result<Item, String> {
    let data = Arc::clone(&loot.data);
    let tables = &data.tables;
    let code = u32::from_le_bytes(request.code);
    let class_id = tables.class_from_code(code).ok_or_else(|| unknown_item(request.code))?;
    let wanted = i32::from(request.quality).max(quality::NORMAL);
    let named = request.row.is_some();
    if named && wanted != quality::UNIQUE && wanted != quality::SET {
        return Err("a unique or set row needs a unique or set quality".to_owned());
    }
    let file_index = request.row.map_or(-1, |row| i32::try_from(row).map_or(i32::MAX, |row| row.saturating_add(1)));
    let drop_flags = if named { CTX_FORCE_NAMED_ROW as i32 } else { 0 };
    // Named dev spawns use Hell difficulty so Hell-only bases also pass base drop rules.
    let drop_difficulty = if named { 2 } else { difficulty };
    let ctx = generate::drop_context(class_id, wanted, file_index, drop_flags, -1, level, pos, expansion, drop_difficulty);
    let mut item = loot.generate_ground_item(&ctx).ok_or_else(|| format!("no item {:?} was created", String::from_utf8_lossy(&request.code)))?;
    if let Some(row) = request.row
        && (item.quality != wanted || u32::try_from(item.file_index).ok() != Some(row))
    {
        return Err(format!("row {row} of {} is not eligible: the generator made quality {} row {}", String::from_utf8_lossy(&request.code).trim_end(), item.quality, item.file_index));
    }
    item.item_level = item.item_level.clamp(1, FORCED_ROW_ITEM_LEVEL);
    if let Some(plan) = request.sockets {
        apply_sockets(tables, &mut item, plan).map_err(|why| format!("{} {why}", String::from_utf8_lossy(&request.code).trim_end()))?;
    }
    item.flags |= flag::IDENTIFIED;
    Ok(item)
}

fn insert_dev_item_in_container(loot: &mut Loot, index: usize, picker: &Picker, frame: u32, mut item: Item, page: u8, pos: (i32, i32)) -> PlacedItem {
    let data = Arc::clone(&loot.data);
    let tables = &data.tables;
    for &step in &item.unported {
        loot.unported.push((item.guid, step));
    }
    item.unported.clear();
    let size = tables.item(item.class_id).map_or((1, 1), |row| (i32::from(row.inv_width()), i32::from(row.inv_height())));
    item.mode = mode::CONTAINER;
    item.page = page;
    item.pos = pos;
    item.body_loc = 0;
    item.flags |= flag::IDENTIFIED | flag::RELOAD;
    item.flags &= !flag::DISABLED;
    let guid = item.guid;
    let placed = item.clone();
    let inventory = loot.inventory(index);
    let mut unported = Vec::new();
    if stored_item_applies(tables, page, pos, size) {
        inventory.update_item_skill(tables, &data.skill_rules, picker.guid, true, &placed, &mut unported);
    }
    inventory.items.push(item);
    inventory.class_id = Some(picker.class_id);
    inventory.upsert(guid, UPDATE_PUT_IN_CONTAINER);
    loot.unported.extend(unported);
    loot.refresh_item_and_fillers_replenish(&placed, frame);
    PlacedItem { guid, pos, page, backpack: page == PAGE_INVENTORY }
}

#[allow(clippy::too_many_arguments)]
fn spawn_to_containers(
    loot: &mut Loot,
    index: usize,
    picker: &Picker,
    frame: u32,
    expansion: bool,
    difficulty: u8,
    request: &ItemRequest,
    level: i32,
) -> Result<PlacedItem, String> {
    if loot.inventory(index).storage_locked() {
        return Err("cannot spawn while trading".to_owned());
    }
    let data = Arc::clone(&loot.data);
    let tables = &data.tables;
    let wanted = i32::from(request.quality).max(quality::NORMAL);
    if request.row.is_some() && wanted != quality::UNIQUE && wanted != quality::SET {
        return Err("a unique or set row needs a unique or set quality".to_owned());
    }
    let slots = plan_container_slots(
        tables,
        loot.inventory(index),
        picker.class_id,
        std::slice::from_ref(&request.code),
        "no room in backpack, Horadric Cube, or personal stash",
    )?;
    let (page, pos) = slots[0];
    let item = create_dev_item(loot, request, level, picker.pos, expansion, difficulty)?;
    Ok(insert_dev_item_in_container(loot, index, picker, frame, item, page, pos))
}

#[allow(clippy::too_many_arguments)]
fn spawn_runeword_kit_to_containers(
    loot: &mut Loot,
    index: usize,
    picker: &Picker,
    frame: u32,
    expansion: bool,
    difficulty: u8,
    requests: &[ItemRequest],
    levels: &[i32],
) -> Result<Vec<PlacedItem>, String> {
    if loot.inventory(index).storage_locked() {
        return Err("cannot spawn while trading".to_owned());
    }
    let data = Arc::clone(&loot.data);
    let tables = &data.tables;
    let codes: Vec<[u8; 4]> = requests.iter().map(|request| request.code).collect();
    let slots = plan_container_slots(
        tables,
        loot.inventory(index),
        picker.class_id,
        &codes,
        "no room in backpack, Horadric Cube, or personal stash for the full runeword kit",
    )?;
    let mut items = Vec::with_capacity(requests.len());
    for (request, &level) in requests.iter().zip(levels) {
        items.push(create_dev_item(loot, request, level, picker.pos, expansion, difficulty)?);
    }
    let mut placed = Vec::with_capacity(items.len());
    for (item, (page, pos)) in items.into_iter().zip(slots) {
        placed.push(insert_dev_item_in_container(loot, index, picker, frame, item, page, pos));
    }
    Ok(placed)
}

impl LiveWorld {
    /// Create `request` and place it directly into backpack, Horadric Cube, or personal stash (never the ground).
    pub(crate) fn dev_spawn_to_containers(&mut self, index: usize, request: &ItemRequest) -> Result<PlacedItem, String> {
        let landing = self.dev_landing(index)?;
        let level = self.dev_item_level(&landing, request);
        let (frame, expansion, difficulty) = (self.game.frame, self.area.st.rules.expansion, self.area.st.rules.difficulty);
        let Some((unit, before, before_charges)) = self.area.begin_item_op(&self.game, index) else {
            return Err("the player cannot receive items right now".to_owned());
        };
        let result = {
            let loot = self.area.st.loot.as_mut().ok_or("the world has no item tables")?;
            spawn_to_containers(loot, index, &landing.picker, frame, expansion, difficulty, request, level)
        };
        if result.is_ok() {
            self.area.end_item_op(&mut self.game, index, unit, &before, &before_charges);
        }
        result
    }

    /// Atomically place a runeword kit across backpack, Horadric Cube, and personal stash, creating nothing if any piece does not fit.
    pub(crate) fn dev_spawn_runeword_kit_to_containers(&mut self, index: usize, base: [u8; 4], sockets: u32, runes: &[[u8; 4]]) -> Result<Vec<PlacedItem>, String> {
        if sockets > MAX_SOCKETS || runes.len() > MAX_SOCKETS as usize {
            return Err(format!("a kit holds at most {MAX_SOCKETS} sockets and runes"));
        }
        let landing = self.dev_landing(index)?;
        let normal = u8::try_from(quality::NORMAL).unwrap_or(2);
        let plan = (sockets > 0).then_some(SocketPlan { socket_count: sockets, property_id: -1, property_value: 0 });
        let requests: Vec<ItemRequest> = std::iter::once(ItemRequest { code: base, quality: normal, level: 0, row: None, sockets: plan })
            .chain(runes.iter().map(|&code| ItemRequest { code, quality: normal, level: 0, row: None, sockets: None }))
            .collect();
        let levels: Vec<i32> = requests.iter().map(|request| self.dev_item_level(&landing, request)).collect();
        let (frame, expansion, difficulty) = (self.game.frame, self.area.st.rules.expansion, self.area.st.rules.difficulty);
        let Some((unit, before, before_charges)) = self.area.begin_item_op(&self.game, index) else {
            return Err("the player cannot receive items right now".to_owned());
        };
        let result = {
            let loot = self.area.st.loot.as_mut().ok_or("the world has no item tables")?;
            spawn_runeword_kit_to_containers(loot, index, &landing.picker, frame, expansion, difficulty, &requests, &levels)
        };
        if result.is_ok() {
            self.area.end_item_op(&mut self.game, index, unit, &before, &before_charges);
        }
        result
    }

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

    fn dev_item_level(&self, landing: &Landing, request: &ItemRequest) -> i32 {
        if request.level > 0 {
            return request.level;
        }
        if request.row.is_some() {
            return FORCED_ROW_ITEM_LEVEL;
        }
        if request.sockets.is_some() {
            return EXPLICIT_REQUEST_LEVEL;
        }
        let rules = &self.area.st.rules;
        let level_id = self
            .act_of_global_room(landing.room as usize)
            .and_then(|act| self.acts[usize::from(act)].as_ref())
            .map(|slot| (&slot.world, slot.world.local_room(landing.room as usize).map_or(1, |room| slot.world.rooms[room].level)));
        level_id.map_or(1, |(world, level)| world.population.monster_level_for_difficulty(level, rules.difficulty, rules.expansion).max(1))
    }

    fn dev_create_item(&mut self, request: &ItemRequest, level: i32, pos: (i32, i32)) -> Result<Item, String> {
        let (expansion, difficulty) = (self.area.st.rules.expansion, self.area.st.rules.difficulty);
        let loot = self.area.st.loot.as_mut().ok_or("the world has no item tables")?;
        create_dev_item(loot, request, level, pos, expansion, difficulty)
    }

    /// Put `item` in the first free backpack cells, or else on the ground next to the player.
    fn dev_place_item(&mut self, index: usize, landing: &Landing, item: Item) -> Result<PlacedItem, String> {
        match self.dev_place_backpack(index, &landing.picker, item) {
            Ok(placed) => Ok(placed),
            Err(item) => self.dev_drop_item(landing, item),
        }
    }

    /// Place `item` in the first free grid cell of the inventory page; the cursor and body stay as they are.
    fn dev_place_backpack(&mut self, index: usize, picker: &Picker, item: Item) -> Result<PlacedItem, Item> {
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
        Ok(insert_dev_item_in_container(loot, index, picker, frame, item, PAGE_INVENTORY, (x as i32, y as i32)))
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
        Ok(PlacedItem { guid, pos, page: PAGE_NONE, backpack: false })
    }
}

fn unknown_item(code: [u8; 4]) -> String {
    format!("no item {:?} exists", String::from_utf8_lossy(&code).trim_end())
}

/// A socket count is capped by the base and its item level, a `sock` property value only by grid area and six.
fn apply_sockets(tables: &ItemTables, item: &mut Item, plan: SocketPlan) -> Result<(), &'static str> {
    if plan.property_id >= 0 {
        let row = tables.item(item.class_id).ok_or("has no base row")?;
        let area = i32::from(row.inv_width()) * i32::from(row.inv_height());
        let sockets = plan.property_value.max(item.stat(stat::ITEM_NUMSOCKETS)).min(area).min(MAX_SOCKETS as i32);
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
mod container_and_spawn_tests {
    use super::*;
    use crate::item::{
        affix::set_test_native_drop_conditions,
        ground::LootData,
        inventory_grid::{InventoryGrids, Layout},
        pickup::NO_PARTY,
        serialize::serialize_item_save,
        tables::{
            ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTables, ItemTypeRow, NamedItem, PROPERTIES_STRIDE, PropertyRow, SETITEMS_STRIDE, SetDef,
            StatSave, UNIQUEITEMS_STRIDE, item_type,
        },
    };

    const STAT_OSKILL: u32 = 97;
    const PROP_OSKILL: i32 = 1;
    const PROP_SOCK: i32 = 2;

    fn picker() -> Picker {
        Picker {
            guid: 1,
            pos: (10, 10),
            room: Some(1),
            level: 99,
            class_id: 0,
            expansion: true,
            strength: 200,
            dexterity: 200,
            weapon_req_percent: 0,
            quest_record: Vec::new(),
            world_busy: false,
            alive: true,
            party_id: NO_PARTY,
            party: Vec::new(),
        }
    }

    fn grid_binary(backpack: (u8, u8), cube: (u8, u8), stash: (u8, u8)) -> Vec<u8> {
        let count = 30u8;
        let mut bytes = vec![0; 4 + usize::from(count) * 0xf0];
        bytes[..4].copy_from_slice(&u32::from(count).to_le_bytes());
        let set_row = |buf: &mut [u8], row: usize, dims: (u8, u8)| {
            let at = 0x14 + row * 0xf0;
            buf[at..at + 2].copy_from_slice(&[dims.0, dims.1]);
        };
        set_row(&mut bytes, 0, backpack);
        set_row(&mut bytes, 9, cube);
        set_row(&mut bytes, 10, stash);
        bytes
    }

    fn write_prop(row: &mut [u8], at: usize, code: i32, param: i32, min: i32, max: i32) {
        row[at..at + 4].copy_from_slice(&code.to_le_bytes());
        row[at + 4..at + 8].copy_from_slice(&param.to_le_bytes());
        row[at + 8..at + 12].copy_from_slice(&min.to_le_bytes());
        row[at + 12..at + 16].copy_from_slice(&max.to_le_bytes());
    }

    fn synthetic_loot(backpack: (u8, u8), cube: (u8, u8), stash: (u8, u8)) -> Loot {
        let mut types = vec![ItemTypeRow(vec![0; ITEMTYPES_STRIDE]); 64];
        for row in &mut types {
            row.0[0x21] = 0xFF;
        }
        types[item_type::WEAPON as usize].0[0x1A..0x1D].copy_from_slice(&[3, 4, 6]);
        types[item_type::ARMOR as usize].0[4..6].copy_from_slice(&(item_type::ANY_ARMOR as i16).to_le_bytes());
        types[item_type::ARMOR as usize].0[0x1A..0x1D].copy_from_slice(&[2, 3, 4]);

        let make_base = |code: &[u8; 4], ty: i16, w: u8, h: u8, sockets: u8| {
            let mut row = ItemRow(vec![0; ITEMS_STRIDE]);
            row.0[0x80..0x84].copy_from_slice(code);
            row.0[0x10F] = w;
            row.0[0x110] = h;
            row.0[0x11E..0x120].copy_from_slice(&ty.to_le_bytes());
            row.0[0x137] = u8::from(sockets > 0);
            row.0[0x138] = sockets;
            row
        };
        let bases = vec![
            make_base(b"sw2 ", item_type::WEAPON as i16, 2, 2, 6),
            make_base(b"ar2 ", item_type::ARMOR as i16, 2, 3, 6),
            make_base(b"r01 ", item_type::MISCELLANEOUS as i16, 1, 1, 0),
            make_base(b"r02 ", item_type::MISCELLANEOUS as i16, 1, 1, 0),
            make_base(b"box ", item_type::MISCELLANEOUS as i16, 2, 2, 0),
            make_base(b"cm1 ", item_type::CHARM as i16, 1, 1, 0),
            make_base(b"jw1 ", item_type::MISCELLANEOUS as i16, 1, 1, 0),
            make_base(b"dag ", item_type::WEAPON as i16, 1, 2, 6),
        ];
        let mut tables = ItemTables::synthetic(bases, types, Vec::new());
        tables.inventory_grids = InventoryGrids::from_bin(&grid_binary(backpack, cube, stash), Layout::Native).unwrap();
        tables.stat_save = vec![StatSave { save_bits: 10, save_param_bits: 16, ..Default::default() }; 200];

        let mut props = vec![PropertyRow(vec![0; PROPERTIES_STRIDE]); 3];
        props[PROP_OSKILL as usize].0[0x18] = 22;
        props[PROP_OSKILL as usize].0[0x20..0x22].copy_from_slice(&(STAT_OSKILL as u16).to_le_bytes());
        props[PROP_SOCK as usize].0[0x18] = 14;
        tables.affix.properties = props;

        let make_unique = |name: &[u8], code: &[u8; 4], spawnable: bool, lvl: i16, prop: Option<(i32, i32, i32)>| {
            let mut row = vec![0; UNIQUEITEMS_STRIDE];
            row[0x2C] = u8::from(spawnable);
            row[0x30] = 1;
            row[0x34..0x36].copy_from_slice(&lvl.to_le_bytes());
            if let Some((code_id, param, value)) = prop {
                write_prop(&mut row, 0x8C, code_id, param, value, value);
            }
            NamedItem { name: name.to_vec(), code: u32::from_le_bytes(*code), row }
        };
        tables.uniques = vec![
            make_unique(b"Tier Unique", b"sw2 ", true, 120, None),
            make_unique(b"Hell Unique", b"sw2 ", true, 85, None),
            make_unique(b"Retired Charm", b"cm1 ", false, 105, None),
            make_unique(b"Skill Jewel", b"jw1 ", true, 110, Some((PROP_OSKILL, 12, 4))),
            make_unique(b"Skill Jewel", b"jw1 ", true, 110, Some((PROP_OSKILL, 55, 6))),
            make_unique(b"Socketed Armor", b"ar2 ", true, 90, Some((PROP_SOCK, 0, 5))),
        ];

        let mut set_row = vec![0; SETITEMS_STRIDE];
        set_row[0x24] = 1;
        set_row[0x2C..0x2E].copy_from_slice(&0x001Du16.to_le_bytes());
        set_row[0x30..0x32].copy_from_slice(&200i16.to_le_bytes());
        set_row[0x34] = 1;
        tables.sets = vec![NamedItem { name: b"High Level Set".to_vec(), code: u32::from_le_bytes(*b"sw2 "), row: set_row }];
        tables.set_defs = vec![SetDef { version: 100, ..Default::default() }; 0x20];
        set_test_native_drop_conditions(&mut tables, &[1], &[0]);

        let mut loot = Loot::new(Arc::new(LootData::new(tables)), 77);
        loot.inventory(0).expansion = true;
        loot.inventory(0).native = true;
        loot
    }

    fn add_owned_cube(loot: &mut Loot, page: u8, mode_val: u8) {
        let req = ItemRequest { code: *b"box ", quality: 2, level: 1, row: None, sockets: None };
        let mut cube = create_dev_item(loot, &req, 1, (0, 0), true, 0).unwrap();
        cube.mode = mode_val;
        cube.page = page;
        cube.pos = (0, 0);
        loot.inventory(0).items.push(cube);
    }

    #[test]
    fn container_priority_skips_unowned_cube_uses_owned_cube_forbids_nested_cube_and_refuses_when_full() {
        let picker = picker();
        let rune = ItemRequest { code: *b"r01 ", quality: 2, level: 1, row: None, sockets: None };
        let cube_req = ItemRequest { code: *b"box ", quality: 2, level: 1, row: None, sockets: None };

        // Without owning a Horadric Cube, full backpack skips Cube and goes straight to personal stash.
        let mut loot = synthetic_loot((1, 1), (2, 2), (1, 1));
        let first = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &rune, 1).unwrap();
        assert_eq!((first.page, first.backpack, first.container_name()), (PAGE_INVENTORY, true, "backpack"));
        let second = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &rune, 1).unwrap();
        assert_eq!((second.page, second.backpack, second.container_name()), (PAGE_STASH, false, "personal stash"));
        let before_items = loot.inventory(0).items.len();
        let err = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &rune, 1).unwrap_err();
        assert_eq!(err, "no room in backpack, Horadric Cube, or personal stash");
        assert_eq!(loot.inventory(0).items.len(), before_items);
        assert!(loot.items.is_empty(), "refused dev spawn must never drop on the ground");

        // With an owned Cube in backpack/stash/equipment, priority is Backpack -> Cube -> Personal Stash -> Refused.
        let mut loot = synthetic_loot((2, 2), (1, 1), (1, 1));
        add_owned_cube(&mut loot, PAGE_INVENTORY, mode::CONTAINER);
        let in_cube = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &rune, 1).unwrap();
        assert_eq!((in_cube.page, in_cube.backpack, in_cube.container_name()), (PAGE_CUBE, false, "Horadric Cube"));
        let in_stash = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &rune, 1).unwrap();
        assert_eq!((in_stash.page, in_stash.backpack, in_stash.container_name()), (PAGE_STASH, false, "personal stash"));
        let before = loot.inventory(0).items.len();
        assert!(spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &rune, 1).is_err());
        assert_eq!(loot.inventory(0).items.len(), before);
        assert!(loot.items.is_empty());

        // Client sync queues UPDATE_PUT_IN_CONTAINER for each placed item and every item serializes for .d2s save.
        let tables = Arc::clone(&loot.data);
        for placed in [in_cube, in_stash] {
            assert!(loot.inventory(0).updates.contains(&(placed.guid, UPDATE_PUT_IN_CONTAINER)));
            let item = loot.inventory(0).items.iter().find(|it| it.guid == placed.guid).unwrap();
            assert_ne!(item.flags & flag::IDENTIFIED, 0);
            assert!(serialize_item_save(&tables.tables, item).is_some());
        }

        // Spawning a Horadric Cube (`box `) never nests inside `PAGE_CUBE`, falling through to personal stash instead.
        let mut loot = synthetic_loot((2, 2), (2, 2), (2, 2));
        add_owned_cube(&mut loot, PAGE_INVENTORY, mode::CONTAINER);
        let placed_cube = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &cube_req, 1).unwrap();
        assert_eq!(placed_cube.page, PAGE_STASH);
    }

    #[test]
    fn atomic_runeword_kit_spans_containers_and_creates_zero_items_when_last_rune_does_not_fit() {
        let picker = picker();
        let kit_requests = [
            ItemRequest { code: *b"sw2 ", quality: 2, level: 0, row: None, sockets: Some(SocketPlan { socket_count: 3, property_id: -1, property_value: 0 }) },
            ItemRequest { code: *b"r01 ", quality: 2, level: 0, row: None, sockets: None },
            ItemRequest { code: *b"r02 ", quality: 2, level: 0, row: None, sockets: None },
        ];
        let levels = [EXPLICIT_REQUEST_LEVEL, 1, 1];

        // Backpack holds the 2x2 base, Cube (owned in stash) holds rune 1, personal stash holds rune 2.
        let mut loot = synthetic_loot((2, 2), (1, 1), (3, 2));
        add_owned_cube(&mut loot, PAGE_STASH, mode::CONTAINER);
        let placed = spawn_runeword_kit_to_containers(&mut loot, 0, &picker, 10, true, 0, &kit_requests, &levels).unwrap();
        assert_eq!(placed.len(), 3);
        assert_eq!((placed[0].page, placed[1].page, placed[2].page), (PAGE_INVENTORY, PAGE_CUBE, PAGE_STASH));
        assert_eq!(container_summary(&placed), "backpack, Horadric Cube, and personal stash");
        let base_item = loot.inventory(0).items.iter().find(|it| it.guid == placed[0].guid).unwrap();
        assert_eq!(base_item.stat(stat::ITEM_NUMSOCKETS), 3);
        assert_ne!(base_item.flags & flag::SOCKETED, 0);
        for p in &placed {
            let item = loot.inventory(0).items.iter().find(|it| it.guid == p.guid).unwrap();
            assert_ne!(item.flags & flag::IDENTIFIED, 0);
            assert!(loot.inventory(0).updates.contains(&(p.guid, UPDATE_PUT_IN_CONTAINER)));
        }

        // When only base + 1 rune fit (last rune has no room), ZERO items are created or queued.
        let mut tight = synthetic_loot((2, 2), (1, 1), (1, 1));
        let err = spawn_runeword_kit_to_containers(&mut tight, 0, &picker, 10, true, 0, &kit_requests, &levels).unwrap_err();
        assert_eq!(err, "no room in backpack, Horadric Cube, or personal stash for the full runeword kit");
        assert!(tight.inventory(0).items.is_empty());
        assert!(tight.inventory(0).updates.is_empty());
        assert!(tight.items.is_empty());
    }

    #[test]
    fn sockets_follow_base_area_and_unique_fixed_socket_rules() {
        let picker = picker();
        let mut loot = synthetic_loot((10, 10), (3, 4), (10, 10));

        // 1x2 weapon with gemsockets=6 is capped by grid area (2).
        let dag_req = ItemRequest {
            code: *b"dag ",
            quality: 2,
            level: 0,
            row: None,
            sockets: Some(SocketPlan { socket_count: 6, property_id: -1, property_value: 0 }),
        };
        let placed = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &dag_req, EXPLICIT_REQUEST_LEVEL).unwrap();
        let dag = loot.inventory(0).items.iter().find(|it| it.guid == placed.guid).unwrap();
        assert_eq!(dag.stat(stat::ITEM_NUMSOCKETS), 2);
        assert_ne!(dag.flags & (flag::SOCKETED | flag::IDENTIFIED), 0);

        // Unique armor (base type max_sock=4, row fixed sock=5, area=2x3=6) keeps 5 empty sockets.
        let uniq_req = ItemRequest {
            code: *b"ar2 ",
            quality: 7,
            level: 0,
            row: Some(5),
            sockets: Some(SocketPlan { socket_count: 0, property_id: PROP_SOCK, property_value: 5 }),
        };
        let placed = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &uniq_req, FORCED_ROW_ITEM_LEVEL).unwrap();
        let armor = loot.inventory(0).items.iter().find(|it| it.guid == placed.guid).unwrap();
        assert_eq!((armor.quality, armor.file_index, armor.stat(stat::ITEM_NUMSOCKETS)), (quality::UNIQUE, 5, 5));
        assert_eq!(armor.flags & (flag::SOCKETED | flag::IDENTIFIED), flag::SOCKETED | flag::IDENTIFIED);
    }

    #[test]
    fn forced_high_level_hell_retired_and_oskill_rows_spawn_identified_and_save_safe() {
        let picker = picker();
        let mut loot = synthetic_loot((10, 10), (3, 4), (10, 10));
        let tables = Arc::clone(&loot.data);

        let cases = [
            (ItemRequest { code: *b"sw2 ", quality: 7, level: 200, row: Some(0), sockets: None }, quality::UNIQUE, 0, None),
            (ItemRequest { code: *b"sw2 ", quality: 7, level: 0, row: Some(1), sockets: None }, quality::UNIQUE, 1, None),
            (ItemRequest { code: *b"cm1 ", quality: 7, level: 0, row: Some(2), sockets: None }, quality::UNIQUE, 2, None),
            (ItemRequest { code: *b"jw1 ", quality: 7, level: 0, row: Some(3), sockets: None }, quality::UNIQUE, 3, Some((12u32, 4))),
            (ItemRequest { code: *b"jw1 ", quality: 7, level: 0, row: Some(4), sockets: None }, quality::UNIQUE, 4, Some((55u32, 6))),
            (ItemRequest { code: *b"sw2 ", quality: 5, level: 200, row: Some(0), sockets: None }, quality::SET, 0, None),
        ];

        for (req, expected_quality, expected_row, expected_oskill) in cases {
            let level = if req.level > 0 { req.level } else { FORCED_ROW_ITEM_LEVEL };
            let placed = spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &req, level).unwrap();
            let item = loot.inventory(0).items.iter().find(|it| it.guid == placed.guid).unwrap();
            assert_eq!((item.quality, item.file_index), (expected_quality, expected_row));
            assert_ne!(item.flags & flag::IDENTIFIED, 0);
            assert!((1..=127).contains(&item.item_level), "item_level {} exceeds 7-bit .d2s limit", item.item_level);
            if let Some((skill_id, skill_val)) = expected_oskill {
                let granted = item.mods.iter().map(|list| list.get(STAT_OSKILL, skill_id)).sum::<i32>();
                assert_eq!(granted, skill_val);
            }
            assert!(serialize_item_save(&tables.tables, item).is_some(), "spawned item must serialize for .d2s");
        }
    }

    #[test]
    fn insert_clears_item_unported_and_storage_locked_refuses_spawns_and_kits() {
        let picker = picker();
        let mut loot = synthetic_loot((10, 10), (3, 4), (10, 10));
        let req = ItemRequest { code: *b"r01 ", quality: 2, level: 1, row: None, sockets: None };

        let mut item = create_dev_item(&mut loot, &req, 1, picker.pos, true, 0).unwrap();
        item.unported.push("ItemModifierRollGemRuneType");
        let placed = insert_dev_item_in_container(&mut loot, 0, &picker, 10, item, PAGE_INVENTORY, (0, 0));
        let stored = loot.inventory(0).items.iter().find(|it| it.guid == placed.guid).unwrap();
        assert!(stored.unported.is_empty(), "stored item must clear unported before native save projection");
        assert!(loot.unported.contains(&(placed.guid, "ItemModifierRollGemRuneType")));

        loot.inventory(0).interact = Some((1, 42));
        let before_count = loot.inventory(0).items.len();
        assert_eq!(spawn_to_containers(&mut loot, 0, &picker, 10, true, 0, &req, 1).unwrap_err(), "cannot spawn while trading");
        let kit = [
            ItemRequest { code: *b"sw2 ", quality: 2, level: 0, row: None, sockets: Some(SocketPlan { socket_count: 2, property_id: -1, property_value: 0 }) },
            ItemRequest { code: *b"r01 ", quality: 2, level: 0, row: None, sockets: None },
        ];
        assert_eq!(
            spawn_runeword_kit_to_containers(&mut loot, 0, &picker, 10, true, 0, &kit, &[EXPLICIT_REQUEST_LEVEL, 1]).unwrap_err(),
            "cannot spawn while trading"
        );
        assert_eq!(loot.inventory(0).items.len(), before_count);
        assert!(loot.items.is_empty());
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
