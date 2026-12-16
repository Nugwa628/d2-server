//! The live area's [`d2_mod::ModWorldBridge`]: corpse transport plus per-player item, belt, stash,
//! state and resistance views.
//!
//! A bridge is a snapshot of the area taken when a mod frame starts. Reads answer from the snapshot
//! and mutations queue as [`BridgeOp`]s that [`Area::with_live_world_bridge`] applies when the
//! frame's mod hooks return.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use d2_mod::{
    BeltSlotInfo, BridgeError, BridgeItem, ItemLocation, MoveItemOutcome, MoveItemRequest,
    ResistValue, SessionPolicy, StashPageInfo, UnitResists, VendorRerollOutcome, WorldUnitSnapshot,
};

use super::states::StateMask;
use super::{Area, UNIT_MONSTER, UNIT_PLAYER, mode};
use crate::item::{
    equip,
    generate::{self, Item},
    pickup::{BELT_CELLS, NO_BELT_ROW, PAGE_INVENTORY},
};
use crate::monster::defense::stat as defense;
use crate::path::CollisionMap;

/// Shared stash tabs are `SHARED_STASH_GRID` cells wide and high.
const SHARED_STASH_GRID: u8 = 10;
/// The engine's physical resistance cap, which has no stat of its own.
const PHYSICAL_RESIST_CAP: i32 = 50;
const PAGE_CUBE: u8 = 3;
const PAGE_STASH: u8 = 4;

/// Host facts the area cannot know on its own, gathered by the world that owns the area.
#[derive(Clone, Debug, Default)]
pub(crate) struct BridgeHost {
    pub(crate) policy: SessionPolicy,
    /// Player unit IDs with a bound shared stash.
    pub(crate) stash_players: BTreeSet<u32>,
}

pub(super) enum BridgeOp {
    SetAirborne { unit_id: u32, airborne: bool },
    Land { unit_id: u32, x: i32, y: i32, room: Option<usize> },
    MoveInventoryItem { client: usize, item_guid: u32, x: i32, y: i32 },
}

struct PlayerView {
    client: usize,
    items: Vec<BridgeItem>,
    belt: Vec<BeltSlotInfo>,
    /// Backpack grid width and height in cells.
    grid: (u8, u8),
}

#[derive(Clone, Copy)]
struct UnitTelemetry {
    states: StateMask,
    resists: UnitResists,
}

pub(super) struct LiveAreaBridgeState {
    pub(super) units: Vec<WorldUnitSnapshot>,
    pub(super) rooms: BTreeMap<u32, Option<usize>>,
    pub(super) map: CollisionMap,
    pub(super) ops: Vec<BridgeOp>,
    host: BridgeHost,
    players: BTreeMap<u32, PlayerView>,
    telemetry: HashMap<(u8, u32), UnitTelemetry>,
}

pub(super) struct LiveAreaWorldBridge {
    pub(super) inner: Mutex<LiveAreaBridgeState>,
}

impl LiveAreaWorldBridge {
    fn state(&self) -> std::sync::MutexGuard<'_, LiveAreaBridgeState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl LiveAreaBridgeState {
    pub(super) fn new(units: Vec<WorldUnitSnapshot>, rooms: BTreeMap<u32, Option<usize>>, map: CollisionMap, host: BridgeHost) -> Self {
        Self { units, rooms, map, ops: Vec::new(), host, players: BTreeMap::new(), telemetry: HashMap::new() }
    }

    fn player(&self, player_unit_id: u32) -> Result<&PlayerView, BridgeError> {
        self.players.get(&player_unit_id).ok_or(BridgeError::UnknownUnit(player_unit_id))
    }
}

fn item_code(code: u32) -> String {
    let bytes = code.to_le_bytes();
    String::from_utf8_lossy(&bytes).trim_end_matches([' ', '\0']).to_owned()
}

fn state_ids(mask: &StateMask) -> Vec<u16> {
    let mut ids = Vec::new();
    for (word, bits) in mask.iter().enumerate() {
        ids.extend((0..32u16).filter(|bit| bits & (1 << bit) != 0).map(|bit| word as u16 * 32 + bit));
    }
    ids
}

