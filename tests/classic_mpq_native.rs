use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::Duration,
};

use d2_gs::{
    d2gs::{Command, GameLogon, Session as Client},
    d2gs_messages::ServerMessage,
    d2r::{
        ClientModEntry, Profile, ProofChallenge, ProofOutcome, ProofPresentation,
        STASH_CAPABILITIES, negotiate_client_with_mods,
    },
};
use d2_server::{
    DataProfile, RuntimeProfile,
    character::{live_world::LiveWorld, native_starter},
    classic_sp::{self, Config, ControlRequest},
    data_source::DataRoot,
    host::StopHandle,
    mods::init_server_mods,
    tcpip::{Preloaded, SessionEnd},
};
use d2_transport::PeerStream;

struct ChannelWriter(mpsc::Sender<String>);

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let s = String::from_utf8_lossy(buf).into_owned();
        let _ = self.0.send(s);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn setup_fixtures() -> Option<(PathBuf, tempfile::TempDir, tempfile::TempDir, PathBuf, String)> {
    let base_mpqs = PathBuf::from(std::env::var_os("D2_CLASSIC_MPQ_DIR")?);
    let patch_mpq = PathBuf::from(std::env::var_os("D2_CLASSIC_PATCH_MPQ")?);
    let warlock_mpq = PathBuf::from(std::env::var_os("D2_CLASSIC_WARLOCK_MPQ")?);
    let mods_dir = PathBuf::from(std::env::var_os("D2_CLASSIC_MODS_DIR")?);
    let mod_id = std::env::var("D2_CLASSIC_MOD_ID").unwrap_or_default();
    if !base_mpqs.is_dir() || !patch_mpq.is_file() || !warlock_mpq.is_file() || !mods_dir.is_dir() {
        eprintln!("skipped: classic MPQ / mod test fixtures not present");
        return None;
    }

    let mod_mpq_dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&patch_mpq, mod_mpq_dir.path().join("Patch_D2.mpq")).unwrap();
        std::os::unix::fs::symlink(&warlock_mpq, mod_mpq_dir.path().join("warlock_overlay.mpq")).unwrap();
    }

    let staged_mods = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("cp")
        .args(["-rL", mods_dir.to_str().unwrap(), staged_mods.path().to_str().unwrap()])
        .status()
        .expect("cp -rL mods");
    assert!(status.success(), "cp -rL failed");
    let deref_mods_dir = staged_mods.path().join("mods");

    Some((base_mpqs, mod_mpq_dir, staged_mods, deref_mods_dir, mod_id))
}

fn write_d2sp_preface(stream: &mut TcpStream, token: &[u8; 32]) -> io::Result<()> {
    let mut preface = [0u8; 38];
    preface[0..4].copy_from_slice(b"D2SP");
    preface[4..6].copy_from_slice(&[1, 0]);
    preface[6..38].copy_from_slice(token);
    stream.write_all(&preface)?;
    stream.flush()
}

