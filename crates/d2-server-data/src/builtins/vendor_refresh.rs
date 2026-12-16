//! Off-by-default `vendor-refresh` builtin: reroll a vendor's stock on request.
//!
//! A clean-room server version of the vendor stock refresh idea first shipped as RuffnecKk's
//! "Vendor Stock Refresh" mod (version 2.1.7); it shares the behaviour, not the code.
//!
//! ## Wire sub-protocol on the `vendor-refresh` dynamic `0xEC` channel
//! - `0x01` **C2S `RequestReroll`** (`5` bytes): `[0x01][npc_unit_id: u32 LE]`
//! - `0x02` **S2C `RerollReply`** (`13..=213` bytes):
//!   `[0x02][status: u8][npc_unit_id: u32 LE][item_count: u16 LE][generation: u32 LE][msg_len: u8][msg]`
//!   - `status`: `0` ok, `1` unsupported, `2` unknown unit, `3` invalid request, `4` denied, `5` rate limited.
//!   - `msg` is a UTF-8 refusal reason of at most 200 bytes; empty on success.
//!
//! Malformed frames are dropped without a reply. Each successful reroll also dispatches the
//! `mod:vendor-refresh.rerolled` hook so other mods can refresh their own store views.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use d2_mod::{
    BridgeError, HookFlow, LifecycleFrameTick, LogLevel, ModContext, ModNetTarget, ModPlugin,
    ModResult, Phase, PluginMetadata, VendorRerollOutcome,
};

use super::BuiltinConfigStore;

pub const VENDOR_REFRESH_NAME: &str = "vendor-refresh";
pub const SUB_OP_REQUEST_REROLL: u8 = 0x01;
pub const SUB_OP_REROLL_REPLY: u8 = 0x02;
/// Hook dispatched after every successful reroll.
pub const REROLLED_HOOK: &str = "mod:vendor-refresh.rerolled";

pub const STATUS_OK: u8 = 0;
pub const STATUS_UNSUPPORTED: u8 = 1;
pub const STATUS_UNKNOWN_UNIT: u8 = 2;
pub const STATUS_INVALID_REQUEST: u8 = 3;
pub const STATUS_DENIED: u8 = 4;
pub const STATUS_RATE_LIMITED: u8 = 5;

const MAX_MESSAGE_BYTES: usize = 200;
/// Replies stay within this many bytes.
pub const MAX_REPLY_BYTES: usize = 224;
/// Minimum frames between two requests of one player.
const COOLDOWN_FRAMES: u64 = 50;
/// Cooldown entries kept before expired ones are pruned.
const PRUNE_ABOVE: usize = 64;

/// Encode an `0x02 RerollReply`, cutting the message at a character boundary within the limit.
pub fn encode_reply(status: u8, npc_unit_id: u32, outcome: VendorRerollOutcome, message: &str) -> Vec<u8> {
    let mut end = message.len().min(MAX_MESSAGE_BYTES);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = Vec::with_capacity(13 + end);
    out.push(SUB_OP_REROLL_REPLY);
    out.push(status);
    out.extend_from_slice(&npc_unit_id.to_le_bytes());
    out.extend_from_slice(&outcome.item_count.to_le_bytes());
    out.extend_from_slice(&outcome.generation.to_le_bytes());
    out.push(end as u8);
    out.extend_from_slice(&message.as_bytes()[..end]);
    out
}

fn status_of(error: &BridgeError) -> u8 {
    match error {
        BridgeError::Unsupported => STATUS_UNSUPPORTED,
        BridgeError::UnknownUnit(_) => STATUS_UNKNOWN_UNIT,
        BridgeError::InvalidRequest(_) => STATUS_INVALID_REQUEST,
        BridgeError::Denied(_) => STATUS_DENIED,
    }
}

struct VendorRefreshPlugin {
    store: Arc<BuiltinConfigStore>,
    frame: Arc<AtomicU64>,
    last_request: Mutex<BTreeMap<u32, u64>>,
}

impl VendorRefreshPlugin {
    /// Record a request and report whether the player is still cooling down.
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
}