fn unit_kind_key(unit_kind: u8) -> Result<u8, BridgeError> {
    match u32::from(unit_kind) {
        UNIT_PLAYER | UNIT_MONSTER => Ok(unit_kind),
        _ => Err(BridgeError::InvalidRequest(format!("unit kind {unit_kind} is not a player or monster"))),
    }
}

impl d2_mod::ModWorldBridge for LiveAreaWorldBridge {
    fn query_monsters_and_corpses(&self) -> Result<Vec<WorldUnitSnapshot>, String> {
        Ok(self.state().units.clone())
    }

    fn set_corpse_airborne(&self, unit_id: u32, airborne: bool) -> Result<bool, String> {
        let mut st = self.state();
        let Some(unit) = st.units.iter_mut().find(|u| u.unit_id == unit_id && u.is_corpse) else {
            return Ok(false);
        };
        unit.airborne = airborne;
        st.ops.push(BridgeOp::SetAirborne { unit_id, airborne });
        Ok(true)
    }

    fn land_corpse(&self, unit_id: u32, target_x: i32, target_y: i32) -> Result<Option<(i32, i32)>, String> {
        let mut st = self.state();
        let Some(idx) = st.units.iter().position(|u| u.unit_id == unit_id && u.is_corpse) else {
            return Ok(None);
        };
        let fallback = (st.units[idx].x, st.units[idx].y);
        let room_hint = st.rooms.get(&unit_id).copied().flatten();
        let (lx, ly, lroom) = super::snap_walkable_tile(&st.map, room_hint, fallback, target_x, target_y);
        st.units[idx].x = lx;
        st.units[idx].y = ly;
        st.units[idx].airborne = false;
        st.rooms.insert(unit_id, lroom);
        st.ops.push(BridgeOp::Land { unit_id, x: lx, y: ly, room: lroom });
        Ok(Some((lx, ly)))
    }

    fn player_items(&self, player_unit_id: u32) -> Result<Vec<BridgeItem>, BridgeError> {
        Ok(self.state().player(player_unit_id)?.items.clone())
    }

    /// Moves a backpack item to another backpack cell; other containers are not routed yet.
    fn move_item(&self, req: MoveItemRequest) -> Result<MoveItemOutcome, BridgeError> {
        let mut st = self.state();
        let view = st.player(req.player_unit_id)?;
        let item = view.items.iter().find(|i| i.unit_id == req.item_unit_id).ok_or(BridgeError::UnknownUnit(req.item_unit_id))?;
        if item.location != ItemLocation::Inventory || req.to != ItemLocation::Inventory {
            return Err(BridgeError::Unsupported);
        }
        let (grid_w, grid_h) = view.grid;
        if u16::from(req.x) + u16::from(item.width) > u16::from(grid_w) || u16::from(req.y) + u16::from(item.height) > u16::from(grid_h) {
            return Err(BridgeError::InvalidRequest("destination leaves the backpack grid".to_owned()));
        }
        let overlaps = view.items.iter().filter(|o| o.unit_id != item.unit_id && o.location == ItemLocation::Inventory).any(|o| {
            req.x < o.x + o.width && o.x < req.x + item.width && req.y < o.y + o.height && o.y < req.y + item.height
        });
        if overlaps {
            return Err(BridgeError::Denied("destination cells are occupied".to_owned()));
        }
        let op = BridgeOp::MoveInventoryItem { client: view.client, item_guid: req.item_unit_id, x: i32::from(req.x), y: i32::from(req.y) };
        let view = st.players.get_mut(&req.player_unit_id).expect("player checked above");
        if let Some(item) = view.items.iter_mut().find(|i| i.unit_id == req.item_unit_id) {
            item.x = req.x;
            item.y = req.y;
        }
        st.ops.push(op);
        Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::Inventory })
    }

    fn stash_page_info(&self, player_unit_id: u32) -> Result<StashPageInfo, BridgeError> {
        let st = self.state();
        st.player(player_unit_id)?;
        if !st.host.stash_players.contains(&player_unit_id) {
            return Err(BridgeError::Denied("no shared stash is bound to this player".to_owned()));
        }
        Ok(StashPageInfo {
            page_count: d2_save::stash::SHARED_PAGES as u8,
            page_width: SHARED_STASH_GRID,
            page_height: SHARED_STASH_GRID,
            items_per_page: Vec::new(),
        })
    }

    fn vendor_reroll(&self, player_unit_id: u32, npc_unit_id: u32) -> Result<VendorRerollOutcome, BridgeError> {
        self.state().player(player_unit_id)?;
        crate::npc::store::reroll_stock(player_unit_id, npc_unit_id)
    }

    fn belt_slots(&self, player_unit_id: u32) -> Result<Vec<BeltSlotInfo>, BridgeError> {
        Ok(self.state().player(player_unit_id)?.belt.clone())
    }

    fn unit_states(&self, unit_kind: u8, unit_id: u32) -> Result<Vec<u16>, BridgeError> {
        let st = self.state();
        let unit = st.telemetry.get(&(unit_kind_key(unit_kind)?, unit_id)).ok_or(BridgeError::UnknownUnit(unit_id))?;
        Ok(state_ids(&unit.states))
    }

    fn unit_resists(&self, unit_kind: u8, unit_id: u32) -> Result<UnitResists, BridgeError> {
        let st = self.state();
        let unit = st.telemetry.get(&(unit_kind_key(unit_kind)?, unit_id)).ok_or(BridgeError::UnknownUnit(unit_id))?;
        Ok(unit.resists)
    }

    fn session_policy(&self) -> SessionPolicy {
        self.state().host.policy
    }
}

