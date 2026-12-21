//! The world half of the mod bridge: the host seat, the services a frame's hooks borrow and the dev menu host.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

#[path = "live_world_mod/dev_spawn.rs"]
pub(super) mod dev_spawn;

use d2_gs::stash::Action;
use d2_mod::{BridgeError, ModNetTarget, ModWorldBridge, OutboundModMessage};

use super::DebugCommand;
use super::shared_stash::{AccountStash, named_tabs::ItemFilter};
use super::{LiveWorld, Peer, STATE_IN_GAME, STAT_EXPERIENCE};
use crate::builtins::dev_menu::{self, DevMenuHost, PlayerProgress, SocketPlan, SpawnSpec, VerifiedSeat};
use crate::monster::live::{BridgeEffects, BridgeHost, SharedStashView, VendorServices, stat};
use crate::npc::store::RerollPolicy;
use crate::quest::{Record, qs, real};
use crate::world::object_ops::{NO_WAYPOINT, WAYPOINT_SIGNATURE, enable_waypoint, new_waypoints, operate, waypoint_list_packet};

const COMPLETE_QUEST_WORDS_CLASSIC: &[u8] = &[
    real::SPOKE_TO_WARRIV,
    real::DEN,
    real::BURIAL,
    real::TOOLS,
    real::CAIN,
    real::TOWER,
    real::ANDARIEL,
    real::ABLE_ACT2,
    real::SPOKE_TO_JERHYN,
    real::RADAMENT,
    real::STAFF,
    real::TAINTED_SUN,
    real::ARCANE,
    real::SUMMONER,
    real::TOMBS,
    real::ABLE_ACT3,
    real::SPOKE_TO_HRATLI,
    real::LAM_ESEN,
    real::KHALIM,
    real::BLADE,
    real::GOLDEN_BIRD,
    real::TEMPLE,
    real::GUARDIAN,
    real::ABLE_ACT4,
    real::SPOKE_TO_TYRAEL,
    real::FALLEN_ANGEL,
    real::TERRORS_END,
    real::FORGE,
    real::ACT_INTRODUCED,
];

const COMPLETE_QUEST_WORDS_EXPANSION: &[u8] = &[
    real::ABLE_ACT5,
    real::SPOKE_TO_MALACHAI,
    real::ACT4_TRAVERSED,
    real::SIEGE,
    real::RESCUE,
    real::PRISON_OF_ICE,
    real::BETRAYAL,
    real::RITE,
    real::EVE,
];

fn dev_complete_quest_record(record: &mut Record, expansion: bool) {
    let extra = if expansion { COMPLETE_QUEST_WORDS_EXPANSION } else { &[] };
    for &word in COMPLETE_QUEST_WORDS_CLASSIC.iter().chain(extra) {
        crate::quest::unset_steps(record, word);
        crate::quest::unset(record, word, qs::REWARD_AWAITS);
        crate::quest::unset(record, word, qs::JUST_COMPLETED);
        crate::quest::unset(record, word, qs::CANNOT_COMPLETE);
        crate::quest::set(record, word, qs::COMPLETED);
        crate::quest::set(record, word, qs::BOX_GRAYED);
    }
}

/// A request of the dev menu the world applies once the hook that made it returns.
#[derive(Debug, PartialEq, Eq)]
enum DevOp {
    Spawn { player: u32, code: [u8; 4], quality: u8, row: Option<u32>, sockets: Option<SocketPlan> },
    SpawnKit { player: u32, base: [u8; 4], sockets: u32, runes: Vec<[u8; 4]> },
    Travel { player: u32, level: i32 },
    Experience { player: u32, experience: u64 },
    SetStat { player: u32, stat: u16, value: i32 },
    UnlockWaypoints { player: u32, waypoints: Vec<u8> },
    CompleteQuests { player: u32 },
}

