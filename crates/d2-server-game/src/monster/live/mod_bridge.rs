//! The live area's [`d2_mod::ModWorldBridge`]: corpse transport plus per-player item, belt, stash, vendor and state views.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use d2_gs::stash::{Action, Slot, Tab};
use d2_mod::{
    BeltSlotInfo, BridgeError, BridgeItem, ItemLocation, MoveItemOutcome, MoveItemRequest, ResistValue, SessionPolicy, StashPageInfo,
    UnitResists, VendorRerollOutcome, WorldUnitSnapshot,
};
use d2_mod::net::StateTimer;
use d2_save::stash::Stash;

use super::states::{StateMask, UnitStates};
use super::{Area, UNIT_MONSTER, UNIT_PLAYER};
use crate::character::live_world::shared_stash::{self, named_tabs::ItemFilter};
use crate::item::{
    bridge_move::{self, LocalPlace},
    generate::Item,
    ground::Loot,
    pickup::{Inventory, PAGE_INVENTORY},
    save::PAGE_STASH,
};
use crate::monster::defense::stat as defense;
use crate::npc::{
    NpcTables, rolls,
    stock::{self, StockWorld},
    store::{NpcControl, RerollPolicy},
};
use crate::path::CollisionMap;
use crate::seed::Seed;

/// The engine's physical resistance cap, which has no stat of its own.
const PHYSICAL_RESIST_CAP: i32 = 50;

/// The account's shared stash as the sending player's mod frame sees it.
pub(crate) struct SharedStashView {
    /// Unit id of the player that owns the account.
    pub(crate) owner: u32,
    pub(crate) stash: Stash,
    /// One filter per shared tab; a tab without one takes every item.
    pub(crate) filters: Vec<ItemFilter>,
}

/// The world parts a vendor reroll draws from, lent to the bridge for one frame and returned with the effects.
pub(crate) struct VendorServices {
    pub(crate) control: NpcControl,
    /// The NPC control seed.
    pub(crate) seed: Seed,
    pub(crate) tables: Arc<NpcTables>,
    pub(crate) difficulty: u8,
    pub(crate) host_tick: u32,
    pub(crate) policy: RerollPolicy,
    /// Players whose last sale is still unpaid.
    pub(crate) unpaid_sales: BTreeSet<u32>,
}

/// Host facts the area cannot know on its own, gathered by the world that owns the area.
#[derive(Default)]
pub(crate) struct BridgeHost {
    pub(crate) policy: SessionPolicy,
    /// Player unit IDs with a bound shared stash.
    pub(crate) stash_players: BTreeSet<u32>,
    /// Player unit IDs standing at an open stash they may use right now.
    pub(crate) stash_access: BTreeSet<u32>,
    pub(crate) shared: Option<SharedStashView>,
    pub(crate) vendor: Option<VendorServices>,
}

/// A vendor whose stock a reroll replaced while a player had its store open.
pub(crate) struct VendorRefresh {
    pub(crate) player: u32,
    pub(crate) npc_unit_id: u32,
    pub(crate) class: i32,
    /// The generated stock the reroll dropped, for the remove packets.
    pub(crate) removed: Vec<Item>,
    /// The regenerated stock now on the shelves, as item unit IDs.
    pub(crate) added: Vec<u32>,
}

/// What a frame's hooks left for the world to finish.
pub(crate) struct BridgeEffects {
    /// Shared stash transfers validated at the hook, for the world to apply with the account's stash.
    pub(crate) stash_moves: Vec<Action>,
    pub(crate) vendor: Option<VendorServices>,
    /// Rerolls in the order they ran, for the world to push to the open store windows.
    pub(crate) vendor_refreshes: Vec<VendorRefresh>,
}

pub(super) enum BridgeOp {
    SetAirborne { unit_id: u32, airborne: bool },
    Land { unit_id: u32, x: i32, y: i32, room: Option<usize> },
}

#[derive(Clone, Copy)]
struct PlayerRef {
    client: usize,
    level: i32,
}

struct UnitTelemetry {
    states: StateMask,
    /// Remaining frames per active state; filled for players only.
    timers: Vec<StateTimer>,
    resists: UnitResists,
}

