//! The world half of the mod bridge: the host seat, the services a frame's hooks borrow and the dev menu host.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

#[path = "live_world_mod/dev_spawn.rs"]
pub(super) mod dev_spawn;

use d2_gs::stash::Action;
use d2_mod::{BridgeError, ModWorldBridge};

use super::DebugCommand;
use super::shared_stash::{AccountStash, named_tabs::ItemFilter};
use super::{LiveWorld, Peer, STATE_IN_GAME, STAT_EXPERIENCE};
use crate::builtins::dev_menu::{self, DevMenuHost, PlayerProgress, SocketPlan, SpawnSpec};
use crate::monster::live::{BridgeEffects, BridgeHost, SharedStashView, VendorServices, stat};
use crate::npc::store::RerollPolicy;

/// A request of the dev menu the world applies once the hook that made it returns.
#[derive(Debug, PartialEq, Eq)]
enum DevOp {
    Spawn { player: u32, code: [u8; 4], quality: u8, row: Option<u32>, sockets: Option<SocketPlan> },
    SpawnKit { player: u32, base: [u8; 4], sockets: u32, runes: Vec<[u8; 4]> },
    Travel { player: u32, level: i32 },
    Experience { player: u32, experience: u64 },
    SetStat { player: u32, stat: u16, value: i32 },
}

struct DevState {
    seat: Option<u32>,
    players: BTreeMap<u32, PlayerProgress>,
    ops: Vec<DevOp>,
}

/// The production [`DevMenuHost`]: answers from a snapshot taken at hook start and queues every action.
struct LiveDevHost {
    state: Mutex<DevState>,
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
    fn seated_host(&self) -> Option<u32> {
        let guid = self.host_seat?;
        let index = self.game.clients.iter().position(|client| client.guid == guid)?;
        self.slots.get(index)?.as_ref().map(|_| guid)
    }

    fn stash_open_for(&self, index: usize) -> bool {
        let Some(slot) = self.slots.get(index).and_then(Option::as_ref) else { return false };
        self.stash_owner(slot.peer).is_ok_and(|(index, inv, _)| self.stash_access(index, inv).is_some())
    }

    fn dev_host(&self) -> Arc<LiveDevHost> {
        let mut players = BTreeMap::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let (Some(slot), Some(client)) = (slot, self.game.clients.get(index)) else { continue };
            let Some(unit) = self.area.st.units.iter().find(|unit| unit.client == Some(index)) else { continue };
            let area = slot.walker.path.room.and_then(|room| self.room_level(room)).unwrap_or(0);
            players.insert(
                client.guid,
                PlayerProgress {
                    class: client.class,
                    level: u8::try_from(unit.stat(stat::LEVEL)).unwrap_or(u8::MAX),
                    experience: u64::try_from(unit.stat(STAT_EXPERIENCE)).unwrap_or(0),
                    area,
                },
            );
        }
        Arc::new(LiveDevHost { state: Mutex::new(DevState { seat: self.seated_host(), players, ops: Vec::new() }) })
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

    fn finish_mod_bridge(&mut self, effects: BridgeEffects, sender: Option<Peer>, account: Option<&mut dyn AccountStash>, dev: Option<Arc<LiveDevHost>>) {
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
        for op in dev.iter().flat_map(|host| host.take_ops()) {
            self.apply_dev_op(op);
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

    fn apply_dev_op(&mut self, op: DevOp) {
        let outcome = match op {
            DevOp::Spawn { player, code, quality, row, sockets } => self.dev_peer(player).map(|(_, peer)| {
                self.debug_command(peer, &DebugCommand::SpawnItem { code, quality, level: 0, row, sockets }).map(drop)
            }),
            DevOp::SpawnKit { player, base, sockets, runes } => self.dev_peer(player).map(|(_, peer)| {
                self.debug_command(peer, &DebugCommand::SpawnRunewordKit { base, sockets, runes }).map(drop)
            }),
            DevOp::Travel { player, level } => self.dev_peer(player).map(|(_, peer)| self.debug_command(peer, &DebugCommand::Warp { level }).map(drop)),
            DevOp::Experience { player, experience } => self.dev_peer(player).map(|(index, _)| {
                self.grant_experience(index, experience);
                Ok(())
            }),
            DevOp::SetStat { player, stat, value } => self.dev_peer(player).map(|(index, _)| {
                let current = self.area.st.units.iter().find(|unit| unit.client == Some(index)).and_then(|unit| unit.base_stats().get(&u32::from(stat)).copied());
                self.add_unit_stat(index, u32::from(stat), value.wrapping_sub(current.unwrap_or(0)));
                Ok(())
            }),
        };
        match outcome {
            Some(Ok(())) => {}
            Some(Err(error)) => eprintln!("live world: dev menu action failed: {error}"),
            None => eprintln!("live world: dev menu action for a player who left"),
        }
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