impl Area {
    fn bridge_player_view(&self, client: usize) -> Option<PlayerView> {
        let loot = self.st.loot.as_ref()?;
        let inv = loot.inventories.iter().find(|inv| inv.client == client)?;
        let tables = &loot.data.tables;
        let class = inv.class_id.unwrap_or(0);
        let grid = inv.page_grid(tables, class, PAGE_INVENTORY).unwrap_or((0, 0));
        let mut items = Vec::new();
        let mut belt_items: BTreeMap<u8, &Item> = BTreeMap::new();
        for item in &inv.items {
            let location = match item.mode {
                generate::mode::CONTAINER => match item.page {
                    PAGE_INVENTORY => ItemLocation::Inventory,
                    PAGE_CUBE => ItemLocation::Cube,
                    PAGE_STASH => ItemLocation::Stash,
                    _ => continue,
                },
                generate::mode::EQUIPMENT => ItemLocation::Equipped { slot: item.body_loc },
                generate::mode::BELT => {
                    belt_items.insert(item.pos.0 as u8, item);
                    ItemLocation::Belt { slot: item.pos.0 as u8 }
                }
                generate::mode::CURSOR => ItemLocation::Cursor,
                _ => continue,
            };
            let (width, height) = tables.item(item.class_id).map_or((1, 1), |row| (row.inv_width(), row.inv_height()));
            items.push(BridgeItem {
                unit_id: item.guid,
                code: item_code(item.code),
                location,
                x: item.pos.0 as u8,
                y: item.pos.1 as u8,
                width,
                height,
                quality: item.quality as u8,
                item_level: item.item_level as u8,
                quantity: item.stat(generate::stat::QUANTITY).max(1) as u32,
            });
        }
        let line = inv
            .items
            .iter()
            .find(|i| i.mode == generate::mode::EQUIPMENT && i.body_loc == equip::body::BELT)
            .and_then(|b| tables.item(b.class_id))
            .map_or(NO_BELT_ROW, |r| usize::from(r.belt()));
        let boxes = i32::from(tables.belt_boxes.get(line).copied().unwrap_or(0)).min(BELT_CELLS);
        let belt = (0..boxes as u8)
            .map(|slot| {
                let held = belt_items.get(&slot).copied();
                BeltSlotInfo {
                    slot,
                    item_unit_id: held.map(|i| i.guid),
                    code: held.map(|i| item_code(i.code)),
                    quantity: held.map_or(0, |i| i.stat(generate::stat::QUANTITY).max(1) as u32),
                }
            })
            .collect();
        Some(PlayerView { client, items, belt, grid })
    }

