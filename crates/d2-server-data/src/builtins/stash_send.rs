//! Off-by-default `stash-send` builtin: moves a backpack item into a shared stash tab over the mod channel.
//!
//! Frames (little endian, at most [`MAX_FRAME`] bytes): request `[1][guid u32][tab u8]`, reply `[2][status u8][guid u32][tab u8][len u8][text]`.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use d2_mod::net::builtin_wire::stash_send as wire;
use d2_mod::{
    BridgeError, BridgeItem, ItemLocation, LogLevel, ModConfig, ModContext, ModNetTarget, ModPlugin, ModResult,
    ModWorldBridge, MoveItemRequest, PluginMetadata,
};

use super::BuiltinConfigStore;

pub const STASH_SEND_NAME: &str = "stash-send";
/// Sentinel tab id routing a backpack item into the stackable materials pool.
pub const TAB_MATERIALS: u8 = u8::MAX;

pub use wire::{slot_has_room, SendStatus, MAX_FRAME, OP_REPLY, OP_REQUEST, STACK_CAP};
use wire::{encode_reply, parse_request, Request};

const BURST: u64 = 40;
const REFILL_MS_PER_REQUEST: u64 = 100;

/// Which shared-stash tabs stack and which item codes may go on them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StackableRules {
    pages: BTreeSet<u8>,
    codes: BTreeSet<String>,
}

impl StackableRules {
    pub fn new(pages: impl IntoIterator<Item = u8>, codes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self { pages: pages.into_iter().collect(), codes: codes.into_iter().map(Into::into).collect() }
    }

    /// Reads `stash-send.stackable_pages` (integers) and `stash-send.stackable_codes` (strings).
    pub fn from_config(config: &ModConfig) -> Self {
        let list = |key: &str| config.get(&format!("{STASH_SEND_NAME}.{key}")).and_then(|v| v.as_array()).cloned();
        let pages = list("stackable_pages").unwrap_or_default();
        let codes = list("stackable_codes").unwrap_or_default();
        Self::new(
            pages.iter().filter_map(|v| v.as_integer()).filter_map(|n| u8::try_from(n).ok()),
            codes.iter().filter_map(|v| v.as_str()).map(str::to_owned),
        )
    }

    fn is_stackable_page(&self, page: u8) -> bool {
        self.pages.contains(&page)
    }

    fn is_eligible(&self, code: &str) -> bool {
        self.codes.contains(code)
    }
}

fn first_free_spot(page_width: u8, page_height: u8, on_page: &[&BridgeItem], (w, h): (u8, u8)) -> Option<(u8, u8)> {
    let (pw, ph, w, h) = (page_width as usize, page_height as usize, w.max(1) as usize, h.max(1) as usize);
    let mut taken = vec![false; pw * ph];
    for item in on_page {
        for dy in 0..item.height.max(1) as usize {
            for dx in 0..item.width.max(1) as usize {
                let (x, y) = (item.x as usize + dx, item.y as usize + dy);
                if x < pw && y < ph {
                    taken[y * pw + x] = true;
                }
            }
        }
    }
    let fits = |x: usize, y: usize| (0..h).all(|dy| (0..w).all(|dx| !taken[(y + dy) * pw + x + dx]));
    let (max_x, max_y) = (pw.checked_sub(w)?, ph.checked_sub(h)?);
    (0..=max_y).flat_map(|y| (0..=max_x).map(move |x| (x, y))).find(|&(x, y)| fits(x, y)).map(|(x, y)| (x as u8, y as u8))
}

