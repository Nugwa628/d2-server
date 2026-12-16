//! Off-by-default `dev-menu` builtin: player-owned session developer tools, authorised on the server for every request.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use d2_mod::{
    BridgeError, HookFlow, LifecycleFrameTick, LogLevel, ModContext, ModNetTarget, ModPlugin, ModResult, Phase,
    PluginMetadata, SessionPolicy,
};

use super::BuiltinConfigStore;

pub const DEV_MENU_NAME: &str = "dev-menu";
/// Catalog file, relative to the mod package directory.
pub const CATALOG_PATH: &str = "data/devmenu/catalog.tsv";
/// C2S `[0x01][kind: u8 (0 item, 1 runeword kit)][index: u16 LE]`.
pub const OP_SPAWN: u8 = 0x01;
/// C2S `[0x02][level_id: u16 LE]`.
pub const OP_TRAVEL: u8 = 0x02;
/// C2S `[0x03][target_level: u8]`.
pub const OP_SET_LEVEL: u8 = 0x03;
/// C2S `[0x04][stat_id: u16 LE][value: i32 LE]`.
pub const OP_SET_STAT: u8 = 0x04;
/// S2C `[0x80][request_op][status][msg_len: u8][msg]`.
pub const OP_REPLY: u8 = 0x80;

pub const STATUS_OK: u8 = 0;
pub const STATUS_UNSUPPORTED: u8 = 1;
pub const STATUS_REFUSED: u8 = 2;
pub const STATUS_NOT_HOST: u8 = 3;
pub const STATUS_RATE_LIMITED: u8 = 4;
pub const STATUS_MALFORMED: u8 = 5;
pub const STATUS_BAD_TARGET: u8 = 6;
pub const STATUS_NO_CATALOG: u8 = 7;
pub const STATUS_DENIED: u8 = 8;
pub const STATUS_UNKNOWN_OPCODE: u8 = 9;

/// Request payloads and replies stay within this many bytes.
pub const MAX_PAYLOAD: usize = 224;
const MAX_MESSAGE_BYTES: usize = 200;
const COOLDOWN_FRAMES: u64 = 10;
const PRUNE_ABOVE: usize = 64;
const MAX_CATALOG_BYTES: u64 = 8 << 20;
const MAX_STAT_ID: u16 = 1023;

pub const CATALOG_FORMAT: i32 = 4;
pub const MAX_LEVEL: usize = 120;
pub const CLASS_COUNT: usize = 8;
pub const MAX_RUNES: usize = 6;
pub const QUALITY_NORMAL: u32 = 2;
pub const QUALITY_SET: u32 = 5;
pub const QUALITY_UNIQUE: u32 = 7;

/// Port of `MakeCode` in `devmenu_logic.h`: up to four bytes, space padded, little endian.
pub fn make_code(s: &[u8]) -> u32 {
    (0..4).fold(0, |v, i| v | u32::from(s.get(i).copied().unwrap_or(b' ')) << (8 * i))
}

/// The padded code as text, without its trailing spaces.
pub fn code_string(code: u32) -> String {
    String::from_utf8_lossy(&code.to_le_bytes()).trim_end().to_owned()
}

/// Port of `panel_logic::ToInt` (`strtol` over the whole field, `fallback` otherwise).
fn to_int(s: &str, fallback: i32) -> i32 {
    if s.is_empty() || s.len() > 11 {
        return fallback;
    }
    s.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']).parse::<i64>().map_or(fallback, |v| v as i32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Unique,
    Set,
    Charm,
    Quest,
    Base,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub cat: Category,
    pub code: u32,
    pub quality: u32,
    pub row: i32,
    pub sockets: i32,
    pub name: String,
    pub tag: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kit {
    pub base: u32,
    pub sockets: i32,
    pub runes: Vec<u32>,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Level {
    pub id: i32,
    pub act: i32,
    pub note: i32,
    pub waypoint: i32,
    pub name: String,
}

/// An uber level: travel goes to `entry`, the area before it, never into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uber {
    pub id: i32,
    pub entry: i32,
    pub how: i32,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    pub ok: bool,
    pub hash: String,
    pub sock_property: i32,
    pub items: Vec<Item>,
    pub kits: Vec<Kit>,
    pub levels: Vec<Level>,
    pub ubers: Vec<Uber>,
    pub thresholds: [[i32; MAX_LEVEL]; CLASS_COUNT],
    pub error: String,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            ok: false,
            hash: String::new(),
            sock_property: -1,
            items: Vec::new(),
            kits: Vec::new(),
            levels: Vec::new(),
            ubers: Vec::new(),
            thresholds: [[-1; MAX_LEVEL]; CLASS_COUNT],
            error: "no catalog loaded".to_owned(),
        }
    }
}