pub(super) struct LiveAreaBridgeState {
    pub(super) units: Vec<WorldUnitSnapshot>,
    pub(super) rooms: BTreeMap<u32, Option<usize>>,
    pub(super) map: CollisionMap,
    pub(super) ops: Vec<BridgeOp>,
    host: BridgeHost,
    loot: Option<Loot>,
    players: BTreeMap<u32, PlayerRef>,
    /// Vendor unit IDs with the NPC class that trades there.
    vendors: BTreeMap<u32, i32>,
    stash_moves: Vec<Action>,
    vendor_refreshes: Vec<VendorRefresh>,
    expansion: bool,
    closed_non_ladder: bool,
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
    fn player(&self, player_unit_id: u32) -> Result<PlayerRef, BridgeError> {
        self.players.get(&player_unit_id).copied().ok_or(BridgeError::UnknownUnit(player_unit_id))
    }

    fn loot(&mut self) -> Result<&mut Loot, BridgeError> {
        self.loot.as_mut().ok_or(BridgeError::Unsupported)
    }

    fn inventory(&self, player_unit_id: u32) -> Result<(&Loot, &Inventory), BridgeError> {
        let client = self.player(player_unit_id)?.client;
        let loot = self.loot.as_ref().ok_or(BridgeError::Unsupported)?;
        let inv = loot.inventories.iter().find(|inv| inv.client == client).ok_or(BridgeError::UnknownUnit(player_unit_id))?;
        Ok((loot, inv))
    }

    /// The bound shared stash of `player_unit_id`, when that player may use it right now.
    fn shared_for(&self, player_unit_id: u32) -> Result<&SharedStashView, BridgeError> {
        let bound = self.host.stash_players.contains(&player_unit_id);
        match &self.host.shared {
            Some(view) if bound && view.owner == player_unit_id => Ok(view),
            _ => Err(BridgeError::Denied("no shared stash is bound to this player".to_owned())),
        }
    }

    fn require_stash_access(&self, player_unit_id: u32) -> Result<(), BridgeError> {
        if self.host.stash_access.contains(&player_unit_id) {
            Ok(())
        } else {
            Err(BridgeError::Denied("the player is not at an open stash".to_owned()))
        }
    }

    fn queue_stash_move(&mut self, action: Action) -> Result<(), BridgeError> {
        if !self.stash_moves.is_empty() {
            return Err(BridgeError::Denied("a stash transfer is already pending".to_owned()));
        }
        self.stash_moves.push(action);
        Ok(())
    }