    fn bridge_telemetry(&self) -> HashMap<(u8, u32), UnitTelemetry> {
        let resist = |u: &super::Unit, current: u32, max: u32| ResistValue { current: u.stat(current), max: u.stat(max) };
        self.st
            .units
            .iter()
            .filter(|u| matches!(u.kind, UNIT_PLAYER | UNIT_MONSTER))
            .map(|u| {
                let resists = UnitResists {
                    physical: ResistValue { current: u.stat(defense::DAMAGERESIST), max: PHYSICAL_RESIST_CAP },
                    magic: resist(u, defense::MAGICRESIST, defense::MAXMAGICRESIST),
                    fire: resist(u, defense::FIRERESIST, defense::MAXFIRERESIST),
                    cold: resist(u, defense::COLDRESIST, defense::MAXCOLDRESIST),
                    lightning: resist(u, defense::LIGHTRESIST, defense::MAXLIGHTRESIST),
                    poison: resist(u, defense::POISONRESIST, defense::MAXPOISONRESIST),
                };
                ((u.kind as u8, u.guid), UnitTelemetry { states: u.states.active_mask(), resists })
            })
            .collect()
    }

    /// Run `f` with a live, safe [`d2_mod::ModWorldBridge`] backed by this area's real collision
    /// map (moved via `std::mem::take` and restored immediately), applying any corpse state, landing
    /// or backpack mutations back onto the area when `f` returns.
    pub(crate) fn with_live_world_bridge<R>(&mut self, host: BridgeHost, f: impl FnOnce(std::sync::Arc<dyn d2_mod::ModWorldBridge>) -> R) -> R {
        let units = self.query_monsters_and_corpses();
        let mut rooms = BTreeMap::new();
        let mut players = BTreeMap::new();
        for u in &self.st.units {
            if u.kind == UNIT_MONSTER {
                rooms.insert(u.guid, u.room.map(|r| r as usize));
            } else if u.kind == UNIT_PLAYER
                && let Some(view) = u.client.and_then(|client| self.bridge_player_view(client))
            {
                players.insert(u.guid, view);
            }
        }
        let telemetry = self.bridge_telemetry();
        let map = std::mem::take(&mut self.st.map);
        let mut state = LiveAreaBridgeState::new(units, rooms, map, host);
        state.players = players;
        state.telemetry = telemetry;
        let bridge = std::sync::Arc::new(LiveAreaWorldBridge { inner: Mutex::new(state) });
        let bridge_dyn: std::sync::Arc<dyn d2_mod::ModWorldBridge> = bridge.clone();
        let res = f(bridge_dyn);
        let mut st = bridge.state();
        self.st.map = std::mem::take(&mut st.map);
        let ops = std::mem::take(&mut st.ops);
        drop(st);
        for op in ops {
            self.apply_bridge_op(op);
        }
        res
    }

