//! Off-by-default `player-pages` builtin: extra personal inventory pages over a dedicated `0xEC` channel.
//!
//! Wire format (little endian, every frame `<= 224` bytes, first field is the `u16` message id):
//! `Hello(1){protocol u16, version [16]}`, `Move(2){seq u32, guid u32, page u8, x u8, y u8}` from the client;
//! `Welcome(101){protocol u16, verdict u8, layout_frames u8, version [16]}`,
//! `MoveDone(102){seq u32, guid u32, result u8, page u8, x u8, y u8}` and
//! `Layout(103){index u8, total u8, count u8, entries}` from the server. A layout entry is
//! `{page u8, cols u8, rows u8, name_len u8, name, rect_count u8, rects (x, y, w, h)}`.
//!
//! The sending player is the session's sender id and never a field of a message. The client only asks to move an item
//! it owns to a cell; the server checks page, ownership and bounds and then routes through `ModWorldBridge::move_item`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use d2_mod::{
    BridgeError, ItemLocation, LogLevel, ModContext, ModError, ModNetTarget, ModPlugin, ModResult,
    ModWorldBridge, MoveItemOutcome, MoveItemRequest, PluginMetadata,
};
use serde::Deserialize;

use super::BuiltinConfigStore;

pub const PLAYER_PAGES_NAME: &str = "player-pages";

/// Backpack page id; the extra pages are the ids the game core accepts (5 and 6).
const BACKPACK_PAGE: u8 = 0;
const BACKPACK_EDGE: u8 = 16;
const EXTRA_PAGE_IDS: std::ops::RangeInclusive<u8> = 5..=6;
const MAX_RECTS: usize = 16;
const MAX_NAME: usize = 16;

pub(super) const MAX_PAYLOAD: usize = 224;
pub(super) const PROTOCOL: u16 = 1;
pub(super) const MSG_HELLO: u16 = 1;
pub(super) const MSG_MOVE: u16 = 2;
pub(super) const MSG_WELCOME: u16 = 101;
pub(super) const MSG_MOVE_DONE: u16 = 102;
pub(super) const MSG_LAYOUT: u16 = 103;
const VERSION_LEN: usize = 16;
const MAX_PEERS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Verdict {
    Accepted = 0,
    ProtocolMismatch = 1,
    NoStash = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum MoveResult {
    Moved = 0,
    Swapped = 1,
    NotWelcome = 2,
    UnknownSlot = 3,
    NotFound = 4,
    OutOfBounds = 5,
    Denied = 6,
    RateLimited = 7,
    Unsupported = 9,
}

impl From<BridgeError> for MoveResult {
    fn from(error: BridgeError) -> Self {
        match error {
            BridgeError::Unsupported => Self::Unsupported,
            BridgeError::UnknownUnit(_) => Self::NotFound,
            BridgeError::InvalidRequest(_) | BridgeError::Denied(_) => Self::Denied,
        }
    }
}

/// Counters of frames the channel ignored or refused, per channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelStats {
    pub malformed: u64,
    pub unknown: u64,
    pub rate_limited: u64,
    pub rejected_hellos: u64,
    pub moves_done: u64,
    pub moves_refused: u64,
}

/// Token bucket per peer: `burst` frames at once, `per_second` refill.
pub(super) struct RateLimiter {
    burst: f64,
    per_second: f64,
    tokens: f64,
    last_ms: Option<u64>,
}

impl RateLimiter {
    pub(super) fn new(burst: u32, per_second: u32) -> Self {
        Self { burst: burst.into(), per_second: per_second.into(), tokens: burst.into(), last_ms: None }
    }