fn send_item(bridge: &dyn ModWorldBridge, rules: &StackableRules, player: u32, req: Request) -> SendStatus {
    let info = match bridge.stash_page_info(player) {
        Ok(info) => info,
        Err(BridgeError::Unsupported) => return SendStatus::Unsupported,
        Err(_) => return SendStatus::StashClosed,
    };
    if info.page_count == 0 || info.page_width == 0 || info.page_height == 0 {
        return SendStatus::StashClosed;
    }
    if req.tab != TAB_MATERIALS && req.tab >= info.page_count {
        return SendStatus::BadTab;
    }
    let items = match bridge.player_items(player) {
        Ok(items) => items,
        Err(BridgeError::Unsupported) => return SendStatus::Unsupported,
        Err(_) => return SendStatus::Denied,
    };
    let Some(item) = items.iter().find(|i| i.unit_id == req.guid) else {
        return SendStatus::UnknownItem;
    };
    if item.location != ItemLocation::Inventory {
        return SendStatus::NotInBackpack;
    }
    let to = ItemLocation::SharedStash { page: req.tab };
    if req.tab == TAB_MATERIALS {
        return match bridge.move_item(MoveItemRequest { player_unit_id: player, item_unit_id: item.unit_id, to, x: 0, y: 0 }) {
            Ok(_) => SendStatus::Sent,
            Err(BridgeError::Unsupported) => SendStatus::Unsupported,
            Err(BridgeError::UnknownUnit(_)) => SendStatus::UnknownItem,
            Err(_) => SendStatus::Denied,
        };
    }
    let on_page: Vec<&BridgeItem> = items.iter().filter(|i| i.location == to).collect();
    let merge_cell = if rules.is_stackable_page(req.tab) {
        if !rules.is_eligible(&item.code) {
            return SendStatus::NotEligible;
        }
        let same: Vec<&&BridgeItem> = on_page.iter().filter(|i| i.code == item.code).collect();
        if !slot_has_room(same.iter().map(|i| i.quantity).sum(), item.quantity) {
            return SendStatus::StackFull;
        }
        same.first().map(|i| (i.x, i.y))
    } else {
        None
    };
    let mut spot = merge_cell;
    if let Some((x, y)) = spot {
        match bridge.move_item(MoveItemRequest { player_unit_id: player, item_unit_id: item.unit_id, to, x, y }) {
            Ok(_) => return SendStatus::Sent,
            Err(BridgeError::Unsupported) => return SendStatus::Unsupported,
            Err(BridgeError::UnknownUnit(_)) => return SendStatus::UnknownItem,
            Err(_) => spot = None,
        }
    }
    let Some((x, y)) = spot.or_else(|| first_free_spot(info.page_width, info.page_height, &on_page, (item.width, item.height))) else {
        return SendStatus::PageFull;
    };
    match bridge.move_item(MoveItemRequest { player_unit_id: player, item_unit_id: item.unit_id, to, x, y }) {
        Ok(_) => SendStatus::Sent,
        Err(BridgeError::Unsupported) => SendStatus::Unsupported,
        Err(BridgeError::UnknownUnit(_)) => SendStatus::UnknownItem,
        Err(_) => SendStatus::Denied,
    }
}

/// Counters of what the plugin ignored or answered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendStashStats {
    pub ignored: u64,
    pub rate_limited: u64,
    pub sent: u64,
    pub refused: u64,
}

#[derive(Default)]
struct AtomicStats {
    ignored: AtomicU64,
    rate_limited: AtomicU64,
    sent: AtomicU64,
    refused: AtomicU64,
}

impl AtomicStats {
    fn snapshot(&self) -> SendStashStats {
        let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
        SendStashStats {
            ignored: load(&self.ignored),
            rate_limited: load(&self.rate_limited),
            sent: load(&self.sent),
            refused: load(&self.refused),
        }
    }
}

type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

struct StashSend {
    store: Arc<BuiltinConfigStore>,
    rules: StackableRules,
    clock: Clock,
    active: bool,
    /// Per sender: request budget in milliseconds of refill, and the clock reading it was computed at.
    buckets: HashMap<u32, (u64, u64)>,
    stats: Arc<AtomicStats>,
}

impl StashSend {
    fn new(store: Arc<BuiltinConfigStore>, rules: StackableRules, clock: Clock) -> Self {
        Self { store, rules, clock, active: false, buckets: HashMap::new(), stats: Arc::default() }
    }