impl Catalog {
    fn failed(error: &str) -> Self {
        Self { error: error.to_owned(), ..Self::default() }
    }

    pub fn find_level(&self, id: i32) -> Option<&Level> {
        self.levels.iter().find(|l| l.id == id)
    }
}

/// Port of `ParseCatalog` in `devmenu_logic.h`: a malformed file yields `ok == false` and `error` names the problem.
pub fn parse_catalog(text: &str) -> Catalog {
    const CATS: [(&str, Category); 5] = [
        ("U", Category::Unique),
        ("S", Category::Set),
        ("C", Category::Charm),
        ("Q", Category::Quest),
        ("B", Category::Base),
    ];
    let mut c = Catalog { error: String::new(), ..Catalog::default() };
    let mut header = false;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        match f[0] {
            "#devmenu" => {
                if f.len() < 3 || to_int(f[1], -1) != CATALOG_FORMAT {
                    return Catalog::failed("unknown catalog format");
                }
                c.hash = f[2].to_owned();
                c.sock_property = f.get(3).map_or(-1, |s| to_int(s, -1));
                header = true;
            }
            "I" if f.len() >= 7 && f[2].len() <= 4 => {
                let Some(&(_, cat)) = CATS.iter().find(|(letter, _)| *letter == f[1]) else { continue };
                c.items.push(Item {
                    cat,
                    code: make_code(f[2].as_bytes()),
                    quality: match to_int(f[3], 0) {
                        5 => QUALITY_SET,
                        7 => QUALITY_UNIQUE,
                        _ => QUALITY_NORMAL,
                    },
                    row: to_int(f[4], -1),
                    sockets: to_int(f[5], 0),
                    name: f[6].to_owned(),
                    tag: f.get(7).map_or_else(String::new, |t| (*t).to_owned()),
                });
            }
            "K" if f.len() >= 5 && f[1].len() <= 4 => {
                let mut runes = Vec::new();
                let mut rest = f[3].as_bytes();
                while !rest.is_empty() {
                    let comma = rest.iter().position(|&b| b == b',').unwrap_or(rest.len());
                    runes.push(make_code(&rest[..comma]));
                    rest = &rest[(comma + 1).min(rest.len())..];
                }
                if runes.is_empty() || runes.len() > MAX_RUNES {
                    return Catalog::failed("bad runeword line");
                }
                c.kits.push(Kit { base: make_code(f[1].as_bytes()), sockets: to_int(f[2], 0), runes, name: f[4].to_owned() });
            }
            "L" if f.len() >= 6 => {
                let id = to_int(f[1], -1);
                if id > 0 {
                    c.levels.push(Level {
                        id,
                        act: to_int(f[2], 0),
                        note: to_int(f[3], 0),
                        waypoint: to_int(f[4], 255),
                        name: f[5].to_owned(),
                    });
                }
            }
            "U" if f.len() >= 5 => {
                let (id, entry) = (to_int(f[1], -1), to_int(f[2], -1));
                if id > 0 && entry > 0 {
                    c.ubers.push(Uber { id, entry, how: to_int(f[3], 0), name: f[4].to_owned() });
                }
            }
            "X" if f.len() == MAX_LEVEL + 2 => {
                let cls = to_int(f[1], -1);
                if (0..CLASS_COUNT as i32).contains(&cls) {
                    for (i, cell) in c.thresholds[cls as usize].iter_mut().enumerate() {
                        *cell = to_int(f[i + 2], -1);
                    }
                }
            }
            _ => {}
        }
    }
    if !header {
        return Catalog::failed("no catalog header");
    }
    if c.items.is_empty() || c.levels.is_empty() {
        return Catalog::failed("empty catalog");
    }
    c.ok = true;
    c
}

/// How a spawn asks for sockets: a normal item by count, a set or unique one by the `sock` property (`PlanSockets`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SocketPlan {
    pub socket_count: u32,
    pub property_id: i32,
    pub property_value: i32,
}

