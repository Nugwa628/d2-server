//! The dev menu builtin served by a live world: only the seat that hosts a player-owned game may use it.

use std::sync::{Arc, Mutex};

use d2_mod::{HookRegistry, LifecycleFrameTick, LifecycleFrameTickPayload, ModManager, ModManifest, ModNetSender, ModNetTarget, ModWorldBridge, OutboundModMessage, SessionPolicy};

use super::*;
use crate::{
    builtins::{
        BuiltinConfigStore, register_all,
        dev_menu::{
            ACT_TAB_QUEST_BITS, ACT_TAB_QUEST_WORDS, CATALOG_PATH, MAX_LEVEL, OP_COMPLETE_QUESTS, OP_REPLY, OP_SET_LEVEL, OP_SET_STAT, OP_SPAWN, OP_TRAVEL,
            OP_TRAVEL_UBER, OP_UNLOCK_WAYPOINTS, STATUS_BAD_TARGET, STATUS_NOT_HOST, STATUS_OK, STATUS_REFUSED, bind_dev_menu_host, decode_reply,
        },
    },
    character::live_world::quest_admission_tests::{admit, load, save},
    data_source::DataRoot,
    item::item_save_replenish_tests::installed,
};

fn test_catalog() -> String {
    let x0: Vec<String> = (0..MAX_LEVEL).map(|i| (i * 1000).to_string()).collect();
    format!(
        "#devmenu\t4\tabc\t133\n\
         I\tB\thax\t0\t-1\t0\tHand Axe\n\
         I\tU\thax\t7\t65535\t0\tBroken Unique\n\
         L\t1\t0\t0\t0\tRogue Encampment\n\
         L\t3\t0\t0\t1\tCold Plains\n\
         L\t4\t0\t0\t2\tStony Field\n\
         L\t125\t4\t1\t255\tTrial Arena\n\
         U\t59\t3\t0\tTest Boss\n\
         U\t60\t4\t1\tPortal Boss\n\
         X\t0\t{}\n",
        x0.join("\t")
    )
}
const STAT_POINTS: u16 = 4;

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

/// The real `dev-menu` builtin in a mod manager, fed requests through a live world's bridge.
struct DevRig {
    manager: ModManager,
    hooks: Arc<HookRegistry>,
    sent: Arc<Mutex<Vec<OutboundModMessage>>>,
    frame: u64,
    _dir: tempfile::TempDir,
}

impl DevRig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let catalog = dir.path().join(CATALOG_PATH);
        std::fs::create_dir_all(catalog.parent().unwrap()).unwrap();
        std::fs::write(catalog, test_catalog()).unwrap();
        let manifest = ModManifest::parse_toml("id = 'dev'\nname = 'Dev'\nbuiltin_plugin = 'dev-menu'\n[config.dev-menu]\nenabled = true").unwrap();
        let store = BuiltinConfigStore::new();
        store.set("dev", manifest.config.clone());
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(Arc::clone(&hooks));
        manager.set_server_mode(true);
        register_all(manager.builtins_mut(), &store);
        let sent = Arc::new(Mutex::new(Vec::new()));
        manager.set_net_sender(Arc::new(VecSender(Arc::clone(&sent))));
        manager.register_manifest(manifest, Some(dir.path().to_path_buf())).unwrap();
        manager.enable_all().unwrap();
        Self { manager, hooks, sent, frame: 0, _dir: dir }
    }

    /// Send `payload` as `peer` and return the reply status and message (verifying strictly one reply).
    fn request_reply(&mut self, world: &mut LiveWorld, peer: Peer, payload: &[u8]) -> (u8, String) {
        self.frame += 100;
        self.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: self.frame, dt_seconds: 0.04 });
        let before = self.sent.lock().unwrap().len();
        world.mod_outbox.clear();
        let sender = u32::from(peer.identity.0);
        world.with_mod_bridge(Some((peer, None)), |bridge| {
            self.manager.set_world_bridge(bridge);
            self.manager.dispatch_net_message("dev", sender, 1, payload).unwrap();
        });
        let immediate: Vec<_> = self.sent.lock().unwrap().drain(before..).collect();
        let deferred: Vec<_> = std::mem::take(&mut world.mod_outbox);
        assert_eq!(immediate.len() + deferred.len(), 1, "expected exactly one reply (immediate={}, deferred={})", immediate.len(), deferred.len());
        let msg = immediate.into_iter().chain(deferred).next().unwrap();
        let decoded = decode_reply(&msg.payload).expect("valid OP_REPLY frame");
        assert_eq!(decoded.op, payload[0]);
        (decoded.status, decoded.message)
    }

    /// Send `payload` as `peer` and return the reply status.
    fn request(&mut self, world: &mut LiveWorld, peer: Peer, payload: &[u8]) -> u8 {
        self.request_reply(world, peer, payload).0
    }
}

