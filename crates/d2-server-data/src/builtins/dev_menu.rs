//! Off-by-default `dev-menu` builtin: player-owned session developer tools, authorised on the server for every request.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use d2_mod::net::builtin_wire::dev_menu as wire;
use d2_mod::{
    BridgeError, HookFlow, LifecycleFrameTick, LifecycleWorldEnter, LifecycleWorldLeave, LogLevel, ModContext, ModNetTarget, ModPlugin,
    ModResult, Phase, PluginMetadata, SessionPolicy,
};

use super::BuiltinConfigStore;

pub const DEV_MENU_NAME: &str = "dev-menu";
pub use wire::{
    check_raise, class_ok, code_string, decode_reply, encode_reply, make_code, parse_catalog, parse_uber_levels_config, plan_sockets, spawn_sockets,
    use_npc_travel, xp_to_reach, Catalog, Category, Item, Kit, Level, Raise, SocketPlan, SpawnSpec, Uber, ACT_TAB_QUEST_BITS,
    ACT_TAB_QUEST_WORDS, CATALOG_FORMAT, CATALOG_PATH, CLASS_COUNT, MAX_LEVEL, MAX_PAYLOAD, MAX_RUNES, OP_COMPLETE_QUESTS, OP_REPLY,
    OP_SET_LEVEL, OP_SET_STAT, OP_SPAWN, OP_TRAVEL, OP_TRAVEL_UBER, OP_UNLOCK_WAYPOINTS, QUALITY_NORMAL, QUALITY_SET, QUALITY_UNIQUE,
    STATUS_BAD_TARGET, STATUS_DENIED, STATUS_MALFORMED, STATUS_NOT_HOST, STATUS_NO_CATALOG, STATUS_OK, STATUS_RATE_LIMITED,
    STATUS_REFUSED, STATUS_UNKNOWN_OPCODE, STATUS_UNSUPPORTED,
};
use wire::{decode_request, Request, RequestError, MAX_CATALOG_BYTES};

const COOLDOWN_FRAMES: u64 = 10;
const PRUNE_ABOVE: usize = 64;

/// The caller's standing, read from the live game by the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerProgress {
    pub class: u8,
    pub level: u8,
    pub experience: u64,
    pub area: i32,
    pub max_level: u8,
}

/// What the server verified about a seat at admission; never populated from client packets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerifiedSeat {
    /// The admitted account name, trimmed ASCII-lowercase.
    pub account: String,
    /// Whether this seat is authorized to use the developer menu on server-managed games.
    pub dev_menu: bool,
}

/// What the server game offers the builtin; every call defaults to refusing, and no host means no host seat.
pub trait DevMenuHost: Send + Sync {
    /// Verified identity and dev-menu authorization for `player`, if admitted by a realm host.
    fn verified_seat(&self, player: u32) -> Option<VerifiedSeat> {
        let _ = player;
        None
    }

    /// Unit id of the seat that hosts the game; LAN joiners are never this seat.
    fn host_seat(&self) -> Option<u32> {
        None
    }

    /// When true, the host sends the authoritative `OP_REPLY` once a queued verb executes.
    fn defers_reply(&self) -> bool {
        false
    }

    fn begin_request(&self, _channel: u16, _request_op: u8, _label: &str) {}

    fn progress(&self, player: u32) -> Result<PlayerProgress, BridgeError> {
        Err(BridgeError::UnknownUnit(player))
    }

    fn spawn_item(&self, player: u32, spec: &SpawnSpec) -> Result<(), BridgeError> {
        let _ = (player, spec);
        Err(BridgeError::Unsupported)
    }

    /// Warps `player` to `area`; `npc_route` picks NPC travel over the waypoint move.
    fn travel(&self, player: u32, area: i32, npc_route: bool) -> Result<(), BridgeError> {
        let _ = (player, area, npc_route);
        Err(BridgeError::Unsupported)
    }

    fn grant_experience(&self, player: u32, experience: u64) -> Result<(), BridgeError> {
        let _ = (player, experience);
        Err(BridgeError::Unsupported)
    }

    fn set_stat(&self, player: u32, stat_id: u16, value: i32) -> Result<(), BridgeError> {
        let _ = (player, stat_id, value);
        Err(BridgeError::Unsupported)
    }

    fn unlock_all_waypoints(&self, player: u32, waypoints: &[u8]) -> Result<(), BridgeError> {
        let _ = (player, waypoints);
        Err(BridgeError::Unsupported)
    }

    fn complete_quests(&self, player: u32) -> Result<(), BridgeError> {
        let _ = player;
        Err(BridgeError::Unsupported)
    }
}

pub type DevMenuHostSlot = Arc<RwLock<Option<Arc<dyn DevMenuHost>>>>;

fn global_slot() -> &'static DevMenuHostSlot {
    static SLOT: OnceLock<DevMenuHostSlot> = OnceLock::new();
    SLOT.get_or_init(DevMenuHostSlot::default)
}

thread_local! {
    /// The host bound for the current hook dispatch of this thread; it wins over the process-wide slot.
    static SCOPED_HOST: RefCell<Option<Arc<dyn DevMenuHost>>> = const { RefCell::new(None) };
}

/// Binds (or clears) the process-wide game host the builtin acts through.
pub fn set_dev_menu_host(host: Option<Arc<dyn DevMenuHost>>) {
    *global_slot().write().unwrap_or_else(|e| e.into_inner()) = host;
}

/// Restores the host that was bound on this thread before [`bind_dev_menu_host`].
pub struct DevMenuHostGuard {
    previous: Option<Arc<dyn DevMenuHost>>,
}

impl Drop for DevMenuHostGuard {
    fn drop(&mut self) {
        SCOPED_HOST.with(|cell| *cell.borrow_mut() = self.previous.take());
    }
}

/// Binds `host` for hooks dispatched on this thread until the guard drops, so a world's host never outlives its frame.
#[must_use = "the host is unbound again when the guard drops"]
pub fn bind_dev_menu_host(host: Arc<dyn DevMenuHost>) -> DevMenuHostGuard {
    DevMenuHostGuard { previous: SCOPED_HOST.with(|cell| cell.borrow_mut().replace(host)) }
}

fn scoped_host() -> Option<Arc<dyn DevMenuHost>> {
    SCOPED_HOST.with(|cell| cell.borrow().clone())
}

/// The audit name of a request opcode.
pub fn op_name(op: u8) -> Cow<'static, str> {
    Cow::Borrowed(match op {
        OP_SPAWN => "spawn",
        OP_TRAVEL => "travel",
        OP_SET_LEVEL => "set-level",
        OP_SET_STAT => "set-stat",
        OP_UNLOCK_WAYPOINTS => "unlock-waypoints",
        OP_COMPLETE_QUESTS => "complete-quests",
        OP_TRAVEL_UBER => "travel-uber",
        OP_REPLY => "reply",
        _ => return Cow::Owned(format!("unknown({op:#04x})")),
    })
}

fn result_label(status: u8, queued: bool) -> &'static str {
    match status {
        STATUS_OK if queued => "queued",
        STATUS_OK => "ok",
        STATUS_RATE_LIMITED => "rate-limited",
        STATUS_MALFORMED | STATUS_UNKNOWN_OPCODE => "malformed",
        STATUS_REFUSED | STATUS_NOT_HOST => "refused",
        _ => "failed",
    }
}

/// One audit log line; `detail` is debug-escaped so it can never forge another line.
pub fn audit_line(account: Option<&str>, player: u32, op: u8, result: &str, status: u8, detail: &str) -> String {
    audit_line_with_op(account, player, Some(op), result, status, detail)
}

fn audit_line_with_op(account: Option<&str>, player: u32, op: Option<u8>, result: &str, status: u8, detail: &str) -> String {
    let account = account.map(str::trim).filter(|a| !a.is_empty()).map_or_else(|| "<unverified>".to_owned(), |a| format!("{a:?}"));
    let op_label = op.map_or(Cow::Borrowed("missing"), op_name);
    format!("[dev-menu:audit] account={account} player={player} op={op_label} result={result} status={status} detail={detail:?}")
}

type Outcome = Result<String, (u8, String)>;

fn refuse(status: u8, message: &str) -> Outcome {
    Err((status, message.to_owned()))
}

fn bridge_refusal(error: BridgeError) -> (u8, String) {
    let status = match error {
        BridgeError::Unsupported => STATUS_UNSUPPORTED,
        BridgeError::UnknownUnit(_) | BridgeError::InvalidRequest(_) => STATUS_BAD_TARGET,
        BridgeError::Denied(_) => STATUS_DENIED,
    };
    (status, error.to_string())
}

struct DevMenuPlugin {
    store: Arc<BuiltinConfigStore>,
    host: DevMenuHostSlot,
    frame: Arc<AtomicU64>,
    last_request: Arc<Mutex<BTreeMap<u32, u64>>>,
    catalog: Catalog,
}

