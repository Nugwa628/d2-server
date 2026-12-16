//! Opt-in `combat-telemetry` builtin: buff, floating-damage and monster-display streams on one `0xEC` channel.
//!
//! Clean-room implementation by the d2-server contributors, AGPL-3.0-or-later; it uses only the public
//! `d2_mod` bridge (`unit_states`, `unit_resists`, `session_policy`) and the `server.combat.hit` hook.
//!
//! Wire sub-protocol (little endian, every server message is at most [`MAX_MESSAGE_BYTES`] bytes):
//! - `0x01` C2S `Subscribe` `[0x01][streams: u8]`: bit 0 buffs, bit 1 damage, bit 2 monster display; replaces the set.
//! - `0x02` C2S `Hover` `[0x02][unit_id: u32]`: asks for a monster's stats and resists.
//! - `0x10` S2C `BuffDiff` `[0x10][unit: u32][added: u8][removed: u8]` then `added` + `removed` state ids as `u16`.
//! - `0x11` S2C `Damage` `[0x11][count: u8]` then records `[victim: u32][hit_flags: u16][mask: u8][u32 per set bit]`.
//! - `0x12` S2C `MonsterInfo` `[0x12][unit: u32][class: u16][rarity: u8][alive: u8][hp: i32][immune: u8][6 x (cur: i16, max: i16)]`.
//!
//! Element order everywhere (mask bits, resist pairs): physical, magic, fire, cold, lightning, poison.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use d2_mod::{
    HookFlow, LifecycleFrameTick, ModContext, ModNetSender, ModNetTarget, ModPlugin, ModResult, ModWorldBridge,
    Phase, PluginMetadata, SerializedHookOutcome, SessionPolicy, UnitResists, WorldUnitSnapshot,
};
use serde::Deserialize;

use super::BuiltinConfigStore;

pub const COMBAT_TELEMETRY_NAME: &str = "combat-telemetry";

pub const SUB_SUBSCRIBE: u8 = 0x01;
pub const SUB_HOVER: u8 = 0x02;
pub const SUB_BUFF_DIFF: u8 = 0x10;
pub const SUB_DAMAGE: u8 = 0x11;
pub const SUB_MONSTER_INFO: u8 = 0x12;

pub const STREAM_BUFFS: u8 = 1;
pub const STREAM_DAMAGE: u8 = 2;
pub const STREAM_MONSTER: u8 = 4;
const STREAM_ALL: u8 = STREAM_BUFFS | STREAM_DAMAGE | STREAM_MONSTER;

/// Largest payload of any server message.
pub const MAX_MESSAGE_BYTES: usize = 224;
/// Buff states are polled on frames divisible by this.
pub const BUFF_POLL_FRAMES: u64 = 25;
/// Client messages are counted per window of this many frames.
pub const RATE_WINDOW_FRAMES: u64 = 25;
pub const MAX_CLIENT_MESSAGES_PER_WINDOW: u32 = 8;
const MAX_PENDING_HOVERS: usize = 4;
const MAX_DAMAGE_MESSAGES_PER_FRAME: usize = 4;
const MAX_HITS_PER_FRAME: usize = 256;
const BUFF_HEADER_BYTES: usize = 7;
const MONSTER_KIND: u8 = 1;
const PLAYER_KIND: u8 = 0;
const IMMUNE_AT: i32 = 100;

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

#[derive(Clone, Debug, Default, Deserialize)]
struct HitEvent {
    #[serde(default)]
    attacker_guid: u32,
    #[serde(default)]
    victim_guid: u32,
    #[serde(default)]
    phys: i32,
    #[serde(default)]
    mag: i32,
    #[serde(default)]
    fire: i32,
    #[serde(default)]
    cold: i32,
    #[serde(default)]
    light: i32,
    #[serde(default)]
    pois: i32,
    #[serde(default)]
    hit_flags: u32,
}

impl HitEvent {
    fn elements(&self) -> [i32; 6] {
        [self.phys, self.mag, self.fire, self.cold, self.light, self.pois]
    }
}

fn encode_buff_chunks(unit: u32, added: &[u16], removed: &[u16]) -> Vec<Vec<u8>> {
    let entries: Vec<(u16, bool)> = added
        .iter()
        .map(|&s| (s, true))
        .chain(removed.iter().map(|&s| (s, false)))
        .collect();
    entries
        .chunks((MAX_MESSAGE_BYTES - BUFF_HEADER_BYTES) / 2)
        .map(|chunk| {
            let n_added = chunk.iter().filter(|e| e.1).count() as u8;
            let mut msg = vec![SUB_BUFF_DIFF];
            msg.extend_from_slice(&unit.to_le_bytes());
            msg.extend_from_slice(&[n_added, chunk.len() as u8 - n_added]);
            for (state, _) in chunk {
                msg.extend_from_slice(&state.to_le_bytes());
            }
            msg
        })
        .collect()
}