impl DevOp {
    fn player(&self) -> u32 {
        match *self {
            Self::Spawn { player, .. }
            | Self::SpawnKit { player, .. }
            | Self::Travel { player, .. }
            | Self::Experience { player, .. }
            | Self::SetStat { player, .. }
            | Self::UnlockWaypoints { player, .. }
            | Self::CompleteQuests { player } => player,
        }
    }
}

impl DevOp {
    /// The wire opcode of the request that normally queues this op.
    fn request_op(&self) -> u8 {
        match self {
            Self::Spawn { .. } | Self::SpawnKit { .. } => dev_menu::OP_SPAWN,
            Self::Travel { .. } => dev_menu::OP_TRAVEL,
            Self::Experience { .. } => dev_menu::OP_SET_LEVEL,
            Self::SetStat { .. } => dev_menu::OP_SET_STAT,
            Self::UnlockWaypoints { .. } => dev_menu::OP_UNLOCK_WAYPOINTS,
            Self::CompleteQuests { .. } => dev_menu::OP_COMPLETE_QUESTS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RequestMeta {
    channel: u16,
    request_op: u8,
    label: String,
}

#[derive(Debug, PartialEq, Eq)]
struct PendingDevOp {
    request: Option<RequestMeta>,
    op: DevOp,
    account: Option<String>,
}

struct DevState {
    seat: Option<u32>,
    players: BTreeMap<u32, PlayerProgress>,
    ops: Vec<DevOp>,
}

struct DeferredState {
    active_request: Option<RequestMeta>,
    pending: Vec<PendingDevOp>,
}

/// The production [`DevMenuHost`]: answers from a snapshot taken at hook start and queues every action.
struct LiveDevHost {
    state: Mutex<DevState>,
}

pub(super) struct DeferredDevHost {
    inner: LiveDevHost,
    seats: BTreeMap<u32, VerifiedSeat>,
    deferred: Mutex<DeferredState>,
}

impl DeferredDevHost {
    fn new(seat: Option<u32>, players: BTreeMap<u32, PlayerProgress>) -> Self {
        Self {
            inner: LiveDevHost { state: Mutex::new(DevState { seat, players, ops: Vec::new() }) },
            seats: BTreeMap::new(),
            deferred: Mutex::new(DeferredState { active_request: None, pending: Vec::new() }),
        }
    }

    /// Snapshot of the verified seats of the players in the world; never read from client packets.
    fn with_seats(mut self, seats: BTreeMap<u32, VerifiedSeat>) -> Self {
        self.seats = seats;
        self
    }

    fn record(&self, result: Result<(), BridgeError>) -> Result<(), BridgeError> {
        let mut deferred = self.deferred.lock().unwrap_or_else(|e| e.into_inner());
        let request = deferred.active_request.take();
        result?;
        for op in self.inner.take_ops() {
            let account = self.seats.get(&op.player()).map(|seat| seat.account.clone());
            deferred.pending.push(PendingDevOp { request: request.clone(), op, account });
        }
        Ok(())
    }

    fn take_pending(&self) -> Vec<PendingDevOp> {
        std::mem::take(&mut self.deferred.lock().unwrap_or_else(|e| e.into_inner()).pending)
    }
}

impl LiveDevHost {
    fn push(&self, player: u32, op: DevOp) -> Result<(), BridgeError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.players.contains_key(&player) {
            return Err(BridgeError::UnknownUnit(player));
        }
        state.ops.push(op);
        Ok(())
    }

    fn take_ops(&self) -> Vec<DevOp> {
        std::mem::take(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()).ops)
    }
}

impl DevMenuHost for LiveDevHost {
    fn host_seat(&self) -> Option<u32> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).seat
    }

    fn progress(&self, player: u32) -> Result<PlayerProgress, BridgeError> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).players.get(&player).copied().ok_or(BridgeError::UnknownUnit(player))
    }

    /// An item by code and quality, optionally of an explicit unique or set row and with sockets, or a runeword kit.
    fn spawn_item(&self, player: u32, spec: &SpawnSpec) -> Result<(), BridgeError> {
        let invalid = |why: &str| BridgeError::InvalidRequest(why.to_owned());
        let op = match spec {
            SpawnSpec::Item { code, quality, row, sockets } => DevOp::Spawn {
                player,
                code: code.to_le_bytes(),
                quality: u8::try_from(*quality).map_err(|_| invalid("item quality is out of range"))?,
                row: u32::try_from(*row).ok(),
                sockets: (sockets.socket_count > 0 || sockets.property_id >= 0).then_some(*sockets),
            },
            SpawnSpec::Runeword { base, sockets, runes } => {
                if *sockets > dev_spawn::MAX_SOCKETS || runes.len() > dev_spawn::MAX_SOCKETS as usize {
                    return Err(invalid("a runeword kit holds at most six sockets and runes"));
                }
                DevOp::SpawnKit { player, base: base.to_le_bytes(), sockets: *sockets, runes: runes.iter().map(|rune| rune.to_le_bytes()).collect() }
            }
        };
        self.push(player, op)
    }

    fn travel(&self, player: u32, area: i32, _npc_route: bool) -> Result<(), BridgeError> {
        self.push(player, DevOp::Travel { player, level: area })
    }

    fn grant_experience(&self, player: u32, experience: u64) -> Result<(), BridgeError> {
        self.push(player, DevOp::Experience { player, experience })
    }

    fn set_stat(&self, player: u32, stat_id: u16, value: i32) -> Result<(), BridgeError> {
        self.push(player, DevOp::SetStat { player, stat: stat_id, value })
    }

    fn unlock_all_waypoints(&self, player: u32, waypoints: &[u8]) -> Result<(), BridgeError> {
        self.push(player, DevOp::UnlockWaypoints { player, waypoints: waypoints.to_vec() })
    }

    fn complete_quests(&self, player: u32) -> Result<(), BridgeError> {
        self.push(player, DevOp::CompleteQuests { player })
    }
}

