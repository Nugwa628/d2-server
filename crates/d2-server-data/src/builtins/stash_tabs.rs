//! Off-by-default `stash-tabs` builtin: named extended shared stash tabs over a dedicated `0xEC` channel.
//!
//! Wire format (little endian, every frame `<= 224` bytes, first field is the `u16` message id):
//! `Hello(1){protocol u16, version [16]}`, `Move(2){seq u32, guid u32, tab u8, x u8, y u8}` and `Switch(3){tab u8}` from the
//! client; `Welcome(101){protocol u16, verdict u8, tab_frames u8, version [16]}`,
//! `MoveDone(102){seq u32, guid u32, result u8, tab u8, x u8, y u8}`, `TabList(103){index u8, total u8, count u8, entries}`
//! and `SwitchDone(104){tab u8, result u8}` from the server. A tab entry is
//! `{tab u8, page u8, width u8, height u8, name_len u8, name, allow_len u8, allow, deny_len u8, deny}` where `page` is the
//! shared stash page the host offers for the tab and the filters are comma separated type codes.
//!
//! The sending player is the session's sender id and never a field of a message. The server owns the tab table, the
//! active tab and every placement, which goes through `ModWorldBridge::move_item` to `ItemLocation::SharedStash`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use d2_mod::net::builtin_wire::pages::{encode_move_done, layout_frames, MoveMsg, MoveResult, Verdict, PROTOCOL};
use d2_mod::net::builtin_wire::stash_tabs::{
    decode_request, encode_switch_done, encode_tab, Request, Tab, MAX_EDGE, MAX_FILTER_TEXT, MAX_TAB_NAME, MAX_TABS,
};
use d2_mod::{
    ItemLocation, LogLevel, ModContext, ModNetTarget, ModPlugin, ModResult, ModWorldBridge, MoveItemOutcome, MoveItemRequest,
    PluginMetadata,
};
use serde::Deserialize;

use super::BuiltinConfigStore;
use super::player_pages::{bad_config, config_list, encode_welcome, ChannelStats, Peers, Sender};

pub const STASH_TABS_NAME: &str = "stash-tabs";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabConfig {
    name: String,
    width: u8,
    height: u8,
    #[serde(default)]
    allow: String,
    #[serde(default)]
    deny: String,
}

/// Normalised comma list of 1..=4 character ASCII type codes, as the game core's filter parses them.
fn filter_text(path: &str, list: &str) -> ModResult<String> {
    let codes: Vec<&str> = list.split(',').map(str::trim).filter(|code| !code.is_empty()).collect();
    if codes.iter().any(|code| code.len() > 4 || !code.is_ascii() || code.bytes().any(|b| b.is_ascii_control())) {
        return Err(bad_config(path, "filter codes are 1..=4 ASCII characters"));
    }
    let text = codes.join(",");
    if text.len() > MAX_FILTER_TEXT {
        return Err(bad_config(path, "filter list is too long"));
    }
    Ok(text)
}

/// Mirrors the game core's tab rules: unique trimmed names of 1..=32 bytes, grids of 1..=16 cells per side.
fn parse_tabs(configs: Vec<TabConfig>) -> ModResult<Vec<Tab>> {
    if configs.len() > MAX_TABS {
        return Err(bad_config(STASH_TABS_NAME, "too many tabs"));
    }
    let mut seen = BTreeSet::new();
    let mut tabs = Vec::new();
    for cfg in configs {
        let name = cfg.name.trim().to_owned();
        let path = format!("{STASH_TABS_NAME}.tabs[{name}]");
        if name.is_empty() || name.len() > MAX_TAB_NAME || name.chars().any(char::is_control) {
            return Err(bad_config(&path, "name must be 1..=32 bytes without control characters"));
        }
        if !seen.insert(name.clone()) {
            return Err(bad_config(&path, "duplicate tab name"));
        }
        if !(1..=MAX_EDGE).contains(&cfg.width) || !(1..=MAX_EDGE).contains(&cfg.height) {
            return Err(bad_config(&path, "width and height must be 1..=16"));
        }
        let (allow, deny) = (filter_text(&path, &cfg.allow)?, filter_text(&path, &cfg.deny)?);
        tabs.push(Tab { name, width: cfg.width, height: cfg.height, allow, deny });
    }
    Ok(tabs)
}