fn run_sp_client_session(
    addr: SocketAddr,
    token: &[u8; 32],
    char_name: &str,
    class_id: u8,
    mod_id: &str,
) {
    let mut tcp = TcpStream::connect(addr).expect("connect loopback");
    tcp.set_nodelay(true).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    tcp.set_write_timeout(Some(Duration::from_secs(15))).unwrap();

    write_d2sp_preface(&mut tcp, token).expect("write D2SP preface");

    let profile = Profile::for_data_profile(95032, STASH_CAPABILITIES, DataProfile::D2r34Extended);
    let mut installed_mods = vec![
        ClientModEntry { mod_id: d2_gs::d2r::WIDE_STATES.into(), version: "1.0.0".into() },
        ClientModEntry { mod_id: "player-pages".into(), version: "0.1.0".into() },
        ClientModEntry { mod_id: "vendor-refresh".into(), version: "0.1.0".into() },
        ClientModEntry { mod_id: "belt-refill".into(), version: "0.1.0".into() },
        ClientModEntry { mod_id: "stash-send".into(), version: "0.1.0".into() },
        ClientModEntry { mod_id: "stash-tabs".into(), version: "0.1.0".into() },
    ];
    if !mod_id.is_empty() {
        installed_mods.push(ClientModEntry { mod_id: mod_id.into(), version: "0.1.0".into() });
    }
    let manifest = negotiate_client_with_mods(&mut tcp, profile, &installed_mods)
        .expect("D2RX + ModManifest");
    // Wait for the server's 0xAF greeting, then pause 50ms (> 5ms SO_RCVTIMEO) before sending 0x68.
    let mut greet_peek = [0u8; 2];
    loop {
        let n = tcp.peek(&mut greet_peek).expect("peek 0xAF greeting");
        if n >= 2 {
            assert_eq!(greet_peek[0], 0xAF, "expected 0xAF greeting, got {greet_peek:02x?}");
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    thread::sleep(Duration::from_millis(50));

    let logon = GameLogon {
        game_hash: 0,
        game_token: 1,
        character_class: class_id,
        locale: 0,
        character_name: char_name,
    };
    let mut client = Client::resume_after_proof(
        PeerStream::from(tcp),
        &logon,
        ProofOutcome {
            base_profile: profile,
            manifest_accepted: Some(manifest),
            challenge: ProofChallenge::new(60, [0; 32]),
            presentation: ProofPresentation::new(Vec::new(), Vec::new(), [0; 20]),
        },
    )
    .expect("0xAF + 0x68 join after 50ms pause");

    let manifest = client.mod_manifest().expect("mod manifest negotiated");
    let ids: Vec<&str> = manifest.mods.iter().map(|m| m.mod_id.as_str()).collect();
    assert!(
        !ids.iter().any(|id| id.contains("dev-menu") || id.contains("combat-telemetry")),
        "D2R-only channel leaked into Classic SP manifest: {ids:?}"
    );
    assert!(
        ids.contains(&d2_gs::d2r::WIDE_STATES),
        "expected wide_states in manifest, got: {ids:?}"
    );
    if !mod_id.is_empty() {
        assert!(ids.contains(&mod_id), "expected {mod_id} in manifest, got: {ids:?}");
    }

    let mut raw = Vec::new();
    let mut sent_enter = false;
    let mut saw_load_complete = false;
    for _ in 0..500 {
        let Some(_) = client.next_world_frame(&mut raw).expect("next_world_frame") else {
            break;
        };
        if raw.is_empty() {
            continue;
        }
        match raw[0] {
            0x03 if !sent_enter => {
                client.send(Command::Enter).expect("send 0x6B JoinAct");
                sent_enter = true;
            }
            0x04 => {
                saw_load_complete = true;
                break;
            }
            0xB4 => {
                let msg = ServerMessage::decode(&raw);
                panic!("server refused join with 0xB4 SystemError: {msg:?}");
            }
            _ => {}
        }
    }
    assert!(sent_enter, "never received 0x03 LoadAct");
    assert!(saw_load_complete, "never received 0x04 LoadActComplete");

    // Pause 50ms while in-game to verify idle SO_RCVTIMEO polls do not drop the TCP session.
    thread::sleep(Duration::from_millis(50));
    client.send(Command::Leave).expect("send 0x69 LeaveGame");
    let _ = client.finish_and_drain(Duration::from_secs(5));
}

#[test]
fn classic_mpq_native_loads_tables_world_starters_and_classic_sp_session() {
    let Some((base_mpqs, mod_mpq_dir, _staged_mods, deref_mods_dir, mod_id)) = setup_fixtures() else {
        return;
    };

    let _server_mods = init_server_mods(Some(&deref_mods_dir), false, None).expect("init_server_mods");
    let profile = RuntimeProfile::from_data_profile(DataProfile::D2r34Extended);
    let root = DataRoot::classic_mpq_native(&base_mpqs, Some(mod_mpq_dir.path().to_path_buf()))
        .with_data_profile(DataProfile::D2r34Extended)
        .expect("with_data_profile");
    assert!(root.is_native_d2r());

    // 1. Verify Preloaded + Act 1 Rogue Encampment & Blood Moor DRLG + Warlock & Sorceress starters.
    let preloaded = Preloaded::load_with_profile(&root, profile, true).expect("Preloaded::load_with_profile");
    assert_eq!(preloaded.data_build(), Some(95032));
    let _world = LiveWorld::create_game_with_profile(None, &root, profile, true, 0, false, 0x1234_5678)
        .expect("LiveWorld Act 1 generation");
    let mut source = root.open(true).expect("open root");
    let warlock = native_starter::create(&mut source, "TestLock", 7, false, false, 1, 1).expect("Warlock starter");
    assert!(warlock.len() > 335);
    let sorc = native_starter::create(&mut source, "TestSorc", 1, false, false, 1, 1).expect("Sorceress starter");
    assert!(sorc.len() > 335);
    drop(source);

    // 2. Verify invalid character name rejection (path traversal guard).
    let save_dir = tempfile::tempdir().unwrap();
    let bad_stop = StopHandle::default();
    let mut sink = Vec::new();
    let bad_err = classic_sp::serve(
        Config {
            data_dir: base_mpqs.clone(),
            mod_mpq_dir: Some(mod_mpq_dir.path().to_path_buf()),
            save_dir: save_dir.path().to_path_buf(),
            difficulty: 0,
            expansion: true,
            hardcore: false,
            ladder: false,
            seed: Some(42),
            runtime_profile: profile,
        },
        ControlRequest {
            token: "11".repeat(32),
            character: "../evil".into(),
            class: 7,
            difficulty: Some(0),
            expansion: Some(true),
            hardcore: Some(false),
            ladder: Some(false),
        },
        &bad_stop,
        &mut sink,
    )
    .unwrap_err();
    assert_eq!(bad_err.kind(), io::ErrorKind::InvalidInput);

    // 3. Full SP session: fresh Warlock creation + wrong-token rejection + join + leave + persistence.
    let token_bytes = [0xABu8; 32];
    let token_hex = "ab".repeat(32);
    let run_one = |character: &str, class: u8| {
        let (ev_tx, ev_rx) = mpsc::channel::<String>();
        let stop = StopHandle::default();
        let cfg = Config {
            data_dir: base_mpqs.clone(),
            mod_mpq_dir: Some(mod_mpq_dir.path().to_path_buf()),
            save_dir: save_dir.path().to_path_buf(),
            difficulty: 0,
            expansion: true,
            hardcore: false,
            ladder: false,
            seed: Some(0x55AA_1234),
            runtime_profile: profile,
        };
        let req = ControlRequest {
            token: token_hex.clone(),
            character: character.to_owned(),
            class,
            difficulty: Some(0),
            expansion: Some(true),
            hardcore: Some(false),
            ladder: Some(false),
        };
        let handle = thread::spawn(move || {
            let mut writer = ChannelWriter(ev_tx);
            classic_sp::serve(cfg, req, &stop, &mut writer)
        });

        let line = ev_rx.recv_timeout(Duration::from_secs(60)).expect("listening event");
        let parsed: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON event");
        assert_eq!(parsed["event"], "listening", "unexpected event: {line}");
        let addr: SocketAddr = parsed["addr"].as_str().unwrap().parse().unwrap();
        assert!(addr.ip().is_loopback(), "must bind strictly to loopback: {addr}");

        // Wrong token must close connection immediately without killing the server.
        {
            let mut bad = TcpStream::connect(addr).expect("connect bad client");
            bad.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            write_d2sp_preface(&mut bad, &[0x00u8; 32]).unwrap();
            let mut probe = [0u8; 8];
            let res = bad.read(&mut probe);
            assert!(
                matches!(res, Ok(0) | Err(_)),
                "wrong token should close connection immediately, got {res:?}"
            );
        }

        run_sp_client_session(addr, &token_bytes, character, class, &mod_id);

        let end = handle.join().expect("server thread").expect("classic_sp::serve ok");
        assert_eq!(end, SessionEnd::LastPlayerLeft);
    };

    // Session 1: Create new SP Warlock
    run_one("SpLock", 7);
    let warlock_path = save_dir.path().join("SpLock.d2s");
    let stash_path = save_dir.path().join("SharedStashSoftCoreV2.d2i");
    assert!(warlock_path.is_file(), "SpLock.d2s must be persisted");
    assert!(stash_path.is_file(), "SharedStashSoftCoreV2.d2i must be persisted");
    let persisted = std::fs::read(&warlock_path).unwrap();
    assert!(persisted.len() > 335, "persisted Warlock save len={}", persisted.len());
    assert_eq!(&persisted[0..4], &[0x55, 0xAA, 0x55, 0xAA]);
    assert_eq!(
        u32::from_le_bytes([persisted[4], persisted[5], persisted[6], persisted[7]]),
        d2_save::EXTENDED_VERSION,
        "persisted save must be extended v105"
    );

    // Session 2: Rejoin the persisted SP Warlock from disk
    run_one("SpLock", 7);

    // Session 3: Fresh 335-byte Classic v96 stub -> initialized as Sorceress v105
    let stub_path = save_dir.path().join("StubSorc.d2s");
    let mut stub = vec![0u8; 335];
    stub[0..4].copy_from_slice(&[0x55, 0xAA, 0x55, 0xAA]);
    stub[4..8].copy_from_slice(&96u32.to_le_bytes());
    stub[8..12].copy_from_slice(&335u32.to_le_bytes());
    stub[0x14..0x14 + b"StubSorc".len()].copy_from_slice(b"StubSorc");
    stub[0x28] = 1;
    stub[0x29] = 0x10;
    stub[0x2A] = 0x1E;
    stub[0x2B] = 1;
    std::fs::write(&stub_path, &stub).unwrap();
    run_one("StubSorc", 1);
    let upgraded_stub = std::fs::read(&stub_path).unwrap();
    assert!(upgraded_stub.len() > 335);
    assert_eq!(
        u32::from_le_bytes([upgraded_stub[4], upgraded_stub[5], upgraded_stub[6], upgraded_stub[7]]),
        d2_save::EXTENDED_VERSION
    );
}
