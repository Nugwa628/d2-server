//! Opt-in `belt-refill` builtin: refills an emptied belt slot with a matching potion from the backpack.
//!
//! Clean-room server rule. The behaviour (a column is refilled with exactly the potion in its
//! bottom slot; never-refill codes; an emptied column learns nothing) follows the public Auto Belt
//! Refill plugin by jaycachou-svg (<https://github.com/jaycachou-svg/auto-belt-refill>); no code is shared.
//!
//! Config under `[config.belt-refill]`: `enabled` (bool), `match_first_slot` (bool, default `true`),
//! `never_refill` (array of item codes), and for `match_first_slot = false` the fixed per-column
//! priority lists `column1.consumables` .. `column4.consumables`.
//!
//! `0xEC` channel protocol (every frame at most 224 bytes, anything else is ignored): the client sends
//! `[OP_SET, 0|1]` to opt in or out and `[OP_QUERY]` to ask; the server answers both with
//! `[OP_STATUS, 0|1]`. Players are opted out until they send `OP_SET 1`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use d2_mod::{
    BeltSlotInfo, BridgeError, HookFlow, ItemLocation, LifecycleFrameTick, LogLevel, ModConfig, ModContext,
    ModLogger, ModNetTarget, ModPlugin, ModResult, ModWorldBridge, MoveItemRequest, Phase, PluginMetadata,
};

use super::BuiltinConfigStore;

pub const BELT_REFILL_NAME: &str = "belt-refill";
/// C2S: `[OP_SET, 0|1]` opts the sender out or in.
pub const OP_SET: u8 = 0x01;
/// C2S: `[OP_QUERY]` asks for the sender's current status.
pub const OP_QUERY: u8 = 0x02;
/// S2C: `[OP_STATUS, 0|1]` reports whether the player is opted in.
pub const OP_STATUS: u8 = 0x81;
const MAX_FRAME: usize = 224;
const COLUMNS: u8 = 4;

struct Config {
    match_first_slot: bool,
    never: Vec<String>,
    columns: [Vec<String>; COLUMNS as usize],
}

impl Config {
    fn read(config: Option<&ModConfig>) -> Self {
        let list = |path: String| -> Vec<String> {
            config
                .and_then(|c| c.get(&path))
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str()).map(str::to_owned).collect())
                .unwrap_or_default()
        };
        Self {
            match_first_slot: config
                .and_then(|c| c.get_bool(&format!("{BELT_REFILL_NAME}.match_first_slot")))
                .unwrap_or(true),
            never: list(format!("{BELT_REFILL_NAME}.never_refill")),
            columns: std::array::from_fn(|i| list(format!("{BELT_REFILL_NAME}.column{}.consumables", i + 1))),
        }
    }

    /// Potion codes a column may be refilled with, in priority order.
    fn candidates(&self, column: usize, first: Option<&str>, empty: bool, last: Option<&str>) -> Vec<String> {
        if self.match_first_slot {
            return matched_code(first, empty, last, &self.never).map(str::to_owned).into_iter().collect();
        }
        self.columns[column].iter().filter(|c| !is_never(c, &self.never)).cloned().collect()
    }
}

pub fn is_never(code: &str, never: &[String]) -> bool {
    never.iter().any(|n| n == code)
}

/// The code a column refills with: its bottom slot's exact code, never its family or a bigger potion.
/// A completely empty column refills nothing; an empty bottom slot under items keeps `last`; a
/// never-refill code at the bottom is not learned.
pub fn matched_code<'a>(first: Option<&'a str>, column_empty: bool, last: Option<&'a str>, never: &[String]) -> Option<&'a str> {
    match first {
        None if column_empty => None,
        None => last,
        Some(code) => (!is_never(code, never)).then_some(code),
    }
}

#[derive(Default)]
struct Tracked {
    /// Occupied belt slots of the previous frame; `None` before the first sight.
    prev: Option<BTreeSet<u8>>,
    learned: [Option<String>; COLUMNS as usize],
}