    fn allow(&mut self, sender: u32) -> bool {
        let now = (self.clock)();
        let cap = BURST * REFILL_MS_PER_REQUEST;
        let (budget, last) = self.buckets.entry(sender).or_insert((cap, now));
        *budget = (*budget + now.saturating_sub(*last)).min(cap);
        *last = now;
        match budget.checked_sub(REFILL_MS_PER_REQUEST) {
            Some(rest) => {
                *budget = rest;
                true
            }
            None => false,
        }
    }
}

impl ModPlugin for StashSend {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(STASH_SEND_NAME, "Stash Send", "0.1.0");
        meta.required = false;
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        let mod_id = ctx.plugin_id().as_str();
        self.active = self.store.is_enabled(mod_id, STASH_SEND_NAME);
        if self.active && self.rules == StackableRules::default() {
            if let Some(config) = self.store.config(mod_id) {
                self.rules = StackableRules::from_config(&config);
            }
        }
        Ok(())
    }

    fn on_disable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        self.active = false;
        let s = self.stats.snapshot();
        ctx.log(LogLevel::Debug, &format!("stash-send: {s:?}"));
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, sender_id: u32, channel_id: u16, payload: &[u8]) -> ModResult<()> {
        if !self.active {
            return Ok(());
        }
        let Some(req) = parse_request(payload).filter(|_| payload.len() <= MAX_FRAME) else {
            self.stats.ignored.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        };
        if !self.allow(sender_id) {
            self.stats.rate_limited.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let status = match ctx.world_bridge() {
            Some(bridge) => send_item(bridge.as_ref(), &self.rules, sender_id, req),
            None => SendStatus::Unsupported,
        };
        let counter = if status == SendStatus::Sent { &self.stats.sent } else { &self.stats.refused };
        counter.fetch_add(1, Ordering::Relaxed);
        if let Err(err) = ctx.send_mod_message_on_channel(ModNetTarget::Player(sender_id), channel_id, &encode_reply(status, req)) {
            ctx.log(LogLevel::Warn, &format!("stash-send reply to {sender_id} failed: {err}"));
        }
        Ok(())
    }
}

