//! Opt-in `combat-telemetry` builtin: buff, floating-damage and monster-display streams on one `0xEC` channel.
//!
//! Clean-room implementation by the d2-server contributors, AGPL-3.0-or-later; it uses only the public
//! `d2_mod` bridge (`unit_states`, `unit_state_timers`, `unit_resists`, `session_policy`) and the `server.combat.hit` hook.
//!
//! Wire sub-protocol (little endian, every server message is at most [`MAX_MESSAGE_BYTES`] bytes):
//! - `0x01` C2S `Subscribe` `[0x01][streams: u8]`: bit 0 buffs, bit 1 damage, bit 2 monster display; replaces the set.
//! - `0x02` C2S `Hover` `[0x02][unit_id: u32]`: asks for a monster's stats and resists.
//! - `0x10` S2C `BuffDiff` `[0x10][unit: u32][added: u8][removed: u8]` then `added` + `removed` state ids as `u16`.
//! - `0x11` S2C `Damage` `[0x11][count: u8]` then records `[victim: u32][hit_flags: u16][mask: u8][u32 per set bit]`.
//! - `0x12` S2C `MonsterInfo` `[0x12][unit: u32][class: u16][rarity: u8][alive: u8][hp: i32][immune: u8][6 x (cur: i16, max: i16)]`.
//! - `0x13` S2C `BuffTimers` `[0x13][unit: u32][count: u8]` then `count` x `[state: u16][remaining_frames: u32]` (`0` = untimed).
//!
//! Element order everywhere (mask bits, resist pairs): physical, magic, fire, cold, lightning, poison.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use d2_mod::net::builtin_wire::combat_telemetry::{
    decode_client_message, encode_buff_chunks, encode_buff_timers, encode_damage_batches, encode_monster_info, ClientMessage,
    HitEvent,
};
use d2_mod::net::StateTimer;
use d2_mod::{
    HookFlow, LifecycleFrameTick, ModContext, ModNetSender, ModNetTarget, ModPlugin, ModResult, ModWorldBridge,
    Phase, PluginMetadata, SerializedHookOutcome, SessionPolicy,
};

use serde::Deserialize;

use super::BuiltinConfigStore;

pub const COMBAT_TELEMETRY_NAME: &str = "combat-telemetry";

pub use d2_mod::net::builtin_wire::combat_telemetry::{
    MAX_MESSAGE_BYTES, STREAM_BUFFS, STREAM_DAMAGE, STREAM_MONSTER, SUB_BUFF_DIFF, SUB_BUFF_TIMERS, SUB_DAMAGE, SUB_HOVER,
    SUB_MONSTER_INFO, SUB_SUBSCRIBE,
};

/// Buff states are polled on frames divisible by this.
pub const BUFF_POLL_FRAMES: u64 = 25;
/// Client messages are counted per window of this many frames.
pub const RATE_WINDOW_FRAMES: u64 = 25;
pub const MAX_CLIENT_MESSAGES_PER_WINDOW: u32 = 8;
const MAX_PENDING_HOVERS: usize = 4;
const MAX_DAMAGE_MESSAGES_PER_FRAME: usize = 4;
const MAX_HITS_PER_FRAME: usize = 256;
const MONSTER_KIND: u8 = 1;
const PLAYER_KIND: u8 = 0;

/// Host source of party membership; the bridge exposes none, so the default knows no party.
pub trait PartyDirectory: Send + Sync {
    /// Units that share a party with `unit_id`, excluding `unit_id` itself.
    fn members(&self, unit_id: u32) -> Vec<u32>;
}

struct NoParty;

impl PartyDirectory for NoParty {
    fn members(&self, _unit_id: u32) -> Vec<u32> {
        Vec::new()
    }
}

/// A `server.combat.hit` payload with the player that owns a summoned attacker (`0` = none).
#[derive(Deserialize)]
struct HookHit {
    #[serde(flatten)]
    hit: HitEvent,
    #[serde(default)]
    attacker_owner_guid: u32,
}

impl HookHit {
    /// Whether a subscriber watching `watch` may see this hit: it involves a watched attacker, victim or summon owner.
    fn involves(&self, watch: &BTreeSet<u32>) -> bool {
        watch.contains(&self.hit.attacker_guid)
            || watch.contains(&self.hit.victim_guid)
            || (self.attacker_owner_guid != 0 && watch.contains(&self.attacker_owner_guid))
    }
}

/// Counters of everything the plugin ignored or could not deliver.
#[derive(Default)]
pub struct TelemetryStats {
    pub malformed: AtomicU64,
    pub rate_limited: AtomicU64,
    pub denied: AtomicU64,
    pub unresolved: AtomicU64,
    pub dropped: AtomicU64,
    pub send_failed: AtomicU64,
}