pub fn plan_sockets(quality: u32, sockets: u32, sock_property: i32) -> SocketPlan {
    let mut plan = SocketPlan { socket_count: 0, property_id: -1, property_value: 0 };
    if sockets == 0 {
        return plan;
    }
    if quality != QUALITY_NORMAL && sock_property >= 0 {
        plan.property_id = sock_property;
        plan.property_value = sockets as i32;
    } else {
        plan.socket_count = sockets;
    }
    plan
}

/// `SpawnSockets`: the catalog's count, zero for a negative one.
pub fn spawn_sockets(item: &Item) -> u32 {
    u32::try_from(item.sockets).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Raise {
    Ok,
    NotHigher,
    TooHigh,
    NoTable,
}

pub fn check_raise(current: i32, target: i32, max_level: i32, table_ok: bool) -> Raise {
    if !table_ok {
        Raise::NoTable
    } else if target > max_level {
        Raise::TooHigh
    } else if target <= current {
        Raise::NotHigher
    } else {
        Raise::Ok
    }
}

/// `XpToReach`: experience still to award for `target` from `current`, zero when reached or the table has no value.
pub fn xp_to_reach(thresholds: &[i32; MAX_LEVEL], target: i32, current: i64) -> i64 {
    let Some(&at) = usize::try_from(target - 1).ok().and_then(|i| thresholds.get(i)) else { return 0 };
    if at < 0 {
        return 0;
    }
    (i64::from(at) - current).max(0)
}

pub fn class_ok(class: i32) -> bool {
    (0..CLASS_COUNT as i32).contains(&class)
}

/// A level in another act is reached by NPC travel; inside one act by the waypoint move.
pub fn use_npc_travel(act_from: i32, act_to: i32) -> bool {
    act_from != act_to
}

/// A validated spawn the host creates identified, for the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnSpec {
    Item { code: u32, quality: u32, row: i32, sockets: SocketPlan },
    Runeword { base: u32, sockets: u32, runes: Vec<u32> },
}

/// The caller's standing, read from the live game by the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerProgress {
    pub class: u8,
    pub level: u8,
    pub experience: u64,
    pub area: i32,
}

/// What the server game offers the builtin; every call defaults to refusing, and no host means no host seat.
pub trait DevMenuHost: Send + Sync {
    /// Unit id of the seat that hosts the game; LAN joiners are never this seat.
    fn host_seat(&self) -> Option<u32> {
        None
    }

    fn progress(&self, player: u32) -> Result<PlayerProgress, BridgeError> {
        Err(BridgeError::UnknownUnit(player))
    }

    fn spawn_item(&self, player: u32, spec: &SpawnSpec) -> Result<(), BridgeError> {
        let _ = (player, spec);
        Err(BridgeError::Unsupported)
    }

    /// `area` is already routed to an entry area; `npc_route` picks NPC travel over the waypoint move.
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

/// Encode an `OP_REPLY`, cutting the message at a character boundary within the limit.
pub fn encode_reply(op: u8, status: u8, message: &str) -> Vec<u8> {
    let mut end = message.len().min(MAX_MESSAGE_BYTES);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = vec![OP_REPLY, op, status, end as u8];
    out.extend_from_slice(&message.as_bytes()[..end]);
    out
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
    last_request: Mutex<BTreeMap<u32, u64>>,
    catalog: Catalog,
}

impl DevMenuPlugin {
    fn new(store: Arc<BuiltinConfigStore>, host: DevMenuHostSlot) -> Self {
        Self { store, host, frame: Arc::default(), last_request: Mutex::default(), catalog: Catalog::default() }
    }