/// The `(allow, deny)` type code lists of the enabled `stash-tabs` package, in tab order.
pub fn configured_filters(store: &BuiltinConfigStore) -> ModResult<Vec<(String, String)>> {
    let Some((mod_id, _)) = store.enabled_config(STASH_TABS_NAME) else { return Ok(Vec::new()) };
    let tabs = parse_tabs(super::player_pages::config_list(store, &mod_id, "stash-tabs.tabs")?)?;
    Ok(tabs.into_iter().map(|tab| (tab.allow, tab.deny)).collect())
}

/// The channel state machine, independent of the plugin plumbing so tests drive it with a clock and a bridge.
pub struct StashChannel {
    tabs: Vec<Tab>,
    peers: Peers<u8>,
    stats: ChannelStats,
}

impl StashChannel {
    fn new(tabs: Vec<Tab>) -> Self {
        Self { tabs, peers: Peers::new(), stats: ChannelStats::default() }
    }

    pub fn stats(&self) -> ChannelStats {
        self.stats
    }

    /// `Some(active tab)` once `sender` completed an accepted handshake.
    pub fn active_tab(&self, sender: &Sender) -> Option<u8> {
        self.peers.find(sender).filter(|p| p.welcomed).map(|p| p.extra)
    }

    /// The custom tabs are the last `tabs.len()` shared stash pages the host offers this player.
    fn first_page(&self, bridge: &dyn ModWorldBridge, sender: u32) -> Result<u8, MoveResult> {
        let count = bridge.stash_page_info(sender).map_err(MoveResult::from)?.page_count;
        count.checked_sub(self.tabs.len() as u8).ok_or(MoveResult::Unsupported)
    }