    fn move_item(&mut self, req: MoveItemRequest) -> Result<MoveItemOutcome, BridgeError> {
        let player = self.player(req.player_unit_id)?;
        if let Some(cell) = shared_stash::shared_unit_cell(req.item_unit_id) {
            return self.withdraw_from_shared(req, cell);
        }
        let loot = self.loot()?;
        let tables = std::sync::Arc::clone(&loot.data);
        let tables = &tables.tables;
        let inv = loot.inventory(player.client);
        let item = inv.items.iter().find(|i| i.guid == req.item_unit_id).ok_or(BridgeError::UnknownUnit(req.item_unit_id))?;
        let from = bridge_move::item_location(tables, item).ok_or(BridgeError::UnknownUnit(req.item_unit_id))?;
        let (item_class, item_cell, socketed_empty) = (item.class_id, (item.pos.0 as u8, item.pos.1 as u8), item.socketed.is_empty());
        let at = |page| LocalPlace::Grid { page, x: req.x, y: req.y };
        let place = match req.to {
            ItemLocation::Inventory => at(PAGE_INVENTORY),
            ItemLocation::ExtraPage { page } if tables.inventory_grids.is_extra_page(page) => at(page),
            ItemLocation::ExtraPage { page } => return Err(BridgeError::InvalidRequest(format!("page {page} is not an extra page of this game"))),
            ItemLocation::Stash => at(PAGE_STASH),
            ItemLocation::Belt { slot } => LocalPlace::Belt { slot },
            ItemLocation::SharedStash { page } => {
                let source = match from {
                    ItemLocation::Inventory => Tab::Backpack,
                    ItemLocation::Stash => Tab::Personal,
                    _ => return Err(BridgeError::Denied("only backpack and personal stash items go to the shared stash".to_owned())),
                };
                if source == Tab::Personal {
                    self.require_stash_access(req.player_unit_id)?;
                }
                let view = self.shared_for(req.player_unit_id)?;
                let from_slot = Slot { tab: source, x: item_cell.0, y: item_cell.1 };
                let action = if page == shared_stash::MOD_MATERIALS_PAGE {
                    if source != Tab::Backpack {
                        return Err(BridgeError::Denied("only backpack items deposit into the materials tab".to_owned()));
                    }
                    shared_stash::plan_material_deposit(tables, &view.stash, from_slot, item_class, socketed_empty)?
                } else {
                    shared_stash::plan_deposit(tables, &view.stash, &view.filters, from_slot, item_class, (page, req.x, req.y))?
                };
                self.queue_stash_move(action)?;
                return Ok(MoveItemOutcome::Moved { from, to: req.to });
            }
            ItemLocation::Equipped { .. } | ItemLocation::Cube | ItemLocation::Cursor => return Err(BridgeError::Unsupported),
        };
        if from == ItemLocation::Stash || req.to == ItemLocation::Stash {
            self.require_stash_access(req.player_unit_id)?;
        }
        self.loot()?.bridge_move(player.client, req.player_unit_id, req.item_unit_id, place)
    }

    /// Plan taking shared stash item `cell` back to the backpack or personal stash.
    fn withdraw_from_shared(&mut self, req: MoveItemRequest, cell: (u8, u8, u8)) -> Result<MoveItemOutcome, BridgeError> {
        let (tab, page) = match req.to {
            ItemLocation::Inventory => (Tab::Backpack, PAGE_INVENTORY),
            ItemLocation::Stash => (Tab::Personal, PAGE_STASH),
            _ => return Err(BridgeError::Unsupported),
        };
        self.require_stash_access(req.player_unit_id)?;
        let view = self.shared_for(req.player_unit_id)?;
        let (loot, inv) = self.inventory(req.player_unit_id)?;
        let tables = &loot.data.tables;
        let (action, class_id) = shared_stash::plan_withdrawal(tables, &view.stash, cell, Slot { tab, x: req.x, y: req.y })?;
        inv.check_grid_placement(tables, page, class_id, None, (i32::from(req.x), i32::from(req.y)))?;
        self.queue_stash_move(action)?;
        Ok(MoveItemOutcome::Moved { from: ItemLocation::SharedStash { page: cell.0 }, to: req.to })
    }

    fn vendor_reroll(&mut self, player_unit_id: u32, npc_unit_id: u32) -> Result<VendorRerollOutcome, BridgeError> {
        let player = self.player(player_unit_id)?;
        let class = *self.vendors.get(&npc_unit_id).ok_or(BridgeError::UnknownUnit(npc_unit_id))?;
        let (expansion, closed_non_ladder) = (self.expansion, self.closed_non_ladder);
        let loot = self.loot.as_mut().ok_or(BridgeError::Unsupported)?;
        let VendorServices { control, seed, tables, difficulty, host_tick, policy, unpaid_sales } =
            self.host.vendor.as_mut().ok_or(BridgeError::Unsupported)?;
        let inv = loot.inventory(player.client);
        if inv.interact != Some((UNIT_MONSTER as u8, npc_unit_id)) {
            return Err(BridgeError::Denied("the player is not trading with this vendor".to_owned()));
        }
        let trade_pending = unpaid_sales.contains(&player_unit_id) || inv.player_trade_pending();
        let mut gold = inv.gold;
        let npc = control.npc(class).ok_or(BridgeError::UnknownUnit(npc_unit_id))?;
        if !npc.interactions.iter().any(|&(trader, gambling)| trader == player_unit_id && !gambling) {
            return Err(BridgeError::Denied("the player has not opened this vendor's store".to_owned()));
        }
        let dropped: Vec<Item> = npc.items.iter().filter(|item| npc.generated.contains(&item.guid)).cloned().collect();
        npc.begin_reroll(*policy, trade_pending, &mut gold)?;
        loot.inventory(player.client).gold = gold;
        npc.last_tick = *host_tick;
        let store_level = rolls::act_capped_level(*difficulty, Some(npc.act), player.level.wrapping_add(5));
        let mut world = StockWorld { seed, loot, tables: &**tables, difficulty: *difficulty, expansion, closed_non_ladder };
        stock::fill_shared_stock(&mut world, npc, store_level, player.level);
        let added = npc.items.iter().map(|item| item.guid).filter(|guid| npc.generated.contains(guid)).collect();
        let outcome = npc.finish_reroll();
        self.vendor_refreshes.push(VendorRefresh { player: player_unit_id, npc_unit_id, class, removed: dropped, added });
        Ok(outcome)
    }
}