impl DevMenuHost for DeferredDevHost {
    fn verified_seat(&self, player: u32) -> Option<VerifiedSeat> {
        self.seats.get(&player).cloned()
    }

    fn host_seat(&self) -> Option<u32> {
        self.inner.host_seat()
    }

    fn defers_reply(&self) -> bool {
        true
    }

    fn begin_request(&self, channel: u16, request_op: u8, label: &str) {
        self.deferred.lock().unwrap_or_else(|e| e.into_inner()).active_request = Some(RequestMeta {
            channel,
            request_op,
            label: label.to_owned(),
        });
    }

    fn progress(&self, player: u32) -> Result<PlayerProgress, BridgeError> {
        self.inner.progress(player)
    }

    fn spawn_item(&self, player: u32, spec: &SpawnSpec) -> Result<(), BridgeError> {
        self.record(self.inner.spawn_item(player, spec))
    }

    fn travel(&self, player: u32, area: i32, npc_route: bool) -> Result<(), BridgeError> {
        self.record(self.inner.travel(player, area, npc_route))
    }

    fn grant_experience(&self, player: u32, experience: u64) -> Result<(), BridgeError> {
        self.record(self.inner.grant_experience(player, experience))
    }

    fn set_stat(&self, player: u32, stat_id: u16, value: i32) -> Result<(), BridgeError> {
        self.record(self.inner.set_stat(player, stat_id, value))
    }

    fn unlock_all_waypoints(&self, player: u32, waypoints: &[u8]) -> Result<(), BridgeError> {
        self.record(self.inner.unlock_all_waypoints(player, waypoints))
    }

    fn complete_quests(&self, player: u32) -> Result<(), BridgeError> {
        self.record(self.inner.complete_quests(player))
    }
}

impl LiveWorld {
    /// The first seat admitted to a single-player or LAN game; a server-managed game has none.
    pub fn host_seat(&self) -> Option<u32> {
        self.host_seat
    }

    /// Set what a vendor reroll costs, in carried gold; the default is free.
    pub fn set_vendor_reroll_gold_cost(&mut self, gold_cost: i32) {
        self.vendor_policy = RerollPolicy { gold_cost: gold_cost.max(0) };
    }