    fn apply_bridge_op(&mut self, op: BridgeOp) {
        match op {
            BridgeOp::SetAirborne { unit_id, airborne } => {
                let _ = self.set_corpse_airborne(unit_id, airborne);
            }
            BridgeOp::Land { unit_id, x, y, room } => {
                if let Some(u) = self.st.units.iter_mut().find(|u| u.kind == UNIT_MONSTER && u.guid == unit_id && u.mode == mode::DEAD) {
                    u.pos = (x, y);
                    if let Some(r) = room {
                        u.room = Some(r as u32);
                    }
                    u.airborne = false;
                }
            }
            BridgeOp::MoveInventoryItem { client, item_guid, x, y } => {
                let Some(loot) = self.st.loot.as_mut() else { return };
                let inv = loot.inventory(client);
                if let Some(item) = inv.items.iter_mut().find(|i| i.guid == item_guid && i.mode == generate::mode::CONTAINER && i.page == PAGE_INVENTORY) {
                    item.pos = (x, y);
                    inv.refresh = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::ModWorldBridge;

    fn item(unit_id: u32, x: u8, y: u8, width: u8, height: u8) -> BridgeItem {
        BridgeItem {
            unit_id,
            code: "hp1".to_owned(),
            location: ItemLocation::Inventory,
            x,
            y,
            width,
            height,
            quality: 2,
            item_level: 1,
            quantity: 1,
        }
    }

    fn bridge(policy: SessionPolicy, stash: bool) -> LiveAreaWorldBridge {
        let host = BridgeHost { policy, stash_players: if stash { BTreeSet::from([7]) } else { BTreeSet::new() } };
        let mut state = LiveAreaBridgeState::new(Vec::new(), BTreeMap::new(), CollisionMap::default(), host);
        state.players.insert(
            7,
            PlayerView { client: 0, items: vec![item(100, 0, 0, 1, 2), item(101, 3, 0, 2, 2)], belt: Vec::new(), grid: (10, 4) },
        );
        let mut states = StateMask::default();
        states[1] |= 1 << 3;
        state.telemetry.insert((UNIT_PLAYER as u8, 7), UnitTelemetry { states, resists: UnitResists::default() });
        LiveAreaWorldBridge { inner: Mutex::new(state) }
    }

    fn request(item_unit_id: u32, x: u8, y: u8) -> MoveItemRequest {
        MoveItemRequest { player_unit_id: 7, item_unit_id, to: ItemLocation::Inventory, x, y }
    }

    #[test]
    fn move_item_validates_grid_and_queues_the_move() {
        let b = bridge(SessionPolicy::SinglePlayer, false);
        assert_eq!(b.move_item(request(101, 9, 0)), Err(BridgeError::InvalidRequest("destination leaves the backpack grid".to_owned())));
        assert!(matches!(b.move_item(request(100, 4, 1)), Err(BridgeError::Denied(_))));
        assert_eq!(b.move_item(request(9, 0, 0)), Err(BridgeError::UnknownUnit(9)));
        assert_eq!(b.move_item(request(100, 6, 0)), Ok(MoveItemOutcome::Moved { from: ItemLocation::Inventory, to: ItemLocation::Inventory }));
        assert_eq!(b.player_items(7).unwrap()[0].x, 6);
        assert!(matches!(b.state().ops.as_slice(), [BridgeOp::MoveInventoryItem { item_guid: 100, x: 6, y: 0, .. }]));
        let stash = MoveItemRequest { to: ItemLocation::Stash, ..request(100, 0, 0) };
        assert_eq!(b.move_item(stash), Err(BridgeError::Unsupported));
    }

    #[test]
    fn stash_info_needs_a_bound_stash_and_reroll_is_a_stub() {
        let b = bridge(SessionPolicy::LanHost, true);
        let info = b.stash_page_info(7).unwrap();
        assert_eq!((info.page_count, info.page_width, info.page_height), (5, 10, 10));
        assert_eq!(b.vendor_reroll(7, 55), Err(BridgeError::Unsupported));
        assert_eq!(b.vendor_reroll(8, 55), Err(BridgeError::UnknownUnit(8)));
        assert_eq!(b.session_policy(), SessionPolicy::LanHost);
        let unbound = bridge(SessionPolicy::default(), false);
        assert!(matches!(unbound.stash_page_info(7), Err(BridgeError::Denied(_))));
        assert_eq!(unbound.session_policy(), SessionPolicy::ServerManaged);
    }

    #[test]
    fn unit_telemetry_lists_states_and_rejects_other_kinds() {
        let b = bridge(SessionPolicy::default(), false);
        assert_eq!(b.unit_states(0, 7).unwrap(), vec![35]);
        assert_eq!(b.unit_resists(0, 7).unwrap(), UnitResists::default());
        assert_eq!(b.unit_states(0, 8), Err(BridgeError::UnknownUnit(8)));
        assert!(matches!(b.unit_states(5, 7), Err(BridgeError::InvalidRequest(_))));
    }
}