fn spawn_request() -> Vec<u8> {
    vec![OP_SPAWN, 0, 0, 0]
}

fn travel_request(level: u16) -> Vec<u8> {
    [&[OP_TRAVEL][..], &level.to_le_bytes()].concat()
}

fn stat_request(stat: u16, value: i32) -> Vec<u8> {
    [&[OP_SET_STAT][..], &stat.to_le_bytes(), &value.to_le_bytes()].concat()
}

/// A world of two admitted players, the first (guid 1) admitted before the second (guid 2).
fn two_player_world(policy: SessionPolicy) -> (LiveWorld, Peer, Peer) {
    let (_, tables) = installed();
    let host = load(&tables, "Host", &save(&tables, "Host", b"JM\0\0"), 1).1;
    let guest = load(&tables, "Guest", &save(&tables, "Guest", b"JM\0\0"), 2).1;
    let data = std::path::PathBuf::from(std::env::var_os("D2_SERVER_TEST_DATA").unwrap());
    let mut world = LiveWorld::create(&DataRoot::legacy(&data), &host, 1).unwrap();
    world.set_session_policy(policy);
    let host_peer = admit(&mut world, &host);
    let guest_peer = admit(&mut world, &guest);
    (world, host_peer, guest_peer)
}

fn ground_items(world: &LiveWorld) -> usize {
    world.area.st.loot.as_ref().unwrap().items.len()
}

fn carried_items(world: &LiveWorld, peer: Peer) -> usize {
    let index = world.index(peer).unwrap();
    world.area.st.loot.as_ref().unwrap().inventories.iter().find(|inv| inv.client == index).map_or(0, |inv| inv.items.len())
}

fn stat_points(world: &LiveWorld, peer: Peer) -> Option<i32> {
    let index = world.index(peer).unwrap();
    world.area.st.units.iter().find(|unit| unit.client == Some(index)).and_then(|unit| unit.base_stats().get(&u32::from(STAT_POINTS)).copied())
}

fn area_of(world: &LiveWorld, guid: u32) -> i32 {
    world.dev_host().inner.state.lock().unwrap().players[&guid].area
}

struct PolicyBridge(SessionPolicy);

impl ModWorldBridge for PolicyBridge {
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

#[test]
fn deferred_dev_host_queues_ops_without_duplicate_replies_and_uses_live_max_level() {
    let mut rig = DevRig::new();
    rig.manager.set_world_bridge(Arc::new(PolicyBridge(SessionPolicy::SinglePlayer)));
    let players = BTreeMap::from([(
        1u32,
        PlayerProgress { class: 0, level: 1, experience: 0, area: 1, max_level: 5 },
    )]);
    let host = Arc::new(DeferredDevHost::new(Some(1), players));
    assert!(host.defers_reply());

    let mut dispatch = |sender: u32, payload: &[u8]| {
        rig.frame += 100;
        rig.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: rig.frame, dt_seconds: 0.04 });
        let _bound = bind_dev_menu_host(Arc::clone(&host) as Arc<dyn DevMenuHost>);
        rig.manager.dispatch_net_message("dev", sender, 7, payload).unwrap();
    };

    // Accepted verbs emit zero immediate replies and capture channel + opcode + rich label metadata.
    dispatch(1, &[OP_UNLOCK_WAYPOINTS]);
    dispatch(1, &[OP_COMPLETE_QUESTS]);
    dispatch(1, &[OP_TRAVEL_UBER, 0, 0]);
    dispatch(1, &[OP_TRAVEL_UBER, 1, 0]);
    dispatch(1, &travel_request(125));
    dispatch(1, &[OP_SET_LEVEL, 5]);
    assert!(rig.sent.lock().unwrap().is_empty(), "deferred host must suppress immediate builtin replies");

    let pending = host.take_pending();
    assert_eq!(pending.len(), 6);
    assert_eq!(pending[0].request.as_ref().map(|m| (m.channel, m.request_op)), Some((7, OP_UNLOCK_WAYPOINTS)));
    assert_eq!(pending[0].op, DevOp::UnlockWaypoints { player: 1, waypoints: vec![0, 1, 2] });
    assert_eq!(pending[1].request.as_ref().map(|m| (m.channel, m.request_op)), Some((7, OP_COMPLETE_QUESTS)));
    assert_eq!(pending[1].op, DevOp::CompleteQuests { player: 1 });
    assert_eq!(
        pending[2].request.as_ref().map(|m| (m.channel, m.request_op, m.label.as_str())),
        Some((7, OP_TRAVEL_UBER, "arrived in Cold Plains, right before Test Boss: its entrance is in this area"))
    );
    assert_eq!(pending[2].op, DevOp::Travel { player: 1, level: 3 });
    assert_eq!(
        pending[3].request.as_ref().map(|m| (m.channel, m.request_op, m.label.as_str())),
        Some((7, OP_TRAVEL_UBER, "arrived in Stony Field, right before Portal Boss: its red portal is in this area"))
    );
    assert_eq!(pending[3].op, DevOp::Travel { player: 1, level: 4 });
    assert_eq!(
        pending[4].request.as_ref().map(|m| (m.channel, m.request_op, m.label.as_str())),
        Some((7, OP_TRAVEL, "travelled to Trial Arena (map only: the fight needs its normal summon)"))
    );
    assert_eq!(pending[4].op, DevOp::Travel { player: 1, level: 125 });
    assert_eq!(pending[5].request.as_ref().map(|m| (m.channel, m.request_op)), Some((7, OP_SET_LEVEL)));
    assert_eq!(pending[5].op, DevOp::Experience { player: 1, experience: 4000 });

    // Refusals (level above live max_level, or non-host) reply immediately and queue nothing.
    dispatch(1, &[OP_SET_LEVEL, 6]);
    dispatch(2, &[OP_UNLOCK_WAYPOINTS]);
    assert!(host.take_pending().is_empty());
    let sent = rig.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!((sent[0].payload[0], sent[0].payload[1], sent[0].payload[2]), (OP_REPLY, OP_SET_LEVEL, STATUS_BAD_TARGET));
    assert_eq!((sent[1].payload[0], sent[1].payload[1], sent[1].payload[2]), (OP_REPLY, OP_UNLOCK_WAYPOINTS, STATUS_NOT_HOST));
}