impl DevMenuPlugin {
    fn new(store: Arc<BuiltinConfigStore>, host: DevMenuHostSlot) -> Self {
        Self { store, host, frame: Arc::default(), last_request: Arc::default(), catalog: Catalog::default() }
    }

    fn rate_limited(&self, player: u32) -> bool {
        let now = self.frame.load(Ordering::Relaxed);
        let mut last = self.last_request.lock().unwrap_or_else(|e| e.into_inner());
        if last.get(&player).is_some_and(|&at| now >= at && now - at < COOLDOWN_FRAMES) {
            return true;
        }
        if last.len() >= PRUNE_ABOVE {
            last.retain(|_, &mut at| now >= at && now - at < COOLDOWN_FRAMES);
        }
        last.insert(player, now);
        false
    }

    fn load_catalog(ctx: &ModContext) -> Catalog {
        let Some(path) = ctx.mod_dir().map(|dir| dir.join(CATALOG_PATH)) else {
            return Catalog::failed("no mod directory");
        };
        match std::fs::metadata(&path) {
            Ok(meta) if meta.len() <= MAX_CATALOG_BYTES => {}
            Ok(_) => return Catalog::failed("catalog too large"),
            Err(_) => return Catalog::failed("catalog file not found"),
        }
        std::fs::read_to_string(&path).map_or_else(|_| Catalog::failed("catalog is not readable text"), |text| parse_catalog(&text))
    }

    fn policy(ctx: &ModContext) -> SessionPolicy {
        ctx.world_bridge().map_or(SessionPolicy::ServerManaged, |bridge| bridge.session_policy())
    }

