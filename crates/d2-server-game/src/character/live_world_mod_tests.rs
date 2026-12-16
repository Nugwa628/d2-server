//! The dev menu builtin served by a live world: only the seat that hosts a player-owned game may use it.

use std::sync::{Arc, Mutex};

use d2_mod::{HookRegistry, LifecycleFrameTick, LifecycleFrameTickPayload, ModManager, ModManifest, ModNetSender, ModNetTarget, OutboundModMessage, SessionPolicy};

use super::*;
use crate::{
    builtins::{
        BuiltinConfigStore, register_all,
        dev_menu::{CATALOG_PATH, OP_REPLY, OP_SET_STAT, OP_SPAWN, OP_TRAVEL, STATUS_NOT_HOST, STATUS_OK, STATUS_REFUSED},
    },
    character::live_world::quest_admission_tests::{admit, load, save},
    data_source::DataRoot,
    item::item_save_replenish_tests::installed,
};

const CATALOG: &str = "#devmenu\t4\tabc\t133\nI\tB\thax\t0\t-1\t0\tHand Axe\nL\t1\t0\t0\t0\tRogue Encampment\nL\t3\t0\t0\t0\tCold Plains\n";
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
        std::fs::write(catalog, CATALOG).unwrap();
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

    /// Send `payload` as `peer` and return the reply status.
    fn request(&mut self, world: &mut LiveWorld, peer: Peer, payload: &[u8]) -> u8 {
        self.frame += 100;
        self.hooks.dispatch::<LifecycleFrameTick>(&mut LifecycleFrameTickPayload { frame_index: self.frame, dt_seconds: 0.04 });
        let before = self.sent.lock().unwrap().len();
        let sender = u32::from(peer.identity.0);
        world.with_mod_bridge(Some((peer, None)), |bridge| {
            self.manager.set_world_bridge(bridge);
            self.manager.dispatch_net_message("dev", sender, 1, payload).unwrap();
        });
        let sent = self.sent.lock().unwrap();
        assert_eq!(sent.len(), before + 1);
        let reply = &sent[before].payload;
        assert_eq!((reply[0], reply[1]), (OP_REPLY, payload[0]));
        reply[2]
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

fn stat_points(world: &LiveWorld, peer: Peer) -> Option<i32> {
    let index = world.index(peer).unwrap();
    world.area.st.units.iter().find(|unit| unit.client == Some(index)).and_then(|unit| unit.base_stats().get(&u32::from(STAT_POINTS)).copied())
}

fn area_of(world: &LiveWorld, guid: u32) -> i32 {
    world.dev_host().state.lock().unwrap().players[&guid].area
}

#[test]
#[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
fn the_host_seat_drives_the_live_world_in_single_player_and_lan_games() {
    for policy in [SessionPolicy::SinglePlayer, SessionPolicy::LanHost] {
        let (mut world, host, _) = two_player_world(policy);
        assert_eq!(world.host_seat(), Some(1), "{policy:?}");
        let mut rig = DevRig::new();

        let items = ground_items(&world);
        assert_eq!(rig.request(&mut world, host, &spawn_request()), STATUS_OK, "{policy:?}");
        assert_eq!(ground_items(&world), items + 1, "{policy:?}");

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