impl Tracked {
    /// Records this frame's belt and returns the slots that just emptied with their refill candidates.
    fn plan(&mut self, config: &Config, slots: &[BeltSlotInfo]) -> Vec<(u8, Vec<String>)> {
        let occupied = |s: &BeltSlotInfo| s.item_unit_id.is_some();
        let candidates: Vec<Vec<String>> = (0..COLUMNS)
            .map(|c| {
                let first = slots.iter().find(|s| s.slot == c && occupied(s)).and_then(|s| s.code.as_deref());
                let empty = !slots.iter().any(|s| s.slot % COLUMNS == c && occupied(s));
                config.candidates(c.into(), first, empty, self.learned[usize::from(c)].as_deref())
            })
            .collect();
        let now: BTreeSet<u8> = slots.iter().filter(|s| occupied(s)).map(|s| s.slot).collect();
        let mut plan: Vec<(u8, Vec<String>)> = match &self.prev {
            Some(prev) => slots
                .iter()
                .filter(|s| !occupied(s) && prev.contains(&s.slot))
                .map(|s| (s.slot, candidates[usize::from(s.slot % COLUMNS)].clone()))
                .filter(|(_, c)| !c.is_empty())
                .collect(),
            None => Vec::new(),
        };
        plan.sort_by_key(|(slot, _)| *slot);
        self.prev = Some(now);
        if config.match_first_slot {
            for (learned, c) in self.learned.iter_mut().zip(&candidates) {
                *learned = c.first().cloned();
            }
        }
        plan
    }
}

fn refill(bridge: &dyn ModWorldBridge, log: &dyn Fn(&str), player: u32, plan: &[(u8, Vec<String>)]) {
    if plan.is_empty() {
        return;
    }
    let items = match bridge.player_items(player) {
        Ok(items) => items,
        Err(err) => return log(&format!("player {player}: cannot list items: {err}")),
    };
    let mut taken = BTreeSet::new();
    for (slot, codes) in plan {
        let pick = codes.iter().find_map(|code| {
            items
                .iter()
                .filter(|i| i.location == ItemLocation::Inventory && &i.code == code && !taken.contains(&i.unit_id))
                .min_by_key(|i| (i.y, i.x, i.unit_id))
        });
        let Some(item) = pick else { continue };
        let request = MoveItemRequest {
            player_unit_id: player,
            item_unit_id: item.unit_id,
            to: ItemLocation::Belt { slot: *slot },
            x: 0,
            y: 0,
        };
        match bridge.move_item(request) {
            Ok(_) => {
                taken.insert(item.unit_id);
            }
            Err(err) => log(&format!("player {player}: belt slot {slot} refill refused: {err}")),
        }
    }
}

struct BeltRefill {
    store: Arc<BuiltinConfigStore>,
    config: Option<Arc<Config>>,
    players: Arc<Mutex<BTreeMap<u32, Tracked>>>,
}

fn mod_config(store: &BuiltinConfigStore, mod_id: &str) -> Option<ModConfig> {
    store.by_mod.read().unwrap_or_else(|e| e.into_inner()).get(mod_id).cloned()
}