#[test]
fn dev_complete_quest_record_sets_completed_and_grayed_and_clears_steps() {
    let mut record = [0u16; 48];
    let stale_bits = (1u16 << qs::REWARD_AWAITS) | (1u16 << qs::JUST_COMPLETED) | (1u16 << qs::CANNOT_COMPLETE);
    record[usize::from(real::DEN)] = (1 << qs::STEP2) | (1 << qs::STEP5) | stale_bits;
    record[usize::from(real::EVE)] = (1 << qs::STEP11) | stale_bits;
    record[usize::from(real::RESPEC)] = 0x0001;

    dev_complete_quest_record(&mut record, true);
    let expected = (1u16 << qs::COMPLETED) | (1u16 << qs::BOX_GRAYED);
    for &word in COMPLETE_QUEST_WORDS_CLASSIC.iter().chain(COMPLETE_QUEST_WORDS_EXPANSION) {
        let value = record[usize::from(word)];
        assert_eq!(value & expected, expected, "word {word}");
        assert_eq!(value & 0x0ffc, 0, "step bits 2..=11 cleared on word {word}");
        assert_eq!(value & stale_bits, 0, "stale reward/just-completed/cannot-complete bits cleared on word {word}");
    }
    assert_eq!(record[usize::from(real::RESPEC)], 0x0001);

    let mut classic = [0u16; 48];
    classic[usize::from(real::TERRORS_END)] = stale_bits;
    dev_complete_quest_record(&mut classic, false);
    assert_eq!(classic[usize::from(real::TERRORS_END)], expected);
    assert_eq!(classic[usize::from(real::ABLE_ACT5)], 0);
    assert_eq!(classic[usize::from(real::SIEGE)], 0);
    assert_eq!(classic[usize::from(real::EVE)], 0);
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn the_host_seat_drives_the_live_world_in_single_player_and_lan_games() {
    for policy in [SessionPolicy::SinglePlayer, SessionPolicy::LanHost] {
        let (mut world, host, _) = two_player_world(policy);
        assert_eq!(world.host_seat(), Some(1), "{policy:?}");
        let mut rig = DevRig::new();

        let items = ground_items(&world);
        let carried_before = carried_items(&world, host);
        assert_eq!(rig.request(&mut world, host, &spawn_request()), STATUS_OK, "{policy:?}");
        assert_eq!(ground_items(&world), items, "{policy:?}");
        assert_eq!(carried_items(&world, host), carried_before + 1, "{policy:?}");

        assert_eq!(rig.request(&mut world, host, &stat_request(STAT_POINTS, 9)), STATUS_OK, "{policy:?}");
        assert_eq!(stat_points(&world, host), Some(9), "{policy:?}");

        assert_eq!(area_of(&world, 1), 1);
        assert_eq!(rig.request(&mut world, host, &travel_request(3)), STATUS_OK, "{policy:?}");
        assert_eq!(area_of(&world, 1), 3, "{policy:?}");
    }
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn a_second_client_is_refused_and_changes_nothing() {
    for policy in [SessionPolicy::SinglePlayer, SessionPolicy::LanHost] {
        let (mut world, host, guest) = two_player_world(policy);
        let mut rig = DevRig::new();
        let items = ground_items(&world);
        let guest_points = stat_points(&world, guest);
        for payload in [spawn_request(), stat_request(STAT_POINTS, 9), travel_request(3)] {
            assert_eq!(rig.request(&mut world, guest, &payload), STATUS_NOT_HOST, "{policy:?} {payload:?}");
        }
        assert_eq!((ground_items(&world), stat_points(&world, guest), area_of(&world, 2)), (items, guest_points, 1), "{policy:?}");
        assert_eq!(rig.request(&mut world, host, &spawn_request()), STATUS_OK, "{policy:?}");
    }
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn a_server_managed_game_has_no_host_and_refuses_everyone() {
    let (mut world, first, second) = two_player_world(SessionPolicy::ServerManaged);
    assert_eq!(world.host_seat(), None);
    let mut rig = DevRig::new();
    let items = ground_items(&world);
    for peer in [first, second] {
        for payload in [spawn_request(), stat_request(STAT_POINTS, 9), travel_request(3)] {
            assert_eq!(rig.request(&mut world, peer, &payload), STATUS_REFUSED, "{payload:?}");
        }
    }
    assert_eq!((ground_items(&world), world.host_seat()), (items, None));
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn the_host_seat_is_bound_once_and_cleared_when_the_policy_stops_being_player_owned() {
    let (mut world, _, _) = two_player_world(SessionPolicy::LanHost);
    assert_eq!(world.host_seat(), Some(1));
    world.set_session_policy(SessionPolicy::ServerManaged);
    assert_eq!(world.host_seat(), None);
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn unlock_waypoints_complete_quests_and_deferred_failures_sync_and_persist() {
    let (mut world, host, _) = two_player_world(SessionPolicy::SinglePlayer);
    let mut rig = DevRig::new();
    let _ = world.flush(host, false);

    // Deferred execution failure returns STATUS_REFUSED with no duplicate reply.
    let (status, msg) = rig.request_reply(&mut world, host, &[OP_SPAWN, 0, 1, 0]);
    assert_eq!(status, STATUS_REFUSED, "broken unique row must refuse authoritatively: {msg}");
    assert!(!msg.is_empty());

    // UnlockWaypoints updates live waypoints, act tabs, sends 0x28 + 0x52, and marks all-difficulty save fields.
    let (status, msg) = rig.request_reply(&mut world, host, &[OP_UNLOCK_WAYPOINTS]);
    assert_eq!(status, STATUS_OK, "{msg}");
    assert!(msg.contains("Unlocked all"), "{msg}");
    let packets = world.flush(host, false);
    assert!(packets.iter().any(|p| p.first() == Some(&0x28)), "expected 0x28 QuestInfo");
    assert!(packets.iter().any(|p| p.first() == Some(&0x52)), "expected 0x52 QuestLog");
    let save = world.save_state(host);
    let wp_all = save.waypoints_all_difficulties.expect("all-difficulty waypoints set");
    assert_eq!(wp_all[0], 0x0102);
    assert_eq!(wp_all[1] & 0x0007, 0x0007);
    assert!(save.unlock_act_tabs_all_difficulties);
    let tab_mask = ACT_TAB_QUEST_BITS.iter().fold(0u16, |acc, &b| acc | (1u16 << b));
    let active_quests = save.quests.expect("active quests").1;
    for &word in &ACT_TAB_QUEST_WORDS {
        assert_eq!(active_quests[usize::from(word)] & tab_mask, tab_mask);
    }

    // CompleteQuests updates active difficulty quests and progression, sending 0x28 + 0x52.
    let (status, msg) = rig.request_reply(&mut world, host, &[OP_COMPLETE_QUESTS]);
    assert_eq!(status, STATUS_OK, "{msg}");
    assert_eq!(msg, "Completed quests for this difficulty.");
    let packets = world.flush(host, false);
    assert!(packets.iter().any(|p| p.first() == Some(&0x28)), "expected 0x28 QuestInfo");
    assert!(packets.iter().any(|p| p.first() == Some(&0x52)), "expected 0x52 QuestLog");
    let save = world.save_state(host);
    assert_eq!(save.progression, 5);
    let active_quests = save.quests.expect("active quests").1;
    assert_eq!(active_quests[usize::from(real::DEN)] & tab_mask, tab_mask);
    assert_eq!(active_quests[usize::from(real::EVE)] & tab_mask, tab_mask);
}