    /// Handles one inbound frame from `sender` and returns the frames to send back to that sender only.
    pub fn handle(&mut self, bridge: Option<&dyn ModWorldBridge>, sender: &Sender, payload: &[u8], now_ms: u64) -> Vec<Vec<u8>> {
        let request = match decode_request(payload) {
            Ok(request) => request,
            Err(unknown) => {
                if unknown {
                    self.stats.unknown += 1;
                } else {
                    self.stats.malformed += 1;
                }
                return Vec::new();
            }
        };
        let peer = self.peers.get(sender);
        let allowed = peer.limiter.allow(now_ms);
        let welcomed = peer.welcomed;
        if !allowed {
            self.stats.rate_limited += 1;
        }
        match request {
            Request::Hello(_) | Request::Switch(_) if !allowed => Vec::new(),
            Request::Hello(protocol) => {
                let first = bridge.map(|b| self.first_page(b, sender.unit_id));
                let peer = self.peers.get(sender);
                if protocol != PROTOCOL {
                    peer.welcomed = false;
                    self.stats.rejected_hellos += 1;
                    return vec![encode_welcome(Verdict::ProtocolMismatch, 0)];
                }
                let Some(Ok(first)) = first else {
                    peer.welcomed = false;
                    return vec![encode_welcome(Verdict::NoStash, 0)];
                };
                (peer.welcomed, peer.extra) = (true, 0);
                let entries: Vec<Vec<u8>> = self.tabs.iter().enumerate().map(|(i, t)| encode_tab(i as u8, first + i as u8, t)).collect();
                let frames = layout_frames(&entries);
                let mut out = vec![encode_welcome(Verdict::Accepted, frames.len() as u8)];
                out.extend(frames);
                out
            }
            Request::Switch(tab) => {
                let result = if !welcomed {
                    MoveResult::NotWelcome
                } else if usize::from(tab) >= self.tabs.len() {
                    MoveResult::UnknownSlot
                } else {
                    self.peers.get(sender).extra = tab;
                    MoveResult::Moved
                };
                vec![encode_switch_done(tab, result)]
            }
            Request::Move(msg) => {
                let result = if !allowed {
                    MoveResult::RateLimited
                } else if !welcomed {
                    MoveResult::NotWelcome
                } else {
                    self.place(bridge, sender.unit_id, &msg)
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
        let Some(tab) = self.tabs.get(usize::from(msg.slot)) else { return MoveResult::UnknownSlot };
        let Some(bridge) = bridge else { return MoveResult::Unsupported };
        let items = match bridge.player_items(sender) {
            Ok(items) => items,
            Err(e) => return e.into(),
        };
        let Some(item) = items.iter().find(|i| i.unit_id == msg.guid) else { return MoveResult::NotFound };
        let (w, h) = (item.width.max(1), item.height.max(1));
        if u16::from(msg.x) + u16::from(w) > tab.width.into() || u16::from(msg.y) + u16::from(h) > tab.height.into() {
            return MoveResult::OutOfBounds;
        }
        let page = match self.first_page(bridge, sender) {
            Ok(first) => first + msg.slot,
            Err(result) => return result,
        };
        let request = MoveItemRequest { player_unit_id: sender, item_unit_id: msg.guid, to: ItemLocation::SharedStash { page }, x: msg.x, y: msg.y };
        match bridge.move_item(request) {
            Ok(MoveItemOutcome::Moved { .. }) => MoveResult::Moved,
            Ok(MoveItemOutcome::Swapped { .. }) => MoveResult::Swapped,
            Err(e) => e.into(),
        }
    }
}

struct StashTabsPlugin {
    store: Arc<BuiltinConfigStore>,
    channel: Option<StashChannel>,
    started: Instant,
}

/// Registered by [`super::register_all`]; nothing runs unless the mod sets `enabled = true` for it.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(StashTabsPlugin { store, channel: None, started: Instant::now() })
}

impl ModPlugin for StashTabsPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(STASH_TABS_NAME, "Stash Tabs", "1.0.0");
        meta.required = false;
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        let mod_id = ctx.plugin_id().as_str();
        if !self.store.is_enabled(mod_id, STASH_TABS_NAME) {
            return Ok(());
        }
        let tabs = parse_tabs(config_list(&self.store, mod_id, "stash-tabs.tabs")?)?;
        ctx.log(LogLevel::Info, &format!("stash tabs enabled with {} named tab(s)", tabs.len()));
        self.channel = Some(StashChannel::new(tabs));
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
        for frame in channel.handle(bridge, &Sender::active(sender_id)?, payload, now_ms) {
            ctx.send_mod_message(ModNetTarget::Player(sender_id), &frame)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use d2_mod::{HookRegistry, ModManifest, PluginId};

    use super::super::player_pages::test_support::{item, player, MockWorld, RecordingSender, SilentLogger};
    use d2_mod::net::builtin_wire::pages::{encode_hello, encode_move, MAX_PAYLOAD, MSG_LAYOUT, MSG_MOVE_DONE, MSG_WELCOME};
    use d2_mod::net::builtin_wire::stash_tabs::encode_switch;
    use super::*;
    use crate::mods::{with_mod_session, ModSession};

    fn tab(name: &str, w: u8, h: u8, allow: &str) -> TabConfig {
        TabConfig { name: name.into(), width: w, height: h, allow: allow.into(), deny: String::new() }
    }

    fn channel() -> StashChannel {
        StashChannel::new(parse_tabs(vec![tab("Gems", 10, 4, "gem, rune"), tab("Charms", 6, 6, "")]).unwrap())
    }

    fn hello(protocol: u16) -> Vec<u8> {
        encode_hello(protocol, "1.0.0")
    }

    fn switch(tab: u8) -> Vec<u8> {
        encode_switch(tab)
    }

    fn mv(seq: u32, guid: u32, tab: u8, x: u8, y: u8) -> Vec<u8> {
        encode_move(&MoveMsg { seq, guid, slot: tab, x, y })
    }

    fn result_of(frame: &[u8]) -> u8 {
        assert_eq!(u16::from_le_bytes([frame[0], frame[1]]), MSG_MOVE_DONE);
        frame[10]
    }

    fn two_players() -> MockWorld {
        MockWorld::new(&[(1, vec![item(10, 1, 1), item(11, 2, 2)]), (2, vec![item(20, 1, 1)])])
    }

    #[test]
    fn handshake_pushes_named_tabs_with_pages_and_filters() {
        let world = two_players();
        let mut c = channel();
        let out = c.handle(Some(&world), &player(1), &hello(PROTOCOL), 0);
        assert_eq!(out.len(), 2);
        assert_eq!((u16::from_le_bytes([out[0][0], out[0][1]]), out[0][4], out[0][5]), (MSG_WELCOME, 0, 1));
        assert_eq!(u16::from_le_bytes([out[1][0], out[1][1]]), MSG_LAYOUT);
        assert_eq!(&out[1][2..5], &[0, 1, 2]);
        let gems = encode_tab(0, 3, &c.tabs[0]);
        assert_eq!(&gems[..4], &[0, 3, 10, 4]);
        assert!(gems.ends_with(b"\x08gem,rune\x00"));
        assert!(out[1][5..].starts_with(&gems));
        assert!(out.iter().all(|f| f.len() <= MAX_PAYLOAD));
        assert_eq!(c.active_tab(&player(1)), Some(0));
    }

    #[test]
    fn server_replies_equal_the_shared_golden_vectors() {
        let world = two_players();
        let mut c = channel();
        let out = c.handle(Some(&world), &player(1), &hello(PROTOCOL), 0);
        assert_eq!(out[0], encode_welcome(Verdict::Accepted, 1));
        let gems = [0, 3, 10, 4, 4, b'G', b'e', b'm', b's', 8, b'g', b'e', b'm', b',', b'r', b'u', b'n', b'e', 0];
        let charms = [1, 4, 6, 6, 6, b'C', b'h', b'a', b'r', b'm', b's', 0, 0];
        assert_eq!(out[1], [&[103, 0, 0, 1, 2][..], &gems, &charms].concat());
        assert_eq!(c.handle(Some(&world), &player(1), &switch(1), 0), [vec![104, 0, 1, 0]]);
        assert_eq!(c.handle(Some(&world), &player(1), &switch(5), 0), [vec![104, 0, 5, MoveResult::UnknownSlot as u8]]);
        assert_eq!(c.handle(Some(&world), &player(1), &mv(7, 10, 1, 2, 3), 0), [vec![102, 0, 7, 0, 0, 0, 10, 0, 0, 0, 0, 1, 2, 3]]);
    }

    #[test]
    fn version_mismatch_and_missing_stash_never_welcome() {
        let world = two_players();
        let mut c = channel();
        assert_eq!(c.handle(Some(&world), &player(1), &hello(PROTOCOL + 1), 0)[0][4], Verdict::ProtocolMismatch as u8);
        assert_eq!(c.handle(None, &player(1), &hello(PROTOCOL), 0)[0][4], Verdict::NoStash as u8);
        let few = MockWorld { stash_pages: 1, ..two_players() };
        assert_eq!(c.handle(Some(&few), &player(1), &hello(PROTOCOL), 0)[0][4], Verdict::NoStash as u8);
        assert_eq!(c.active_tab(&player(1)), None);
        assert_eq!(c.stats().rejected_hellos, 1);
        assert_eq!(result_of(&c.handle(Some(&world), &player(1), &mv(1, 10, 0, 0, 0), 0)[0]), MoveResult::NotWelcome as u8);
    }

    #[test]
    fn tab_switches_are_tracked_and_validated() {
        let world = two_players();
        let mut c = channel();
        assert_eq!(c.handle(Some(&world), &player(1), &switch(1), 0)[0], [104, 0, 1, MoveResult::NotWelcome as u8]);
        c.handle(Some(&world), &player(1), &hello(PROTOCOL), 0);
        assert_eq!(c.handle(Some(&world), &player(1), &switch(1), 0)[0], [104, 0, 1, 0]);
        assert_eq!(c.active_tab(&player(1)), Some(1));
        assert_eq!(c.handle(Some(&world), &player(1), &switch(2), 0)[0][3], MoveResult::UnknownSlot as u8);
        assert_eq!(c.active_tab(&player(1)), Some(1));
        assert!(c.handle(Some(&world), &player(1), &[3, 0, 1, 1], 0).is_empty());
        assert_eq!(c.stats().malformed, 1);
    }

    #[test]
    fn moves_go_to_the_shared_stash_page_of_the_tab() {
        let world = two_players();
        let mut c = channel();
        c.handle(Some(&world), &player(1), &hello(PROTOCOL), 0);
        let reply = |c: &mut StashChannel, f: Vec<u8>| result_of(&c.handle(Some(&world), &player(1), &f, 0)[0]);
        assert_eq!(reply(&mut c, mv(1, 10, 1, 2, 3)), MoveResult::Moved as u8);
        assert_eq!(
            world.logged_moves(),
            vec![MoveItemRequest { player_unit_id: 1, item_unit_id: 10, to: ItemLocation::SharedStash { page: 4 }, x: 2, y: 3 }]
        );
        assert_eq!(reply(&mut c, mv(2, 11, 0, 9, 0)), MoveResult::OutOfBounds as u8);
        assert_eq!(reply(&mut c, mv(3, 11, 7, 0, 0)), MoveResult::UnknownSlot as u8);
        assert_eq!(reply(&mut c, mv(4, 20, 0, 0, 0)), MoveResult::NotFound as u8);
        assert_eq!(world.logged_moves().len(), 1);
    }

    #[test]
    fn two_lan_peers_have_independent_tabs_limits_and_replies() {
        let world = two_players();
        let mut c = channel();
        c.handle(Some(&world), &player(1), &hello(PROTOCOL), 0);
        c.handle(Some(&world), &player(2), &hello(PROTOCOL), 0);
        c.handle(Some(&world), &player(1), &switch(1), 0);
        assert_eq!((c.active_tab(&player(1)), c.active_tab(&player(2))), (Some(1), Some(0)));
        let flood: Vec<u8> = (0..10).map(|i| result_of(&c.handle(Some(&world), &player(1), &mv(i, 10, 0, 0, 0), 0)[0])).collect();
        assert!(flood.contains(&(MoveResult::RateLimited as u8)));
        assert_eq!(result_of(&c.handle(Some(&world), &player(2), &mv(1, 20, 0, 1, 1), 0)[0]), MoveResult::Moved as u8);
        assert_eq!(result_of(&c.handle(Some(&world), &player(2), &mv(2, 10, 0, 0, 0), 5_000)[0]), MoveResult::NotFound as u8);
        assert!(world.logged_moves().iter().filter(|m| m.player_unit_id == 2).all(|m| m.item_unit_id == 20));
        assert!(world.session_policy().is_player_owned());
    }

    #[test]
    fn malformed_unknown_and_oversized_frames_are_counted() {
        let world = two_players();
        let mut c = channel();
        for frame in [&[][..], &[2, 0, 9], &[0x55, 0x55, 0], &[0u8; MAX_PAYLOAD + 1]] {
            assert!(c.handle(Some(&world), &player(1), frame, 0).is_empty());
        }
        let stats = c.stats();
        assert_eq!((stats.malformed, stats.unknown), (3, 1));
    }

    #[test]
    fn many_tabs_chunk_every_frame_within_the_cap() {
        let configs = (0..40).map(|i| TabConfig {
            allow: "weap,armo,misc,gem,rune,char".into(),
            deny: "tpot,key".into(),
            ..tab(&format!("Named tab number {i:02}"), 16, 16, "")
        });
        let mut c = StashChannel::new(parse_tabs(configs.collect()).unwrap());
        let world = MockWorld { stash_pages: 50, ..two_players() };
        let out = c.handle(Some(&world), &player(1), &hello(PROTOCOL), 0);
        assert!(out.len() > 2 && out.iter().all(|f| f.len() <= MAX_PAYLOAD));
        assert_eq!(usize::from(out[0][5]), out.len() - 1);
        assert_eq!(out[1..].iter().map(|f| usize::from(f[4])).sum::<usize>(), 40);
    }

    #[test]
    fn config_mirrors_the_core_tab_rules() {
        assert!(parse_tabs(vec![tab("  Gems ", 16, 16, "gem")]).is_ok_and(|t| t[0].name == "Gems"));
        assert!(parse_tabs(vec![tab("", 4, 4, "")]).is_err());
        assert!(parse_tabs(vec![tab(&"n".repeat(33), 4, 4, "")]).is_err());
        assert!(parse_tabs(vec![tab("a\tb", 4, 4, "")]).is_err());
        assert!(parse_tabs(vec![tab("A", 4, 4, ""), tab(" A", 4, 4, "")]).is_err());
        assert!(parse_tabs(vec![tab("A", 0, 4, "")]).is_err());
        assert!(parse_tabs(vec![tab("A", 4, 17, "")]).is_err());
        assert!(parse_tabs(vec![tab("A", 4, 4, "toolong")]).is_err());
        assert!(parse_tabs(vec![tab("A", 4, 4, &"abcd,".repeat(20))]).is_err());
    }

    fn plugin(toml: &str) -> (Box<dyn ModPlugin>, ModContext, Arc<RecordingSender>) {
        let manifest = ModManifest::parse_toml(toml).unwrap();
        let store = BuiltinConfigStore::new();
        store.set("tabs", manifest.config.clone());
        let sender = Arc::new(RecordingSender::default());
        let ctx = ModContext::new(PluginId::new("tabs").unwrap(), Arc::new(HookRegistry::new()), None, Arc::new(SilentLogger), None)
            .with_net_sender(Some(sender.clone()))
            .with_world_bridge(Some(Arc::new(two_players())));
        (create(store), ctx, sender)
    }

    #[test]
    fn the_plugin_replies_to_the_sender_only_and_is_inert_when_disabled() {
        let on = "id = 'tabs'\nname = 'T'\n[config.stash-tabs]\nenabled = true\n[[config.stash-tabs.tabs]]\nname = 'Gems'\nwidth = 10\nheight = 4\nallow = 'gem'";
        let (mut p, mut ctx, sent) = plugin(on);
        p.on_enable(&mut ctx).unwrap();
        with_mod_session(player(2).session, || p.on_net_message(&mut ctx, 2, 7, &hello(PROTOCOL))).unwrap();
        with_mod_session(player(2).session, || p.on_net_message(&mut ctx, 2, 7, &mv(1, 20, 0, 0, 0))).unwrap();
        {
            let sent = sent.0.lock().unwrap();
            assert_eq!(sent.len(), 3);
            assert!(sent.iter().all(|(t, ch, f)| *t == ModNetTarget::Player(2) && *ch == 7 && f.len() <= MAX_PAYLOAD));
            assert_eq!(result_of(&sent[2].2), MoveResult::Moved as u8);
        }
        p.on_disable(&mut ctx).unwrap();
        with_mod_session(player(2).session, || p.on_net_message(&mut ctx, 2, 7, &hello(PROTOCOL))).unwrap();
        assert_eq!(sent.0.lock().unwrap().len(), 3);

        let (mut p, mut ctx, sent) = plugin("id = 'tabs'\nname = 'T'\n[config.stash-tabs]\nenabled = false");
        p.on_enable(&mut ctx).unwrap();
        with_mod_session(player(1).session, || p.on_net_message(&mut ctx, 1, 7, &hello(PROTOCOL))).unwrap();
        assert!(sent.0.lock().unwrap().is_empty());

        let bad = "id = 'tabs'\nname = 'T'\n[config.stash-tabs]\nenabled = true\n[[config.stash-tabs.tabs]]\nname = 'X'\nwidth = 40\nheight = 4";
        let (mut p, mut ctx, _) = plugin(bad);
        assert!(p.on_enable(&mut ctx).is_err());
    }

    #[test]
    fn the_next_player_with_the_same_unit_id_starts_without_a_handshake_and_with_a_full_budget() {
        let (mut p, mut ctx, sent) = plugin(
            "id = 'tabs'\nname = 'T'\n[config.stash-tabs]\nenabled = true\n[[config.stash-tabs.tabs]]\nname = 'Gems'\nwidth = 10\nheight = 4",
        );
        p.on_enable(&mut ctx).unwrap();
        let mut say = |session: &ModSession, frame: &[u8]| -> Vec<Vec<u8>> {
            with_mod_session(session.key(), || p.on_net_message(&mut ctx, 1, 7, frame)).unwrap();
            sent.0.lock().unwrap().drain(..).map(|(_, _, payload)| payload).collect()
        };
        let first = ModSession::default();
        say(&first, &hello(PROTOCOL));
        assert_eq!(result_of(&say(&first, &mv(1, 10, 0, 0, 0))[0]), MoveResult::Moved as u8);
        drop(first);
        let next = ModSession::default();
        assert_eq!(result_of(&say(&next, &mv(1, 10, 0, 0, 0))[0]), MoveResult::NotWelcome as u8);
        for n in 0..40 {
            say(&next, &mv(n, 10, 0, 0, 0));
        }
        drop(next);
        assert!(!say(&ModSession::default(), &hello(PROTOCOL)).is_empty(), "the Hello was rate limited");
    }
}