impl ModPlugin for BeltRefill {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(BELT_REFILL_NAME, "Belt Refill", "0.1.0");
        meta.required = false;
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        let mod_id = ctx.plugin_id().as_str().to_owned();
        if !self.store.is_enabled(&mod_id, BELT_REFILL_NAME) {
            return Ok(());
        }
        let Some(bridge) = ctx.world_bridge().cloned() else {
            ctx.log(LogLevel::Warn, "belt-refill is enabled but the host has no world bridge");
            return Ok(());
        };
        let config = Arc::new(Config::read(mod_config(&self.store, &mod_id).as_ref()));
        self.config = Some(Arc::clone(&config));
        let players = Arc::clone(&self.players);
        let logger: Arc<dyn ModLogger> = Arc::clone(ctx.logger());
        ctx.register_hook::<LifecycleFrameTick, _>(Phase::After, 0, move |_| {
            let log = |msg: &str| logger.log(&mod_id, LogLevel::Debug, msg);
            let mut players = players.lock().unwrap_or_else(|e| e.into_inner());
            let mut gone = Vec::new();
            for (&player, tracked) in players.iter_mut() {
                match bridge.belt_slots(player) {
                    Ok(slots) => refill(bridge.as_ref(), &log, player, &tracked.plan(&config, &slots)),
                    Err(BridgeError::UnknownUnit(_)) => gone.push(player),
                    Err(err) => log(&format!("player {player}: belt unavailable: {err}")),
                }
            }
            for player in gone {
                players.remove(&player);
            }
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, sender_id: u32, _channel_id: u16, payload: &[u8]) -> ModResult<()> {
        if self.config.is_none() || sender_id == 0 || payload.len() > MAX_FRAME {
            return Ok(());
        }
        let mut players = self.players.lock().unwrap_or_else(|e| e.into_inner());
        match *payload {
            [OP_SET, flag @ (0 | 1)] => {
                if flag == 1 {
                    players.entry(sender_id).or_default();
                } else {
                    players.remove(&sender_id);
                }
            }
            [OP_QUERY] => {}
            _ => return Ok(()),
        }
        let status = [OP_STATUS, u8::from(players.contains_key(&sender_id))];
        if let Err(err) = ctx.send_mod_message(ModNetTarget::Player(sender_id), &status) {
            ctx.log(LogLevel::Debug, &format!("belt-refill status to {sender_id} failed: {err}"));
        }
        Ok(())
    }
}

pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(BeltRefill { store, config: None, players: Arc::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{
        BridgeItem, HookRegistry, LifecycleFrameTickPayload, ModManager, ModManifest, ModNetSender,
        MoveItemOutcome, OutboundModMessage, WorldUnitSnapshot,
    };

    #[derive(Default)]
    struct MockWorld {
        belts: Mutex<BTreeMap<u32, Vec<BeltSlotInfo>>>,
        items: Mutex<BTreeMap<u32, Vec<BridgeItem>>>,
        moves: Mutex<Vec<MoveItemRequest>>,
    }

    impl ModWorldBridge for MockWorld {
        fn query_monsters_and_corpses(&self) -> Result<Vec<WorldUnitSnapshot>, String> {
            Ok(Vec::new())
        }
        fn set_corpse_airborne(&self, _: u32, _: bool) -> Result<bool, String> {
            Ok(false)
        }
        fn land_corpse(&self, _: u32, _: i32, _: i32) -> Result<Option<(i32, i32)>, String> {
            Ok(None)
        }
        fn belt_slots(&self, player: u32) -> Result<Vec<BeltSlotInfo>, BridgeError> {
            self.belts.lock().unwrap().get(&player).cloned().ok_or(BridgeError::UnknownUnit(player))
        }
        fn player_items(&self, player: u32) -> Result<Vec<BridgeItem>, BridgeError> {
            self.items.lock().unwrap().get(&player).cloned().ok_or(BridgeError::UnknownUnit(player))
        }
        fn move_item(&self, req: MoveItemRequest) -> Result<MoveItemOutcome, BridgeError> {
            let mut items = self.items.lock().unwrap();
            let list = items.get_mut(&req.player_unit_id).ok_or(BridgeError::UnknownUnit(req.player_unit_id))?;
            let at = list.iter().position(|i| i.unit_id == req.item_unit_id).ok_or(BridgeError::UnknownUnit(req.item_unit_id))?;
            let item = list.remove(at);
            let ItemLocation::Belt { slot } = req.to else { return Err(BridgeError::InvalidRequest("belt only".into())) };
            let mut belts = self.belts.lock().unwrap();
            let cell = belts.get_mut(&req.player_unit_id).unwrap().iter_mut().find(|c| c.slot == slot).unwrap();
            *cell = BeltSlotInfo { slot, item_unit_id: Some(item.unit_id), code: Some(item.code), quantity: 1 };
            self.moves.lock().unwrap().push(req);
            Ok(MoveItemOutcome::Moved { from: item.location, to: req.to })
        }
    }

    struct VecSender(Arc<Mutex<Vec<OutboundModMessage>>>);
    impl ModNetSender for VecSender {
        fn channel_for_mod(&self, _: &str) -> Option<u16> {
            Some(1)
        }
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push(OutboundModMessage { target, channel_id, payload: payload.to_vec() });
            Ok(())
        }
    }

    struct Harness {
        hooks: Arc<HookRegistry>,
        manager: ModManager,
        world: Arc<MockWorld>,
        sent: Arc<Mutex<Vec<OutboundModMessage>>>,
        frame: u64,
    }

    fn harness(config: &str) -> Harness {
        let toml = format!("id = 'belt'\nname = 'Belt'\nbuiltin_plugin = 'belt-refill'\n[config.belt-refill]\n{config}");
        let manifest = ModManifest::parse_toml(&toml).unwrap();
        let store = BuiltinConfigStore::new();
        store.set("belt", manifest.config.clone());
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager.set_server_mode(true);
        super::super::register_all(manager.builtins_mut(), &store);
        let (world, sent) = (Arc::new(MockWorld::default()), Arc::new(Mutex::new(Vec::new())));
        manager.set_net_sender(Arc::new(VecSender(Arc::clone(&sent))));
        manager.set_world_bridge(Arc::clone(&world) as Arc<dyn ModWorldBridge>);
        manager.register_manifest(manifest, None).unwrap();
        manager.enable_all().unwrap();
        Harness { hooks, manager, world, sent, frame: 0 }
    }

    impl Harness {
        fn tick(&mut self) {
            self.frame += 1;
            self.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: self.frame, dt_seconds: 0.04 });
        }
        fn send(&mut self, player: u32, payload: &[u8]) {
            self.manager.dispatch_net_message("belt", player, 1, payload).unwrap();
        }
        fn opt_in(&mut self, player: u32) {
            self.send(player, &[OP_SET, 1]);
        }
        fn set_belt(&self, player: u32, cells: &[(u8, Option<&str>)]) {
            let belt = cells
                .iter()
                .map(|&(slot, code)| BeltSlotInfo {
                    slot,
                    item_unit_id: code.map(|_| 100 + u32::from(slot)),
                    code: code.map(str::to_owned),
                    quantity: 1,
                })
                .collect();
            self.world.belts.lock().unwrap().insert(player, belt);
        }
        fn set_inventory(&self, player: u32, stock: &[(u32, &str, u8, u8)]) {
            let items = stock
                .iter()
                .map(|&(unit_id, code, x, y)| BridgeItem {
                    unit_id,
                    code: code.to_owned(),
                    location: ItemLocation::Inventory,
                    x,
                    y,
                    width: 1,
                    height: 1,
                    quality: 2,
                    item_level: 1,
                    quantity: 1,
                })
                .collect();
            self.world.items.lock().unwrap().insert(player, items);
        }
        fn moves(&self) -> Vec<(u32, u32, ItemLocation)> {
            self.world.moves.lock().unwrap().iter().map(|m| (m.player_unit_id, m.item_unit_id, m.to)).collect()
        }
        fn replies(&self) -> Vec<(ModNetTarget, Vec<u8>)> {
            self.sent.lock().unwrap().iter().map(|m| (m.target, m.payload.clone())).collect()
        }
    }

    const ON: &str = "enabled = true";

    #[test]
    fn matching_vectors() {
        let never = ["ey2".to_owned(), "b@b".to_owned()];
        assert_eq!(matched_code(Some("hp3"), false, Some("hp5"), &never), Some("hp3"));
        assert_eq!(matched_code(Some("mp1"), false, None, &never), Some("mp1"));
        assert_eq!(matched_code(Some("rvs"), false, Some("rvl"), &never), Some("rvs"));
        assert_eq!(matched_code(None, true, Some("hp4"), &never), None);
        assert_eq!(matched_code(None, true, None, &never), None);
        assert_eq!(matched_code(None, false, Some("hp4"), &never), Some("hp4"));
        assert_eq!(matched_code(Some("ey2"), false, Some("hp5"), &never), None);
        assert_eq!(matched_code(Some("b@b"), false, None, &never), None);
        assert!(is_never("b@b", &never));
        assert!(!is_never("hp5", &never));
        assert!(!is_never("ey2", &[]));
    }

    #[test]
    fn emptied_slot_is_refilled_from_the_inventory_in_the_same_column() {
        let mut h = harness(ON);
        h.opt_in(1);
        h.set_belt(1, &[(0, Some("hp3")), (1, Some("mp1")), (4, Some("hp3")), (5, Some("mp1"))]);
        h.set_inventory(1, &[(7, "mp1", 0, 0), (8, "hp3", 3, 0), (9, "hp3", 1, 0)]);
        h.tick();
        assert!(h.moves().is_empty());
        h.set_belt(1, &[(0, Some("hp3")), (1, Some("mp1")), (4, None), (5, Some("mp1"))]);
        h.tick();
        assert_eq!(h.moves(), [(1, 9, ItemLocation::Belt { slot: 4 })]);
        h.tick();
        assert_eq!(h.moves().len(), 1, "a refilled slot does not trigger again");
    }

    #[test]
    fn a_belt_already_empty_when_first_seen_is_not_refilled() {
        let mut h = harness(ON);
        h.opt_in(1);
        h.set_belt(1, &[(0, Some("hp3")), (4, None)]);
        h.set_inventory(1, &[(8, "hp3", 0, 0)]);
        h.tick();
        h.tick();
        assert!(h.moves().is_empty());
    }

    #[test]
    fn players_are_opted_out_until_they_toggle_on() {
        let mut h = harness(ON);
        h.set_belt(1, &[(0, Some("hp3")), (4, Some("hp3"))]);
        h.set_inventory(1, &[(8, "hp3", 0, 0)]);
        h.tick();
        h.set_belt(1, &[(0, Some("hp3")), (4, None)]);
        h.tick();
        assert!(h.moves().is_empty());
        h.send(1, &[OP_QUERY]);
        h.opt_in(1);
        h.send(1, &[OP_SET, 0]);
        let status = |on: u8| (ModNetTarget::Player(1), vec![OP_STATUS, on]);
        assert_eq!(h.replies(), [status(0), status(1), status(0)]);
        h.set_belt(1, &[(0, Some("hp3")), (4, Some("hp3"))]);
        h.tick();
        h.set_belt(1, &[(0, Some("hp3")), (4, None)]);
        h.tick();
        assert!(h.moves().is_empty(), "opted out again");
    }

    #[test]
    fn malformed_and_unknown_frames_are_ignored() {
        let mut h = harness(ON);
        let oversized = [vec![OP_SET, 1], vec![0; 223]].concat();
        for payload in [&[][..], &[0xFF], &[OP_SET], &[OP_SET, 2], &[OP_SET, 1, 0], &[OP_QUERY, 0], &[OP_STATUS, 1], &oversized] {
            h.send(1, payload);
        }
        h.send(0, &[OP_SET, 1]);
        assert!(h.replies().is_empty());
        h.send(1, &[OP_QUERY]);
        assert_eq!(h.replies(), [(ModNetTarget::Player(1), vec![OP_STATUS, 0])]);
    }

    #[test]
    fn column_rules_follow_the_bottom_slot() {
        let mut h = harness("enabled = true\nnever_refill = ['ey2']");
        h.opt_in(1);
        h.set_inventory(1, &[(7, "mp1", 0, 0), (8, "hp3", 1, 0), (9, "ey2", 2, 0)]);
        // column 0 hp3 (shifts), column 1 elixir at the bottom, column 2 a single potion, column 3 mp1 at the bottom
        h.set_belt(1, &[(0, Some("hp3")), (1, Some("ey2")), (2, Some("hp3")), (3, Some("mp1")), (4, Some("hp3")), (5, Some("ey2"))]);
        h.tick();
        h.set_belt(1, &[(0, None), (1, Some("ey2")), (2, None), (3, Some("mp1")), (4, Some("hp3")), (5, None)]);
        h.tick();
        // column 0: bottom emptied under an item, keeps hp3; column 1: never code; column 2: column now empty
        assert_eq!(h.moves(), [(1, 8, ItemLocation::Belt { slot: 0 })]);
    }

    #[test]
    fn a_column_stays_empty_until_the_player_stocks_its_bottom_slot() {
        let mut h = harness(ON);
        h.opt_in(1);
        h.set_inventory(1, &[(8, "hp3", 0, 0)]);
        h.set_belt(1, &[(0, Some("hp3")), (4, None)]);
        h.tick();
        h.set_belt(1, &[(0, None), (4, None)]);
        h.tick();
        assert!(h.moves().is_empty());
    }

    #[test]
    fn fixed_columns_refill_in_priority_order() {
        let config = "enabled = true\nmatch_first_slot = false\n[config.belt-refill.column1]\nconsumables = ['hp5', 'hp4']";
        for (stock, expected) in [([(7, "hp4", 0, 0), (8, "hp5", 1, 0)], 8), ([(7, "hp4", 0, 0), (8, "mp1", 1, 0)], 7)] {
            let mut h = harness(config);
            h.opt_in(1);
            h.set_belt(1, &[(0, Some("mp1")), (4, Some("hp4"))]);
            h.set_inventory(1, &stock);
            h.tick();
            h.set_belt(1, &[(0, Some("mp1")), (4, None)]);
            h.tick();
            assert_eq!(h.moves(), [(1, expected, ItemLocation::Belt { slot: 4 })]);
        }
    }

    #[test]
    fn two_emptied_slots_take_two_distinct_potions_in_backpack_order() {
        let mut h = harness(ON);
        h.opt_in(1);
        h.set_belt(1, &[(0, Some("hp3")), (4, Some("hp3")), (8, Some("hp3"))]);
        h.set_inventory(1, &[(7, "hp3", 5, 1), (8, "hp3", 0, 1), (9, "hp3", 2, 0)]);
        h.tick();
        h.set_belt(1, &[(0, Some("hp3")), (4, None), (8, None)]);
        h.tick();
        assert_eq!(h.moves(), [(1, 9, ItemLocation::Belt { slot: 4 }), (1, 8, ItemLocation::Belt { slot: 8 })]);
    }

    #[test]
    fn an_empty_inventory_refills_nothing() {
        let mut h = harness(ON);
        h.opt_in(1);
        h.set_belt(1, &[(0, Some("hp3")), (4, Some("hp3"))]);
        h.set_inventory(1, &[]);
        h.tick();
        h.set_belt(1, &[(0, Some("hp3")), (4, None)]);
        h.tick();
        h.tick();
        assert!(h.moves().is_empty());
    }

    #[test]
    fn a_builtin_that_is_not_enabled_does_nothing() {
        for config in ["", "enabled = false"] {
            let mut h = harness(config);
            h.opt_in(1);
            h.set_belt(1, &[(0, Some("hp3")), (4, Some("hp3"))]);
            h.set_inventory(1, &[(8, "hp3", 0, 0)]);
            h.tick();
            h.set_belt(1, &[(0, Some("hp3")), (4, None)]);
            h.tick();
            assert!(h.moves().is_empty() && h.replies().is_empty());
        }
    }

    #[test]
    fn players_are_isolated_and_departed_players_are_dropped() {
        let mut h = harness(ON);
        h.opt_in(1);
        h.opt_in(2);
        for player in [1, 2, 3] {
            h.set_belt(player, &[(0, Some("hp3")), (4, Some("hp3"))]);
            h.set_inventory(player, &[(u32::from(player) * 10, "hp3", 0, 0)]);
        }
        h.tick();
        for player in [1, 2, 3] {
            h.set_belt(player, &[(0, Some("hp3")), (4, None)]);
        }
        h.world.belts.lock().unwrap().remove(&1);
        h.tick();
        assert_eq!(h.moves(), [(2, 20, ItemLocation::Belt { slot: 4 })]);
        assert_eq!(h.world.items.lock().unwrap()[&3].len(), 1, "an opted-out player keeps their potion");
        h.set_belt(1, &[(0, Some("hp3")), (4, None)]);
        h.tick();
        assert_eq!(h.moves().len(), 1, "player 1 was dropped when they left and must opt in again");
    }
}