    fn rate_limited(&self, player: u32) -> bool {
        let now = self.frame.load(Ordering::Relaxed);
        let mut last = self.last_request.lock().unwrap_or_else(|e| e.into_inner());
        if last.get(&player).is_some_and(|&at| now.saturating_sub(at) < COOLDOWN_FRAMES) {
            return true;
        }
        if last.len() >= PRUNE_ABOVE {
            last.retain(|_, &mut at| now.saturating_sub(at) < COOLDOWN_FRAMES);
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

    /// The server's own check: only the seat that hosts a single-player or LAN game; everything else fails closed.
    fn authorize(&self, ctx: &ModContext, sender: u32) -> Result<Arc<dyn DevMenuHost>, (u8, String)> {
        let policy = ctx.world_bridge().map_or(SessionPolicy::ServerManaged, |bridge| bridge.session_policy());
        if !policy.is_player_owned() {
            return Err((STATUS_REFUSED, "the dev menu is off in server-managed games".to_owned()));
        }
        let host = scoped_host().or_else(|| self.host.read().unwrap_or_else(|e| e.into_inner()).clone());
        let Some(host) = host else {
            return Err((STATUS_UNSUPPORTED, "no game host is bound".to_owned()));
        };
        if host.host_seat() == Some(sender) {
            Ok(host)
        } else {
            Err((STATUS_NOT_HOST, "only the host of the game may use the dev menu".to_owned()))
        }
    }

    fn handle(&self, host: &dyn DevMenuHost, sender: u32, payload: &[u8]) -> Outcome {
        if !self.catalog.ok {
            return refuse(STATUS_NO_CATALOG, &self.catalog.error);
        }
        match *payload {
            [OP_SPAWN, kind, a, b] => self.spawn(host, sender, kind, usize::from(u16::from_le_bytes([a, b]))),
            [OP_TRAVEL, a, b] => self.travel(host, sender, i32::from(u16::from_le_bytes([a, b]))),
            [OP_SET_LEVEL, target] => self.set_level(host, sender, i32::from(target)),
            [OP_SET_STAT, a, b, c, d, e, f] => {
                let stat = u16::from_le_bytes([a, b]);
                if stat > MAX_STAT_ID {
                    return refuse(STATUS_MALFORMED, "stat id out of range");
                }
                host.set_stat(sender, stat, i32::from_le_bytes([c, d, e, f])).map_err(bridge_refusal)?;
                Ok("stat set".to_owned())
            }
            [OP_SPAWN | OP_TRAVEL | OP_SET_LEVEL | OP_SET_STAT, ..] => refuse(STATUS_MALFORMED, "wrong request length"),
            _ => refuse(STATUS_UNKNOWN_OPCODE, "unknown request"),
        }
    }

    fn spawn(&self, host: &dyn DevMenuHost, sender: u32, kind: u8, index: usize) -> Outcome {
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
        host.spawn_item(sender, &spec).map_err(bridge_refusal)?;
        Ok(format!("spawned {name}"))
    }

    fn travel(&self, host: &dyn DevMenuHost, sender: u32, id: i32) -> Outcome {
        let c = &self.catalog;
        let gated = |level: i32| c.ubers.iter().any(|u| u.id == level) || c.find_level(level).is_some_and(|l| l.note == 1);
        let (target, message) = match c.ubers.iter().find(|u| u.id == id) {
            Some(uber) => {
                let Some(entry) = c.find_level(uber.entry).filter(|l| !gated(l.id)) else {
                    return refuse(STATUS_BAD_TARGET, "that entry is not valid any more");
                };
                let door = if uber.how == 1 { "red portal" } else { "entrance" };
                (entry, format!("arrived in {}, right before {}: its {door} is in this area", entry.name, uber.name))
            }
            None => match c.find_level(id) {
                Some(level) if level.note != 1 => (level, format!("travelled to {}", level.name)),
                Some(_) => return refuse(STATUS_BAD_TARGET, "that level can only be entered through its entry"),
                None => return refuse(STATUS_BAD_TARGET, "that entry is not valid any more"),
            },
        };
        let from_act = host.progress(sender).ok().and_then(|p| c.find_level(p.area)).map(|l| l.act);
        let npc_route = from_act.is_some_and(|act| use_npc_travel(act, target.act));
        host.travel(sender, target.id, npc_route).map_err(bridge_refusal)?;
        Ok(message)
    }

    fn set_level(&self, host: &dyn DevMenuHost, sender: u32, target: i32) -> Outcome {
        let progress = host.progress(sender).map_err(bridge_refusal)?;
        let class = i32::from(progress.class);
        let table = class_ok(class).then(|| &self.catalog.thresholds[usize::from(progress.class)]);
        let xp = table.map_or(0, |t| xp_to_reach(t, target, i64::try_from(progress.experience).unwrap_or(i64::MAX)));
        let table_ok = table.is_some_and(|t| t[0] >= 0);
        match check_raise(i32::from(progress.level), target, MAX_LEVEL as i32, table_ok) {
            Raise::Ok if xp > 0 => {}
            Raise::Ok | Raise::NotHigher => return refuse(STATUS_BAD_TARGET, "the character is at or above that level"),
            Raise::TooHigh => return refuse(STATUS_BAD_TARGET, "that level is above the cap"),
            Raise::NoTable => return refuse(STATUS_NO_CATALOG, "no experience table for this class"),
        }
        host.grant_experience(sender, xp.unsigned_abs()).map_err(bridge_refusal)?;
        Ok(format!("raised to level {target}"))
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
        if !self.catalog.ok {
            ctx.log(LogLevel::Warn, &format!("dev-menu catalog refused: {}", self.catalog.error));
        }
        let frame = Arc::clone(&self.frame);
        ctx.register_hook::<LifecycleFrameTick, _>(Phase::Before, 0, move |tick| {
            frame.store(tick.frame_index, Ordering::Relaxed);
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, sender_id: u32, channel_id: u16, payload: &[u8]) -> ModResult<()> {
        if !self.store.is_enabled(ctx.plugin_id().as_str(), DEV_MENU_NAME) || payload.is_empty() || payload.len() > MAX_PAYLOAD {
            return Ok(());
        }
        let outcome = self.authorize(ctx, sender_id).and_then(|host| {
            if self.rate_limited(sender_id) {
                return Err((STATUS_RATE_LIMITED, "wait before the next dev menu action".to_owned()));
            }
            self.handle(host.as_ref(), sender_id, payload)
        });
        let (status, message) = outcome.map_or_else(|refusal| refusal, |message| (STATUS_OK, message));
        let reply = encode_reply(payload[0], status, &message);
        if let Err(error) = ctx.send_mod_message_on_channel(ModNetTarget::Player(sender_id), channel_id, &reply) {
            ctx.log(LogLevel::Warn, &format!("dev-menu reply to {sender_id} failed: {error}"));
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
        BuiltinPluginRegistry, HookRegistry, LifecycleFrameTickPayload, ModManager, ModManifest, ModNetSender, ModWorldBridge,
        OutboundModMessage,
    };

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
            "I\tC\ta56\t7\t180\t0\tAzmodan's Heart\tretired row",
            "I\tS\tlrg\t5\t0\t4\tCiverb's Ward (Civerb's Vestments)",
            "I\tQ\tbox\t0\t-1\t0\tHoradric Cube",
            "I\tB\tswd\t0\t-1\t2\tShort Sword",
            "K\tcrs\t2\tr01,r02\tWhite Noise",
            "I\tU\tjew\t7\t1803\t0\tCornerstone of the World: Ghost Arrow (Amazon)",
            "I\tU\tjew\t7\t1804\t0\tCornerstone of the World: Barrage (Amazon)",
            "I\tU\tjew\t7\t1960\t0\tCornerstone of the World: Frost Nova (Sorceress)",
            "I\tB\tlrg\t0\t-1\t4\tLarge Shield",
            "I\tU\tswd\t7\t12\t2\tGull",
            "L\t1\t0\t0\t0\tRogue Encampment",
            "L\t59\t1\t0\t255\tFauztinville",
            "L\t125\t4\t1\t255\tWelcome to Toraja",
            "L\t55\t1\t0\t255\tStony Tomb Level 1",
            "L\t111\t4\t0\t31\tFrigid Highlands",
            "L\t115\t4\t0\t34\tGlacial Trail",
            "U\t59\t55\t0\tFauztinville",
            "U\t116\t115\t0\tIsland of the Sunless Sea",
            "U\t125\t111\t1\tWelcome to Toraja",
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
    }

    impl DevMenuHost for MockHost {
        fn host_seat(&self) -> Option<u32> {
            self.seat
        }

        fn progress(&self, _: u32) -> Result<PlayerProgress, BridgeError> {
            Ok(*self.progress.lock().unwrap())
        }

        fn spawn_item(&self, player: u32, spec: &SpawnSpec) -> Result<(), BridgeError> {
            self.calls.lock().unwrap().push(format!("spawn {player} {spec:?}"));
            Ok(())
        }

        fn travel(&self, player: u32, area: i32, npc_route: bool) -> Result<(), BridgeError> {
            self.calls.lock().unwrap().push(format!("travel {player} {area} {npc_route}"));
            Ok(())
        }

        fn grant_experience(&self, player: u32, experience: u64) -> Result<(), BridgeError> {
            self.calls.lock().unwrap().push(format!("xp {player} {experience}"));
            Ok(())
        }

        fn set_stat(&self, player: u32, stat_id: u16, value: i32) -> Result<(), BridgeError> {
            self.calls.lock().unwrap().push(format!("stat {player} {stat_id} {value}"));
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

    struct Rig {
        manager: ModManager,
        hooks: Arc<HookRegistry>,
        host: Arc<MockHost>,
        sent: Arc<Mutex<Vec<OutboundModMessage>>>,
        frame: u64,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        fn new(policy: SessionPolicy, catalog: &str, enabled: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join(CATALOG_PATH);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, catalog).unwrap();
            let toml = format!("id = 'dev'\nname = 'Dev'\nbuiltin_plugin = '{DEV_MENU_NAME}'\n[config.dev-menu]\nenabled = {enabled}");
            let manifest = ModManifest::parse_toml(&toml).unwrap();
            let store = BuiltinConfigStore::new();
            store.set("dev", manifest.config.clone());
            let host = Arc::new(MockHost {
                seat: Some(HOST_SEAT),
                progress: Mutex::new(PlayerProgress { class: 0, level: 10, experience: 9000, area: 1 }),
                calls: Mutex::default(),
            });
            let slot: DevMenuHostSlot = Arc::new(RwLock::new(Some(Arc::clone(&host) as Arc<dyn DevMenuHost>)));
            let hooks = Arc::new(HookRegistry::new());
            let mut manager = ModManager::new(Arc::clone(&hooks));
            manager.set_server_mode(true);
            let mut registry = BuiltinPluginRegistry::new();
            registry.register(DEV_MENU_NAME, move || Box::new(DevMenuPlugin::new(Arc::clone(&store), Arc::clone(&slot))));
            *manager.builtins_mut() = registry;
            let sent = Arc::new(Mutex::new(Vec::new()));
            manager.set_net_sender(Arc::new(VecSender(Arc::clone(&sent))));
            manager.set_world_bridge(Arc::new(MockWorld(policy)));
            manager.register_manifest(manifest, Some(dir.path().to_path_buf())).unwrap();
            manager.enable_all().unwrap();
            Self { manager, hooks, host, sent, frame: 0, _dir: dir }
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
        assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, 50])), STATUS_OK);
        assert_eq!(status(&rig.request(HOST_SEAT, &stat_req(12, -5))), STATUS_OK);
        assert_eq!(
            rig.calls(),
            [
                format!("spawn 7 Item {{ code: {}, quality: 2, row: -1, sockets: SocketPlan {{ socket_count: 4, property_id: -1, property_value: 0 }} }}", make_code(b"lrg")),
                format!("spawn 7 Item {{ code: {}, quality: 5, row: 0, sockets: SocketPlan {{ socket_count: 0, property_id: 133, property_value: 4 }} }}", make_code(b"lrg")),
                format!("spawn 7 Runeword {{ base: {}, sockets: 2, runes: [{}, {}] }}", make_code(b"crs"), make_code(b"r01"), make_code(b"r02")),
                "travel 7 111 true".to_owned(),
                "xp 7 40000".to_owned(),
                "stat 7 12 -5".to_owned(),
            ]
        );
    }

    #[test]
    fn lan_host_seat_is_allowed_and_joiners_are_refused() {
        let mut rig = Rig::new(SessionPolicy::LanHost, &sample(), true);
        assert_eq!(status(&rig.request(HOST_SEAT, &spawn_req(0, 4))), STATUS_OK);
        for payload in [spawn_req(0, 4), travel_req(111), vec![OP_SET_LEVEL, 50], stat_req(1, 1)] {
            let reply = rig.request(JOINER, &payload);
            assert_eq!((reply[1], status(&reply)), (payload[0], STATUS_NOT_HOST));
        }
        assert_eq!(rig.calls().len(), 1);
    }

    #[test]
    fn single_player_refuses_every_seat_but_the_host() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        for payload in [spawn_req(0, 4), travel_req(111), vec![OP_SET_LEVEL, 50], stat_req(1, 1)] {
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

    #[test]
    fn server_managed_is_refused_for_everyone() {
        let mut rig = Rig::new(SessionPolicy::ServerManaged, &sample(), true);
        for sender in [HOST_SEAT, JOINER] {
            for payload in [spawn_req(0, 4), travel_req(111), vec![OP_SET_LEVEL, 50], stat_req(1, 1), vec![0x7F]] {
                assert_eq!(status(&rig.request(sender, &payload)), STATUS_REFUSED);
            }
        }
        assert!(rig.calls().is_empty());
    }

    #[test]
    fn gated_levels_travel_to_their_entry_and_never_inside() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        let reply = rig.request(HOST_SEAT, &travel_req(59));
        assert_eq!(status(&reply), STATUS_OK);
        assert_eq!(message(&reply), "arrived in Stony Tomb Level 1, right before Fauztinville: its entrance is in this area");
        let reply = rig.request(HOST_SEAT, &travel_req(125));
        assert!(message(&reply).contains("Frigid Highlands, right before Welcome to Toraja: its red portal"));
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_req(116))), STATUS_OK);
        assert_eq!(rig.calls(), ["travel 7 55 true", "travel 7 111 true", "travel 7 115 true"]);
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_req(4242))), STATUS_BAD_TARGET);
        assert_eq!(rig.calls().len(), 3);
    }

    #[test]
    fn a_map_only_level_without_an_uber_entry_is_refused() {
        let text = sample().replace("U\t125\t111\t1\tWelcome to Toraja\n", "");
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &text, true);
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_req(125))), STATUS_BAD_TARGET);
        let chained = sample().replace("U\t125\t111\t1", "U\t125\t59\t1");
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &chained, true);
        assert_eq!(status(&rig.request(HOST_SEAT, &travel_req(125))), STATUS_BAD_TARGET);
        assert!(rig.calls().is_empty());
    }

    #[test]
    fn level_raises_follow_the_experience_table() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), true);
        for (target, expected) in [(10u8, STATUS_BAD_TARGET), (5, STATUS_BAD_TARGET), (121, STATUS_BAD_TARGET), (0, STATUS_BAD_TARGET), (11, STATUS_OK)] {
            assert_eq!(status(&rig.request(HOST_SEAT, &[OP_SET_LEVEL, target])), expected, "{target}");
        }
        assert_eq!(rig.calls(), ["xp 7 1000"]);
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
        let cases: [(Vec<u8>, u8); 9] = [
            (vec![OP_SPAWN, 0, 1], STATUS_MALFORMED),
            (vec![OP_SPAWN, 0, 1, 0, 0], STATUS_MALFORMED),
            (vec![OP_TRAVEL, 1], STATUS_MALFORMED),
            (vec![OP_SET_LEVEL], STATUS_MALFORMED),
            (stat_req(MAX_STAT_ID + 1, 0), STATUS_MALFORMED),
            (spawn_req(7, 0), STATUS_MALFORMED),
            (spawn_req(0, 999), STATUS_BAD_TARGET),
            (spawn_req(1, 5), STATUS_BAD_TARGET),
            (vec![0x7F, 1, 2], STATUS_UNKNOWN_OPCODE),
        ];
        for (payload, expected) in cases {
            assert_eq!(status(&rig.request(HOST_SEAT, &payload)), expected, "{payload:?}");
        }
        assert!(rig.request(HOST_SEAT, &[]).is_empty());
        assert!(rig.request(HOST_SEAT, &[OP_REPLY; MAX_PAYLOAD + 1]).is_empty());
        assert!(rig.calls().is_empty());
        let reply = rig.request(HOST_SEAT, &[0x7F; MAX_PAYLOAD]);
        assert_eq!(status(&reply), STATUS_UNKNOWN_OPCODE);
    }

    #[test]
    fn a_malformed_catalog_refuses_every_request() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, "#devmenu\t3\tabc\n", true);
        for payload in [spawn_req(0, 0), travel_req(1), vec![OP_SET_LEVEL, 5], stat_req(1, 1)] {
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
    fn a_disabled_builtin_ignores_requests() {
        let mut rig = Rig::new(SessionPolicy::SinglePlayer, &sample(), false);
        assert!(rig.request(HOST_SEAT, &spawn_req(0, 0)).is_empty() && rig.calls().is_empty());
    }

    #[test]
    fn replies_stay_within_the_size_limit() {
        let reply = encode_reply(OP_SPAWN, STATUS_DENIED, &"é".repeat(400));
        assert!(reply.len() <= MAX_PAYLOAD);
        assert_eq!(usize::from(reply[3]), reply.len() - 4);
        assert!(std::str::from_utf8(&reply[4..]).is_ok());
    }
}