fn state_ids(mask: &StateMask) -> Vec<u16> {
    let mut ids = Vec::new();
    for (word, bits) in mask.iter().enumerate() {
        ids.extend((0..32u16).filter(|bit| bits & (1 << bit) != 0).map(|bit| word as u16 * 32 + bit));
    }
    ids
}

/// Active states with the frames their newest timed list has left; `0` marks an untimed state.
fn state_timers(states: &UnitStates, frame: i32) -> Vec<StateTimer> {
    let mask = states.active_mask();
    state_ids(&mask)
        .into_iter()
        .map(|state| {
            let head = states.lists.iter().rev().find(|l| l.state == u32::from(state));
            let remaining_frames = head.filter(|l| l.flags & 2 != 0).map_or(0, |l| u32::try_from(l.timeout.wrapping_sub(frame).max(1)).unwrap_or(1));
            StateTimer { state, remaining_frames }
        })
        .collect()
}

fn unit_kind_key(unit_kind: u8) -> Result<u8, BridgeError> {
    match u32::from(unit_kind) {
        UNIT_PLAYER | UNIT_MONSTER => Ok(unit_kind),
        _ => Err(BridgeError::InvalidRequest(format!("unit kind {unit_kind} is not a player or monster"))),
    }
}

fn denied(error: std::io::Error) -> BridgeError {
    BridgeError::Denied(error.to_string())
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
        let st = self.state();
        let (loot, inv) = st.inventory(player_unit_id)?;
        let tables = &loot.data.tables;
        let mut items = bridge_move::bridge_items(tables, inv);
        if let Ok(view) = st.shared_for(player_unit_id) {
            for item in shared_stash::shared_items(tables, &view.stash).map_err(denied)? {
                items.push(BridgeItem {
                    unit_id: shared_stash::shared_unit_id(item.page, item.x, item.y),
                    code: String::from_utf8_lossy(&item.code).trim_end_matches([' ', '\0']).to_owned(),
                    location: ItemLocation::SharedStash { page: item.page },
                    x: item.x,
                    y: item.y,
                    width: item.size.0,
                    height: item.size.1,
                    quality: 0,
                    item_level: 0,
                    quantity: 1,
                });
            }
        }
        Ok(items)
    }

    fn move_item(&self, req: MoveItemRequest) -> Result<MoveItemOutcome, BridgeError> {
        self.state().move_item(req)
    }

    fn stash_page_info(&self, player_unit_id: u32) -> Result<StashPageInfo, BridgeError> {
        let st = self.state();
        st.player(player_unit_id)?;
        if !st.host.stash_players.contains(&player_unit_id) {
            return Err(BridgeError::Denied("no shared stash is bound to this player".to_owned()));
        }
        let mut info = StashPageInfo {
            page_count: d2_save::stash::SHARED_PAGES as u8,
            page_width: SHARED_STASH_GRID,
            page_height: SHARED_STASH_GRID,
            items_per_page: Vec::new(),
        };
        if let Ok(view) = st.shared_for(player_unit_id) {
            info.items_per_page = view.stash.pages.iter().map(|tab| u16::try_from(tab.items.len()).unwrap_or(u16::MAX)).collect();
        }
        Ok(info)
    }

    fn vendor_reroll(&self, player_unit_id: u32, npc_unit_id: u32) -> Result<VendorRerollOutcome, BridgeError> {
        self.state().vendor_reroll(player_unit_id, npc_unit_id)
    }

    fn belt_slots(&self, player_unit_id: u32) -> Result<Vec<BeltSlotInfo>, BridgeError> {
        let st = self.state();
        let (loot, inv) = st.inventory(player_unit_id)?;
        Ok(bridge_move::belt_slots(&loot.data.tables, inv))
    }

    fn unit_states(&self, unit_kind: u8, unit_id: u32) -> Result<Vec<u16>, BridgeError> {
        let st = self.state();
        let unit = st.telemetry.get(&(unit_kind_key(unit_kind)?, unit_id)).ok_or(BridgeError::UnknownUnit(unit_id))?;
        Ok(state_ids(&unit.states))
    }

    fn unit_state_timers(&self, unit_id: u32) -> Result<Vec<StateTimer>, BridgeError> {
        let st = self.state();
        let unit = st.telemetry.get(&(UNIT_PLAYER as u8, unit_id)).ok_or(BridgeError::UnknownUnit(unit_id))?;
        Ok(unit.timers.clone())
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

/// Shared stash tabs are `SHARED_STASH_GRID` cells wide and high.
const SHARED_STASH_GRID: u8 = 10;

impl Area {
    fn bridge_telemetry(&self) -> HashMap<(u8, u32), UnitTelemetry> {
        let resist = |u: &super::Unit, current: u32, max: u32| ResistValue { current: u.stat(current), max: u.stat(max) };
        let frame = self.st.frame as i32;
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
                let timers = if u.kind == UNIT_PLAYER { state_timers(&u.states, frame) } else { Vec::new() };
                ((u.kind as u8, u.guid), UnitTelemetry { states: u.states.active_mask(), timers, resists })
            })
            .collect()
    }

    /// Run `f` with a live [`d2_mod::ModWorldBridge`] over this area's collision map and item store, restored afterwards.
    pub(crate) fn with_live_world_bridge<R>(&mut self, mut host: BridgeHost, f: impl FnOnce(Arc<dyn d2_mod::ModWorldBridge>) -> R) -> (R, BridgeEffects) {
        let units = self.query_monsters_and_corpses();
        let mut rooms = BTreeMap::new();
        let mut players = BTreeMap::new();
        let mut vendors = BTreeMap::new();
        for u in &self.st.units {
            if u.kind == UNIT_MONSTER {
                rooms.insert(u.guid, u.room.map(|r| r as usize));
                let trades = host.vendor.as_ref().is_some_and(|v| v.control.npcs.iter().any(|n| n.class == u.class_id && n.store.is_some()));
                if trades && self.npc_view(u.guid).is_some() {
                    vendors.insert(u.guid, u.class_id);
                }
            } else if u.kind == UNIT_PLAYER
                && let Some(client) = u.client
            {
                players.insert(u.guid, PlayerRef { client, level: u.stat(super::stat::LEVEL) });
            }
        }
        let telemetry = self.bridge_telemetry();
        let (expansion, closed_non_ladder) = (self.st.rules.expansion, self.st.closed_non_ladder());
        let map = std::mem::take(&mut self.st.map);
        let loot = self.st.loot.take();
        let state = LiveAreaBridgeState {
            units,
            rooms,
            map,
            ops: Vec::new(),
            host: std::mem::take(&mut host),
            loot,
            players,
            vendors,
            stash_moves: Vec::new(),
            vendor_refreshes: Vec::new(),
            expansion,
            closed_non_ladder,
            telemetry,
        };
        let bridge = Arc::new(LiveAreaWorldBridge { inner: Mutex::new(state) });
        let bridge_dyn: Arc<dyn d2_mod::ModWorldBridge> = bridge.clone();
        let res = f(bridge_dyn);
        let mut st = bridge.state();
        self.st.map = std::mem::take(&mut st.map);
        self.st.loot = st.loot.take();
        let ops = std::mem::take(&mut st.ops);
        let effects = BridgeEffects {
            stash_moves: std::mem::take(&mut st.stash_moves),
            vendor: st.host.vendor.take(),
            vendor_refreshes: std::mem::take(&mut st.vendor_refreshes),
        };
        drop(st);
        for op in ops {
            self.apply_bridge_op(op);
        }
        (res, effects)
    }

    fn apply_bridge_op(&mut self, op: BridgeOp) {
        match op {
            BridgeOp::SetAirborne { unit_id, airborne } => {
                let _ = self.set_corpse_airborne(unit_id, airborne);
            }
            BridgeOp::Land { unit_id, x, y, room } => {
                self.apply_landed_corpse(unit_id, x, y, room);
            }
        }
    }
}