/// Builds the plugin with no stackable tabs configured, so every stackable-tab request is refused.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    let start = Instant::now();
    let clock: Clock = Arc::new(move || start.elapsed().as_millis() as u64);
    Box::new(StashSend::new(store, StackableRules::default(), clock))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use d2_mod::{HookRegistry, ModManifest, ModNetSender, MoveItemOutcome, ModLogger, PluginId, StashPageInfo};

    use super::*;

    const MOD: &str = "tabs";
    const PLAYER: u32 = 10;

    #[derive(Default)]
    struct World {
        items: BTreeMap<u32, Vec<BridgeItem>>,
        stash: BTreeMap<u32, StashPageInfo>,
        moves: Vec<MoveItemRequest>,
        deny: bool,
    }

    #[derive(Default)]
    struct MockWorld(Mutex<World>);

    impl ModWorldBridge for MockWorld {
        fn query_monsters_and_corpses(&self) -> Result<Vec<d2_mod::WorldUnitSnapshot>, String> {
            Ok(Vec::new())
        }
        fn set_corpse_airborne(&self, _: u32, _: bool) -> Result<bool, String> {
            Ok(false)
        }
        fn land_corpse(&self, _: u32, _: i32, _: i32) -> Result<Option<(i32, i32)>, String> {
            Ok(None)
        }
        fn player_items(&self, player: u32) -> Result<Vec<BridgeItem>, BridgeError> {
            self.0.lock().unwrap().items.get(&player).cloned().ok_or(BridgeError::UnknownUnit(player))
        }
        fn stash_page_info(&self, player: u32) -> Result<StashPageInfo, BridgeError> {
            self.0.lock().unwrap().stash.get(&player).cloned().ok_or_else(|| BridgeError::Denied("stash closed".into()))
        }
        fn move_item(&self, req: MoveItemRequest) -> Result<MoveItemOutcome, BridgeError> {
            let mut world = self.0.lock().unwrap();
            if world.deny {
                return Err(BridgeError::Denied("no".into()));
            }
            let item = world
                .items
                .get_mut(&req.player_unit_id)
                .and_then(|items| items.iter_mut().find(|i| i.unit_id == req.item_unit_id))
                .ok_or(BridgeError::UnknownUnit(req.item_unit_id))?;
            let from = std::mem::replace(&mut item.location, req.to);
            (item.x, item.y) = (req.x, req.y);
            world.moves.push(req);
            Ok(MoveItemOutcome::Moved { from, to: req.to })
        }
    }

    struct Silent;

    impl ModLogger for Silent {
        fn log(&self, _: &str, _: LogLevel, _: &str) {}
    }

    #[derive(Default)]
    struct MockSender(Mutex<Vec<(ModNetTarget, u16, Vec<u8>)>>);

    impl ModNetSender for MockSender {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push((target, channel_id, payload.to_vec()));
            Ok(())
        }
        fn channel_for_mod(&self, _: &str) -> Option<u16> {
            Some(7)
        }
    }

    fn item(unit_id: u32, code: &str, location: ItemLocation, (x, y): (u8, u8), (width, height): (u8, u8), quantity: u32) -> BridgeItem {
        BridgeItem { unit_id, code: code.into(), location, x, y, width, height, quality: 2, item_level: 1, quantity }
    }

    fn pack(unit_id: u32, code: &str) -> BridgeItem {
        item(unit_id, code, ItemLocation::Inventory, (0, 0), (1, 1), 1)
    }

    fn on_tab(unit_id: u32, code: &str, tab: u8, at: (u8, u8), size: (u8, u8), quantity: u32) -> BridgeItem {
        item(unit_id, code, ItemLocation::SharedStash { page: tab }, at, size, quantity)
    }

    struct Rig {
        world: Arc<MockWorld>,
        sender: Arc<MockSender>,
        plugin: StashSend,
        ctx: ModContext,
        now: Arc<AtomicU64>,
    }

    impl Rig {
        fn new(enabled: bool, with_bridge: bool) -> Self {
            let store = BuiltinConfigStore::new();
            if enabled {
                let toml = format!("id = '{MOD}'\nname = 'Tabs'\n[config.stash-send]\nenabled = true");
                store.set(MOD, ModManifest::parse_toml(&toml).unwrap().config);
            }
            let world = Arc::new(MockWorld::default());
            {
                let mut w = world.0.lock().unwrap();
                for player in [PLAYER, PLAYER + 1] {
                    w.stash.insert(player, StashPageInfo { page_count: 3, page_width: 4, page_height: 3, items_per_page: vec![] });
                    w.items.insert(player, Vec::new());
                }
            }
            let sender = Arc::new(MockSender::default());
            let now = Arc::new(AtomicU64::new(0));
            let clock_now = Arc::clone(&now);
            let rules = StackableRules::new([2], ["r01", "r33", "gcw", "yo1", "g$a"]);
            let mut plugin = StashSend::new(store, rules, Arc::new(move || clock_now.load(Ordering::Relaxed)));
            let bridge: Option<Arc<dyn ModWorldBridge>> = with_bridge.then(|| Arc::clone(&world) as Arc<dyn ModWorldBridge>);
            let mut ctx = ModContext::new(PluginId::from(MOD), Arc::new(HookRegistry::new()), None, Arc::new(Silent), None)
                .with_net_sender(Some(Arc::clone(&sender) as Arc<dyn ModNetSender>))
                .with_world_bridge(bridge);
            plugin.on_enable(&mut ctx).unwrap();
            Self { world, sender, plugin, ctx, now }
        }

        fn give(&self, player: u32, items: Vec<BridgeItem>) {
            self.world.0.lock().unwrap().items.get_mut(&player).unwrap().extend(items);
        }

        fn raw(&mut self, player: u32, frame: &[u8]) {
            self.plugin.on_net_message(&mut self.ctx, player, 7, frame).unwrap();
        }

        fn send(&mut self, player: u32, guid: u32, tab: u8) -> Option<(SendStatus, String)> {
            let before = self.sender.0.lock().unwrap().len();
            let mut frame = vec![OP_REQUEST];
            frame.extend_from_slice(&guid.to_le_bytes());
            frame.push(tab);
            self.raw(player, &frame);
            let log = self.sender.0.lock().unwrap();
            let (target, channel, bytes) = log.get(before)?;
            assert_eq!((*target, *channel), (ModNetTarget::Player(player), 7));
            assert!(bytes.len() <= MAX_FRAME && bytes[0] == OP_REPLY);
            assert_eq!(u32::from_le_bytes(bytes[2..6].try_into().unwrap()), guid);
            assert_eq!(bytes[6], tab);
            let text = String::from_utf8(bytes[8..].to_vec()).unwrap();
            assert_eq!(bytes[7] as usize, text.len());
            let status = SendStatus::from_u8(bytes[1]).unwrap();
            assert_eq!(text, status.message());
            Some((status, text))
        }

        fn status(&mut self, player: u32, guid: u32, tab: u8) -> SendStatus {
            self.send(player, guid, tab).expect("a reply").0
        }

        fn moves(&self) -> Vec<MoveItemRequest> {
            self.world.0.lock().unwrap().moves.clone()
        }

        fn stats(&self) -> SendStashStats {
            self.plugin.stats.snapshot()
        }
    }

    #[test]
    fn stack_cap_matches_the_reference_vectors() {
        // (slot count before, items already planned, expected send): the reference plan of an El Rune slot at 97, a full slot and an empty one.
        let vectors = [(97, 0, true), (97, 1, true), (97, 2, false), (98, 0, true), (98, 1, false), (99, 0, false), (0, 0, true), (0, 98, true), (0, 99, false)];
        for (stack, planned, send) in vectors {
            assert_eq!(slot_has_room(stack + planned, 1), send, "stack {stack} planned {planned}");
        }
        assert!(slot_has_room(90, 9) && !slot_has_room(90, 10) && slot_has_room(0, 0));
    }

    #[test]
    fn slot_codes_follow_the_reference_split() {
        let rules = StackableRules::new([2], ["r01", "r33", "gcw", "yo1", "g$a"]);
        for code in ["r01", "r33", "gcw", "yo1", "g$a"] {
            assert!(rules.is_eligible(code), "{code}");
        }
        for code in ["box", "hp1", "key", "r57", "cm1", "isc"] {
            assert!(!rules.is_eligible(code), "{code}");
        }
    }

    #[test]
    fn three_runes_into_a_slot_of_97_stop_at_the_cap_with_impossible() {
        let mut rig = Rig::new(true, true);
        rig.give(PLAYER, vec![on_tab(50, "r01", 2, (0, 0), (1, 1), 97), pack(1, "r01"), pack(2, "r01"), pack(3, "r01")]);
        assert_eq!(rig.status(PLAYER, 1, 2), SendStatus::Sent);
        assert_eq!(rig.status(PLAYER, 2, 2), SendStatus::Sent);
        assert_eq!(rig.send(PLAYER, 3, 2), Some((SendStatus::StackFull, "Impossible.".into())));
        assert_eq!(rig.moves().len(), 2);
        assert_eq!(rig.stats(), SendStashStats { sent: 2, refused: 1, ..Default::default() });
    }

    #[test]
    fn stackable_send_merges_into_the_existing_slot_cell() {
        let mut rig = Rig::new(true, true);
        rig.give(PLAYER, vec![on_tab(50, "gcw", 2, (3, 1), (1, 1), 5), pack(1, "gcw")]);
        assert_eq!(rig.status(PLAYER, 1, 2), SendStatus::Sent);
        let to = ItemLocation::SharedStash { page: 2 };
        assert_eq!(rig.moves(), vec![MoveItemRequest { player_unit_id: PLAYER, item_unit_id: 1, to, x: 3, y: 1 }]);
    }

    #[test]
    fn stackable_send_without_a_slot_takes_the_first_free_cell() {
        let mut rig = Rig::new(true, true);
        rig.give(PLAYER, vec![on_tab(50, "r01", 2, (0, 0), (1, 1), 1), pack(1, "yo1")]);
        assert_eq!(rig.status(PLAYER, 1, 2), SendStatus::Sent);
        assert_eq!((rig.moves()[0].x, rig.moves()[0].y), (1, 0));
    }

    #[test]
    fn non_stackable_send_takes_the_first_spot_that_fits_the_footprint() {
        let mut rig = Rig::new(true, true);
        let sword = item(1, "7cr", ItemLocation::Inventory, (0, 0), (2, 3), 1);
        rig.give(PLAYER, vec![on_tab(50, "box", 0, (0, 0), (1, 1), 1), on_tab(51, "box", 0, (1, 1), (1, 1), 1), sword]);
        assert_eq!(rig.status(PLAYER, 1, 0), SendStatus::Sent);
        let m = rig.moves()[0];
        assert_eq!((m.to, m.x, m.y), (ItemLocation::SharedStash { page: 0 }, 2, 0));
    }

    #[test]
    fn refusal_paths_reply_with_their_status_and_move_nothing() {
        let mut rig = Rig::new(true, true);
        let mut belt = pack(6, "hp1");
        belt.location = ItemLocation::Belt { slot: 0 };
        let wall: Vec<BridgeItem> = (0..4).flat_map(|x| (0..3).map(move |y| on_tab(100 + x as u32 * 3 + y as u32, "box", 1, (x, y), (1, 1), 1))).collect();
        rig.give(PLAYER, [vec![pack(1, "r01"), pack(2, "box"), pack(3, "key"), belt, on_tab(7, "box", 0, (0, 0), (1, 1), 1)], wall].concat());
        assert_eq!(rig.status(PLAYER, 1, 3), SendStatus::BadTab);
        assert_eq!(rig.status(PLAYER, 99, 0), SendStatus::UnknownItem);
        assert_eq!(rig.status(PLAYER, 6, 0), SendStatus::NotInBackpack);
        assert_eq!(rig.status(PLAYER, 7, 1), SendStatus::NotInBackpack);
        assert_eq!(rig.status(PLAYER, 2, 2), SendStatus::NotEligible);
        assert_eq!(rig.status(PLAYER, 2, 1), SendStatus::PageFull);
        rig.world.0.lock().unwrap().stash.remove(&PLAYER);
        assert_eq!(rig.status(PLAYER, 1, 0), SendStatus::StashClosed);
        rig.world.0.lock().unwrap().stash.insert(PLAYER, StashPageInfo { page_count: 0, page_width: 4, page_height: 3, items_per_page: vec![] });
        assert_eq!(rig.status(PLAYER, 1, 0), SendStatus::StashClosed);
        assert!(rig.moves().is_empty());
        assert_eq!(rig.stats().refused, 8);
    }

    #[test]
    fn a_bridge_denial_and_a_missing_bridge_are_clean_refusals() {
        let mut rig = Rig::new(true, true);
        rig.give(PLAYER, vec![pack(1, "box")]);
        rig.world.0.lock().unwrap().deny = true;
        assert_eq!(rig.status(PLAYER, 1, 0), SendStatus::Denied);
        assert!(rig.moves().is_empty());
        let mut bare = Rig::new(true, false);
        assert_eq!(bare.status(PLAYER, 1, 0), SendStatus::Unsupported);
    }

    #[test]
    fn a_disabled_builtin_answers_nothing() {
        let mut rig = Rig::new(false, true);
        rig.give(PLAYER, vec![pack(1, "box")]);
        assert_eq!(rig.send(PLAYER, 1, 0), None);
        assert!(rig.moves().is_empty());
        assert_eq!(rig.stats(), SendStashStats::default());
    }

    #[test]
    fn malformed_oversized_and_unknown_frames_are_ignored_and_counted() {
        let mut rig = Rig::new(true, true);
        rig.give(PLAYER, vec![pack(1, "box")]);
        let good = [OP_REQUEST, 1, 0, 0, 0, 0];
        let frames: [&[u8]; 6] = [&[], &[OP_REQUEST], &good[..5], &[OP_REPLY, 1, 0, 0, 0, 0], &[9, 1, 0, 0, 0, 0], &[OP_REQUEST, 1, 0, 0, 0, 0, 0]];
        for frame in frames {
            rig.raw(PLAYER, frame);
        }
        rig.raw(PLAYER, &vec![OP_REQUEST; MAX_FRAME + 1]);
        assert_eq!(rig.stats().ignored, 7);
        assert!(rig.sender.0.lock().unwrap().is_empty() && rig.moves().is_empty());
        assert_eq!(rig.status(PLAYER, 1, 0), SendStatus::Sent);
    }

    #[test]
    fn the_rate_limit_is_per_player_and_refills() {
        let mut rig = Rig::new(true, true);
        for _ in 0..BURST {
            assert_eq!(rig.status(PLAYER, 99, 0), SendStatus::UnknownItem);
        }
        assert_eq!(rig.send(PLAYER, 99, 0), None);
        assert_eq!(rig.stats().rate_limited, 1);
        assert_eq!(rig.status(PLAYER + 1, 99, 0), SendStatus::UnknownItem);
        rig.now.store(REFILL_MS_PER_REQUEST, Ordering::Relaxed);
        assert_eq!(rig.status(PLAYER, 99, 0), SendStatus::UnknownItem);
        assert_eq!(rig.send(PLAYER, 99, 0), None);
    }

    #[test]
    fn players_cannot_send_or_see_each_others_items() {
        let mut rig = Rig::new(true, true);
        rig.give(PLAYER, vec![pack(1, "box")]);
        rig.give(PLAYER + 1, vec![pack(2, "box")]);
        assert_eq!(rig.status(PLAYER + 1, 1, 0), SendStatus::UnknownItem);
        assert_eq!(rig.status(PLAYER, 2, 0), SendStatus::UnknownItem);
        assert_eq!(rig.status(PLAYER + 1, 2, 0), SendStatus::Sent);
        let moves = rig.moves();
        assert_eq!(moves.len(), 1);
        assert_eq!((moves[0].player_unit_id, moves[0].item_unit_id), (PLAYER + 1, 2));
        assert_eq!(rig.status(PLAYER + 5, 1, 0), SendStatus::StashClosed);
    }

    #[test]
    fn rules_load_from_the_builtin_config_table() {
        let toml = "id = 'tabs'\nname = 'Tabs'\n[config.stash-send]\nenabled = true\nstackable_pages = [2, 300, -1]\nstackable_codes = ['r01', 5]";
        let manifest = ModManifest::parse_toml(toml).unwrap();
        let rules = StackableRules::from_config(&manifest.config);
        assert_eq!(rules, StackableRules::new([2], ["r01"]));
        assert_eq!(StackableRules::from_config(&ModConfig::default()), StackableRules::default());

        let store = BuiltinConfigStore::new();
        store.set("tabs", manifest.config);
        let mut plugin = create(store);
        let world = Arc::new(MockWorld::default());
        {
            let mut w = world.0.lock().unwrap();
            w.stash.insert(PLAYER, StashPageInfo { page_count: 5, page_width: 10, page_height: 10, items_per_page: vec![0; 5] });
            w.items.insert(PLAYER, vec![pack(1, "r01"), pack(2, "box")]);
        }
        let sender = Arc::new(MockSender::default());
        let mut ctx = ModContext::new(PluginId::from("tabs"), Arc::new(HookRegistry::new()), None, Arc::new(Silent), None)
            .with_net_sender(Some(sender.clone()))
            .with_world_bridge(Some(world));
        plugin.on_enable(&mut ctx).unwrap();
        plugin.on_net_message(&mut ctx, PLAYER, 7, &wire::encode_request(Request { guid: 2, tab: 2 })).unwrap();
        plugin.on_net_message(&mut ctx, PLAYER, 7, &wire::encode_request(Request { guid: 1, tab: 2 })).unwrap();
        let replies: Vec<_> = sender.0.lock().unwrap().iter().filter_map(|(_, _, b)| wire::parse_reply(b)).map(|r| r.status).collect();
        assert_eq!(replies, vec![SendStatus::NotEligible, SendStatus::Sent]);
    }

    #[test]
    fn a_server_reply_equals_the_shared_golden_vector() {
        let mut rig = Rig::new(true, true);
        rig.give(PLAYER, vec![pack(1, "box")]);
        rig.raw(PLAYER, &wire::encode_request(Request { guid: 1, tab: 0 }));
        let golden = [2, 0, 1, 0, 0, 0, 0, 5, b'S', b'e', b'n', b't', b'.'];
        assert_eq!(rig.sender.0.lock().unwrap()[0].2, golden);
        assert_eq!(wire::encode_reply(SendStatus::Sent, Request { guid: 1, tab: 0 }), golden);
        rig.raw(PLAYER, &wire::encode_request(Request { guid: 9, tab: 2 }));
        let refused = rig.sender.0.lock().unwrap()[1].2.clone();
        assert_eq!(&refused[..8], &[2, 4, 9, 0, 0, 0, 2, 13]);
        assert_eq!(&refused[8..], b"No such item.");
    }

    #[test]
    fn reply_frames_fit_the_channel_limit_for_every_status() {
        for code in 0..10u8 {
            let status = SendStatus::ALL[code as usize];
            assert_eq!(status as u8, code);
            assert!(encode_reply(status, Request { guid: u32::MAX, tab: 255 }).len() <= MAX_FRAME);
        }
        assert_eq!(parse_request(&[OP_REQUEST, 1, 2, 3, 4, 5]), Some(Request { guid: 0x0403_0201, tab: 5 }));
    }

    #[test]
    fn materials_tab_sentinel_routes_to_materials_pool_and_free_grid_fallback_avoids_overlap() {
        let mut rig = Rig::new(true, true);
        rig.give(PLAYER, vec![pack(1, "r01")]);
        assert_eq!(rig.status(PLAYER, 1, TAB_MATERIALS), SendStatus::Sent);
        assert_eq!(rig.moves()[0].to, ItemLocation::SharedStash { page: TAB_MATERIALS });

        struct GridOnlyWorld(Mutex<Vec<BridgeItem>>);
        impl ModWorldBridge for GridOnlyWorld {
            fn query_monsters_and_corpses(&self) -> Result<Vec<d2_mod::WorldUnitSnapshot>, String> { Ok(Vec::new()) }
            fn set_corpse_airborne(&self, _: u32, _: bool) -> Result<bool, String> { Ok(false) }
            fn land_corpse(&self, _: u32, _: i32, _: i32) -> Result<Option<(i32, i32)>, String> { Ok(None) }
            fn player_items(&self, _: u32) -> Result<Vec<BridgeItem>, BridgeError> { Ok(self.0.lock().unwrap().clone()) }
            fn stash_page_info(&self, _: u32) -> Result<StashPageInfo, BridgeError> {
                Ok(StashPageInfo { page_count: 5, page_width: 4, page_height: 3, items_per_page: vec![] })
            }
            fn move_item(&self, req: MoveItemRequest) -> Result<MoveItemOutcome, BridgeError> {
                let mut items = self.0.lock().unwrap();
                if items.iter().any(|i| i.location == req.to && (i.x, i.y) == (req.x, req.y)) {
                    return Err(BridgeError::Denied("occupied".into()));
                }
                let item = items.iter_mut().find(|i| i.unit_id == req.item_unit_id).ok_or(BridgeError::UnknownUnit(req.item_unit_id))?;
                let from = std::mem::replace(&mut item.location, req.to);
                (item.x, item.y) = (req.x, req.y);
                Ok(MoveItemOutcome::Moved { from, to: req.to })
            }
        }

        let world = GridOnlyWorld(Mutex::new(vec![on_tab(10, "r01", 2, (0, 0), (1, 1), 1), pack(11, "r01")]));
        let rules = StackableRules::new([2], ["r01"]);
        assert_eq!(send_item(&world, &rules, PLAYER, Request { guid: 11, tab: 2 }), SendStatus::Sent);
        let placed = world.0.lock().unwrap().iter().find(|i| i.unit_id == 11).cloned().unwrap();
        assert_eq!((placed.location, placed.x, placed.y), (ItemLocation::SharedStash { page: 2 }, 1, 0));
    }
}