    /// The `(allow, deny)` `itemtypes.txt` code lists of each shared stash tab, in tab order.
    pub fn set_shared_stash_filters(&mut self, filters: &[(&str, &str)]) -> std::io::Result<()> {
        self.stash_filters = filters.iter().map(|(allow, deny)| ItemFilter::parse(allow, deny)).collect::<std::io::Result<_>>()?;
        Ok(())
    }

    pub(super) fn bind_host_seat(&mut self, guid: u32) {
        if self.host_seat.is_none() && self.session_policy.is_player_owned() {
            self.host_seat = Some(guid);
        }
    }

    /// The seat that hosts the game, while that player is still in it.
    pub(super) fn seated_host(&self) -> Option<u32> {
        let guid = self.host_seat?;
        let index = self.game.clients.iter().position(|client| client.guid == guid)?;
        self.slots.get(index)?.as_ref().map(|_| guid)
    }

    fn stash_open_for(&self, index: usize) -> bool {
        let Some(slot) = self.slots.get(index).and_then(Option::as_ref) else { return false };
        self.stash_owner(slot.peer).is_ok_and(|(index, inv, _)| self.stash_access(index, inv).is_some())
    }

    pub(super) fn dev_host(&self) -> Arc<DeferredDevHost> {
        let mut players = BTreeMap::new();
        let mut seats = BTreeMap::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let (Some(slot), Some(client)) = (slot, self.game.clients.get(index)) else { continue };
            let Some(unit) = self.area.st.units.iter().find(|unit| unit.client == Some(index)) else { continue };
            let area = slot.walker.path.room.and_then(|room| self.room_level(room)).unwrap_or(0);
            let max_level = self.area.st.rules.experience.max_level(i32::from(client.class)).clamp(0, i32::from(u8::MAX)) as u8;
            players.insert(
                client.guid,
                PlayerProgress {
                    class: client.class,
                    level: u8::try_from(unit.stat(stat::LEVEL)).unwrap_or(u8::MAX),
                    experience: u64::try_from(unit.stat(STAT_EXPERIENCE)).unwrap_or(0),
                    area,
                    max_level,
                },
            );
            if let Some(seat) = client.verified_seat.clone() {
                seats.insert(client.guid, seat);
            }
        }
        Arc::new(DeferredDevHost::new(self.seated_host(), players).with_seats(seats))
    }

    /// The session policy and the players with a bound shared stash.
    pub(super) fn mod_bridge_host(&self) -> BridgeHost {
        let stash_players = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.as_ref().is_some_and(|slot| slot.stash_source.is_some()))
            .map(|(index, _)| self.game.clients[index].guid)
            .collect();
        BridgeHost { policy: self.session_policy, stash_players, ..BridgeHost::default() }
    }

    /// Lend the vendor stock and the NPC seed to a frame's hooks.
    fn lend_vendor_services(&mut self) -> Option<VendorServices> {
        let tables = self.npc.tables.clone()?;
        let unpaid_sales = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.as_ref().is_some_and(|slot| slot.pending_sale.is_some()))
            .map(|(index, _)| self.game.clients[index].guid)
            .collect::<BTreeSet<_>>();
        Some(VendorServices {
            control: std::mem::take(&mut self.npc.control),
            seed: self.rng.npc_control().clone(),
            tables,
            difficulty: self.difficulty,
            host_tick: self.area.st.ai.host_tick(),
            policy: self.vendor_policy,
            unpaid_sales,
        })
    }

    /// Run `f` with the live world bridge; a hook answering a message of `from` also sees its stash and the dev host.
    pub(super) fn with_mod_bridge<R>(&mut self, from: Option<(Peer, Option<&mut dyn AccountStash>)>, f: impl FnOnce(Arc<dyn ModWorldBridge>) -> R) -> R {
        let mut host = self.mod_bridge_host();
        host.vendor = self.lend_vendor_services();
        let mut dev = None;
        let mut account = None;
        let mut sender = None;
        if let Some((peer, stash)) = from {
            sender = Some(peer);
            if let Some(index) = self.index(peer) {
                let guid = self.game.clients[index].guid;
                if let Some(stash) = stash
                    && let Ok(value) = stash.stash_mut()
                {
                    host.shared = Some(SharedStashView { owner: guid, stash: value.clone(), filters: self.stash_filters.clone() });
                    if self.stash_open_for(index) {
                        host.stash_access.insert(guid);
                    }
                    account = Some(stash);
                }
            }
            dev = Some(self.dev_host());
        }
        let _bound = dev.as_ref().map(|host| dev_menu::bind_dev_menu_host(host.clone()));
        let (result, effects) = self.area.with_live_world_bridge(host, f);
        drop(_bound);
        self.finish_mod_bridge(effects, sender, account, dev);
        result
    }

    fn finish_mod_bridge(&mut self, effects: BridgeEffects, sender: Option<Peer>, account: Option<&mut dyn AccountStash>, dev: Option<Arc<DeferredDevHost>>) {
        if let Some(vendor) = effects.vendor {
            self.npc.control = vendor.control;
            *self.rng.npc_control() = vendor.seed;
        }
        for refresh in effects.vendor_refreshes {
            self.push_vendor_refresh(refresh.player, refresh.npc_unit_id, refresh.class, refresh.removed, &refresh.added);
        }
        if let (Some(peer), Some(account)) = (sender, account) {
            for action in effects.stash_moves {
                self.apply_account_stash_move(peer, account, action);
            }
        }
        for pending in dev.iter().flat_map(|host| host.take_pending()) {
            self.apply_pending_dev_op(pending);
        }
    }

    fn apply_account_stash_move(&mut self, peer: Peer, account: &mut dyn AccountStash, action: Action) {
        let applied = account.stash_mut().and_then(|stash| self.apply_shared_stash_remote(peer, stash, action));
        match applied {
            Ok(true) => {
                if let Err(error) = account.edited() {
                    eprintln!("live world: shared stash edit could not be recorded: {error}");
                }
            }
            Ok(false) => eprintln!("live world: a shared stash transfer the hook validated was refused when applied"),
            Err(error) => eprintln!("live world: shared stash transfer failed: {error}"),
        }
    }

    fn dev_peer(&self, guid: u32) -> Option<(usize, Peer)> {
        let index = self.game.clients.iter().position(|client| client.guid == guid)?;
        Some((index, self.slots.get(index)?.as_ref()?.peer))
    }

    fn apply_pending_dev_op(&mut self, pending: PendingDevOp) {
        let player = pending.op.player();
        let label = pending.request.as_ref().map_or("", |meta| meta.label.as_str());
        let op_code = pending.request.as_ref().map_or_else(|| pending.op.request_op(), |meta| meta.request_op);
        let result = self.apply_dev_op(pending.op, label);
        if let Err((_, error)) = &result {
            eprintln!("live world: dev menu action failed: {error}");
        }
        if !self.session_policy.is_player_owned() {
            let (status, detail, outcome) = match &result {
                Ok(message) => (dev_menu::STATUS_OK, message.as_str(), "applied"),
                Err((status, message)) => (*status, message.as_str(), "failed"),
            };
            eprintln!("{}", dev_menu::audit_line(pending.account.as_deref(), player, op_code, outcome, status, detail));
        }
        if let Some(meta) = pending.request {
            let (status, message) = match result {
                Ok(message) => (dev_menu::STATUS_OK, message),
                Err((status, message)) => (status, message),
            };
            self.mod_outbox.push(OutboundModMessage {
                target: ModNetTarget::Player(player),
                channel_id: meta.channel,
                payload: dev_menu::encode_reply(meta.request_op, status, &message),
            });
        }
    }

    fn apply_dev_op(&mut self, op: DevOp, label: &str) -> Result<String, (u8, String)> {
        let missing = || (dev_menu::STATUS_BAD_TARGET, "the player is not in the game".to_owned());
        let refused = |error: String| (dev_menu::STATUS_REFUSED, error);
        match op {
            DevOp::Spawn { player, code, quality, row, sockets } => {
                let (index, _) = self.dev_peer(player).ok_or_else(missing)?;
                let request = dev_spawn::ItemRequest { code, quality, level: 0, row, sockets };
                let name = if label.is_empty() { "item" } else { label };
                let placed = self
                    .dev_spawn_to_containers(index, &request)
                    .map_err(|reason| (dev_menu::STATUS_REFUSED, format!("{name} was not created: {reason}")))?;
                Ok(format!("Spawned {name} in your {}.", placed.container_name()))
            }
            DevOp::SpawnKit { player, base, sockets, runes } => {
                let (index, _) = self.dev_peer(player).ok_or_else(missing)?;
                let name = if label.is_empty() { "runeword" } else { label };
                let items = self
                    .dev_spawn_runeword_kit_to_containers(index, base, sockets, &runes)
                    .map_err(|reason| (dev_menu::STATUS_REFUSED, format!("{name} kit was not created: {reason}")))?;
                Ok(format!("Spawned {name} kit ({} items) in your {}.", items.len(), dev_spawn::container_summary(&items)))
            }
            DevOp::Travel { player, level } => {
                let (_, peer) = self.dev_peer(player).ok_or_else(missing)?;
                self.debug_command(peer, &DebugCommand::Warp { level }).map_err(refused)?;
                Ok(if label.is_empty() { format!("travelled to area {level}") } else { label.to_owned() })
            }
            DevOp::Experience { player, experience } => {
                let (index, _) = self.dev_peer(player).ok_or_else(missing)?;
                self.grant_experience(index, experience);
                Ok(if label.is_empty() { "experience granted".to_owned() } else { format!("raised to {label}") })
            }
            DevOp::SetStat { player, stat, value } => {
                let (index, _) = self.dev_peer(player).ok_or_else(missing)?;
                let current = self.area.st.units.iter().find(|unit| unit.client == Some(index)).and_then(|unit| unit.base_stats().get(&u32::from(stat)).copied());
                self.add_unit_stat(index, u32::from(stat), value.wrapping_sub(current.unwrap_or(0)));
                Ok(if label.is_empty() { format!("set stat {stat}") } else { format!("set {label}") })
            }
            DevOp::UnlockWaypoints { player, waypoints } => {
                let (index, _) = self.dev_peer(player).ok_or_else(missing)?;
                let count = self.dev_unlock_all_waypoints(index, &waypoints)?;
                Ok(format!("Unlocked all {count} waypoints across Normal, Nightmare, and Hell."))
            }
            DevOp::CompleteQuests { player } => {
                let (index, _) = self.dev_peer(player).ok_or_else(missing)?;
                self.dev_complete_quests(index)?;
                Ok("Completed quests for this difficulty.".to_owned())
            }
        }
    }

    pub(super) fn dev_unlock_all_waypoints(&mut self, index: usize, waypoints: &[u8]) -> Result<u32, (u8, String)> {
        let mut mask = new_waypoints();
        if waypoints.is_empty() {
            if let Some(act_slot) = self.acts.iter().flatten().next() {
                for &id in act_slot.world.waypoint_ids.iter() {
                    if id != NO_WAYPOINT && id < 0x70 {
                        enable_waypoint(&mut mask, id);
                    }
                }
            }
        } else {
            for &id in waypoints {
                if id < 0x70 {
                    enable_waypoint(&mut mask, id);
                }
            }
        }
        let words = self.waypoints.get_mut(index).ok_or_else(|| (dev_menu::STATUS_BAD_TARGET, "the player is not in the game".to_owned()))?;
        words[0] = WAYPOINT_SIGNATURE;
        for (dst, src) in words[1..].iter_mut().zip(&mask[1..]) {
            *dst |= *src;
        }
        let updated = *words;
        for act_slot in self.acts.iter_mut().flatten() {
            act_slot.world.set_waypoints(index, updated);
        }
        let act = usize::from(self.client_act(index));
        let open_wp = self.acts.get(act).and_then(Option::as_ref).and_then(|act_slot| {
            act_slot.world.interact_info(index).filter(|&guid| {
                act_slot.world.object(guid).is_some_and(|obj| obj.shape.operate == operate::WAYPOINT)
            })
        });
        if let Some(guid) = open_wp {
            let packet = waypoint_list_packet(guid, &updated);
            self.game.clients[index].queue_packet(&packet);
        }
        let act_tab_mask = dev_menu::ACT_TAB_QUEST_BITS.iter().fold(0u16, |acc, &bit| acc | (1u16 << bit));
        if let Some(quests) = self.area.quests_mut()
            && let Some(player) = quests.player_by_client(index)
        {
            let record = &mut quests.players[player].record;
            for &word in &dev_menu::ACT_TAB_QUEST_WORDS {
                if let Some(slot) = record.get_mut(usize::from(word)) {
                    *slot |= act_tab_mask;
                }
            }
        }
        self.area.refresh_quest_data(&mut self.game, index);
        if let Some(Some(slot)) = self.slots.get_mut(index) {
            let merged = match slot.waypoints_all_difficulties {
                Some(mut prev) => {
                    prev[0] = WAYPOINT_SIGNATURE;
                    for (dst, src) in prev[1..].iter_mut().zip(&mask[1..]) {
                        *dst |= *src;
                    }
                    prev
                }
                None => mask,
            };
            slot.waypoints_all_difficulties = Some(merged);
            slot.unlock_act_tabs_all_difficulties = true;
        }
        Ok(mask[1..].iter().map(|word| word.count_ones()).sum())
    }

    pub(super) fn dev_complete_quests(&mut self, index: usize) -> Result<(), (u8, String)> {
        let expansion = self.expansion;
        let updated = if let Some(quests) = self.area.quests_mut()
            && let Some(player) = quests.player_by_client(index)
        {
            dev_complete_quest_record(&mut quests.players[player].record, expansion);
            true
        } else {
            false
        };
        if !updated {
            return Err((dev_menu::STATUS_REFUSED, "quest state is unavailable".to_owned()));
        }
        if let Some(Some(slot)) = self.slots.get_mut(index) {
            let acts = if self.expansion { 5 } else { 4 };
            let progress = (self.difficulty + 1).saturating_mul(acts);
            slot.progression = slot.progression.max(progress);
        }
        self.area.refresh_quest_data(&mut self.game, index);
        Ok(())
    }

    /// Award `experience` through the level-up path, one class level per step.
    fn grant_experience(&mut self, index: usize, experience: u64) {
        let mut remaining = experience;
        while remaining > 0 {
            let before = self.area.st.units.iter().find(|unit| unit.client == Some(index)).map_or(0, |unit| unit.stat(STAT_EXPERIENCE));
            let amount = u32::try_from(remaining).unwrap_or(u32::MAX);
            self.area.with_game_ctx(Some(&mut self.game), |ctx| ctx.apply_ancients_experience(index, amount));
            let after = self.area.st.units.iter().find(|unit| unit.client == Some(index)).map_or(0, |unit| unit.stat(STAT_EXPERIENCE));
            let gained = u64::try_from(after.wrapping_sub(before)).unwrap_or(0);
            if gained == 0 {
                break;
            }
            remaining = remaining.saturating_sub(gained);
        }
    }

    /// Whether the frame can serve hooks that need the account stash.
    pub(super) fn in_game(&self, peer: Peer) -> Option<usize> {
        let index = self.index(peer)?;
        (self.game.clients[index].connection_state == STATE_IN_GAME && !self.disconnects.iter().any(|&(pending, _)| pending == peer)).then_some(index)
    }
}

#[cfg(test)]
#[path = "live_world_mod_tests.rs"]
mod tests;