    fn bound_host(&self) -> Option<Arc<dyn DevMenuHost>> {
        scoped_host().or_else(|| self.host.read().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// The server's own check: the host seat of a single-player or LAN game, or a verified seat granted on a server-managed game; else fail closed.
    fn authorize(&self, ctx: &ModContext, sender: u32) -> Result<Arc<dyn DevMenuHost>, (u8, String)> {
        let policy = Self::policy(ctx);
        let host = self.bound_host();
        if policy.is_player_owned() {
            let Some(host) = host else {
                return Err((STATUS_UNSUPPORTED, "no game host is bound".to_owned()));
            };
            return if host.host_seat() == Some(sender) {
                Ok(host)
            } else {
                Err((STATUS_NOT_HOST, "only the host of the game may use the dev menu".to_owned()))
            };
        }
        let Some(host) = host else {
            return Err((STATUS_REFUSED, "the dev menu is off in server-managed games".to_owned()));
        };
        if host.verified_seat(sender).is_some_and(|seat| seat.dev_menu) {
            Ok(host)
        } else {
            Err((STATUS_REFUSED, "this account may not use the dev menu on this server".to_owned()))
        }
    }

    fn handle(&self, host: &dyn DevMenuHost, sender: u32, channel: u16, payload: &[u8]) -> Outcome {
        if !self.catalog.ok {
            return refuse(STATUS_NO_CATALOG, &self.catalog.error);
        }
        match decode_request(payload) {
            Ok(req @ Request::Spawn { kind, index }) => self.spawn(host, sender, channel, req.op(), kind, usize::from(index)),
            Ok(req @ Request::Travel { level }) => self.travel(host, sender, channel, req.op(), i32::from(level)),
            Ok(req @ Request::TravelUber { index }) => self.travel_uber(host, sender, channel, req.op(), usize::from(index)),
            Ok(req @ Request::SetLevel { target }) => self.set_level(host, sender, channel, req.op(), i32::from(target)),
            Ok(req @ Request::SetStat { stat, value }) => {
                host.begin_request(channel, req.op(), &format!("stat {stat}"));
                host.set_stat(sender, stat, value).map_err(bridge_refusal)?;
                Ok("stat set".to_owned())
            }
            Ok(req @ Request::UnlockWaypoints) => self.unlock_waypoints(host, sender, channel, req.op()),
            Ok(req @ Request::CompleteQuests) => self.complete_quests(host, sender, channel, req.op()),
            Err(RequestError::Malformed) if payload.len() == 7 && payload[0] == OP_SET_STAT => refuse(RequestError::Malformed.status(), "stat id out of range"),
            Err(RequestError::Malformed) => refuse(RequestError::Malformed.status(), "wrong request length"),
            Err(RequestError::UnknownOpcode) => refuse(RequestError::UnknownOpcode.status(), "unknown request"),
        }
    }

    fn spawn(&self, host: &dyn DevMenuHost, sender: u32, channel: u16, op: u8, kind: u8, index: usize) -> Outcome {
        let c = &self.catalog;
        let (spec, name) = match kind {
            0 => c.items.get(index).map(|it| {
                let sockets = spawn_sockets(it);
                (SpawnSpec::Item { code: it.code, quality: it.quality, row: it.row, sockets: plan_sockets(it.quality, sockets, c.sock_property) }, &it.name)
            }),
            1 => c.kits.get(index).map(|k| {
                (SpawnSpec::Runeword { base: k.base, sockets: u32::try_from(k.sockets).unwrap_or(0), runes: k.runes.clone() }, &k.name)
            }),
            _ => return refuse(STATUS_MALFORMED, "unknown spawn kind"),
        }
        .ok_or((STATUS_BAD_TARGET, "that entry is not valid any more".to_owned()))?;
        host.begin_request(channel, op, name);
        host.spawn_item(sender, &spec).map_err(bridge_refusal)?;
        Ok(format!("spawned {name}"))
    }

    fn travel(&self, host: &dyn DevMenuHost, sender: u32, channel: u16, op: u8, id: i32) -> Outcome {
        let c = &self.catalog;
        let Some(level) = c.find_level(id) else {
            return refuse(STATUS_BAD_TARGET, "that entry is not valid any more");
        };
        let from_act = host.progress(sender).ok().and_then(|p| c.find_level(p.area)).map(|l| l.act);
        let npc_route = from_act.is_some_and(|act| use_npc_travel(act, level.act));
        let message = if level.note == 1 {
            format!("travelled to {} (map only: the fight needs its normal summon)", level.name)
        } else {
            format!("travelled to {}", level.name)
        };
        host.begin_request(channel, op, &message);
        host.travel(sender, level.id, npc_route).map_err(bridge_refusal)?;
        Ok(message)
    }

    fn travel_uber(&self, host: &dyn DevMenuHost, sender: u32, channel: u16, op: u8, index: usize) -> Outcome {
        let c = &self.catalog;
        let Some(uber) = c.ubers.get(index) else {
            return refuse(STATUS_BAD_TARGET, "that entry is not valid any more");
        };
        let Some(entry) = c.find_level(uber.entry) else {
            return refuse(STATUS_BAD_TARGET, "that entry is not valid any more");
        };
        let from_act = host.progress(sender).ok().and_then(|p| c.find_level(p.area)).map(|l| l.act);
        let npc_route = from_act.is_some_and(|act| use_npc_travel(act, entry.act));
        let door = if uber.how == 1 { "red portal" } else { "entrance" };
        let message = format!("arrived in {}, right before {}: its {door} is in this area", entry.name, uber.name);
        host.begin_request(channel, op, &message);
        host.travel(sender, entry.id, npc_route).map_err(bridge_refusal)?;
        Ok(message)
    }

    fn set_level(&self, host: &dyn DevMenuHost, sender: u32, channel: u16, op: u8, target: i32) -> Outcome {
        let progress = host.progress(sender).map_err(bridge_refusal)?;
        let max_level = if progress.max_level > 0 { i32::from(progress.max_level) } else { i32::from(self.catalog.max_level()) };
        if target < 1 {
            return refuse(STATUS_BAD_TARGET, "that level is out of range");
        }
        let class = i32::from(progress.class);
        let table = class_ok(class).then(|| &self.catalog.thresholds[usize::from(progress.class)]);
        let table_ok = table.is_some_and(|t| t[0] >= 0);
        match check_raise(i32::from(progress.level), target, max_level, table_ok) {
            Raise::Ok => {}
            Raise::NotHigher => return refuse(STATUS_REFUSED, "the character is already at or above that level"),
            Raise::TooHigh => return refuse(STATUS_BAD_TARGET, &format!("that level is above the cap ({max_level})")),
            Raise::NoTable => return refuse(STATUS_NO_CATALOG, "no experience table for this class"),
        }
        let table = table.expect("table_ok implies table is Some");
        let threshold = usize::try_from(target - 1).ok().and_then(|i| table.get(i)).copied().unwrap_or(-1);
        if threshold < 0 {
            return refuse(STATUS_BAD_TARGET, "that level is above the experience table");
        }
        let xp = xp_to_reach(table, target, i64::try_from(progress.experience).unwrap_or(i64::MAX));
        if xp <= 0 {
            return refuse(STATUS_REFUSED, "the character already has enough experience for that level");
        }
        host.begin_request(channel, op, &format!("level {target}"));
        host.grant_experience(sender, xp.unsigned_abs()).map_err(bridge_refusal)?;
        Ok(format!("raised to level {target}"))
    }

    fn unlock_waypoints(&self, host: &dyn DevMenuHost, sender: u32, channel: u16, op: u8) -> Outcome {
        let waypoints = self.catalog.waypoint_numbers();
        host.begin_request(channel, op, "all waypoints");
        host.unlock_all_waypoints(sender, &waypoints).map_err(bridge_refusal)?;
        Ok(format!("unlocked {} waypoints", waypoints.len()))
    }

    fn complete_quests(&self, host: &dyn DevMenuHost, sender: u32, channel: u16, op: u8) -> Outcome {
        host.begin_request(channel, op, "quests");
        host.complete_quests(sender).map_err(bridge_refusal)?;
        Ok("completed quests".to_owned())
    }
}

impl ModPlugin for DevMenuPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(DEV_MENU_NAME, "Dev Menu", "1.0.0");
        meta.required = false;
        meta.description = "Spawn items, travel and raise levels or stats in games the player owns.".to_owned();
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        if !self.store.is_enabled(ctx.plugin_id().as_str(), DEV_MENU_NAME) {
            return Ok(());
        }
        self.catalog = Self::load_catalog(ctx);
        if self.catalog.ok {
            let cfg = self
                .store
                .config(ctx.plugin_id().as_str())
                .filter(|c| !parse_uber_levels_config(c).is_empty())
                .or_else(|| self.store.config(DEV_MENU_NAME));
            if let Some(cfg) = cfg {
                self.catalog.apply_uber_config(&cfg);
            }
        } else {
            ctx.log(LogLevel::Warn, &format!("dev-menu catalog refused: {}", self.catalog.error));
        }
        let frame = Arc::clone(&self.frame);
        ctx.register_hook::<LifecycleFrameTick, _>(Phase::Before, 0, move |tick| {
            frame.store(tick.frame_index, Ordering::Relaxed);
            HookFlow::Continue
        });
        let enter_frame = Arc::clone(&self.frame);
        let enter_last = Arc::clone(&self.last_request);
        ctx.register_hook::<LifecycleWorldEnter, _>(Phase::Before, 0, move |_| {
            enter_frame.store(0, Ordering::Relaxed);
            enter_last.lock().unwrap_or_else(|e| e.into_inner()).clear();
            HookFlow::Continue
        });
        let leave_frame = Arc::clone(&self.frame);
        let leave_last = Arc::clone(&self.last_request);
        ctx.register_hook::<LifecycleWorldLeave, _>(Phase::Before, 0, move |_| {
            leave_frame.store(0, Ordering::Relaxed);
            leave_last.lock().unwrap_or_else(|e| e.into_inner()).clear();
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, sender_id: u32, channel_id: u16, payload: &[u8]) -> ModResult<()> {
        if !self.store.is_enabled(ctx.plugin_id().as_str(), DEV_MENU_NAME) {
            return Ok(());
        }
        let managed = !Self::policy(ctx).is_player_owned();
        let account = managed.then(|| self.bound_host().and_then(|host| host.verified_seat(sender_id)).map(|seat| seat.account)).flatten();
        if payload.is_empty() || payload.len() > MAX_PAYLOAD {
            if managed {
                let detail = if payload.is_empty() {
                    "empty dev-menu payload"
                } else {
                    "dev-menu payload exceeds maximum length"
                };
                ctx.log(
                    LogLevel::Warn,
                    &audit_line_with_op(account.as_deref(), sender_id, payload.first().copied(), "malformed", STATUS_MALFORMED, detail),
                );
            }
            return Ok(());
        }
        let (status, message, queued) = match self.authorize(ctx, sender_id) {
            Err((status, message)) => (status, message, false),
            Ok(_) if self.rate_limited(sender_id) => (STATUS_RATE_LIMITED, "wait before the next dev menu action".to_owned(), false),
            Ok(host) => match self.handle(host.as_ref(), sender_id, channel_id, payload) {
                Ok(message) => (STATUS_OK, message, host.defers_reply()),
                Err((status, message)) => (status, message, false),
            },
        };
        if managed {
            let level = if status == STATUS_OK { LogLevel::Info } else { LogLevel::Warn };
            ctx.log(level, &audit_line(account.as_deref(), sender_id, payload[0], result_label(status, queued), status, &message));
        }
        if !queued {
            let frame = encode_reply(payload[0], status, &message);
            if let Err(error) = ctx.send_mod_message_on_channel(ModNetTarget::Player(sender_id), channel_id, &frame) {
                ctx.log(LogLevel::Warn, &format!("dev-menu reply to {sender_id} failed: {error}"));
            }
        }
        Ok(())
    }
}

pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(DevMenuPlugin::new(store, Arc::clone(global_slot())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{
        BuiltinPluginRegistry, HookRegistry, LifecycleFrameTickPayload, LifecycleWorldEnterPayload, LifecycleWorldLeavePayload,
        ModManager, ModManifest, ModNetSender, ModWorldBridge, OutboundModMessage,
    };

    use d2_mod::net::builtin_wire::dev_menu::MAX_STAT_ID;

    const HOST_SEAT: u32 = 7;
    const JOINER: u32 = 9;

    fn xline(class: usize) -> String {
        let cells: Vec<String> = (0..MAX_LEVEL).map(|i| (i * 1000).to_string()).collect();
        format!("X\t{class}\t{}", cells.join("\t"))
    }

    fn sample() -> String {
        let rows = [
            "#devmenu\t4\tabc\t133",
            "I\tU\tvip\t7\t0\t0\tAmulet of the Viper",
            "I\tC\ta56\t7\t180\t0\tSample Charm\tretired row",
            "I\tS\tlrg\t5\t0\t4\tSample Set Shield",
            "I\tQ\tbox\t0\t-1\t0\tHoradric Cube",
            "I\tB\tswd\t0\t-1\t2\tShort Sword",
            "K\tcrs\t2\tr01,r02\tSample Word",
            "I\tU\tjew\t7\t1803\t0\tSample Jewel A",
            "I\tU\tjew\t7\t1804\t0\tSample Jewel B",
            "I\tU\tjew\t7\t1960\t0\tSample Jewel C",
            "I\tB\tlrg\t0\t-1\t4\tLarge Shield",
            "I\tU\tswd\t7\t12\t2\tGull",
            "L\t1\t0\t0\t0\tRogue Encampment",
            "L\t59\t1\t0\t255\tHidden Grove",
            "L\t125\t4\t1\t255\tSunless Isle",
            "L\t55\t1\t0\t255\tTomb Level 1",
            "L\t111\t4\t0\t31\tFrigid Highlands",
            "L\t115\t4\t0\t34\tGlacial Trail",
            "U\t59\t55\t0\tHidden Grove",
            "U\t116\t115\t0\tSunless Isle",
            "U\t125\t111\t1\tSunless Isle",
        ];
        format!("{}\n{}\n{}\n", rows.join("\n"), xline(0), xline(4))
    }

    #[test]
    fn the_catalog_parses_to_the_reference_vectors() {
        let c = parse_catalog(&sample());
        assert!(c.ok && c.items.len() == 10 && c.levels.len() == 6 && c.ubers.len() == 3, "{}", c.error);
        assert!(c.kits.len() == 1 && c.kits[0].sockets == 2 && c.kits[0].runes == [make_code(b"r01"), make_code(b"r02")]);
        assert_eq!((c.ubers[0].id, c.ubers[0].entry, c.ubers[2].how), (59, 55, 1));
        assert_eq!(c.items[1].tag, "retired row");
        assert!(c.items[0].quality == QUALITY_UNIQUE && c.items[0].row == 0 && c.items[2].quality == QUALITY_SET);
        assert!(c.items[4].quality == QUALITY_NORMAL && c.items[4].row == -1 && c.levels[2].note == 1);
        assert_eq!((c.thresholds[0][49], c.thresholds[4][1], c.sock_property), (49000, 1000, 133));
        assert!(c.find_level(125).is_some() && c.find_level(999).is_none());
        assert_eq!(code_string(make_code(b"r01")), "r01");
    }

    #[test]
    fn malformed_catalogs_are_refused() {
        let item = "I\tU\tvip\t7\t0\t0\tAmulet of the Viper\nL\t1\t0\t0\t0\tx\n";
        for text in [
            "".to_owned(),
            "garbage\n".to_owned(),
            format!("#devmenu\t9\tabc\n{item}"),
            format!("#devmenu\t1\tabc\n{item}"),
            format!("#devmenu\t2\tabc\n{item}"),
            format!("#devmenu\t3\tabc\n{item}"),
            "#devmenu\t4\tabc\nL\t1\t0\t0\t0\tx\n".to_owned(),
            format!("#devmenu\t4\tabc\nK\tcrs\t2\t\tNoRunes\n{item}"),
            format!("#devmenu\t4\tabc\nK\tcrs\t2\ta,b,c,d,e,f,g\tTooMany\n{item}"),
        ] {
            assert!(!parse_catalog(&text).ok, "{text}");
        }
        assert_eq!(parse_catalog(&format!("#devmenu\t4\tabc\n{item}")).sock_property, -1);
    }

    #[test]
    fn socket_and_level_arithmetic_match_the_reference() {
        let c = parse_catalog(&sample());
        let sockets: Vec<u32> = c.items.iter().map(spawn_sockets).collect();
        assert_eq!(sockets, [0, 0, 4, 0, 2, 0, 0, 0, 4, 2]);
        let none = SocketPlan { socket_count: 0, property_id: -1, property_value: 0 };
        assert_eq!(plan_sockets(QUALITY_NORMAL, 4, 133), SocketPlan { socket_count: 4, ..none });
        assert_eq!(plan_sockets(QUALITY_SET, 4, 133), SocketPlan { property_id: 133, property_value: 4, ..none });
        assert_eq!(plan_sockets(QUALITY_UNIQUE, 6, 133), SocketPlan { property_id: 133, property_value: 6, ..none });
        assert_eq!(plan_sockets(QUALITY_UNIQUE, 0, 133), none);
        assert_eq!(plan_sockets(QUALITY_SET, 4, -1), SocketPlan { socket_count: 4, ..none });
        assert_eq!(check_raise(1, 50, 120, true), Raise::Ok);
        assert_eq!((check_raise(50, 50, 120, true), check_raise(60, 50, 120, true)), (Raise::NotHigher, Raise::NotHigher));
        assert_eq!((check_raise(1, 121, 120, true), check_raise(1, 50, 120, false)), (Raise::TooHigh, Raise::NoTable));
        let table: [i32; MAX_LEVEL] = std::array::from_fn(|i| i as i32 * 1000);
        assert_eq!((xp_to_reach(&table, 50, 0), xp_to_reach(&table, 50, 49000), xp_to_reach(&table, 50, 60000)), (49000, 0, 0));
        assert_eq!((xp_to_reach(&table, 121, 0), xp_to_reach(&table, 0, 0)), (0, 0));
        assert!(use_npc_travel(0, 1) && !use_npc_travel(1, 1));
        assert!(class_ok(0) && class_ok(7) && !class_ok(8) && !class_ok(-1));
    }

    #[derive(Default)]
    struct MockHost {
        seat: Option<u32>,
        progress: Mutex<PlayerProgress>,
        calls: Mutex<Vec<String>>,
        begins: Mutex<Vec<(u16, u8, String)>>,
        defer_reply: bool,
        fail_with: Mutex<Option<BridgeError>>,
        verified: Mutex<BTreeMap<u32, VerifiedSeat>>,
    }

    impl MockHost {
        fn next_error(&self) -> Result<(), BridgeError> {
            match self.fail_with.lock().unwrap().take() {
                Some(err) => Err(err),
                None => Ok(()),
            }
        }
    }

    impl DevMenuHost for MockHost {
        fn verified_seat(&self, player: u32) -> Option<VerifiedSeat> {
            self.verified.lock().unwrap().get(&player).cloned()
        }

        fn host_seat(&self) -> Option<u32> {
            self.seat
        }

        fn defers_reply(&self) -> bool {
            self.defer_reply
        }

        fn begin_request(&self, channel: u16, request_op: u8, label: &str) {
            self.begins.lock().unwrap().push((channel, request_op, label.to_owned()));
        }

        fn progress(&self, _: u32) -> Result<PlayerProgress, BridgeError> {
            Ok(*self.progress.lock().unwrap())
        }

        fn spawn_item(&self, player: u32, spec: &SpawnSpec) -> Result<(), BridgeError> {
            self.next_error()?;
            self.calls.lock().unwrap().push(format!("spawn {player} {spec:?}"));
            Ok(())
        }

        fn travel(&self, player: u32, area: i32, npc_route: bool) -> Result<(), BridgeError> {
            self.next_error()?;
            self.calls.lock().unwrap().push(format!("travel {player} {area} {npc_route}"));
            Ok(())
        }

        fn grant_experience(&self, player: u32, experience: u64) -> Result<(), BridgeError> {
            self.next_error()?;
            self.calls.lock().unwrap().push(format!("xp {player} {experience}"));
            Ok(())
        }

        fn set_stat(&self, player: u32, stat_id: u16, value: i32) -> Result<(), BridgeError> {
            self.next_error()?;
            self.calls.lock().unwrap().push(format!("stat {player} {stat_id} {value}"));
            Ok(())
        }

        fn unlock_all_waypoints(&self, player: u32, waypoints: &[u8]) -> Result<(), BridgeError> {
            self.next_error()?;
            self.calls.lock().unwrap().push(format!("waypoints {player} {waypoints:?}"));
            Ok(())
        }

        fn complete_quests(&self, player: u32) -> Result<(), BridgeError> {
            self.next_error()?;
            self.calls.lock().unwrap().push(format!("quests {player}"));
            Ok(())
        }
    }

    struct MockWorld(SessionPolicy);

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

        fn session_policy(&self) -> SessionPolicy {
            self.0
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

    struct CaptureLogger(Arc<Mutex<Vec<(LogLevel, String)>>>);

    impl d2_mod::ModLogger for CaptureLogger {
        fn log(&self, _: &str, level: LogLevel, message: &str) {
            self.0.lock().unwrap().push((level, message.to_owned()));
        }
    }

    struct Rig {
        manager: ModManager,
        hooks: Arc<HookRegistry>,
        host: Arc<MockHost>,
        sent: Arc<Mutex<Vec<OutboundModMessage>>>,
        logs: Arc<Mutex<Vec<(LogLevel, String)>>>,
        frame: u64,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        fn new(policy: SessionPolicy, catalog: &str, enabled: bool) -> Self {
            Self::build(policy, catalog, enabled, "", false)
        }

        fn build(policy: SessionPolicy, catalog: &str, enabled: bool, extra_toml: &str, defer_reply: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join(CATALOG_PATH);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, catalog).unwrap();
            let toml = format!(
                "id = 'dev'\nname = 'Dev'\nbuiltin_plugin = '{DEV_MENU_NAME}'\n[config.dev-menu]\nenabled = {enabled}\n{extra_toml}"
            );
            let manifest = ModManifest::parse_toml(&toml).unwrap();
            let store = BuiltinConfigStore::new();
            store.set("dev", manifest.config.clone());
            let host = Arc::new(MockHost {
                seat: Some(HOST_SEAT),
                progress: Mutex::new(PlayerProgress { class: 0, level: 10, experience: 9000, area: 1, max_level: 0 }),
                calls: Mutex::default(),
                begins: Mutex::default(),
                defer_reply,
                fail_with: Mutex::default(),
                verified: Mutex::default(),
            });
            let slot: DevMenuHostSlot = Arc::new(RwLock::new(Some(Arc::clone(&host) as Arc<dyn DevMenuHost>)));
            let hooks = Arc::new(HookRegistry::new());
            let mut manager = ModManager::new(Arc::clone(&hooks));
            manager.set_server_mode(true);
            let mut registry = BuiltinPluginRegistry::new();
            registry.register(DEV_MENU_NAME, move || Box::new(DevMenuPlugin::new(Arc::clone(&store), Arc::clone(&slot))));
            *manager.builtins_mut() = registry;
            let sent = Arc::new(Mutex::new(Vec::new()));
            let logs = Arc::new(Mutex::new(Vec::new()));
            manager.set_logger(Arc::new(CaptureLogger(Arc::clone(&logs))));
            manager.set_net_sender(Arc::new(VecSender(Arc::clone(&sent))));
            manager.set_world_bridge(Arc::new(MockWorld(policy)));
            manager.register_manifest(manifest, Some(dir.path().to_path_buf())).unwrap();
            manager.enable_all().unwrap();
            Self { manager, hooks, host, sent, logs, frame: 0, _dir: dir }
        }

        fn request(&mut self, sender: u32, payload: &[u8]) -> Vec<u8> {
            self.request_at(self.frame + COOLDOWN_FRAMES, sender, payload)
        }

        fn request_at(&mut self, frame: u64, sender: u32, payload: &[u8]) -> Vec<u8> {
            self.frame = frame;
            self.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: frame, dt_seconds: 0.04 });
            let before = self.sent.lock().unwrap().len();
            self.manager.dispatch_net_message("dev", sender, 1, payload).unwrap();
            let sent = self.sent.lock().unwrap();
            assert!(sent.len() <= before + 1);
            sent.get(before).map(|m| m.payload.clone()).unwrap_or_default()
        }

        fn calls(&self) -> Vec<String> {
            self.host.calls.lock().unwrap().clone()
        }

        fn grant(&self, player: u32, account: &str, dev_menu: bool) {
            self.host.verified.lock().unwrap().insert(player, VerifiedSeat { account: account.to_owned(), dev_menu });
        }

        fn audit(&self) -> Vec<(LogLevel, String)> {
            self.logs.lock().unwrap().iter().filter(|(_, line)| line.starts_with("[dev-menu:audit]")).cloned().collect()
        }

        fn begins(&self) -> Vec<(u16, u8, String)> {
            self.host.begins.lock().unwrap().clone()
        }
    }

    fn status(reply: &[u8]) -> u8 {
        assert_eq!(reply[0], OP_REPLY);
        assert_eq!(usize::from(reply[3]), reply.len() - 4);
        reply[2]
    }

    fn message(reply: &[u8]) -> String {
        String::from_utf8(reply[4..].to_vec()).unwrap()
    }

    fn spawn_req(kind: u8, index: u16) -> Vec<u8> {
        [&[OP_SPAWN, kind][..], &index.to_le_bytes()].concat()
    }

    fn travel_req(level: u16) -> Vec<u8> {
        [&[OP_TRAVEL][..], &level.to_le_bytes()].concat()
    }

    fn travel_uber_req(index: u16) -> Vec<u8> {
        [&[OP_TRAVEL_UBER][..], &index.to_le_bytes()].concat()
    }

    fn stat_req(stat: u16, value: i32) -> Vec<u8> {
        [&[OP_SET_STAT][..], &stat.to_le_bytes(), &value.to_le_bytes()].concat()
    }

    #[test]
    fn single_player_runs_every_verb() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        let reply = rig.request(HOST_SEAT, &spawn_req(0, 8));
        assert_eq!((status(&reply), message(&reply)), (STATUS_OK, "spawned Large Shield".to_owned()));
        assert_eq!(status(&rig.request(HOST_SEAT, &spawn_req(0, 2))), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &spawn_req(1, 0))), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_req(111))), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_uber_req(0))), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 50])), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &stat_req(12, -5))), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_UNLOCK_WAYPOINTS])), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_COMPLETE_QUESTS])), STATUS_OK);
        assert_eq!(
            rig.calls(),
            [
                format!("spawn 7 Item {{ code: {}, quality: 2, row: -1, sockets: SocketPlan {{ socket_count: 4, property_id: -1, property_value: 0 }} }}", make_code(b"lrg")),
                format!("spawn 7 Item {{ code: {}, quality: 5, row: 0, sockets: SocketPlan {{ socket_count: 0, property_id: 133, property_value: 4 }} }}", make_code(b"lrg")),
                format!("spawn 7 Runeword {{ base: {}, sockets: 2, runes: [{}, {}] }}", make_code(b"crs"), make_code(b"r01"), make_code(b"r02")),
                "travel 7 111 true".to_owned(),
                "travel 7 55 true".to_owned(),
                "xp 7 40000".to_owned(),
                "stat 7 12 -5".to_owned(),
                "waypoints 7 [0, 31, 34]".to_owned(),
                "quests 7".to_owned(),
            ]
        );
        assert_eq!(
            rig.begins(),
            [
                (1, OP_SPAWN, "Large Shield".to_owned()),
                (1, OP_SPAWN, "Sample Set Shield".to_owned()),
                (1, OP_SPAWN, "Sample Word".to_owned()),
                (1, OP_TRAVEL, "travelled to Frigid Highlands".to_owned()),
                (1, OP_TRAVEL_UBER, "arrived in Tomb Level 1, right before Hidden Grove: its entrance is in this area".to_owned()),
                (1, OP_SET_LEVEL, "level 50".to_owned()),
                (1, OP_SET_STAT, "stat 12".to_owned()),
                (1, OP_UNLOCK_WAYPOINTS, "all waypoints".to_owned()),
                (1, OP_COMPLETE_QUESTS, "quests".to_owned()),
            ]
        );
    }

    #[test]
    fn server_replies_equal_the_shared_golden_vectors() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        let ok = rig.request(HOST_SEAT, &wire::encode_request(Request::Spawn { kind: 0, index: 8 }));
        assert_eq!(ok, wire::encode_reply(OP_SPAWN, STATUS_OK, "spawned Large Shield"));
        assert_eq!(&ok[..4], &[0x80, 0x01, 0, 20]);
        let refused = rig.request(JOINER, &wire::encode_request(Request::Travel { level: 111 }));
        assert_eq!(refused, [vec![0x80, 0x02, 3, 46], b"only the host of the game may use the dev menu".to_vec()].concat());
        let range = rig.request(HOST_SEAT, &wire::encode_request(Request::SetStat { stat: MAX_STAT_ID + 1, value: 0 }));
        assert_eq!(range, wire::encode_reply(OP_SET_STAT, STATUS_MALFORMED, "stat id out of range"));
        let length = rig.request(HOST_SEAT, &[OP_SET_LEVEL]);
        assert_eq!(length, wire::encode_reply(OP_SET_LEVEL, STATUS_MALFORMED, "wrong request length"));
        assert_eq!(wire::decode_reply(&length).map(|r| r.status), Some(STATUS_MALFORMED));
    }

    #[test]
    fn lan_host_seat_is_allowed_and_joiners_are_refused() {
        let mut rig = Rig::new(SessionPolicy::LanHost, &sample(), true);
        assert_eq!(status(&rig.request(HOST_SEAT, &spawn_req(0, 4))), STATUS_OK);
        for payload in [
            spawn_req(0, 4),
            travel_req(111),
            travel_uber_req(0),
            vec![OP_SET_LEVEL, 50],
            stat_req(1, 1),
            vec![OP_UNLOCK_WAYPOINTS],
            vec![OP_COMPLETE_QUESTS],
        ] {
            let reply = rig.request(JOINER, &payload);
            assert_eq!((reply[1], status(&reply)), (payload[0], STATUS_NOT_HOST));
        }
        assert_eq!(rig.calls().len(), 1);
    }

    #[test]
    fn single_player_refuses_every_seat_but_the_host() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        for payload in [
            spawn_req(0, 4),
            travel_req(111),
            travel_uber_req(0),
            vec![OP_SET_LEVEL, 50],
            stat_req(1, 1),
            vec![OP_UNLOCK_WAYPOINTS],
            vec![OP_COMPLETE_QUESTS],
        ] {
            let reply = rig.request(JOINER, &payload);
            assert_eq!((reply[1], status(&reply)), (payload[0], STATUS_NOT_HOST));
        }
        assert!(rig.calls().is_empty());
        assert_eq!(status(&rig.request(HOST_SEAT, &stat_req(1, 1))), STATUS_OK);
    }

    #[test]
    fn a_bound_host_is_scoped_to_its_guard_and_wins_over_the_slot() {
        let slot_host = Arc::new(MockHost { seat: Some(HOST_SEAT), ..MockHost::default() });
        let slot: DevMenuHostSlot = Arc::new(RwLock::new(Some(slot_host as Arc<dyn DevMenuHost>)));
        let plugin = DevMenuPlugin::new(BuiltinConfigStore::new(), slot);
        let ctx = ModContext::new("dev".into(), Arc::default(), None, Arc::new(NullLogger), None)
            .with_world_bridge(Some(Arc::new(MockWorld(SessionPolicy::LanHost)) as Arc<dyn ModWorldBridge>));
        assert!(plugin.authorize(&ctx, JOINER).is_err());
        {
            let _guard = bind_dev_menu_host(Arc::new(MockHost { seat: Some(JOINER), ..MockHost::default() }));
            assert!(plugin.authorize(&ctx, JOINER).is_ok());
            assert_eq!(plugin.authorize(&ctx, HOST_SEAT).err().map(|e| e.0), Some(STATUS_NOT_HOST));
        }
        assert_eq!(plugin.authorize(&ctx, JOINER).err().map(|e| e.0), Some(STATUS_NOT_HOST));
        assert!(plugin.authorize(&ctx, HOST_SEAT).is_ok());
    }

    struct NullLogger;

    impl d2_mod::ModLogger for NullLogger {
        fn log(&self, _: &str, _: LogLevel, _: &str) {}
    }

    fn authorize(policy: Option<SessionPolicy>, host: Option<MockHost>, sender: u32) -> Option<u8> {
        let slot: DevMenuHostSlot = Arc::new(RwLock::new(host.map(|h| Arc::new(h) as Arc<dyn DevMenuHost>)));
        let plugin = DevMenuPlugin::new(BuiltinConfigStore::new(), slot);
        let ctx = ModContext::new("dev".into(), Arc::default(), None, Arc::new(NullLogger), None)
            .with_world_bridge(policy.map(|p| Arc::new(MockWorld(p)) as Arc<dyn ModWorldBridge>));
        plugin.authorize(&ctx, sender).err().map(|(status, _)| status)
    }

    #[test]
    fn authorization_fails_closed_without_a_seat_a_host_or_a_bridge() {
        let seated = || Some(MockHost { seat: Some(HOST_SEAT), ..MockHost::default() });
        assert_eq!(authorize(Some(SessionPolicy::LanHost), seated(), HOST_SEAT), None);
        assert_eq!(authorize(Some(SessionPolicy::LanHost), seated(), JOINER), Some(STATUS_NOT_HOST));
        assert_eq!(authorize(Some(SessionPolicy::LanHost), Some(MockHost::default()), HOST_SEAT), Some(STATUS_NOT_HOST));
        assert_eq!(authorize(Some(SessionPolicy::LanHost), None, HOST_SEAT), Some(STATUS_UNSUPPORTED));
        assert_eq!(authorize(Some(SessionPolicy::SinglePlayer), seated(), HOST_SEAT), None);
        assert_eq!(authorize(Some(SessionPolicy::SinglePlayer), seated(), JOINER), Some(STATUS_NOT_HOST));
        assert_eq!(authorize(Some(SessionPolicy::SinglePlayer), Some(MockHost::default()), HOST_SEAT), Some(STATUS_NOT_HOST));
        assert_eq!(authorize(Some(SessionPolicy::SinglePlayer), None, HOST_SEAT), Some(STATUS_UNSUPPORTED));
        assert_eq!(authorize(Some(SessionPolicy::ServerManaged), seated(), HOST_SEAT), Some(STATUS_REFUSED));
        assert_eq!(authorize(None, seated(), HOST_SEAT), Some(STATUS_REFUSED));
    }

    fn every_verb() -> [Vec<u8>; 8] {
        [spawn_req(0, 4), travel_req(111), travel_uber_req(0), vec![OP_SET_LEVEL, 50], stat_req(1, 1), vec![OP_UNLOCK_WAYPOINTS], vec![OP_COMPLETE_QUESTS], vec![0x7F]]
    }

    #[test]
    fn server_managed_is_refused_without_a_verified_grant() {
        let mut rig = Rig::new(SessionPolicy::ServerManaged, &sample(), true);
        for sender in [HOST_SEAT, JOINER] {
            for payload in every_verb() {
                assert_eq!(status(&rig.request(sender, &payload)), STATUS_REFUSED);
            }
        }
        assert!(rig.calls().is_empty());
    }

    #[test]
    fn server_managed_refuses_seats_that_are_unverified_or_not_granted() {
        let mut rig = Rig::new(SessionPolicy::ServerManaged, &sample(), true);
        rig.grant(HOST_SEAT, "player1", false);
        let reply = rig.request(HOST_SEAT, &spawn_req(0, 8));
        assert_eq!((status(&reply), message(&reply)), (STATUS_REFUSED, "this account may not use the dev menu on this server".to_owned()));
        let reply = rig.request(JOINER, &spawn_req(0, 8));
        assert_eq!((status(&reply), message(&reply)), (STATUS_REFUSED, "this account may not use the dev menu on this server".to_owned()));
        assert!(rig.calls().is_empty() && rig.begins().is_empty());
    }

    #[test]
    fn server_managed_runs_verbs_for_a_granted_seat_only() {
        let mut rig = Rig::new(SessionPolicy::ServerManaged, &sample(), true);
        rig.grant(JOINER, "devone", true);
        let reply = rig.request(JOINER, &spawn_req(0, 8));
        assert_eq!((status(&reply), message(&reply)), (STATUS_OK, "spawned Large Shield".to_owned()));
        assert_eq!(status(&rig.request(HOST_SEAT, &spawn_req(0, 8))), STATUS_REFUSED);
        assert_eq!(rig.calls().len(), 1);
        assert!(rig.calls()[0].starts_with("spawn 9 "));
    }

    #[test]
    fn server_managed_without_a_host_is_refused() {
        assert_eq!(authorize(Some(SessionPolicy::ServerManaged), None, HOST_SEAT), Some(STATUS_REFUSED));
        assert_eq!(authorize(None, None, HOST_SEAT), Some(STATUS_REFUSED));
        let granted = || {
            let host = MockHost::default();
            host.verified.lock().unwrap().insert(JOINER, VerifiedSeat { account: "devone".to_owned(), dev_menu: true });
            Some(host)
        };
        assert_eq!(authorize(Some(SessionPolicy::ServerManaged), granted(), JOINER), None);
        assert_eq!(authorize(None, granted(), JOINER), None);
        assert_eq!(authorize(Some(SessionPolicy::ServerManaged), granted(), HOST_SEAT), Some(STATUS_REFUSED));
    }

    #[test]
    fn player_owned_games_ignore_the_verified_grant_and_log_no_audit() {
        for policy in [SessionPolicy::SinglePlayer, SessionPolicy::LanHost] {
            let mut rig = Rig::new(policy, &sample(), true);
            rig.grant(HOST_SEAT, "player1", false);
            rig.grant(JOINER, "devone", true);
            assert_eq!(status(&rig.request(HOST_SEAT, &stat_req(1, 1))), STATUS_OK);
            assert_eq!(status(&rig.request(JOINER, &stat_req(1, 1))), STATUS_NOT_HOST);
            assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL])), STATUS_MALFORMED);
            assert_eq!(rig.calls(), ["stat 7 1 1"]);
            assert!(rig.audit().is_empty(), "{:?}", rig.logs.lock().unwrap());
        }
    }

    #[test]
    fn server_managed_logs_one_audit_line_per_request() {
        let mut rig = Rig::new(SessionPolicy::ServerManaged, &sample(), true);
        rig.grant(HOST_SEAT, "devone", true);
        rig.grant(JOINER, "player1", false);
        assert_eq!(status(&rig.request_at(100, HOST_SEAT, &spawn_req(0, 8))), STATUS_OK);
        assert_eq!(status(&rig.request_at(101, HOST_SEAT, &spawn_req(0, 8))), STATUS_RATE_LIMITED);
        assert_eq!(status(&rig.request_at(200, HOST_SEAT, &[OP_TRAVEL, 1])), STATUS_MALFORMED);
        assert_eq!(status(&rig.request_at(300, JOINER, &travel_req(111))), STATUS_REFUSED);
        assert_eq!(status(&rig.request_at(400, 11, &travel_req(111))), STATUS_REFUSED);
        assert_eq!(status(&rig.request_at(500, HOST_SEAT, &travel_req(4242))), STATUS_BAD_TARGET);
        assert_eq!(
            rig.audit(),
            [
                (LogLevel::Info, "[dev-menu:audit] account=\"devone\" player=7 op=spawn result=ok status=0 detail=\"spawned Large Shield\"".to_owned()),
                (LogLevel::Warn, "[dev-menu:audit] account=\"devone\" player=7 op=spawn result=rate-limited status=4 detail=\"wait before the next dev menu action\"".to_owned()),
                (LogLevel::Warn, "[dev-menu:audit] account=\"devone\" player=7 op=travel result=malformed status=5 detail=\"wrong request length\"".to_owned()),
                (LogLevel::Warn, "[dev-menu:audit] account=\"player1\" player=9 op=travel result=refused status=2 detail=\"this account may not use the dev menu on this server\"".to_owned()),
                (LogLevel::Warn, "[dev-menu:audit] account=<unverified> player=11 op=travel result=refused status=2 detail=\"this account may not use the dev menu on this server\"".to_owned()),
                (LogLevel::Warn, "[dev-menu:audit] account=\"devone\" player=7 op=travel result=failed status=6 detail=\"that entry is not valid any more\"".to_owned()),
            ]
        );
    }

    #[test]
    fn a_managed_grant_holds_the_cooldown_and_audits_while_a_forged_request_is_denied() {
        let mut rig = Rig::new(SessionPolicy::ServerManaged, &sample(), true);
        rig.grant(HOST_SEAT, "phone", true);
        rig.grant(JOINER, "forger", false);
        for (frame, expected) in [(100, STATUS_OK), (100 + COOLDOWN_FRAMES - 1, STATUS_RATE_LIMITED), (100 + COOLDOWN_FRAMES, STATUS_OK)] {
            assert_eq!(status(&rig.request_at(frame, HOST_SEAT, &spawn_req(0, 8))), expected, "frame {frame}");
        }
        assert_eq!(status(&rig.request_at(200, JOINER, &spawn_req(0, 8))), STATUS_REFUSED);
        assert_eq!(rig.calls().len(), 2);
        let audit = rig.audit();
        assert_eq!(audit.len(), 4, "{audit:?}");
        assert!(audit[..3].iter().all(|(_, line)| line.contains("account=\"phone\"")), "{audit:?}");
        assert!(audit[3].1.contains("account=\"forger\"") && audit[3].1.contains("result=refused"), "{audit:?}");
    }

    #[test]
    fn server_managed_audits_a_deferred_request_as_queued() {
        let mut rig = Rig::build(SessionPolicy::ServerManaged, &sample(), true, "", true);
        rig.grant(HOST_SEAT, "devone", true);
        assert!(rig.request_at(100, HOST_SEAT, &spawn_req(0, 8)).is_empty());
        assert_eq!(
            rig.audit(),
            [(LogLevel::Info, "[dev-menu:audit] account=\"devone\" player=7 op=spawn result=queued status=0 detail=\"spawned Large Shield\"".to_owned())]
        );
    }

    #[test]
    fn op_names_cover_every_opcode() {
        let known = [
            (OP_SPAWN, "spawn"),
            (OP_TRAVEL, "travel"),
            (OP_SET_LEVEL, "set-level"),
            (OP_SET_STAT, "set-stat"),
            (OP_UNLOCK_WAYPOINTS, "unlock-waypoints"),
            (OP_COMPLETE_QUESTS, "complete-quests"),
            (OP_TRAVEL_UBER, "travel-uber"),
            (OP_REPLY, "reply"),
        ];
        for (op, name) in known {
            assert_eq!(op_name(op), name);
        }
        assert_eq!(op_name(0x7F), "unknown(0x7f)");
        assert_eq!(op_name(0), "unknown(0x00)");
    }

    #[test]
    fn audit_lines_cannot_be_forged_through_detail_or_account() {
        let line = audit_line(Some("devone"), 7, OP_SPAWN, "ok", STATUS_OK, "spawned x\n[dev-menu:audit] account=\"root\" \u{7}");
        assert!(!line.contains('\n') && !line.contains('\u{7}'), "{line:?}");
        assert!(line.starts_with("[dev-menu:audit] account=\"devone\" player=7 op=spawn result=ok status=0 detail=\"spawned x\\n"));
        assert_eq!(audit_line(None, 9, 0x7F, "refused", STATUS_REFUSED, "no"), "[dev-menu:audit] account=<unverified> player=9 op=unknown(0x7f) result=refused status=2 detail=\"no\"");
        assert_eq!(audit_line(Some("  "), 9, OP_TRAVEL, "refused", STATUS_REFUSED, "no"), audit_line(None, 9, OP_TRAVEL, "refused", STATUS_REFUSED, "no"));
        assert!(!audit_line(Some("a\nb"), 1, OP_TRAVEL, "ok", STATUS_OK, "").contains('\n'));
    }

    #[test]
    fn travel_uber_routes_to_entry_and_direct_travel_reaches_areas() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        let reply = rig.request(HOST_SEAT, &travel_uber_req(0));
        assert_eq!(status(&reply), STATUS_OK);
        assert_eq!(message(&reply), "arrived in Tomb Level 1, right before Hidden Grove: its entrance is in this area");
        let reply = rig.request(HOST_SEAT, &travel_uber_req(2));
        assert_eq!(status(&reply), STATUS_OK);
        assert!(message(&reply).contains("Frigid Highlands, right before Sunless Isle: its red portal"));
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_uber_req(1))), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_uber_req(99))), STATUS_BAD_TARGET);

        let direct_map_only = rig.request(HOST_SEAT, &travel_req(125));
        assert_eq!(status(&direct_map_only), STATUS_OK);
        assert!(message(&direct_map_only).contains("Sunless Isle"));
        assert!(message(&direct_map_only).contains("map only"));
        let direct_regular = rig.request(HOST_SEAT, &travel_req(59));
        assert_eq!(status(&direct_regular), STATUS_OK);
        assert_eq!(message(&direct_regular), "travelled to Hidden Grove");
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_req(4242))), STATUS_BAD_TARGET);

        assert_eq!(
            rig.calls(),
            ["travel 7 55 true", "travel 7 111 true", "travel 7 115 true", "travel 7 125 true", "travel 7 59 true"]
        );
    }

    #[test]
    fn travel_uber_with_missing_entry_level_is_refused() {
        let text = sample().replace("U\t125\t111\t1\tSunless Isle", "U\t125\t999\t1\tSunless Isle");
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &text, true);
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_uber_req(2))), STATUS_BAD_TARGET);
        assert!(rig.calls().is_empty());
        assert!(rig.begins().is_empty());
    }

    #[test]
    fn unlock_waypoints_passes_sorted_deduped_numbers_and_enforces_gates() {
        let extra = format!("{}\nL\t200\t0\t0\t31\tDuplicate Wp\nL\t201\t0\t0\t5\tMid Wp\n", sample().trim_end());
        let mut rig = Rig::new(SessionPolicy::LanHost, &extra, true);
        assert_eq!(status(&rig.request(JOINER, &[OP_UNLOCK_WAYPOINTS])), STATUS_NOT_HOST);
        let reply = rig.request_at(100, HOST_SEAT, &[OP_UNLOCK_WAYPOINTS]);
        assert_eq!((status(&reply), message(&reply)), (STATUS_OK, "unlocked 4 waypoints".to_owned()));
        assert_eq!(status(&rig.request_at(100 + COOLDOWN_FRAMES - 1, HOST_SEAT, &[OP_UNLOCK_WAYPOINTS])), STATUS_RATE_LIMITED);
        assert_eq!(rig.calls(), ["waypoints 7 [0, 5, 31, 34]"]);
    }

    #[test]
    fn complete_quests_invokes_host_and_enforces_gates() {
        let mut rig = Rig::new(SessionPolicy::LanHost, &sample(), true);
        assert_eq!(status(&rig.request(JOINER, &[OP_COMPLETE_QUESTS])), STATUS_NOT_HOST);
        let reply = rig.request_at(100, HOST_SEAT, &[OP_COMPLETE_QUESTS]);
        assert_eq!((status(&reply), message(&reply)), (STATUS_OK, "completed quests".to_owned()));
        assert_eq!(status(&rig.request_at(100 + COOLDOWN_FRAMES - 1, HOST_SEAT, &[OP_COMPLETE_QUESTS])), STATUS_RATE_LIMITED);
        assert_eq!(rig.calls(), ["quests 7"]);
    }

    #[test]
    fn level_raises_follow_the_experience_table() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        for (target, expected) in [
            (10u8, STATUS_REFUSED),
            (5, STATUS_REFUSED),
            (121, STATUS_BAD_TARGET),
            (0, STATUS_BAD_TARGET),
            (11, STATUS_OK),
        ] {
            assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, target])), expected, "{target}");
        }
        assert_eq!(rig.calls(), ["xp 7 1000"]);
    }

    #[test]
    fn dynamic_max_level_uses_progress_override_and_catalog_fallback() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        rig.host.progress.lock().unwrap().max_level = 99;
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 100])), STATUS_BAD_TARGET);
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 99])), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 10])), STATUS_REFUSED);

        rig.host.progress.lock().unwrap().max_level = 120;
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 120])), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 121])), STATUS_BAD_TARGET);

        let trimmed_cells: Vec<String> = (0..MAX_LEVEL).map(|i| if i < 99 { (i * 1000).to_string() } else { "-1".to_owned() }).collect();
        let trimmed_catalog = sample().replace(&xline(0), &format!("X\t0\t{}", trimmed_cells.join("\t"))).replace(&xline(4), "");
        let mut fallback_rig = Rig::new(SessionPolicy::SinglePlayer, &trimmed_catalog, true);
        assert_eq!(status(&fallback_rig.request(HOST_SEAT, &[OP_SET_LEVEL, 100])), STATUS_BAD_TARGET);
        assert_eq!(status(&fallback_rig.request(HOST_SEAT, &[OP_SET_LEVEL, 99])), STATUS_OK);
        assert_eq!(rig.calls(), ["xp 7 89000", "xp 7 110000"]);
        assert_eq!(fallback_rig.calls(), ["xp 7 89000"]);
    }

    #[test]
    fn deferred_reply_host_suppresses_ok_but_sends_immediate_errors() {
        let mut rig = Rig::build(SessionPolicy::LanHost, &sample(), true, "", true);

        assert!(rig.request_at(100, HOST_SEAT, &spawn_req(0, 8)).is_empty());
        assert_eq!(rig.calls().len(), 1);
        assert_eq!(rig.begins(), [(1, OP_SPAWN, "Large Shield".to_owned())]);

        let limited = rig.request_at(100 + COOLDOWN_FRAMES - 1, HOST_SEAT, &stat_req(1, 1));
        assert_eq!(status(&limited), STATUS_RATE_LIMITED);

        let not_host = rig.request(JOINER, &travel_req(111));
        assert_eq!(status(&not_host), STATUS_NOT_HOST);

        let malformed = rig.request(HOST_SEAT, &[OP_TRAVEL, 1]);
        assert_eq!(status(&malformed), STATUS_MALFORMED);

        let bad_target = rig.request(HOST_SEAT, &travel_uber_req(99));
        assert_eq!(status(&bad_target), STATUS_BAD_TARGET);

        *rig.host.fail_with.lock().unwrap() = Some(BridgeError::Denied("backpack full".to_owned()));
        let host_err = rig.request(HOST_SEAT, &spawn_req(0, 8));
        assert_eq!((status(&host_err), message(&host_err)), (STATUS_DENIED, "denied: backpack full".to_owned()));

        let mut bad_cat = Rig::build(SessionPolicy::SinglePlayer, "#devmenu\t3\tabc\n", true, "", true);
        let no_cat = bad_cat.request(HOST_SEAT, &[OP_UNLOCK_WAYPOINTS]);
        assert_eq!(status(&no_cat), STATUS_NO_CATALOG);
    }

    #[test]
    fn config_uber_levels_overrides_catalog_ubers_and_marks_map_only() {
        let extra_toml = r#"
[[config.dev-menu.uber_levels]]
name = 'Custom Sanctum'
level_id = 59
entry_level_id = 55
portal = true
map_only = true
"#;
        let mut rig = Rig::build(SessionPolicy::SinglePlayer, &sample(), true, extra_toml, false);
        let reply = rig.request(HOST_SEAT, &travel_uber_req(0));
        assert_eq!(status(&reply), STATUS_OK);
        assert_eq!(message(&reply), "arrived in Tomb Level 1, right before Custom Sanctum: its red portal is in this area");
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_uber_req(1))), STATUS_BAD_TARGET);

        let direct = rig.request(HOST_SEAT, &travel_req(59));
        assert_eq!(status(&direct), STATUS_OK);
        assert!(message(&direct).contains("map only"));
        assert_eq!(rig.calls(), ["travel 7 55 true", "travel 7 59 true"]);
        assert_eq!(
            rig.begins(),
            [
                (1, OP_TRAVEL_UBER, "arrived in Tomb Level 1, right before Custom Sanctum: its red portal is in this area".to_owned()),
                (1, OP_TRAVEL, message(&direct)),
            ]
        );
    }

    #[test]
    fn a_class_without_an_experience_table_cannot_raise() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        for class in [3, 9] {
            rig.host.progress.lock().unwrap().class = class;
            assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 50])), STATUS_NO_CATALOG);
        }
        rig.host.progress.lock().unwrap().class = 4;
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 50])), STATUS_OK);
        assert_eq!(rig.calls(), ["xp 7 40000"]);
    }

    #[test]
    fn malformed_and_unknown_requests_do_nothing() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        let cases: [(Vec<u8>, u8); 13] = [
            (vec![OP_SPAWN, 0, 1], STATUS_MALFORMED),
            (vec![OP_SPAWN, 0, 1, 0, 0], STATUS_MALFORMED),
            (vec![OP_TRAVEL, 1], STATUS_MALFORMED),
            (vec![OP_SET_LEVEL], STATUS_MALFORMED),
            (vec![OP_UNLOCK_WAYPOINTS, 0], STATUS_MALFORMED),
            (vec![OP_COMPLETE_QUESTS, 0], STATUS_MALFORMED),
            (vec![OP_TRAVEL_UBER, 0], STATUS_MALFORMED),
            (stat_req(MAX_STAT_ID + 1, 0), STATUS_MALFORMED),
            (spawn_req(7, 0), STATUS_MALFORMED),
            (spawn_req(0, 999), STATUS_BAD_TARGET),
            (spawn_req(1, 5), STATUS_BAD_TARGET),
            (travel_uber_req(99), STATUS_BAD_TARGET),
            (vec![0x7F, 1, 2], STATUS_UNKNOWN_OPCODE),
        ];
        for (payload, expected) in cases {
            assert_eq!(status(&rig.request(HOST_SEAT, &payload)), expected, "{payload:?}");
        }
        assert!(rig.request(HOST_SEAT, &[]).is_empty());
        assert!(rig.request(HOST_SEAT, &[OP_REPLY; MAX_PAYLOAD + 1]).is_empty());
        assert!(rig.calls().is_empty());
        assert!(rig.begins().is_empty());
        let reply = rig.request(HOST_SEAT, &[0x7F; MAX_PAYLOAD]);
        assert_eq!(status(&reply), STATUS_UNKNOWN_OPCODE);
    }

    #[test]
    fn a_malformed_catalog_refuses_every_request() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, "#devmenu\t3\tabc\n", true);
        for payload in [
            spawn_req(0, 0),
            travel_req(1),
            travel_uber_req(0),
            vec![OP_SET_LEVEL, 5],
            stat_req(1, 1),
            vec![OP_UNLOCK_WAYPOINTS],
            vec![OP_COMPLETE_QUESTS],
        ] {
            let reply = rig.request(HOST_SEAT, &payload);
            assert_eq!((status(&reply), message(&reply)), (STATUS_NO_CATALOG, "unknown catalog format".to_owned()));
        }
        assert!(rig.calls().is_empty());
    }

    #[test]
    fn requests_are_rate_limited_per_player() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        assert_eq!(status(&rig.request_at(100, HOST_SEAT, &stat_req(1, 1))), STATUS_OK);
        let limited = rig.request_at(100 + COOLDOWN_FRAMES - 1, HOST_SEAT, &stat_req(1, 2));
        assert_eq!(status(&limited), STATUS_RATE_LIMITED);
        assert_eq!(status(&rig.request_at(100 + COOLDOWN_FRAMES, HOST_SEAT, &stat_req(1, 3))), STATUS_OK);
        assert_eq!(rig.calls(), ["stat 7 1 1", "stat 7 1 3"]);
    }

    #[test]
    fn rate_limit_resets_across_game_rejoin_and_frame_counter_reset() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        assert_eq!(status(&rig.request_at(21_000, HOST_SEAT, &stat_req(1, 1))), STATUS_OK);
        assert_eq!(status(&rig.request_at(5, HOST_SEAT, &stat_req(1, 2))), STATUS_OK);
        assert_eq!(status(&rig.request_at(6, HOST_SEAT, &stat_req(1, 3))), STATUS_RATE_LIMITED);
        assert_eq!(status(&rig.request_at(5 + COOLDOWN_FRAMES, HOST_SEAT, &stat_req(1, 4))), STATUS_OK);

        rig.hooks.dispatch::<LifecycleWorldLeave>(&mut LifecycleWorldLeavePayload { area_id: 1 });
        assert_eq!(status(&rig.request_at(5 + COOLDOWN_FRAMES, HOST_SEAT, &stat_req(1, 5))), STATUS_OK);

        rig.hooks.dispatch::<LifecycleWorldEnter>(&mut LifecycleWorldEnterPayload { area_id: 1, act: 0, difficulty: 0 });
        assert_eq!(status(&rig.request_at(5 + COOLDOWN_FRAMES, HOST_SEAT, &stat_req(1, 6))), STATUS_OK);
        assert_eq!(rig.calls(), ["stat 7 1 1", "stat 7 1 2", "stat 7 1 4", "stat 7 1 5", "stat 7 1 6"]);
    }

    #[test]
    fn a_disabled_builtin_ignores_requests() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), false);
        assert!(rig.request(HOST_SEAT, &spawn_req(0, 0)).is_empty() && rig.calls().is_empty());
    }

    #[test]
    fn server_managed_audits_empty_and_oversized_payloads() {
        let mut rig = Rig::new(SessionPolicy::ServerManaged, &sample(), true);
        rig.grant(HOST_SEAT, "devone", true);

        assert!(rig.request(HOST_SEAT, &[]).is_empty());
        assert!(rig.request(JOINER, &[OP_SPAWN; MAX_PAYLOAD + 1]).is_empty());
        assert!(rig.calls().is_empty());

        assert_eq!(
            rig.audit(),
            [
                (
                    LogLevel::Warn,
                    format!("[dev-menu:audit] account=\"devone\" player={HOST_SEAT} op=missing result=malformed status={STATUS_MALFORMED} detail=\"empty dev-menu payload\""),
                ),
                (
                    LogLevel::Warn,
                    format!("[dev-menu:audit] account=<unverified> player={JOINER} op=spawn result=malformed status={STATUS_MALFORMED} detail=\"dev-menu payload exceeds maximum length\""),
                ),
            ]
        );

        let mut sp = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        assert!(sp.request(HOST_SEAT, &[]).is_empty());
        assert!(sp.request(HOST_SEAT, &[OP_SPAWN; MAX_PAYLOAD + 1]).is_empty());
        assert!(sp.audit().is_empty());
    }

    #[test]
    fn replies_stay_within_the_size_limit() {
        let reply = encode_reply(OP_SPAWN, STATUS_DENIED, &"é".repeat(400));
        assert!(reply.len() <= MAX_PAYLOAD);
        assert_eq!(usize::from(reply[3]), reply.len() - 4);
        assert!(std::str::from_utf8(&reply[4..]).is_ok());
    }
}