fn encode_hit_record(hit: &HitEvent) -> Vec<u8> {
    let mut mask = 0u8;
    let mut values = Vec::new();
    for (bit, value) in hit.elements().into_iter().enumerate() {
        if value > 0 {
            mask |= 1 << bit;
            values.extend_from_slice(&(value as u32).to_le_bytes());
        }
    }
    let mut record = hit.victim_guid.to_le_bytes().to_vec();
    record.extend_from_slice(&(hit.hit_flags as u16).to_le_bytes());
    record.push(mask);
    record.extend(values);
    record
}

fn encode_damage_batches(hits: &[&HitEvent]) -> Vec<Vec<u8>> {
    let mut batches: Vec<(u8, Vec<u8>)> = Vec::new();
    for record in hits.iter().map(|hit| encode_hit_record(hit)) {
        match batches.last_mut() {
            Some((count, body)) if 2 + body.len() + record.len() <= MAX_MESSAGE_BYTES && *count < u8::MAX => {
                *count += 1;
                body.extend(record);
            }
            _ => batches.push((1, record)),
        }
    }
    batches
        .into_iter()
        .map(|(count, body)| [&[SUB_DAMAGE, count][..], &body].concat())
        .collect()
}

fn encode_monster_info(unit: &WorldUnitSnapshot, resists: &UnitResists) -> Vec<u8> {
    let rows = [
        resists.physical,
        resists.magic,
        resists.fire,
        resists.cold,
        resists.lightning,
        resists.poison,
    ];
    let immune = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.current >= IMMUNE_AT)
        .fold(0u8, |mask, (bit, _)| mask | (1 << bit));
    let mut msg = vec![SUB_MONSTER_INFO];
    msg.extend_from_slice(&unit.unit_id.to_le_bytes());
    msg.extend_from_slice(&unit.class_id.to_le_bytes());
    msg.extend_from_slice(&[unit.rarity, u8::from(unit.alive)]);
    msg.extend_from_slice(&unit.hp.to_le_bytes());
    msg.push(immune);
    for row in rows {
        msg.extend_from_slice(&(row.current.clamp(i16::MIN.into(), i16::MAX.into()) as i16).to_le_bytes());
        msg.extend_from_slice(&(row.max.clamp(i16::MIN.into(), i16::MAX.into()) as i16).to_le_bytes());
    }
    msg
}

#[derive(Default)]
struct PlayerState {
    streams: u8,
    window_start: u64,
    window_count: u32,
    buff_due: bool,
    last_states: BTreeMap<u32, BTreeSet<u16>>,
    hovers: Vec<u32>,
}

#[derive(Default)]
struct State {
    enabled: bool,
    mod_id: String,
    sender: Option<Arc<dyn ModNetSender>>,
    bridge: Option<Arc<dyn ModWorldBridge>>,
    last_frame: u64,
    hits: Vec<HitEvent>,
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
        let Ok(hit) = serde_json::from_slice::<HitEvent>(bytes) else {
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
        match payload {
            [SUB_SUBSCRIBE, streams] if streams & !STREAM_ALL == 0 => {
                if streams & STREAM_BUFFS == 0 || player.streams & STREAM_BUFFS == 0 {
                    player.last_states.clear();
                    player.buff_due = streams & STREAM_BUFFS != 0;
                }
                if streams & STREAM_MONSTER == 0 {
                    player.hovers.clear();
                }
                player.streams = *streams;
            }
            [SUB_HOVER, _, _, _, _] if player.streams & STREAM_MONSTER == 0 => {
                TelemetryStats::bump(&self.stats.denied, 1);
            }
            [SUB_HOVER, a, b, c, d] => {
                let unit = u32::from_le_bytes([*a, *b, *c, *d]);
                if player.hovers.len() >= MAX_PENDING_HOVERS {
                    TelemetryStats::bump(&self.stats.rate_limited, 1);
                } else if !player.hovers.contains(&unit) {
                    player.hovers.push(unit);
                }
            }
            _ => TelemetryStats::bump(&self.stats.malformed, 1),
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
                for &unit in &watch {
                    let Ok(states) = bridge.unit_states(PLAYER_KIND, unit) else {
                        continue;
                    };
                    let now: BTreeSet<u16> = states.into_iter().collect();
                    let previous = player.last_states.entry(unit).or_default();
                    let added: Vec<u16> = now.difference(previous).copied().collect();
                    let removed: Vec<u16> = previous.difference(&now).copied().collect();
                    if added.is_empty() && removed.is_empty() {
                        continue;
                    }
                    *previous = now;
                    out.extend(encode_buff_chunks(unit, &added, &removed).into_iter().map(|m| (id, m)));
                }
            }
            if player.streams & STREAM_DAMAGE != 0 {
                let visible: Vec<&HitEvent> = hits
                    .iter()
                    .filter(|h| {
                        policy == SessionPolicy::SinglePlayer
                            || watch.contains(&h.attacker_guid)
                            || watch.contains(&h.victim_guid)
                    })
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
    use d2_mod::{
        HookRegistry, LifecycleFrameTickPayload, ModConfig, ModManager, ModManifest, OutboundModMessage, ResistValue,
    };

    #[derive(Default)]
    struct MockWorld {
        policy: SessionPolicy,
        states: Mutex<BTreeMap<u32, Vec<u16>>>,
        monsters: Mutex<Vec<WorldUnitSnapshot>>,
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