    pub(super) fn allow(&mut self, now_ms: u64) -> bool {
        if let Some(last) = self.last_ms {
            let elapsed = now_ms.saturating_sub(last) as f64 / 1000.0;
            self.tokens = (self.tokens + elapsed * self.per_second).min(self.burst);
        }
        self.last_ms = Some(now_ms);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

pub(super) struct Peer<T> {
    pub(super) welcomed: bool,
    pub(super) limiter: RateLimiter,
    pub(super) extra: T,
}

/// Per-sender state; a sender is a live player unit id, so players never share an entry.
pub(super) struct Peers<T>(BTreeMap<u32, Peer<T>>);

impl<T: Default> Peers<T> {
    pub(super) fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// `None` when the table is full of other senders.
    pub(super) fn get(&mut self, sender: u32) -> Option<&mut Peer<T>> {
        if !self.0.contains_key(&sender) && self.0.len() >= MAX_PEERS {
            return None;
        }
        Some(self.0.entry(sender).or_insert_with(|| Peer { welcomed: false, limiter: RateLimiter::new(8, 8), extra: T::default() }))
    }

    pub(super) fn find(&self, sender: u32) -> Option<&Peer<T>> {
        self.0.get(&sender)
    }
}

pub(super) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    pub(super) fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|[b]| b)
    }

    pub(super) fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }

    pub(super) fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    /// Printable text, NUL terminated inside its 16 byte field.
    fn version(&mut self) -> Option<String> {
        let field = self.take::<VERSION_LEN>()?;
        let end = field.iter().position(|&b| b == 0)?;
        let text = &field[..end];
        text.iter().all(|b| (0x20..0x7f).contains(b)).then(|| String::from_utf8_lossy(text).into_owned())
    }

    /// Succeeds only when the whole frame was consumed.
    pub(super) fn done(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

fn put_version(out: &mut Vec<u8>, version: &str) {
    let mut field = [0u8; VERSION_LEN];
    let text: Vec<u8> = version.bytes().filter(|b| (0x20..0x7f).contains(b)).take(VERSION_LEN - 1).collect();
    field[..text.len()].copy_from_slice(&text);
    out.extend_from_slice(&field);
}

pub(super) fn encode_welcome(verdict: Verdict, layout_frames: u8) -> Vec<u8> {
    let mut out = MSG_WELCOME.to_le_bytes().to_vec();
    out.extend_from_slice(&PROTOCOL.to_le_bytes());
    out.push(verdict as u8);
    out.push(layout_frames);
    put_version(&mut out, env!("CARGO_PKG_VERSION"));
    out
}

/// A decoded `Hello`: protocol version and the client's plugin version text.
pub(super) fn decode_hello(mut r: Reader) -> Option<(u16, String)> {
    let protocol = r.u16().filter(|&p| p != 0)?;
    let version = r.version()?;
    r.done()?;
    Some((protocol, version))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MoveMsg {
    pub(super) seq: u32,
    pub(super) guid: u32,
    pub(super) slot: u8,
    pub(super) x: u8,
    pub(super) y: u8,
}

pub(super) fn decode_move(mut r: Reader) -> Option<MoveMsg> {
    let msg = MoveMsg { seq: r.u32()?, guid: r.u32()?, slot: r.u8()?, x: r.u8()?, y: r.u8()? };
    r.done()?;
    Some(msg)
}

pub(super) fn encode_move_done(msg: &MoveMsg, result: MoveResult) -> Vec<u8> {
    let mut out = MSG_MOVE_DONE.to_le_bytes().to_vec();
    out.extend_from_slice(&msg.seq.to_le_bytes());
    out.extend_from_slice(&msg.guid.to_le_bytes());
    out.extend_from_slice(&[result as u8, msg.slot, msg.x, msg.y]);
    out
}

enum Request {
    Hello(u16),
    Move(MoveMsg),
}

/// What a raw frame is: a known request, a known-size violation, or an id this channel does not define.
enum Decoded {
    Request(Request),
    Malformed,
    Unknown,
}

fn decode_request(payload: &[u8]) -> Decoded {
    if payload.len() > MAX_PAYLOAD {
        return Decoded::Malformed;
    }
    let mut r = Reader::new(payload);
    let found = match r.u16() {
        Some(MSG_HELLO) => decode_hello(r).map(|(protocol, _)| Request::Hello(protocol)),
        Some(MSG_MOVE) => decode_move(r).map(Request::Move),
        Some(_) => return Decoded::Unknown,
        None => None,
    };
    found.map_or(Decoded::Malformed, Decoded::Request)
}

/// Packs pre-encoded layout entries into `Layout` frames of at most [`MAX_PAYLOAD`] bytes (one empty frame for none).
pub(super) fn layout_frames(entries: &[Vec<u8>]) -> Vec<Vec<u8>> {
    const HEADER: usize = 2 + 3;
    let mut groups: Vec<Vec<&Vec<u8>>> = vec![Vec::new()];
    let mut used = HEADER;
    for entry in entries {
        assert!(HEADER + entry.len() <= MAX_PAYLOAD, "layout entry too large; config validation must cap it");
        if used + entry.len() > MAX_PAYLOAD {
            groups.push(Vec::new());
            used = HEADER;
        }
        groups.last_mut().expect("one group").push(entry);
        used += entry.len();
    }
    let total = u8::try_from(groups.len()).expect("at most 255 layout frames");
    groups
        .iter()
        .enumerate()
        .map(|(index, group)| {
            let mut frame = MSG_LAYOUT.to_le_bytes().to_vec();
            frame.extend_from_slice(&[index as u8, total, group.len() as u8]);
            group.iter().for_each(|entry| frame.extend_from_slice(entry));
            frame
        })
        .collect()
}

/// `[config.<builtin>]` list at `path` (for example `player-pages.pages`); absent means none.
pub(super) fn config_list<T: serde::de::DeserializeOwned>(store: &BuiltinConfigStore, mod_id: &str, path: &str) -> ModResult<Vec<T>> {
    let by_mod = store.by_mod.read().unwrap_or_else(|e| e.into_inner());
    let Some(value) = by_mod.get(mod_id).and_then(|config| config.get(path)) else {
        return Ok(Vec::new());
    };
    let json = serde_json::to_value(value).map_err(|e| ModError::Plugin(format!("{path}: {e}")))?;
    serde_json::from_value(json).map_err(|e| ModError::Plugin(format!("{path}: {e}")))
}

pub(super) fn bad_config(path: &str, why: impl std::fmt::Display) -> ModError {
    ModError::Plugin(format!("{path}: {why}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageConfig {
    page_id: u8,
    cols: u8,
    rows: u8,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    charm_rects: Vec<[u8; 4]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Page {
    id: u8,
    cols: u8,
    rows: u8,
    name: String,
    rects: Vec<[u8; 4]>,
}

/// One extra player page as the host's inventory grids take it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraPageSpec {
    pub page_id: u8,
    pub cols: u8,
    pub rows: u8,
    /// Charm rectangles as `[x, y, width, height]`.
    pub charm_rects: Vec<[u8; 4]>,
}

/// The extra pages the enabled `player-pages` package configures; an invalid table is an error.
pub fn configured_pages(store: &BuiltinConfigStore) -> ModResult<Vec<ExtraPageSpec>> {
    let Some((mod_id, _)) = store.enabled_config(PLAYER_PAGES_NAME) else { return Ok(Vec::new()) };
    let pages = parse_pages(config_list(store, &mod_id, "player-pages.pages")?)?;
    Ok(pages.into_iter().map(|p| ExtraPageSpec { page_id: p.id, cols: p.cols, rows: p.rows, charm_rects: p.rects }).collect())
}

fn overlaps(a: [u8; 4], b: [u8; 4]) -> bool {
    let (ax, ay, aw, ah) = (u16::from(a[0]), u16::from(a[1]), u16::from(a[2]), u16::from(a[3]));
    let (bx, by, bw, bh) = (u16::from(b[0]), u16::from(b[1]), u16::from(b[2]), u16::from(b[3]));
    ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
}

/// Mirrors the game core's extra page rules: ids 5 and 6 once, 1..=16 cells per side, charm rects inside and disjoint.
fn parse_pages(configs: Vec<PageConfig>) -> ModResult<Vec<Page>> {
    let mut pages: Vec<Page> = Vec::new();
    for cfg in configs {
        let path = format!("{PLAYER_PAGES_NAME}.pages[{}]", cfg.page_id);
        if !EXTRA_PAGE_IDS.contains(&cfg.page_id) {
            return Err(bad_config(&path, "page_id must be an extra page id (5 or 6)"));
        }
        if pages.iter().any(|p| p.id == cfg.page_id) {
            return Err(bad_config(&path, "configured twice"));
        }
        if !(1..=BACKPACK_EDGE).contains(&cfg.cols) || !(1..=BACKPACK_EDGE).contains(&cfg.rows) {
            return Err(bad_config(&path, "cols and rows must be 1..=16"));
        }
        if cfg.charm_rects.len() > MAX_RECTS {
            return Err(bad_config(&path, "too many charm rects"));
        }
        for (i, &rect) in cfg.charm_rects.iter().enumerate() {
            let [x, y, w, h] = rect.map(u16::from);
            if w == 0 || h == 0 || x + w > cfg.cols.into() || y + h > cfg.rows.into() {
                return Err(bad_config(&path, format!("charm rect {i} is empty or leaves the page")));
            }
            if cfg.charm_rects[..i].iter().any(|&earlier| overlaps(earlier, rect)) {
                return Err(bad_config(&path, "overlapping charm rects"));
            }
        }
        let name = cfg.name.unwrap_or_else(|| format!("Page {}", cfg.page_id));
        if name.is_empty() || name.len() > MAX_NAME || !name.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return Err(bad_config(&path, "name must be 1..=16 printable ASCII bytes"));
        }
        pages.push(Page { id: cfg.page_id, cols: cfg.cols, rows: cfg.rows, name, rects: cfg.charm_rects });
    }
    Ok(pages)
}

fn encode_page(page: &Page) -> Vec<u8> {
    let mut out = vec![page.id, page.cols, page.rows, page.name.len() as u8];
    out.extend_from_slice(page.name.as_bytes());
    out.push(page.rects.len() as u8);
    page.rects.iter().for_each(|rect| out.extend_from_slice(rect));
    out
}

/// The bridge location of a page id: the backpack or one of the extra page ids; anything else fails closed.
fn bridge_location(page: u8) -> Option<ItemLocation> {
    if page == BACKPACK_PAGE {
        Some(ItemLocation::Inventory)
    } else {
        EXTRA_PAGE_IDS.contains(&page).then_some(ItemLocation::ExtraPage { page })
    }
}

/// The channel state machine, independent of the plugin plumbing so tests drive it with a clock and a bridge.
pub struct PagesChannel {
    pages: Vec<Page>,
    peers: Peers<()>,
    stats: ChannelStats,
}

impl PagesChannel {
    fn new(pages: Vec<Page>) -> Self {
        Self { pages, peers: Peers::new(), stats: ChannelStats::default() }
    }

    pub fn stats(&self) -> ChannelStats {
        self.stats
    }

    /// Whether `sender` completed an accepted handshake.
    pub fn is_welcomed(&self, sender: u32) -> bool {
        self.peers.find(sender).is_some_and(|p| p.welcomed)
    }

    /// Handles one inbound frame from `sender` and returns the frames to send back to that sender only.
    pub fn handle(&mut self, bridge: Option<&dyn ModWorldBridge>, sender: u32, payload: &[u8], now_ms: u64) -> Vec<Vec<u8>> {
        let request = match decode_request(payload) {
            Decoded::Request(request) => request,
            Decoded::Unknown => {
                self.stats.unknown += 1;
                return Vec::new();
            }
            Decoded::Malformed => {
                self.stats.malformed += 1;
                return Vec::new();
            }
        };
        let Some(peer) = self.peers.get(sender) else {
            self.stats.rate_limited += 1;
            return Vec::new();
        };
        let allowed = peer.limiter.allow(now_ms);
        match request {
            Request::Hello(_) if !allowed => {
                self.stats.rate_limited += 1;
                Vec::new()
            }
            Request::Hello(protocol) if protocol != PROTOCOL => {
                peer.welcomed = false;
                self.stats.rejected_hellos += 1;
                vec![encode_welcome(Verdict::ProtocolMismatch, 0)]
            }
            Request::Hello(_) => {
                peer.welcomed = true;
                let frames = layout_frames(&self.pages.iter().map(encode_page).collect::<Vec<_>>());
                let mut out = vec![encode_welcome(Verdict::Accepted, frames.len() as u8)];
                out.extend(frames);
                out
            }
            Request::Move(msg) => {
                let welcomed = peer.welcomed;
                let result = if !allowed {
                    self.stats.rate_limited += 1;
                    MoveResult::RateLimited
                } else if !welcomed {
                    MoveResult::NotWelcome
                } else {
                    self.place(bridge, sender, &msg)
                };
                match result {
                    MoveResult::Moved | MoveResult::Swapped => self.stats.moves_done += 1,
                    _ => self.stats.moves_refused += 1,
                }
                vec![encode_move_done(&msg, result)]
            }
        }
    }

    fn place(&self, bridge: Option<&dyn ModWorldBridge>, sender: u32, msg: &MoveMsg) -> MoveResult {
        let (cols, rows) = match self.pages.iter().find(|p| p.id == msg.slot) {
            Some(page) => (page.cols, page.rows),
            None if msg.slot == BACKPACK_PAGE => (BACKPACK_EDGE, BACKPACK_EDGE),
            None => return MoveResult::UnknownSlot,
        };
        let Some(bridge) = bridge else { return MoveResult::Unsupported };
        let items = match bridge.player_items(sender) {
            Ok(items) => items,
            Err(e) => return e.into(),
        };
        let Some(item) = items.iter().find(|i| i.unit_id == msg.guid) else { return MoveResult::NotFound };
        let (w, h) = (item.width.max(1), item.height.max(1));
        if u16::from(msg.x) + u16::from(w) > cols.into() || u16::from(msg.y) + u16::from(h) > rows.into() {
            return MoveResult::OutOfBounds;
        }
        let Some(to) = bridge_location(msg.slot) else { return MoveResult::Unsupported };
        let request = MoveItemRequest { player_unit_id: sender, item_unit_id: msg.guid, to, x: msg.x, y: msg.y };
        match bridge.move_item(request) {
            Ok(MoveItemOutcome::Moved { .. }) => MoveResult::Moved,
            Ok(MoveItemOutcome::Swapped { .. }) => MoveResult::Swapped,
            Err(e) => e.into(),
        }
    }
}

struct PlayerPagesPlugin {
    store: Arc<BuiltinConfigStore>,
    channel: Option<PagesChannel>,
    started: Instant,
}

/// Registered by [`super::register_all`]; nothing runs unless the mod sets `enabled = true` for it.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(PlayerPagesPlugin { store, channel: None, started: Instant::now() })
}

impl ModPlugin for PlayerPagesPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(PLAYER_PAGES_NAME, "Player Pages", "1.0.0");
        meta.required = false;
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        let mod_id = ctx.plugin_id().as_str();
        if !self.store.is_enabled(mod_id, PLAYER_PAGES_NAME) {
            return Ok(());
        }
        let pages = parse_pages(config_list(&self.store, mod_id, "player-pages.pages")?)?;
        ctx.log(LogLevel::Info, &format!("player pages enabled with {} extra page(s)", pages.len()));
        self.channel = Some(PagesChannel::new(pages));
        Ok(())
    }

    fn on_disable(&mut self, _: &mut ModContext) -> ModResult<()> {
        self.channel = None;
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, sender_id: u32, _: u16, payload: &[u8]) -> ModResult<()> {
        let Some(channel) = self.channel.as_mut() else { return Ok(()) };
        let now_ms = self.started.elapsed().as_millis() as u64;
        let bridge = ctx.world_bridge().map(|b| &**b);
        for frame in channel.handle(bridge, sender_id, payload, now_ms) {
            ctx.send_mod_message(ModNetTarget::Player(sender_id), &frame)?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod test_support {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use d2_mod::{
        BridgeError, BridgeItem, ItemLocation, ModNetSender, ModNetTarget, ModWorldBridge, MoveItemOutcome, MoveItemRequest,
        SessionPolicy, StashPageInfo, WorldUnitSnapshot,
    };

    pub(in crate::builtins) fn item(unit_id: u32, w: u8, h: u8) -> BridgeItem {
        BridgeItem {
            unit_id,
            code: "cm1".into(),
            location: ItemLocation::Inventory,
            x: 0,
            y: 0,
            width: w,
            height: h,
            quality: 2,
            item_level: 1,
            quantity: 1,
        }
    }

    /// Per-player items, a shared stash shape and a log of every accepted `move_item`.
    pub(in crate::builtins) struct MockWorld {
        pub items: Mutex<BTreeMap<u32, Vec<BridgeItem>>>,
        pub moves: Mutex<Vec<MoveItemRequest>>,
        pub stash_pages: u8,
        pub deny: bool,
        pub policy: SessionPolicy,
    }

    impl MockWorld {
        pub fn new(players: &[(u32, Vec<BridgeItem>)]) -> Self {
            Self {
                items: Mutex::new(players.iter().cloned().collect()),
                moves: Mutex::default(),
                stash_pages: 5,
                deny: false,
                policy: SessionPolicy::LanHost,
            }
        }

        pub fn logged_moves(&self) -> Vec<MoveItemRequest> {
            self.moves.lock().unwrap().clone()
        }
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

        fn player_items(&self, player: u32) -> Result<Vec<BridgeItem>, BridgeError> {
            self.items.lock().unwrap().get(&player).cloned().ok_or(BridgeError::UnknownUnit(player))
        }

        fn move_item(&self, req: MoveItemRequest) -> Result<MoveItemOutcome, BridgeError> {
            if self.deny {
                return Err(BridgeError::Denied("occupied".into()));
            }
            let mut items = self.items.lock().unwrap();
            let owned = items.get_mut(&req.player_unit_id).ok_or(BridgeError::UnknownUnit(req.player_unit_id))?;
            let it = owned.iter_mut().find(|i| i.unit_id == req.item_unit_id).ok_or(BridgeError::UnknownUnit(req.item_unit_id))?;
            let from = std::mem::replace(&mut it.location, req.to);
            (it.x, it.y) = (req.x, req.y);
            self.moves.lock().unwrap().push(req);
            Ok(MoveItemOutcome::Moved { from, to: req.to })
        }

        fn stash_page_info(&self, player: u32) -> Result<StashPageInfo, BridgeError> {
            self.items.lock().unwrap().get(&player).ok_or(BridgeError::UnknownUnit(player))?;
            Ok(StashPageInfo { page_count: self.stash_pages, page_width: 10, page_height: 10, items_per_page: Vec::new() })
        }

        fn session_policy(&self) -> SessionPolicy {
            self.policy
        }
    }

    pub(in crate::builtins) struct SilentLogger;

    impl d2_mod::ModLogger for SilentLogger {
        fn log(&self, _: &str, _: d2_mod::LogLevel, _: &str) {}
    }

    /// Records every `(target, channel, payload)` the plugin sends.
    #[derive(Default)]
    pub(in crate::builtins) struct RecordingSender(pub Mutex<Vec<(ModNetTarget, u16, Vec<u8>)>>);

    impl ModNetSender for RecordingSender {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push((target, channel_id, payload.to_vec()));
            Ok(())
        }

        fn channel_for_mod(&self, _: &str) -> Option<u16> {
            Some(7)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use d2_mod::{HookRegistry, ModManifest, PluginId};

    use super::test_support::{item, MockWorld, RecordingSender, SilentLogger};
    use super::*;

    fn hello(protocol: u16, version: &str) -> Vec<u8> {
        let mut out = MSG_HELLO.to_le_bytes().to_vec();
        out.extend_from_slice(&protocol.to_le_bytes());
        put_version(&mut out, version);
        out
    }

    fn mv(seq: u32, guid: u32, page: u8, x: u8, y: u8) -> Vec<u8> {
        let mut out = MSG_MOVE.to_le_bytes().to_vec();
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&guid.to_le_bytes());
        out.extend_from_slice(&[page, x, y]);
        out
    }

    fn cfg(page_id: u8, cols: u8, rows: u8, rects: &[[u8; 4]]) -> PageConfig {
        PageConfig { page_id, cols, rows, name: None, charm_rects: rects.to_vec() }
    }

    fn channel() -> PagesChannel {
        PagesChannel::new(parse_pages(vec![cfg(5, 10, 4, &[[0, 0, 4, 2]]), cfg(6, 6, 6, &[])]).unwrap())
    }

    fn welcome(c: &mut PagesChannel, w: &MockWorld, who: u32, now: u64) -> Vec<Vec<u8>> {
        c.handle(Some(w), who, &hello(PROTOCOL, "1.0.0"), now)
    }

    fn done(frame: &[u8]) -> (u32, u32, u8, u8, u8, u8) {
        assert_eq!(u16::from_le_bytes([frame[0], frame[1]]), MSG_MOVE_DONE);
        assert_eq!(frame.len(), 14);
        let u32_at = |i: usize| u32::from_le_bytes(frame[i..i + 4].try_into().unwrap());
        (u32_at(2), u32_at(6), frame[10], frame[11], frame[12], frame[13])
    }

    #[test]
    fn messages_round_trip_with_a_fixed_little_endian_layout() {
        let h = hello(PROTOCOL, "1.0.0");
        assert_eq!(h.len(), 2 + 2 + 16);
        assert_eq!(decode_hello(Reader::new(&h[2..])), Some((PROTOCOL, "1.0.0".into())));
        let long = hello(PROTOCOL, "0123456789abcdefXYZ");
        assert_eq!(decode_hello(Reader::new(&long[2..])).unwrap().1, "0123456789abcde");
        let m = mv(7, 0xABCD_EF01, 5, 2, 3);
        assert_eq!(m.len(), 2 + 4 + 4 + 3);
        assert_eq!(&m[..4], &[2, 0, 7, 0]);
        assert_eq!(m[6], 0x01);
        assert_eq!(m[9], 0xAB);
        assert_eq!(decode_move(Reader::new(&m[2..])), Some(MoveMsg { seq: 7, guid: 0xABCD_EF01, slot: 5, x: 2, y: 3 }));
        let w = encode_welcome(Verdict::Accepted, 2);
        assert_eq!((w.len(), w[0], w[4], w[5]), (22, 101, 0, 2));
        let d = encode_move_done(&MoveMsg { seq: 7, guid: 9, slot: 5, x: 2, y: 3 }, MoveResult::Denied);
        assert_eq!(done(&d), (7, 9, 6, 5, 2, 3));
    }

    #[test]
    fn decoders_reject_bad_messages() {
        let h = hello(PROTOCOL, "v");
        let body = &h[2..];
        assert!(decode_hello(Reader::new(&body[..body.len() - 1])).is_none());
        assert!(decode_hello(Reader::new(&[body, &[0]].concat())).is_none());
        let mut unterminated = body.to_vec();
        unterminated[2..].fill(b'a');
        assert!(decode_hello(Reader::new(&unterminated)).is_none());
        let mut control = body.to_vec();
        control[2] = 7;
        assert!(decode_hello(Reader::new(&control)).is_none());
        let mut zero = body.to_vec();
        zero[..2].fill(0);
        assert!(decode_hello(Reader::new(&zero)).is_none());
        let m = mv(1, 2, 5, 0, 0);
        assert!(decode_move(Reader::new(&m[2..m.len() - 1])).is_none());
        assert!(decode_move(Reader::new(&[&m[2..], &[0][..]].concat())).is_none());
        assert!(decode_move(Reader::new(&[])).is_none());
    }

    #[test]
    fn rate_limiter_matches_the_reference_vectors() {
        let mut r = RateLimiter::new(3, 2);
        assert!(r.allow(0) && r.allow(0) && r.allow(0));
        assert!(!r.allow(0));
        assert!(!r.allow(400));
        assert!(r.allow(500));
        assert!(r.allow(10_000) && r.allow(10_000) && r.allow(10_000) && !r.allow(10_000));
    }

    #[test]
    fn handshake_negotiates_protocol_and_pushes_layout_within_the_payload_cap() {
        let world = MockWorld::new(&[(1, vec![item(10, 1, 1)])]);
        let mut c = channel();
        let out = welcome(&mut c, &world, 1, 0);
        assert_eq!((out.len(), out[0][4], out[0][5]), (2, 0, 1));
        assert!(c.is_welcomed(1));
        let layout = &out[1];
        assert_eq!(u16::from_le_bytes([layout[0], layout[1]]), MSG_LAYOUT);
        assert_eq!(&layout[2..5], &[0, 1, 2]);
        assert_eq!(&layout[5..], &[encode_page(&c.pages[0]), encode_page(&c.pages[1])].concat()[..]);
        let bad = c.handle(Some(&world), 2, &hello(PROTOCOL + 1, "9"), 0);
        assert_eq!((bad.len(), bad[0][4]), (1, Verdict::ProtocolMismatch as u8));
        assert!(!c.is_welcomed(2));
        assert_eq!(c.stats().rejected_hellos, 1);
    }

    #[test]
    fn many_pages_chunk_into_frames_of_at_most_224_bytes() {
        let entries: Vec<Vec<u8>> = (0..9).map(|i| vec![i; 90]).collect();
        let frames = layout_frames(&entries);
        assert_eq!(frames.len(), 5);
        assert!(frames.iter().all(|f| f.len() <= MAX_PAYLOAD && f[3] == 5));
        assert_eq!(frames.iter().map(|f| usize::from(f[4])).sum::<usize>(), 9);
        assert_eq!(layout_frames(&[]).len(), 1);
    }

    #[test]
    fn moves_are_server_validated_and_routed_through_the_bridge() {
        let world = MockWorld::new(&[(1, vec![item(10, 1, 3), item(11, 1, 1)])]);
        let mut c = channel();
        let reply = |c: &mut PagesChannel, frame: Vec<u8>, now| done(&c.handle(Some(&world), 1, &frame, now)[0]);
        assert_eq!(reply(&mut c, mv(1, 10, 0, 1, 1), 0).2, MoveResult::NotWelcome as u8);
        welcome(&mut c, &world, 1, 0);
        assert_eq!(reply(&mut c, mv(2, 10, 0, 1, 1), 0), (2, 10, MoveResult::Moved as u8, 0, 1, 1));
        let logged = world.logged_moves();
        assert_eq!(logged, vec![MoveItemRequest { player_unit_id: 1, item_unit_id: 10, to: ItemLocation::Inventory, x: 1, y: 1 }]);
        assert_eq!(bridge_location(6), Some(ItemLocation::ExtraPage { page: 6 }));
        assert_eq!(bridge_location(4), None);
        assert_eq!(reply(&mut c, mv(3, 99, 0, 0, 0), 0).2, MoveResult::NotFound as u8);
        assert_eq!(reply(&mut c, mv(4, 10, 0, 0, 14), 0).2, MoveResult::OutOfBounds as u8);
        assert_eq!(reply(&mut c, mv(5, 11, 3, 0, 0), 0).2, MoveResult::UnknownSlot as u8);
        assert_eq!(reply(&mut c, mv(6, 11, 5, 9, 3), 0), (6, 11, MoveResult::Moved as u8, 5, 9, 3));
        assert_eq!(reply(&mut c, mv(7, 10, 5, 9, 2), 0).2, MoveResult::OutOfBounds as u8);
        let logged = world.logged_moves();
        assert_eq!(logged.len(), 2);
        assert_eq!(logged[1], MoveItemRequest { player_unit_id: 1, item_unit_id: 11, to: ItemLocation::ExtraPage { page: 5 }, x: 9, y: 3 });
        assert_eq!(c.stats().moves_done, 2);
        assert_eq!(c.stats().moves_refused, 5);
        let denied = MockWorld { deny: true, ..MockWorld::new(&[(1, vec![item(10, 1, 1)])]) };
        welcome(&mut c, &denied, 1, 1_000);
        assert_eq!(done(&c.handle(Some(&denied), 1, &mv(8, 10, 0, 0, 0), 1_000)[0]).2, MoveResult::Denied as u8);
        assert_eq!(done(&c.handle(None, 1, &mv(9, 10, 0, 0, 0), 2_000)[0]).2, MoveResult::Unsupported as u8);
    }

    #[test]
    fn malformed_unknown_and_oversized_frames_are_ignored_and_counted() {
        let world = MockWorld::new(&[(1, vec![])]);
        let mut c = channel();
        assert!(c.handle(Some(&world), 1, &[], 0).is_empty());
        assert!(c.handle(Some(&world), 1, &[2, 0, 1], 0).is_empty());
        assert!(c.handle(Some(&world), 1, &[0xFF, 0x7F, 0, 0], 0).is_empty());
        assert!(c.handle(Some(&world), 1, &[0; MAX_PAYLOAD + 1], 0).is_empty());
        assert!(c.handle(Some(&world), 1, &[&hello(PROTOCOL, "x")[..], &[0]].concat(), 0).is_empty());
        let stats = c.stats();
        assert_eq!((stats.malformed, stats.unknown), (4, 1));
        assert!(!c.is_welcomed(1));
    }

    #[test]
    fn a_flood_is_rate_limited_per_peer() {
        let world = MockWorld::new(&[(1, vec![item(10, 1, 1)]), (2, vec![item(20, 1, 1)])]);
        let mut c = channel();
        welcome(&mut c, &world, 1, 0);
        welcome(&mut c, &world, 2, 0);
        let results: Vec<u8> = (0..10).map(|i| done(&c.handle(Some(&world), 1, &mv(i, 10, 0, 0, 0), 0)[0]).2).collect();
        assert_eq!(results.iter().filter(|&&r| r == MoveResult::RateLimited as u8).count(), 3);
        assert_eq!(done(&c.handle(Some(&world), 2, &mv(1, 20, 0, 0, 0), 0)[0]).2, MoveResult::Moved as u8);
        assert!(c.stats().rate_limited >= 3);
    }

    #[test]
    fn two_lan_peers_have_isolated_sessions_layouts_and_items() {
        let world = MockWorld::new(&[(1, vec![item(10, 1, 1)]), (2, vec![item(20, 1, 1)])]);
        assert!(world.session_policy().is_player_owned());
        let mut c = channel();
        assert!(!welcome(&mut c, &world, 1, 0).is_empty());
        assert!(c.handle(Some(&world), 2, &mv(1, 20, 0, 0, 0), 0).iter().all(|f| done(f).2 == MoveResult::NotWelcome as u8));
        assert!(!c.is_welcomed(2));
        welcome(&mut c, &world, 2, 0);
        assert_eq!(done(&c.handle(Some(&world), 1, &mv(2, 20, 0, 0, 0), 0)[0]).2, MoveResult::NotFound as u8);
        assert_eq!(done(&c.handle(Some(&world), 2, &mv(3, 10, 0, 0, 0), 0)[0]).2, MoveResult::NotFound as u8);
        assert_eq!(done(&c.handle(Some(&world), 2, &mv(4, 20, 0, 3, 3), 0)[0]).2, MoveResult::Moved as u8);
        assert_eq!(world.logged_moves().iter().map(|m| m.player_unit_id).collect::<Vec<_>>(), vec![2]);
        assert_eq!(world.player_items(1).unwrap()[0].x, 0);
    }

    #[test]
    fn config_mirrors_the_core_page_rules() {
        assert!(parse_pages(vec![cfg(5, 16, 16, &[[0, 0, 16, 16]])]).is_ok());
        assert!(parse_pages(vec![cfg(4, 4, 4, &[])]).is_err());
        assert!(parse_pages(vec![cfg(5, 4, 4, &[]), cfg(5, 4, 4, &[])]).is_err());
        assert!(parse_pages(vec![cfg(5, 0, 4, &[])]).is_err());
        assert!(parse_pages(vec![cfg(5, 17, 4, &[])]).is_err());
        assert!(parse_pages(vec![cfg(5, 4, 4, &[[3, 0, 2, 1]])]).is_err());
        assert!(parse_pages(vec![cfg(5, 4, 4, &[[0, 0, 0, 1]])]).is_err());
        assert!(parse_pages(vec![cfg(5, 4, 4, &[[0, 0, 2, 2], [1, 1, 2, 2]])]).is_err());
        let named = PageConfig { name: Some("a-very-long-page-name".into()), ..cfg(5, 4, 4, &[]) };
        assert!(parse_pages(vec![named]).is_err());
    }

    fn enabled_plugin(toml: &str) -> (Box<dyn ModPlugin>, ModContext, Arc<RecordingSender>) {
        let manifest = ModManifest::parse_toml(toml).unwrap();
        let store = BuiltinConfigStore::new();
        store.set("pages", manifest.config.clone());
        let sender = Arc::new(RecordingSender::default());
        let ctx = ModContext::new(PluginId::new("pages").unwrap(), Arc::new(HookRegistry::new()), None, Arc::new(SilentLogger), None)
            .with_net_sender(Some(sender.clone()))
            .with_world_bridge(Some(Arc::new(MockWorld::new(&[(1, vec![item(10, 1, 1)])]))));
        (create(store), ctx, sender)
    }

    #[test]
    fn the_plugin_replies_to_the_sender_only_and_is_inert_when_disabled() {
        let on = "id = 'pages'\nname = 'P'\n[config.player-pages]\nenabled = true\n[[config.player-pages.pages]]\npage_id = 5\ncols = 8\nrows = 4\ncharm_rects = [[0, 0, 2, 2]]";
        let (mut plugin, mut ctx, sent) = enabled_plugin(on);
        plugin.on_enable(&mut ctx).unwrap();
        plugin.on_net_message(&mut ctx, 1, 7, &hello(PROTOCOL, "1.0.0")).unwrap();
        plugin.on_net_message(&mut ctx, 1, 7, &mv(1, 10, 0, 2, 2)).unwrap();
        let sent = sent.0.lock().unwrap();
        assert_eq!(sent.len(), 3);
        assert!(sent.iter().all(|(t, ch, p)| *t == ModNetTarget::Player(1) && *ch == 7 && p.len() <= MAX_PAYLOAD));
        assert_eq!(done(&sent[2].2).2, MoveResult::Moved as u8);

        let off = "id = 'pages'\nname = 'P'\n[config.player-pages]\nenabled = false";
        let (mut plugin, mut ctx, sent) = enabled_plugin(off);
        plugin.on_enable(&mut ctx).unwrap();
        plugin.on_net_message(&mut ctx, 1, 7, &hello(PROTOCOL, "1.0.0")).unwrap();
        assert!(sent.0.lock().unwrap().is_empty());

        let bad = "id = 'pages'\nname = 'P'\n[config.player-pages]\nenabled = true\n[[config.player-pages.pages]]\npage_id = 9\ncols = 8\nrows = 4";
        let (mut plugin, mut ctx, _) = enabled_plugin(bad);
        assert!(plugin.on_enable(&mut ctx).is_err());
    }
}