impl ModPlugin for VendorRefreshPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(VENDOR_REFRESH_NAME, "Vendor Refresh", "1.0.0");
        meta.required = false;
        meta.description = "Reroll a vendor's generated stock on request, keeping items sold back to it.".to_owned();
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        if !self.store.is_enabled(ctx.plugin_id().as_str(), VENDOR_REFRESH_NAME) {
            return Ok(());
        }
        let frame = Arc::clone(&self.frame);
        ctx.register_hook::<LifecycleFrameTick, _>(Phase::Before, 0, move |tick| {
            frame.store(tick.frame_index, Ordering::Relaxed);
            HookFlow::Continue
        });
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, sender_id: u32, channel_id: u16, payload: &[u8]) -> ModResult<()> {
        if !self.store.is_enabled(ctx.plugin_id().as_str(), VENDOR_REFRESH_NAME) {
            return Ok(());
        }
        let &[SUB_OP_REQUEST_REROLL, a, b, c, d] = payload else { return Ok(()) };
        let npc_unit_id = u32::from_le_bytes([a, b, c, d]);
        let (status, outcome, message) = if self.rate_limited(sender_id) {
            (STATUS_RATE_LIMITED, VendorRerollOutcome::default(), "wait before rerolling again".to_owned())
        } else {
            match ctx.world_bridge().ok_or(BridgeError::Unsupported).and_then(|bridge| bridge.vendor_reroll(sender_id, npc_unit_id)) {
                Ok(outcome) => (STATUS_OK, outcome, String::new()),
                Err(error) => (status_of(&error), VendorRerollOutcome::default(), error.to_string()),
            }
        };
        if status == STATUS_OK {
            let mut event = serde_json::json!({
                "player_unit_id": sender_id,
                "npc_unit_id": npc_unit_id,
                "item_count": outcome.item_count,
                "generation": outcome.generation,
            });
            ctx.dispatch_json(REROLLED_HOOK, &mut event);
        }
        let reply = encode_reply(status, npc_unit_id, outcome, &message);
        if let Err(error) = ctx.send_mod_message_on_channel(ModNetTarget::Player(sender_id), channel_id, &reply) {
            ctx.log(LogLevel::Warn, &format!("vendor reroll reply to {sender_id} failed: {error}"));
        }
        Ok(())
    }
}

pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(VendorRefreshPlugin { store, frame: Arc::default(), last_request: Mutex::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{
        BuiltinPluginRegistry, HookRegistry, LifecycleFrameTickPayload, ModManager, ModManifest,
        ModNetSender, ModWorldBridge, OutboundModMessage,
    };

    const PLAYER: u32 = 7;
    const NPC: u32 = 55;

    struct MockWorld {
        calls: Mutex<Vec<(u32, u32)>>,
        result: Mutex<Result<VendorRerollOutcome, BridgeError>>,
    }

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

        fn vendor_reroll(&self, player: u32, npc: u32) -> Result<VendorRerollOutcome, BridgeError> {
            self.calls.lock().unwrap().push((player, npc));
            self.result.lock().unwrap().clone()
        }
    }

    struct VecSender(Arc<Mutex<Vec<OutboundModMessage>>>);

    impl ModNetSender for VecSender {
        fn channel_for_mod(&self, _mod_id: &str) -> Option<u16> {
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
        world: Arc<MockWorld>,
        sent: Arc<Mutex<Vec<OutboundModMessage>>>,
    }

    impl Rig {
        fn new(enabled: bool) -> Self {
            let toml = format!("id = 'shop'\nname = 'Shop'\nbuiltin_plugin = '{VENDOR_REFRESH_NAME}'\n[config.vendor-refresh]\nenabled = {enabled}");
            let manifest = ModManifest::parse_toml(&toml).unwrap();
            let store = BuiltinConfigStore::new();
            store.set("shop", manifest.config.clone());
            let hooks = Arc::new(HookRegistry::new());
            let mut manager = ModManager::new(Arc::clone(&hooks));
            manager.set_server_mode(true);
            let mut registry = BuiltinPluginRegistry::new();
            super::super::register_all(&mut registry, &store);
            *manager.builtins_mut() = registry;
            let world = Arc::new(MockWorld {
                calls: Mutex::default(),
                result: Mutex::new(Ok(VendorRerollOutcome { item_count: 12, generation: 3 })),
            });
            let sent = Arc::new(Mutex::new(Vec::new()));
            manager.set_net_sender(Arc::new(VecSender(Arc::clone(&sent))));
            manager.set_world_bridge(Arc::clone(&world) as Arc<dyn ModWorldBridge>);
            manager.register_manifest(manifest, None).unwrap();
            manager.enable_all().unwrap();
            Self { manager, hooks, world, sent }
        }

        fn request(&mut self, payload: &[u8]) {
            self.manager.dispatch_net_message("shop", PLAYER, 1, payload).unwrap();
        }

        fn reroll(&mut self) {
            let mut payload = vec![SUB_OP_REQUEST_REROLL];
            payload.extend_from_slice(&NPC.to_le_bytes());
            self.request(&payload);
        }

        fn tick(&self, frame: u64) {
            self.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: frame, dt_seconds: 0.04 });
        }

        fn replies(&self) -> Vec<Vec<u8>> {
            self.sent.lock().unwrap().iter().map(|m| m.payload.clone()).collect()
        }
    }

    #[test]
    fn a_reroll_request_calls_the_bridge_and_replies_to_the_player() {
        let mut rig = Rig::new(true);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        rig.hooks.register_json(REROLLED_HOOK, "observer", Phase::After, 0, move |event| {
            sink.lock().unwrap().push(event.clone());
            HookFlow::Continue
        });
        rig.reroll();
        assert_eq!(*rig.world.calls.lock().unwrap(), vec![(PLAYER, NPC)]);
        let sent = rig.sent.lock().unwrap();
        assert_eq!((sent.len(), sent[0].target, sent[0].channel_id), (1, ModNetTarget::Player(PLAYER), 1));
        let expected = encode_reply(STATUS_OK, NPC, VendorRerollOutcome { item_count: 12, generation: 3 }, "");
        assert_eq!(sent[0].payload, expected);
        assert_eq!(seen.lock().unwrap()[0]["generation"], 3);
    }

    #[test]
    fn bridge_refusals_map_to_status_codes_and_skip_the_hook() {
        let cases = [
            (BridgeError::Unsupported, STATUS_UNSUPPORTED),
            (BridgeError::UnknownUnit(NPC), STATUS_UNKNOWN_UNIT),
            (BridgeError::InvalidRequest("bad".to_owned()), STATUS_INVALID_REQUEST),
            (BridgeError::Denied("busy".to_owned()), STATUS_DENIED),
        ];
        for (error, status) in cases {
            let mut rig = Rig::new(true);
            let fired = Arc::new(Mutex::new(0));
            let counter = Arc::clone(&fired);
            rig.hooks.register_json(REROLLED_HOOK, "observer", Phase::After, 0, move |_| {
                *counter.lock().unwrap() += 1;
                HookFlow::Continue
            });
            *rig.world.result.lock().unwrap() = Err(error.clone());
            rig.reroll();
            let reply = rig.replies().remove(0);
            assert_eq!((reply[0], reply[1]), (SUB_OP_REROLL_REPLY, status));
            let text = error.to_string();
            assert_eq!(&reply[13..], text.as_bytes());
            assert_eq!(*fired.lock().unwrap(), 0);
        }
    }

    #[test]
    fn a_disabled_builtin_ignores_requests() {
        let mut rig = Rig::new(false);
        rig.reroll();
        assert!(rig.world.calls.lock().unwrap().is_empty() && rig.replies().is_empty());
    }

    #[test]
    fn malformed_frames_are_dropped_without_a_reply() {
        let mut rig = Rig::new(true);
        for payload in [&[][..], &[SUB_OP_REQUEST_REROLL], &[SUB_OP_REQUEST_REROLL, 1, 2, 3], &[SUB_OP_REQUEST_REROLL, 1, 2, 3, 4, 5], &[0x7F, 1, 2, 3, 4], &[SUB_OP_REROLL_REPLY, 1, 2, 3, 4]] {
            rig.request(payload);
        }
        assert!(rig.world.calls.lock().unwrap().is_empty() && rig.replies().is_empty());
    }

    #[test]
    fn requests_are_rate_limited_per_player_until_the_cooldown_passes() {
        let mut rig = Rig::new(true);
        rig.tick(100);
        rig.reroll();
        rig.tick(100 + COOLDOWN_FRAMES - 1);
        rig.reroll();
        assert_eq!(rig.world.calls.lock().unwrap().len(), 1);
        assert_eq!(rig.replies()[1][1], STATUS_RATE_LIMITED);
        rig.tick(100 + COOLDOWN_FRAMES);
        rig.reroll();
        assert_eq!(rig.world.calls.lock().unwrap().len(), 2);
        assert_eq!(rig.replies()[2][1], STATUS_OK);
    }

    #[test]
    fn replies_stay_within_the_size_limit() {
        let long = "é".repeat(400);
        let reply = encode_reply(STATUS_DENIED, NPC, VendorRerollOutcome::default(), &long);
        assert!(reply.len() <= MAX_REPLY_BYTES);
        assert_eq!(usize::from(reply[12]), reply.len() - 13);
        assert!(std::str::from_utf8(&reply[13..]).is_ok());
    }
}