impl TelemetryStats {
    fn bump(counter: &AtomicU64, by: usize) {
        counter.fetch_add(by as u64, Ordering::Relaxed);
    }

    pub fn get(counter: &AtomicU64) -> u64 {
        counter.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct PlayerState {
    streams: u8,
    window_start: u64,
    window_count: u32,
    buff_due: bool,
    last_states: BTreeMap<u32, BTreeSet<u16>>,
    last_timers: BTreeMap<u32, Vec<StateTimer>>,
    hovers: Vec<u32>,
}

#[derive(Default)]
struct State {
    enabled: bool,
    mod_id: String,
    sender: Option<Arc<dyn ModNetSender>>,
    bridge: Option<Arc<dyn ModWorldBridge>>,
    last_frame: u64,
    hits: Vec<HookHit>,
    players: BTreeMap<u32, PlayerState>,
}

struct Shared {
    state: Mutex<State>,
    party: Arc<dyn PartyDirectory>,
    stats: Arc<TelemetryStats>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Units a subscriber may watch: itself and its party, or only itself when the operator owns the rules.
    fn watch_set(&self, own: u32, policy: SessionPolicy) -> BTreeSet<u32> {
        let mut set = BTreeSet::from([own]);
        if policy.is_player_owned() {
            set.extend(self.party.members(own));
        }
        set
    }

    fn record_hit(&self, bytes: &[u8]) {
        let Ok(hit) = serde_json::from_slice::<HookHit>(bytes) else {
            TelemetryStats::bump(&self.stats.malformed, 1);
            return;
        };
        let mut st = self.lock();
        if !st.enabled || st.players.values().all(|p| p.streams & STREAM_DAMAGE == 0) {
            return;
        }
        if st.hits.len() >= MAX_HITS_PER_FRAME {
            TelemetryStats::bump(&self.stats.dropped, 1);
        } else {
            st.hits.push(hit);
        }
    }

    fn client_message(&self, sender_id: u32, payload: &[u8]) {
        let mut st = self.lock();
        let frame = st.last_frame;
        let player = st.players.entry(sender_id).or_default();
        if frame >= player.window_start + RATE_WINDOW_FRAMES {
            player.window_start = frame;
            player.window_count = 0;
        }
        if player.window_count >= MAX_CLIENT_MESSAGES_PER_WINDOW {
            TelemetryStats::bump(&self.stats.rate_limited, 1);
            return;
        }
        player.window_count += 1;
        match decode_client_message(payload) {
            Some(ClientMessage::Subscribe(streams)) => {
                if streams & STREAM_BUFFS == 0 || player.streams & STREAM_BUFFS == 0 {
                    player.last_states.clear();
                    player.last_timers.clear();
                    player.buff_due = streams & STREAM_BUFFS != 0;
                }
                if streams & STREAM_MONSTER == 0 {
                    player.hovers.clear();
                }
                player.streams = streams;
            }
            Some(ClientMessage::Hover { .. }) if player.streams & STREAM_MONSTER == 0 => {
                TelemetryStats::bump(&self.stats.denied, 1);
            }
            Some(ClientMessage::Hover { unit }) => {
                if player.hovers.len() >= MAX_PENDING_HOVERS {
                    TelemetryStats::bump(&self.stats.rate_limited, 1);
                } else if !player.hovers.contains(&unit) {
                    player.hovers.push(unit);
                }
            }
            None => TelemetryStats::bump(&self.stats.malformed, 1),
        }
    }

    fn tick(&self, frame: u64) {
        let mut st = self.lock();
        st.last_frame = frame;
        let hits = std::mem::take(&mut st.hits);
        let (Some(sender), Some(bridge)) = (st.sender.clone(), st.bridge.clone()) else {
            return;
        };
        let Some(channel) = sender.channel_for_mod(&st.mod_id) else {
            return;
        };
        let policy = bridge.session_policy();
        let mut out: Vec<(u32, Vec<u8>)> = Vec::new();
        for (&id, player) in st.players.iter_mut().filter(|(_, p)| p.streams != 0) {
            let watch = self.watch_set(id, policy);
            if player.streams & STREAM_BUFFS != 0 && (frame % BUFF_POLL_FRAMES == 0 || player.buff_due) {
                player.buff_due = false;
                player.last_states.retain(|unit, _| watch.contains(unit));
                player.last_timers.retain(|unit, _| watch.contains(unit));
                for &unit in &watch {
                    if let Ok(states) = bridge.unit_states(PLAYER_KIND, unit) {
                        let now: BTreeSet<u16> = states.into_iter().collect();
                        let previous = player.last_states.entry(unit).or_default();
                        let added: Vec<u16> = now.difference(previous).copied().collect();
                        let removed: Vec<u16> = previous.difference(&now).copied().collect();
                        if !added.is_empty() || !removed.is_empty() {
                            *previous = now;
                            out.extend(encode_buff_chunks(unit, &added, &removed).into_iter().map(|m| (id, m)));
                        }
                    }
                    if let Ok(mut timers) = bridge.unit_state_timers(unit) {
                        timers.sort_by_key(|t| t.state);
                        if player.last_timers.get(&unit) != Some(&timers) {
                            out.extend(encode_buff_timers(unit, &timers).into_iter().map(|m| (id, m)));
                            player.last_timers.insert(unit, timers);
                        }
                    }
                }
            }
            if player.streams & STREAM_DAMAGE != 0 {
                let visible: Vec<&HitEvent> = hits
                    .iter()
                    .filter(|h| policy == SessionPolicy::SinglePlayer || h.involves(&watch))
                    .map(|h| &h.hit)
                    .collect();
                for (n, batch) in encode_damage_batches(&visible).into_iter().enumerate() {
                    if n < MAX_DAMAGE_MESSAGES_PER_FRAME {
                        out.push((id, batch));
                    } else {
                        TelemetryStats::bump(&self.stats.dropped, 1);
                    }
                }
            }
            let hovers = std::mem::take(&mut player.hovers);
            if policy == SessionPolicy::ServerManaged {
                TelemetryStats::bump(&self.stats.denied, hovers.len());
            } else if !hovers.is_empty() {
                let units = bridge.query_monsters_and_corpses().unwrap_or_default();
                for unit_id in hovers {
                    let found = units.iter().find(|u| u.unit_id == unit_id && u.alive && !u.is_corpse);
                    match found.zip(bridge.unit_resists(MONSTER_KIND, unit_id).ok()) {
                        Some((unit, resists)) => out.push((id, encode_monster_info(unit, &resists))),
                        None => TelemetryStats::bump(&self.stats.unresolved, 1),
                    }
                }
            }
        }
        drop(st);
        for (id, msg) in out {
            let delivered = msg.len() <= MAX_MESSAGE_BYTES
                && sender.send_mod_message(ModNetTarget::Player(id), channel, &msg).is_ok();
            if !delivered {
                TelemetryStats::bump(&self.stats.send_failed, 1);
            }
        }
    }
}

/// The `combat-telemetry` plugin; nothing is registered unless the mod's `[config.combat-telemetry]` enables it.
pub struct CombatTelemetryPlugin {
    store: Arc<BuiltinConfigStore>,
    shared: Arc<Shared>,
}

impl CombatTelemetryPlugin {
    pub fn new(store: Arc<BuiltinConfigStore>) -> Self {
        Self::with_party_directory(store, Arc::new(NoParty))
    }

    pub fn with_party_directory(store: Arc<BuiltinConfigStore>, party: Arc<dyn PartyDirectory>) -> Self {
        let shared = Shared { state: Mutex::default(), party, stats: Arc::default() };
        Self { store, shared: Arc::new(shared) }
    }

    pub fn stats(&self) -> Arc<TelemetryStats> {
        Arc::clone(&self.shared.stats)
    }

    fn bind(&self, ctx: &ModContext) {
        let mut st = self.shared.lock();
        st.mod_id = ctx.plugin_id().as_str().to_owned();
        if let Some(sender) = ctx.net_sender() {
            st.sender = Some(Arc::clone(sender));
        }
        if let Some(bridge) = ctx.world_bridge() {
            st.bridge = Some(Arc::clone(bridge));
        }
    }
}

impl ModPlugin for CombatTelemetryPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(COMBAT_TELEMETRY_NAME, "Combat Telemetry", "1.0.0");
        meta.required = false;
        meta.description = "Buff, floating damage and monster display streams".to_owned();
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        if !self.store.is_enabled(ctx.plugin_id().as_str(), COMBAT_TELEMETRY_NAME) {
            return Ok(());
        }
        self.bind(ctx);
        self.shared.lock().enabled = true;
        let shared = Arc::clone(&self.shared);
        ctx.register_hook::<LifecycleFrameTick, _>(Phase::After, 0, move |payload| {
            shared.tick(payload.frame_index);
            HookFlow::Continue
        });
        let shared = Arc::clone(&self.shared);
        ctx.register_serialized_hook("server.combat.hit", Phase::After, 0, move |bytes| {
            shared.record_hit(bytes);
            Ok(SerializedHookOutcome::Unchanged(HookFlow::Continue))
        });
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, sender_id: u32, _channel_id: u16, payload: &[u8]) -> ModResult<()> {
        if self.shared.lock().enabled {
            // The host installs its sender and bridge after enabling, so late-bind them from the first message.
            self.bind(ctx);
            self.shared.client_message(sender_id, payload);
        }
        Ok(())
    }
}

pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(CombatTelemetryPlugin::new(store))
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::net::builtin_wire::combat_telemetry::{self as wire, BUFF_HEADER_BYTES, STREAM_ALL};
    use d2_mod::{
        HookRegistry, LifecycleFrameTickPayload, ModConfig, ModManager, ModManifest, OutboundModMessage, ResistValue,
        UnitResists, WorldUnitSnapshot,
    };

    #[derive(Default)]
    struct MockWorld {
        policy: SessionPolicy,
        states: Mutex<BTreeMap<u32, Vec<u16>>>,
        monsters: Mutex<Vec<WorldUnitSnapshot>>,
        timers: Mutex<BTreeMap<u32, Vec<StateTimer>>>,
    }

    impl ModWorldBridge for MockWorld {
        fn query_monsters_and_corpses(&self) -> Result<Vec<WorldUnitSnapshot>, String> {
            Ok(self.monsters.lock().unwrap().clone())
        }

        fn set_corpse_airborne(&self, _: u32, _: bool) -> Result<bool, String> {
            Ok(false)
        }

        fn land_corpse(&self, _: u32, _: i32, _: i32) -> Result<Option<(i32, i32)>, String> {
            Ok(None)
        }

        fn unit_states(&self, _kind: u8, unit_id: u32) -> Result<Vec<u16>, d2_mod::BridgeError> {
            self.states.lock().unwrap().get(&unit_id).cloned().ok_or(d2_mod::BridgeError::UnknownUnit(unit_id))
        }

        fn unit_state_timers(&self, unit_id: u32) -> Result<Vec<StateTimer>, d2_mod::BridgeError> {
            self.timers.lock().unwrap().get(&unit_id).cloned().ok_or(d2_mod::BridgeError::UnknownUnit(unit_id))
        }

        fn unit_resists(&self, _kind: u8, unit_id: u32) -> Result<UnitResists, d2_mod::BridgeError> {
            let cap = ResistValue { current: 0, max: 75 };
            Ok(UnitResists {
                fire: ResistValue { current: i32::try_from(unit_id).unwrap() / 10, max: 75 },
                cold: ResistValue { current: 100, max: 100 },
                physical: cap,
                ..UnitResists::default()
            })
        }

        fn session_policy(&self) -> SessionPolicy {
            self.policy
        }
    }

    struct VecSender(Arc<Mutex<Vec<OutboundModMessage>>>);

    impl ModNetSender for VecSender {
        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            (mod_id == COMBAT_TELEMETRY_NAME).then_some(7)
        }

        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push(OutboundModMessage { target, channel_id, payload: payload.to_vec() });
            Ok(())
        }
    }

    struct Party(BTreeMap<u32, Vec<u32>>);

    impl PartyDirectory for Party {
        fn members(&self, unit_id: u32) -> Vec<u32> {
            self.0.get(&unit_id).cloned().unwrap_or_default()
        }
    }

    struct Rig {
        hooks: Arc<HookRegistry>,
        mgr: ModManager,
        world: Arc<MockWorld>,
        sent: Arc<Mutex<Vec<OutboundModMessage>>>,
        stats: Arc<TelemetryStats>,
    }

    fn config(enabled: bool) -> ModConfig {
        let toml = format!("id = 'combat-telemetry'\nname = 'T'\n[config.combat-telemetry]\nenabled = {enabled}");
        ModManifest::parse_toml(&toml).unwrap().config
    }

    fn rig(policy: SessionPolicy, enabled: bool) -> Rig {
        let world = Arc::new(MockWorld { policy, ..MockWorld::default() });
        let sent = Arc::new(Mutex::new(Vec::new()));
        let store = BuiltinConfigStore::new();
        store.set(COMBAT_TELEMETRY_NAME, config(enabled));
        let party = Party(BTreeMap::from([(1, vec![2]), (2, vec![1])]));
        let plugin = CombatTelemetryPlugin::with_party_directory(store, Arc::new(party));
        let stats = plugin.stats();
        let hooks = Arc::new(HookRegistry::new());
        let mut mgr = ModManager::new(Arc::clone(&hooks));
        mgr.set_net_sender(Arc::new(VecSender(Arc::clone(&sent))));
        mgr.set_world_bridge(Arc::clone(&world) as Arc<dyn ModWorldBridge>);
        mgr.register_plugin(Box::new(plugin)).unwrap();
        mgr.enable_all().unwrap();
        Rig { hooks, mgr, world, sent, stats }
    }

    impl Rig {
        fn client(&mut self, player: u32, payload: &[u8]) {
            self.mgr.dispatch_net_message(COMBAT_TELEMETRY_NAME, player, 7, payload).unwrap();
        }

        fn tick(&self, frame: u64) {
            self.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: frame, dt_seconds: 0.04 });
        }

        fn hit(&self, attacker: u32, victim: u32, phys: i32, fire: i32, flags: u32) {
            let mut json = format!(
                r#"{{"attacker_guid":{attacker},"victim_guid":{victim},"phys":{phys},"fire":{fire},"hit_flags":{flags},"dmg_total":0}}"#
            )
            .into_bytes();
            self.hooks.dispatch_serialized("server.combat.hit", &mut json);
        }

        fn hit_by_summon(&self, attacker: u32, owner: u32, victim: u32) {
            let mut json = format!(
                r#"{{"attacker_guid":{attacker},"attacker_owner_guid":{owner},"victim_guid":{victim},"phys":5,"dmg_total":0}}"#
            )
            .into_bytes();
            self.hooks.dispatch_serialized("server.combat.hit", &mut json);
        }

        fn take(&self) -> Vec<(u32, Vec<u8>)> {
            let drained: Vec<_> = std::mem::take(&mut *self.sent.lock().unwrap());
            drained
                .into_iter()
                .map(|m| {
                    assert!(m.payload.len() <= MAX_MESSAGE_BYTES);
                    assert_eq!(m.channel_id, 7);
                    let ModNetTarget::Player(id) = m.target else { panic!("unicast expected") };
                    (id, m.payload)
                })
                .collect()
        }

        fn set_states(&self, unit: u32, states: &[u16]) {
            self.world.states.lock().unwrap().insert(unit, states.to_vec());
        }

        fn set_timers(&self, unit: u32, timers: &[(u16, u32)]) {
            let timers = timers.iter().map(|&(state, remaining_frames)| StateTimer { state, remaining_frames }).collect();
            self.world.timers.lock().unwrap().insert(unit, timers);
        }
    }

    fn monster(unit_id: u32, alive: bool, is_corpse: bool) -> WorldUnitSnapshot {
        WorldUnitSnapshot { unit_id, class_id: 42, x: 1, y: 2, hp: 900, alive, is_corpse, airborne: false, rarity: 2 }
    }

    #[test]
    fn buff_and_damage_messages_never_exceed_the_payload_cap() {
        let states: Vec<u16> = (0..300).collect();
        let chunks = encode_buff_chunks(9, &states[..200], &states[200..]);
        assert!(chunks.len() > 1 && chunks.iter().all(|c| c.len() <= MAX_MESSAGE_BYTES));
        let total: usize = chunks.iter().map(|c| usize::from(c[5]) + usize::from(c[6])).sum();
        assert_eq!(total, 300);
        assert!(chunks.iter().all(|c| c.len() == BUFF_HEADER_BYTES + 2 * (usize::from(c[5]) + usize::from(c[6]))));

        let hit = HitEvent { victim_guid: 5, phys: 10, mag: 1, fire: 2, cold: 3, light: 4, pois: 5, ..HitEvent::default() };
        let refs: Vec<&HitEvent> = std::iter::repeat_n(&hit, 40).collect();
        let batches = encode_damage_batches(&refs);
        assert!(batches.len() > 1 && batches.iter().all(|b| b.len() <= MAX_MESSAGE_BYTES));
        assert_eq!(batches.iter().map(|b| usize::from(b[1])).sum::<usize>(), 40);
    }

    #[test]
    fn server_messages_equal_the_shared_golden_vectors() {
        let mut rig = rig(SessionPolicy::SinglePlayer, true);
        *rig.world.monsters.lock().unwrap() = vec![monster(500, true, false)];
        rig.set_states(1, &[3, 5]);
        rig.tick(1);
        rig.client(1, &wire::encode_subscribe(STREAM_ALL));
        rig.client(1, &wire::encode_hover(500));
        rig.hit(1, 900, 40, 7, 0x20);
        rig.tick(2);
        let out: Vec<Vec<u8>> = rig.take().into_iter().map(|(_, m)| m).collect();
        assert_eq!(out[0], [SUB_BUFF_DIFF, 1, 0, 0, 0, 2, 0, 3, 0, 5, 0]);
        assert_eq!(out[0], wire::encode_buff_chunks(1, &[3, 5], &[])[0]);
        assert_eq!(out[1], [SUB_DAMAGE, 1, 132, 3, 0, 0, 0x20, 0, 0b101, 40, 0, 0, 0, 7, 0, 0, 0]);
        let resists = UnitResists {
            physical: ResistValue { current: 0, max: 75 },
            fire: ResistValue { current: 50, max: 75 },
            cold: ResistValue { current: 100, max: 100 },
            ..UnitResists::default()
        };
        assert_eq!(out[2], wire::encode_monster_info(&monster(500, true, false), &resists));
        assert_eq!(&out[2][..14], &[SUB_MONSTER_INFO, 0xF4, 1, 0, 0, 42, 0, 2, 1, 132, 3, 0, 0, 1 << 3]);
    }

    #[test]
    fn rate_limit_and_malformed_messages_are_counted_and_ignored() {
        let mut rig = rig(SessionPolicy::SinglePlayer, true);
        for bad in [&[][..], &[0x7F, 1][..], &[SUB_SUBSCRIBE][..], &[SUB_SUBSCRIBE, 0x80][..], &[SUB_HOVER, 1][..]] {
            rig.client(1, bad);
        }
        assert_eq!(TelemetryStats::get(&rig.stats.malformed), 5);
        for _ in 0..6 {
            rig.client(1, &[SUB_SUBSCRIBE, STREAM_ALL]);
        }
        assert_eq!(TelemetryStats::get(&rig.stats.rate_limited), 3);
        rig.tick(RATE_WINDOW_FRAMES);
        rig.client(1, &[SUB_SUBSCRIBE, STREAM_ALL]);
        assert_eq!(TelemetryStats::get(&rig.stats.rate_limited), 3);
        for _ in 0..6 {
            rig.client(2, &[SUB_HOVER, 1, 0, 0, 0]);
        }
        assert_eq!(TelemetryStats::get(&rig.stats.denied), 6);
    }

    #[test]
    fn buff_diffs_follow_the_25_frame_cadence_and_skip_unchanged_states() {
        let mut rig = rig(SessionPolicy::SinglePlayer, true);
        rig.set_states(1, &[3, 5]);
        rig.tick(1);
        rig.client(1, &[SUB_SUBSCRIBE, STREAM_BUFFS]);
        rig.tick(2);
        let first = rig.take();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].1, vec![SUB_BUFF_DIFF, 1, 0, 0, 0, 2, 0, 3, 0, 5, 0]);
        rig.set_states(1, &[5, 8]);
        rig.tick(10);
        assert!(rig.take().is_empty());
        rig.tick(25);
        assert_eq!(rig.take()[0].1, vec![SUB_BUFF_DIFF, 1, 0, 0, 0, 1, 1, 8, 0, 3, 0]);
        rig.tick(50);
        rig.tick(75);
        assert!(rig.take().is_empty());
    }

    const TIMERS_3_250: [u8; 12] = [SUB_BUFF_TIMERS, 1, 0, 0, 0, 1, 3, 0, 250, 0, 0, 0];

    #[test]
    fn buff_timers_follow_a_timed_state_from_applied_through_countdown_to_expiry() {
        let mut rig = rig(SessionPolicy::SinglePlayer, true);
        rig.tick(1);
        rig.client(1, &[SUB_SUBSCRIBE, STREAM_BUFFS]);
        rig.set_states(1, &[3]);
        rig.set_timers(1, &[(3, 250)]);
        rig.tick(2);
        let first = rig.take();
        assert_eq!(first.iter().map(|(_, m)| m.clone()).collect::<Vec<_>>(), vec![
            vec![SUB_BUFF_DIFF, 1, 0, 0, 0, 1, 0, 3, 0],
            TIMERS_3_250.to_vec(),
        ]);
        assert_eq!(first[1].1, wire::encode_buff_timers(1, &[StateTimer { state: 3, remaining_frames: 250 }])[0]);
        rig.tick(25);
        assert!(rig.take().is_empty(), "an unchanged timer is not resent");
        rig.set_timers(1, &[(3, 225)]);
        rig.tick(50);
        assert_eq!(rig.take().into_iter().map(|(_, m)| m).collect::<Vec<_>>(), vec![vec![SUB_BUFF_TIMERS, 1, 0, 0, 0, 1, 3, 0, 225, 0, 0, 0]]);
        rig.set_states(1, &[]);
        rig.set_timers(1, &[]);
        rig.tick(75);
        let expired: Vec<Vec<u8>> = rig.take().into_iter().map(|(_, m)| m).collect();
        assert_eq!(expired, vec![vec![SUB_BUFF_DIFF, 1, 0, 0, 0, 0, 1, 3, 0], vec![SUB_BUFF_TIMERS, 1, 0, 0, 0, 0]]);
    }

    #[test]
    fn subscribe_emits_the_current_timers_at_once_or_a_clean_empty_snapshot() {
        let mut rig = rig(SessionPolicy::SinglePlayer, true);
        rig.set_states(1, &[3]);
        rig.set_timers(1, &[(3, 250)]);
        rig.tick(3);
        rig.client(1, &[SUB_SUBSCRIBE, STREAM_DAMAGE]);
        rig.tick(4);
        assert!(rig.take().is_empty(), "no buff stream, no timers");
        rig.client(1, &[SUB_SUBSCRIBE, STREAM_BUFFS]);
        rig.tick(5);
        let out: Vec<Vec<u8>> = rig.take().into_iter().map(|(_, m)| m).collect();
        assert_eq!(out[1], TIMERS_3_250, "off the poll cadence, the next tick answers the subscribe");

        rig.set_timers(2, &[]);
        rig.set_states(2, &[]);
        rig.client(2, &[SUB_SUBSCRIBE, STREAM_BUFFS]);
        rig.tick(6);
        let clean: Vec<Vec<u8>> = rig.take().into_iter().filter(|(to, m)| *to == 2 && m[1] == 2).map(|(_, m)| m).collect();
        assert_eq!(clean, vec![vec![SUB_BUFF_TIMERS, 2, 0, 0, 0, 0]]);
        rig.client(2, &[SUB_SUBSCRIBE, STREAM_BUFFS]);
        rig.tick(7);
        assert!(rig.take().is_empty(), "a repeated subscribe keeps the state already sent");
    }

    #[test]
    fn buff_timers_reach_only_the_player_and_party_in_a_lan_game() {
        let mut rig = rig(SessionPolicy::LanHost, true);
        for unit in [1, 2, 3] {
            rig.set_states(unit, &[3]);
            rig.set_timers(unit, &[(3, 100 + unit)]);
        }
        rig.client(1, &[SUB_SUBSCRIBE, STREAM_BUFFS]);
        rig.tick(1);
        let units: Vec<u8> = rig.take().into_iter().filter(|(_, m)| m[0] == SUB_BUFF_TIMERS).map(|(_, m)| m[1]).collect();
        assert_eq!(units, vec![1, 2]);
    }

    #[test]
    fn a_summon_hit_reaches_its_owner_and_not_unrelated_subscribers() {
        for policy in [SessionPolicy::LanHost, SessionPolicy::ServerManaged] {
            let mut rig = rig(policy, true);
            rig.tick(1);
            for player in [1, 3] {
                rig.client(player, &[SUB_SUBSCRIBE, STREAM_DAMAGE]);
            }
            rig.hit_by_summon(900, 3, 800);
            rig.tick(2);
            let out = rig.take();
            assert_eq!(out.iter().map(|(to, m)| (*to, m[0], m[1])).collect::<Vec<_>>(), vec![(3, SUB_DAMAGE, 1)], "{policy:?}");
            rig.hit_by_summon(900, 2, 800);
            rig.tick(3);
            let party: Vec<u32> = rig.take().into_iter().map(|(to, _)| to).collect();
            assert_eq!(party, if policy == SessionPolicy::LanHost { vec![1] } else { vec![] }, "{policy:?}");
            rig.hit_by_summon(900, 0, 800);
            rig.tick(4);
            assert!(rig.take().is_empty(), "an unowned monster hit stays private to its victim and attacker");
        }
        let mut single = rig(SessionPolicy::SinglePlayer, true);
        single.client(3, &[SUB_SUBSCRIBE, STREAM_DAMAGE]);
        single.hit_by_summon(900, 7, 800);
        single.tick(1);
        assert_eq!(single.take().len(), 1);
    }

    #[test]
    fn combat_hits_are_batched_per_frame_and_flushed_once() {
        let mut rig = rig(SessionPolicy::SinglePlayer, true);
        rig.tick(1);
        rig.hit(1, 900, 5, 0, 0);
        rig.client(1, &[SUB_SUBSCRIBE, STREAM_DAMAGE]);
        rig.hit(1, 900, 40, 7, 0x20);
        rig.hit(900, 1, 0, 0, 0);
        rig.tick(2);
        let out = rig.take();
        assert_eq!(out.len(), 1);
        let msg = &out[0].1;
        assert_eq!(&msg[..2], &[SUB_DAMAGE, 2]);
        assert_eq!(&msg[2..13], &[132, 3, 0, 0, 0x20, 0, 0b101, 40, 0, 0, 0][..]);
        assert_eq!(msg.len(), 2 + 15 + 7);
        rig.tick(3);
        assert!(rig.take().is_empty());
        for _ in 0..3 {
            for _ in 0..100 {
                rig.hit(1, 900, 9, 9, 0);
            }
            rig.tick(4);
        }
        assert!(rig.take().len() <= 3 * MAX_DAMAGE_MESSAGES_PER_FRAME);
        assert!(TelemetryStats::get(&rig.stats.dropped) > 0);
    }

    #[test]
    fn monster_hover_replies_with_stats_resists_and_immunities() {
        let mut rig = rig(SessionPolicy::SinglePlayer, true);
        *rig.world.monsters.lock().unwrap() = vec![monster(500, true, false), monster(501, false, true)];
        rig.client(1, &[SUB_SUBSCRIBE, STREAM_MONSTER]);
        rig.client(1, &[SUB_HOVER, 0xF4, 1, 0, 0]);
        rig.client(1, &[SUB_HOVER, 0xF5, 1, 0, 0]);
        rig.client(1, &[SUB_HOVER, 0x99, 9, 0, 0]);
        rig.tick(1);
        let out = rig.take();
        assert_eq!(out.len(), 1);
        let msg = &out[0].1;
        assert_eq!(msg.len(), 1 + 4 + 2 + 1 + 1 + 4 + 1 + 24);
        assert_eq!(&msg[..9], &[SUB_MONSTER_INFO, 0xF4, 1, 0, 0, 42, 0, 2, 1]);
        assert_eq!(i32::from_le_bytes(msg[9..13].try_into().unwrap()), 900);
        assert_eq!(msg[13], 1 << 3, "only cold is immune");
        assert_eq!(i16::from_le_bytes(msg[22..24].try_into().unwrap()), 50, "fire current");
        assert_eq!(TelemetryStats::get(&rig.stats.unresolved), 2);
    }

    #[test]
    fn lan_host_only_serves_own_unit_and_party_while_single_player_sees_all() {
        for policy in [SessionPolicy::LanHost, SessionPolicy::SinglePlayer, SessionPolicy::ServerManaged] {
            let mut rig = rig(policy, true);
            for unit in [1, 2, 3] {
                rig.set_states(unit, &[10 + unit as u16]);
            }
            rig.client(1, &[SUB_SUBSCRIBE, STREAM_BUFFS | STREAM_DAMAGE | STREAM_MONSTER]);
            rig.client(1, &[SUB_HOVER, 0xF4, 1, 0, 0]);
            *rig.world.monsters.lock().unwrap() = vec![monster(500, true, false)];
            rig.hit(99, 1, 1, 0, 0);
            rig.hit(99, 2, 1, 0, 0);
            rig.hit(99, 3, 1, 0, 0);
            rig.tick(1);
            let out = rig.take();
            let buffed: Vec<u8> = out.iter().filter(|(_, m)| m[0] == SUB_BUFF_DIFF).map(|(_, m)| m[1]).collect();
            let hit_victims: Vec<u8> = out
                .iter()
                .filter(|(_, m)| m[0] == SUB_DAMAGE)
                .flat_map(|(_, m)| m[2..].chunks(11).map(|r| r[0]).collect::<Vec<_>>())
                .collect();
            let hover = out.iter().any(|(_, m)| m[0] == SUB_MONSTER_INFO);
            match policy {
                SessionPolicy::LanHost => {
                    assert_eq!((buffed, hit_victims, hover), (vec![1, 2], vec![1, 2], true));
                }
                SessionPolicy::SinglePlayer => {
                    assert_eq!((buffed, hit_victims, hover), (vec![1, 2], vec![1, 2, 3], true));
                }
                SessionPolicy::ServerManaged => {
                    assert_eq!((buffed, hit_victims, hover), (vec![1], vec![1], false));
                    assert_eq!(TelemetryStats::get(&rig.stats.denied), 1);
                }
            }
            assert!(out.iter().all(|(to, _)| *to == 1));
        }
    }

    #[test]
    fn a_disabled_builtin_registers_nothing_and_ignores_clients() {
        let mut off = rig(SessionPolicy::SinglePlayer, false);
        assert_eq!(off.hooks.total_hook_count(), 0);
        off.set_states(1, &[3]);
        off.client(1, &[SUB_SUBSCRIBE, STREAM_ALL]);
        off.tick(25);
        assert!(off.take().is_empty());
        assert_eq!(TelemetryStats::get(&off.stats.malformed) + TelemetryStats::get(&off.stats.rate_limited), 0);

        let on = rig(SessionPolicy::SinglePlayer, true);
        assert!(on.hooks.has_hooks("server.combat.hit") && on.hooks.has_hooks("lifecycle.frame_tick"));
    }

    #[test]
    fn registry_activates_the_builtin_only_for_an_enabling_manifest() {
        for (enabled, expected) in [(true, true), (false, false)] {
            let toml = format!(
                "id = 'tele'\nname = 'Tele'\nbuiltin_plugin = '{COMBAT_TELEMETRY_NAME}'\n[config.combat-telemetry]\nenabled = {enabled}"
            );
            let manifest = ModManifest::parse_toml(&toml).unwrap();
            let store = BuiltinConfigStore::new();
            store.set("tele", manifest.config.clone());
            let hooks = Arc::new(HookRegistry::new());
            let mut mgr = ModManager::new(Arc::clone(&hooks));
            mgr.set_server_mode(true);
            super::super::register_all(mgr.builtins_mut(), &store);
            mgr.register_manifest(manifest, None).unwrap();
            mgr.enable_all().unwrap();
            assert_eq!(hooks.has_hooks("server.combat.hit"), expected);
        }
    }
}