#[cfg(test)]
#[path = "mod_bridge_tests.rs"]
mod tests;

#[cfg(test)]
mod timer_tests {
    use super::*;
    use crate::egress::frame::{Client, Game};
    use crate::monster::live::PlayerSpec;
    use crate::monster::states::StatList;

    const PLAYER: u32 = 7;

    fn world() -> (Area, Game) {
        let mut game = Game::default();
        let vitals = crate::egress::vitals::PlayerVitals { hitpoints: 4 << 8, max_life: 4 << 8, position: (100, 100), ..Default::default() };
        game.clients.push(Client { guid: PLAYER, room: Some(1), unit: Some(vitals), ..Default::default() });
        let specs = [PlayerSpec {
            client: 0, strength: 20, dexterity: 20, armor_class: 0, tohit: 0, tohit_factor: 5, seed: (1, 2), vitality: 20, energy: 15, stats: &[],
        }];
        (Area::new(crate::monster::live_tests::fixture_rules(), &game, &specs, &[]), game)
    }

    fn timers(area: &mut Area) -> Result<Vec<StateTimer>, BridgeError> {
        let host = BridgeHost { policy: SessionPolicy::SinglePlayer, ..BridgeHost::default() };
        area.with_live_world_bridge(host, |b| b.unit_state_timers(PLAYER)).0
    }

    fn remaining(timers: &[StateTimer], state: u16) -> Option<u32> {
        timers.iter().find(|t| t.state == state).map(|t| t.remaining_frames)
    }

    #[test]
    fn a_timed_state_reports_its_remaining_frames_and_counts_down() {
        let (mut area, game) = world();
        assert_eq!(remaining(&timers(&mut area).unwrap(), 3), None);
        area.st.frame = 100;
        area.add_player_timed_state(&game, 0, 3, 250, (0, 0));
        assert_eq!(remaining(&timers(&mut area).unwrap(), 3), Some(250));
        area.st.frame = 225;
        assert_eq!(remaining(&timers(&mut area).unwrap(), 3), Some(125));
        area.st.frame = 400;
        assert_eq!(remaining(&timers(&mut area).unwrap(), 3), Some(1), "a due state never reads as untimed");
    }

    #[test]
    fn untimed_states_report_zero_and_the_newest_timed_list_wins() {
        let (mut area, game) = world();
        area.st.frame = 10;
        area.add_player_timed_state(&game, 0, 3, 100, (0, 0));
        area.add_player_timed_state(&game, 0, 3, 500, (0, 0));
        let unit = area.st.units.iter().position(|u| u.client == Some(0)).unwrap();
        let mut permanent = StatList::new(0, 0, 0, 0);
        permanent.state = 5;
        area.st.units[unit].states.attach(permanent);
        area.st.units[unit].states.set_from_creation(&area.st.rules.states, 5);
        let got = timers(&mut area).unwrap();
        assert_eq!((remaining(&got, 3), remaining(&got, 5)), (Some(500), Some(0)));
    }

    #[test]
    fn unknown_units_are_refused() {
        let (mut area, _game) = world();
        let host = BridgeHost { policy: SessionPolicy::SinglePlayer, ..BridgeHost::default() };
        let (res, _) = area.with_live_world_bridge(host, |b| b.unit_state_timers(999));
        assert_eq!(res, Err(BridgeError::UnknownUnit(999)));
    }
}
