//! Loopback tests of the live driver against a scripted hub on a real `d2-node/1` endpoint.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use d2_link::control::{
    ControlFrame, GameOpen, HeartbeatAck, HeartbeatVerdict, HeartbeatVerdictKind, PunchHint,
    SaveOutcome, SaveReceipt, SaveRejectReason, SeatClaimVerdict, SeatOffer, SeatTakeVerdict,
    Welcome, WelcomeVerdict, WelcomeVerdictKind,
};
use d2_link::streams::SaveReason;
use d2_link::{
    AuditChainVerifier, AuditEvent, AuditEventKind, MAX_JOURNAL_LEN, SaveGroup, SeatRecord,
    read_control_frame, write_control_frame,
};
use d2_tickets::{
    KeyState, SigningKeyPair, TICKET_TTL_MS, TicketBody, encode_character_name, encode_node_id,
    identity_ref_from_user_hash, nonce_hash,
};
use d2_transport::ServerTrust;
use d2_transport::quic::{
    ALPN_GS, ALPN_PING, ECHO_DEFAULT_MAX_AGE_SECS, ECHO_DEFAULT_MAX_FUTURE_SKEW_SECS, Identity,
    LINK_SUPERSEDED_ERROR_CODE, NodeCertAllowlist, PUNCH_PACKET_LEN, PunchDirection, QuicConn,
    QuicEndpoint, QuicStream, ServerEndpointConfig, encode_punch_packet, verify_echo_attestation,
    verify_punch_packet,
};
use d2_transport::udp::canonical_addr;
use sha2::{Digest, Sha256};

use super::tests::owner;
use super::{ExitReason, LinkBackend, LinkConfig, LinkSignal, LinkTarget, SeatImage, TargetGame};

pub(in crate::realm) const WAIT: Duration = Duration::from_secs(10);
pub(in crate::realm) const USER_HASH: [u8; 32] = [0x55; 32];
pub(in crate::realm) const MANIFEST: [u8; 32] = [0x33; 32];
pub(in crate::realm) const GAME: u64 = 100;

pub(in crate::realm) fn unix_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

pub(in crate::realm) struct Hub {
    _endpoint: std::sync::Arc<QuicEndpoint>,
    listener: d2_transport::quic::QuicListener,
    addr: SocketAddr,
    pub(in crate::realm) identity: Identity,
}

pub(in crate::realm) fn hub_for(node: &Identity) -> Hub {
    let identity = Identity::generate_self_signed(&["hub.test".to_owned()]).unwrap();
    let allowlist = NodeCertAllowlist::from_fingerprints([node.fingerprint()]);
    let config =
        ServerEndpointConfig::node("127.0.0.1:0".parse().unwrap(), identity.clone(), allowlist);
    let (endpoint, listener) = QuicEndpoint::server(config).unwrap();
    let addr = endpoint.local_addr().unwrap();
    Hub {
        _endpoint: endpoint,
        listener,
        addr,
        identity,
    }
}

pub(in crate::realm) fn start_node(hub: &Hub, node: &Identity) -> LinkBackend {
    start_node_for(hub, node, 1)
}

/// A node that takes the client editions in `edition_mask`.
pub(in crate::realm) fn start_node_for(hub: &Hub, node: &Identity, edition_mask: u16) -> LinkBackend {
    let cfg = LinkConfig {
        node_id: "node-a".into(),
        build: "live-test".into(),
        protocol: 1,
        data_hash: [1; 32],
        manifest: MANIFEST,
        edition_mask,
        max_seats: 8,
        endpoint: d2_realm::GsEndpoint {
            player_hosted: false,
            candidates: vec!["127.0.0.1:4000".parse().unwrap()],
            node_cert_sha256: node.fingerprint(),
        },
        boot_id: [9; 16],
        gsid: 7,
        local_hub: true,
    };
    let trust = ServerTrust::Pinned {
        fingerprint: hub.identity.fingerprint(),
    };
    let target = LinkTarget::standalone(vec![hub.addr], trust, node.clone()).unwrap();
    LinkBackend::start(cfg, target).unwrap()
}

/// The hub's end of one connection: it answers heartbeats on its own while waiting for another frame.
pub(in crate::realm) struct HubConn {
    pub(in crate::realm) conn: QuicConn,
    control: QuicStream,
}

impl HubConn {
    pub(in crate::realm) fn accept(hub: &Hub) -> (Self, d2_link::control::Hello) {
        let conn = hub.listener.accept_conn().unwrap();
        let mut control = conn.accept_bi().unwrap();
        let ControlFrame::Hello(hello) = read_control_frame(&mut control).unwrap() else {
            panic!("not a hello")
        };
        (Self { conn, control }, hello)
    }

    pub(in crate::realm) fn send(&mut self, frame: &ControlFrame) {
        write_control_frame(&mut self.control, frame).unwrap();
    }

    /// Welcomes a node, and one that comes back with the seats it held.
    pub(in crate::realm) fn welcome(&mut self, hello: &d2_link::control::Hello, gen_: u64) {
        let kept = |held: &d2_link::control::HeldLease| WelcomeVerdict { lease_id: held.lease_id, verdict: WelcomeVerdictKind::Kept };
        let welcome = Welcome {
            hello_nonce: hello.hello_nonce,
            attempt_no: hello.attempt_no,
            gen_,
            incarnation: [0x44; 16],
            hub_unix_ms: unix_ms(),
            heartbeat_ms: 2_000,
            ttl_ms: 10_000,
            margin_ms: 2_000,
            keys: vec![signer().public_entry(KeyState::Active)],
            verdicts: hello.held.iter().map(kept).collect(),
            observed_addr: None,
        };
        let active_key_id = signer().public_entry(KeyState::Active).key_id;
        self.send(&ControlFrame::Welcome(welcome));
        self.conn.promote_authenticated_node().unwrap();
        // The node acknowledges the welcome's active key before anything else.
        assert!(matches!(read_control_frame(&mut self.control).unwrap(), ControlFrame::KeysAck { active_key_id: acked } if acked == active_key_id));
    }

    pub(in crate::realm) fn next_raw(&mut self) -> ControlFrame {
        read_control_frame(&mut self.control).unwrap()
    }

    pub(in crate::realm) fn ack(&mut self, hb: &d2_link::control::Heartbeat) {
        let verdicts = hb
            .seats
            .iter()
            .map(|s| HeartbeatVerdict {
                lease_id: s.lease_id,
                verdict: HeartbeatVerdictKind::Renewed,
            })
            .collect();
        self.send(&ControlFrame::HeartbeatAck(HeartbeatAck {
            hb_seq: hb.hb_seq,
            hub_unix_ms: unix_ms(),
            granted_ttl_ms: 10_000,
            verdicts,
            observed_addr: None,
        }));
    }

    /// The next frame that is not a heartbeat; heartbeats are acked renewed.
    pub(in crate::realm) fn next(&mut self) -> ControlFrame {
        loop {
            match read_control_frame(&mut self.control).unwrap() {
                ControlFrame::Heartbeat(hb) => self.ack(&hb),
                other => return other,
            }
        }
    }

    /// Why the node closed the connection; until then it sends nothing but heartbeats.
    pub(in crate::realm) fn closed(&mut self) -> String {
        loop {
            match read_control_frame(&mut self.control) {
                Ok(ControlFrame::Heartbeat(_)) => {}
                Ok(other) => panic!("the node sent {other:?}"),
                Err(error) => return error.to_string(),
            }
        }
    }

    /// The first heartbeat after the welcome, acked: it unfences the node.
    pub(in crate::realm) fn ack_first_heartbeat(&mut self) {
        let ControlFrame::Heartbeat(hb) = read_control_frame(&mut self.control).unwrap() else {
            panic!("not a heartbeat")
        };
        self.ack(&hb);
    }

    pub(in crate::realm) fn send_uni(&self, bytes: &[u8]) {
        let mut stream = self.conn.open_uni(WAIT).unwrap();
        stream.write_all(bytes).unwrap();
        stream.finish_and_drain(WAIT).unwrap();
    }
}

pub(in crate::realm) fn signer() -> SigningKeyPair {
    SigningKeyPair::from_seed(1, &[1; 32])
}

pub(in crate::realm) fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub(in crate::realm) fn wait_unfenced(node: &LinkBackend) {
    let unfenced = node
        .shared()
        .wait_for(WAIT, |core| core.fence_guard().then_some(()));
    assert!(
        unfenced.is_some(),
        "the first heartbeat ack never unfenced the node"
    );
}

#[test]
fn the_node_dials_over_mtls_links_heartbeats_and_runs_a_seat_from_offer_to_a_committed_group() {
    let node_identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let hub = hub_for(&node_identity);
    let node = start_node(&hub, &node_identity);

    let (mut conn, hello) = HubConn::accept(&hub);
    assert_eq!(
        (
            hello.node_id.as_str(),
            hello.resume_gen,
            hello.attempt_no,
            hello.boot_id
        ),
        ("node-a", 0, 1, [9; 16])
    );
    assert_eq!(hello.endpoint.node_cert_sha256, node_identity.fingerprint());
    conn.welcome(&hello, 1);
    assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { games } if games.is_empty()));
    conn.ack_first_heartbeat();
    wait_unfenced(&node);
    assert!(node.rtt().is_some() || node.state() == super::LinkState::Linked);

    // A game, then the offer (control frame + D2SR uni stream) the hub would send for a join.
    let open = GameOpen {
        game_uid: GAME,
        local_id: 1,
        mgen: 0,
        name: "g".into(),
        difficulty: 0,
        game_flags: 1,
        creator_level: 1,
        level_difference: 0,
        max_players: 8,
    };
    node.open_game(open, [0; 32]).unwrap();
    assert!(matches!(conn.next(), ControlFrame::GameOpen(g) if g.game_uid == GAME));

    let hub_now = unix_ms();
    let nonce = [7u8; 16];
    let identity_ref = identity_ref_from_user_hash(&USER_HASH);
    let body = TicketBody {
        hardcore: false,
        ladder: false,
        edition: 1,
        issued_ms: hub_now,
        ttl_ms: TICKET_TTL_MS,
        nonce,
        lease_id: 1,
        lease_epoch: 1,
        node_id: encode_node_id("node-a").unwrap(),
        node_cert_sha256: node_identity.fingerprint(),
        gsid: 7,
        game_uid: GAME,
        request_id: 5,
        account_ref: [1; 16],
        character: encode_character_name("Hero").unwrap(),
        mod_manifest_sha256: MANIFEST,
        incarnation: [0x44; 16],
        identity_ref,
        dev_menu: false,
    };
    let ticket = signer().sign(&body).unwrap().to_vec();
    conn.send(&ControlFrame::SeatOffer(SeatOffer {
        lease_id: 1,
        lease_epoch: 1,
        game_uid: GAME,
        request_id: 5,
        offer_expires_hub_ms: hub_now + 30_000,
        account_ref: [1; 16],
        identity_ref,
        account: "Acct1".into(),
        character: "Hero".into(),
        edition: 1,
        mode_flags: 0,
        requires_stash: false,
        ticket_nonce_hash: nonce_hash(&nonce),
    }));
    let image = vec![0xEE; 32];
    let record = SeatRecord {
        lease_id: 1,
        lease_epoch: 1,
        game_uid: GAME,
        char_rev: 10,
        char_sha256: sha(&image),
        char_image: image.clone(),
        stash: None,
    };
    conn.send_uni(&record.encode().unwrap());
    assert!(matches!(
        conn.next(),
        ControlFrame::SeatOfferAck {
            lease_id: 1,
            ok: true,
            ..
        }
    ));

    // The admission thread blocks on the claim; the hub answers claim, then take.
    let target = TargetGame {
        game_uid: GAME,
        edition: 1,
        hardcore: false,
        ladder: false,
    };
    let admission = {
        let node = node.clone();
        std::thread::spawn(move || {
            let grant = node.claim_ticket(&ticket, target, WAIT).unwrap();
            node.verify_stage_b(1, 1, MANIFEST, owner(USER_HASH, 0), 0)
                .unwrap();
            node.take_seat(1, 1, owner(USER_HASH, 0), MANIFEST).unwrap();
            (grant, node.attach_seat(GAME, 1, 1).unwrap())
        })
    };
    let ControlFrame::SeatClaim {
        attempt_id,
        nonce: claimed,
        ..
    } = conn.next()
    else {
        panic!("no claim")
    };
    assert_eq!(claimed, nonce);
    conn.send(&ControlFrame::SeatClaimAck {
        lease_id: 1,
        lease_epoch: 1,
        attempt_id,
        verdict: SeatClaimVerdict::Admitting,
    });
    let ControlFrame::SeatTake {
        attempt_id: taken, ..
    } = conn.next()
    else {
        panic!("no take")
    };
    assert_eq!(taken, attempt_id);
    conn.send(&ControlFrame::SeatTakeAck {
        lease_id: 1,
        lease_epoch: 1,
        attempt_id,
        verdict: SeatTakeVerdict::Active,
    });
    let (grant, mgen) = admission.join().unwrap();
    assert_eq!((grant.lease_id, mgen), (1, 1));

    // A capture goes out on a D2SG uni stream; the hub decodes it and commits.
    let group_id = node
        .capture(
            GAME,
            SaveReason::Periodic,
            vec![SeatImage {
                lease_id: 1,
                char_image: vec![1, 2, 3],
                stash_image: None,
                sale: None,
            }],
        )
        .unwrap();
    let mut stream = conn.conn.accept_uni_timeout(WAIT).unwrap();
    let bytes = stream
        .read_to_end(d2_link::MAX_SAVE_GROUP_LEN, WAIT)
        .unwrap();
    let group = SaveGroup::decode(&bytes, |_| Ok(false)).unwrap();
    assert_eq!(
        (
            group.group_id,
            group.game_uid,
            group.group_seq,
            group.prev_group_id
        ),
        (group_id, GAME, 1, [0; 16])
    );
    assert_eq!(group.seats[0].base_char_rev, 10);
    conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
        group_id,
        outcome: SaveOutcome::Committed,
        reject_reason: SaveRejectReason::None,
        revisions: Vec::new(),
    }));
    let drained = node.shared().wait_for(WAIT, |core| {
        core.queued_group_ids(GAME).is_empty().then_some(())
    });
    assert!(drained.is_some(), "the committed receipt pops the head");
    assert!(node.game_view(GAME).is_some());
}

#[test]
fn a_superseded_close_on_the_welcomed_connection_exits_75() {
    let node_identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let hub = hub_for(&node_identity);
    let node = start_node(&hub, &node_identity);
    let (mut conn, hello) = HubConn::accept(&hub);
    conn.welcome(&hello, 1);
    assert!(matches!(conn.next(), ControlFrame::GamesSnapshot { .. }));
    conn.conn.close(LINK_SUPERSEDED_ERROR_CODE, b"superseded");

    let mut exit = None;
    for _ in 0..50 {
        for signal in node.wait_signals(Duration::from_millis(200)) {
            if let LinkSignal::Exit(reason) = signal {
                exit = Some(reason);
            }
        }
        if exit.is_some() {
            break;
        }
    }
    assert_eq!(exit, Some(ExitReason::Superseded));
    assert_eq!(node.exit_reason().map(|r| r.code()), Some(75));
}

#[test]
fn a_dropped_link_is_redialed_with_the_adopted_generation() {
    let node_identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let hub = hub_for(&node_identity);
    let node = start_node(&hub, &node_identity);
    let (mut conn, hello) = HubConn::accept(&hub);
    conn.welcome(&hello, 41);
    assert!(matches!(conn.next(), ControlFrame::GamesSnapshot { .. }));
    conn.conn.close(u32::from_be_bytes(*b"LBYE"), b"bye");

    let (mut conn, again) = HubConn::accept(&hub);
    assert_eq!(
        (again.resume_gen, again.boot_id, again.attempt_no),
        (41, [9; 16], 2)
    );
    assert_ne!(again.hello_nonce, hello.hello_nonce);
    conn.welcome(&again, 42);
    assert!(matches!(conn.next(), ControlFrame::GamesSnapshot { .. }));
    assert!(node.exit_reason().is_none());
}

#[test]
fn link_backend_load_pair_accepts_extended_version_save_and_stash() {
    use crate::realm::backend::{LoadedStash, RealmBackend};

    let node_identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let hub = hub_for(&node_identity);
    let mut node = start_node(&hub, &node_identity);
    let (mut conn, hello) = HubConn::accept(&hub);
    conn.welcome(&hello, 1);
    assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { .. }));
    conn.ack_first_heartbeat();
    wait_unfenced(&node);

    let open = GameOpen {
        game_uid: GAME,
        local_id: 1,
        mgen: 0,
        name: "ext".into(),
        difficulty: 0,
        game_flags: 1,
        creator_level: 1,
        level_difference: 0,
        max_players: 8,
    };
    node.open_game(open, [0; 32]).unwrap();
    assert!(matches!(conn.next(), ControlFrame::GameOpen(g) if g.game_uid == GAME));

    let hub_now = unix_ms();
    let nonce = [9u8; 16];
    let identity_ref = identity_ref_from_user_hash(&USER_HASH);
    let body = TicketBody {
        hardcore: false,
        ladder: false,
        edition: d2_save::d2r::game_version::EXPANSION,
        issued_ms: hub_now,
        ttl_ms: TICKET_TTL_MS,
        nonce,
        lease_id: 1,
        lease_epoch: 1,
        node_id: encode_node_id("node-a").unwrap(),
        node_cert_sha256: node_identity.fingerprint(),
        gsid: 7,
        game_uid: GAME,
        request_id: 5,
        account_ref: [1; 16],
        character: encode_character_name("Hero").unwrap(),
        mod_manifest_sha256: MANIFEST,
        incarnation: [0x44; 16],
        identity_ref,
        dev_menu: false,
    };
    let ticket = signer().sign(&body).unwrap().to_vec();
    conn.send(&ControlFrame::SeatOffer(SeatOffer {
        lease_id: 1,
        lease_epoch: 1,
        game_uid: GAME,
        request_id: 5,
        offer_expires_hub_ms: hub_now + 30_000,
        account_ref: [1; 16],
        identity_ref,
        account: "Acct1".into(),
        character: "Hero".into(),
        edition: d2_save::d2r::game_version::EXPANSION,
        mode_flags: 0,
        requires_stash: true,
        ticket_nonce_hash: nonce_hash(&nonce),
    }));
    let mut char_image = vec![0; 403];
    char_image[4..8].copy_from_slice(&d2_save::d2r::EXTENDED_VERSION.to_le_bytes());
    char_image[0x14] = 0x20;
    char_image[0xF8] = d2_save::d2r::game_version::EXPANSION;
    let stash_bytes = d2_save::stash::Stash::empty_extended_bytes();
    let record = SeatRecord {
        lease_id: 1,
        lease_epoch: 1,
        game_uid: GAME,
        char_rev: 12,
        char_sha256: sha(&char_image),
        char_image: char_image.clone(),
        stash: Some((4, sha(&stash_bytes), stash_bytes.clone())),
    };
    conn.send_uni(&record.encode().unwrap());
    assert!(matches!(
        conn.next(),
        ControlFrame::SeatOfferAck { lease_id: 1, ok: true, .. }
    ));

    let target = TargetGame {
        game_uid: GAME,
        edition: d2_save::d2r::game_version::EXPANSION,
        hardcore: false,
        ladder: false,
    };
    let claim = {
        let node = node.clone();
        std::thread::spawn(move || node.claim_ticket(&ticket, target, WAIT).unwrap())
    };
    let ControlFrame::SeatClaim { attempt_id, .. } = conn.next() else {
        panic!("no claim")
    };
    conn.send(&ControlFrame::SeatClaimAck {
        lease_id: 1,
        lease_epoch: 1,
        attempt_id,
        verdict: SeatClaimVerdict::Admitting,
    });
    assert_eq!(claim.join().unwrap().lease_id, 1);

    let loaded = node.load_pair(b"Acct1", b"Hero", 12, &char_image).unwrap();
    assert_eq!(loaded, Some(LoadedStash { version: 4, bytes: stash_bytes }));
    assert_eq!(node.load_pair(b"Acct1", b"Hero", 11, &char_image).unwrap(), None);
    let mut wrong_version = char_image.clone();
    wrong_version[4..8].copy_from_slice(&d2_save::d2r::DEFAULT_VERSION.to_le_bytes());
    assert_eq!(node.load_pair(b"Acct1", b"Hero", 12, &wrong_version).unwrap(), None);
}

#[test]
fn live_d2jr_audit_chain_delivers_sequentially_and_publish_heartbeat_preserves_observed_addr() {
    use crate::realm::backend::RealmBackend;

    let node_identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let hub = hub_for(&node_identity);
    let mut node = start_node(&hub, &node_identity);
    let static_endpoint_bytes = d2_realm::encode_gs_endpoint(&d2_realm::GsEndpoint {
        player_hosted: false,
        candidates: vec!["127.0.0.1:4000".parse().unwrap()],
        node_cert_sha256: node_identity.fingerprint(),
    })
    .unwrap();

    let (mut conn, hello) = HubConn::accept(&hub);
    let wan_addr: SocketAddr = "203.0.113.77:4000".parse().unwrap();
    let welcome = Welcome {
        hello_nonce: hello.hello_nonce,
        attempt_no: hello.attempt_no,
        gen_: 1,
        incarnation: [0x44; 16],
        hub_unix_ms: unix_ms(),
        heartbeat_ms: 2_000,
        ttl_ms: 10_000,
        margin_ms: 2_000,
        keys: vec![signer().public_entry(KeyState::Active)],
        verdicts: Vec::new(),
        observed_addr: Some(wan_addr),
    };
    conn.send(&ControlFrame::Welcome(welcome));
    conn.conn.promote_authenticated_node().unwrap();
    assert!(matches!(conn.next_raw(), ControlFrame::KeysAck { .. }));
    assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { .. }));
    let ControlFrame::Heartbeat(first_hb) = conn.next_raw() else {
        panic!("expected first heartbeat");
    };
    assert_eq!(first_hb.endpoint.candidates, vec![wan_addr]);
    conn.ack(&first_hb);
    wait_unfenced(&node);

    // Static startup endpoint from publish_heartbeat must not clobber observed_addr.
    node.publish_heartbeat(7, &[], Some(&static_endpoint_bytes))
        .unwrap();
    assert_eq!(node.shared().lock().cfg.endpoint.candidates, vec![wan_addr]);

    // Emit 3 audit events and verify sequential D2JR uni-stream delivery & hash chain.
    for i in 0..3u64 {
        let mut ev = AuditEvent::new(AuditEventKind::ItemDrop, 0, GAME);
        ev.lease_id = 10 + i;
        ev.account_ref = [i as u8; 16];
        ev.character = format!("Hero{i}");
        ev.amount_delta = i as i64 * 10;
        node.emit_audit(ev);
    }

    let mut verifier = AuditChainVerifier::new();
    for expected_seq in 0..3u64 {
        let mut stream = conn.conn.accept_uni_timeout(WAIT).unwrap();
        let bytes = stream.read_to_end(MAX_JOURNAL_LEN, WAIT).unwrap();
        let entry = verifier.verify_wire(&bytes).unwrap();
        assert_eq!(entry.seq, expected_seq);
        assert_eq!(entry.event.character, format!("Hero{expected_seq}"));
    }
    assert!(node.wait_journal_drained(WAIT));
}

#[test]
fn live_punch_hint_triggers_authenticated_d2pn_datagram_on_node_endpoint() {
    let node_identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let hub = hub_for(&node_identity);
    let node = start_node(&hub, &node_identity);

    let (mut conn, hello) = HubConn::accept(&hub);
    conn.welcome(&hello, 1);
    assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { .. }));
    conn.ack_first_heartbeat();
    wait_unfenced(&node);

    let hub_now = unix_ms();
    let nonce = [0x5Au8; 16];
    let hash = nonce_hash(&nonce);
    conn.send(&ControlFrame::SeatOffer(SeatOffer {
        lease_id: 42,
        lease_epoch: 1,
        game_uid: GAME,
        request_id: 9,
        offer_expires_hub_ms: hub_now + 30_000,
        account_ref: [0x42; 16],
        identity_ref: identity_ref_from_user_hash(&USER_HASH),
        account: "Acct42".into(),
        character: "Puncher".into(),
        edition: 1,
        mode_flags: 0,
        requires_stash: false,
        ticket_nonce_hash: hash,
    }));

    let peer_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer_udp.set_read_timeout(Some(WAIT)).unwrap();
    let peer_addr = peer_udp.local_addr().unwrap();

    conn.send(&ControlFrame::PunchHint(PunchHint {
        lease_id: 42,
        lease_epoch: 1,
        game_uid: GAME,
        ticket_nonce_hash: hash,
        punch_peer: peer_addr,
        punch_start_hub_ms: hub_now,
    }));

    let mut buf = [0u8; 64];
    let (n, _from) = peer_udp.recv_from(&mut buf).unwrap();
    assert_eq!(n, PUNCH_PACKET_LEN);
    assert!(verify_punch_packet(&buf[..n], &hash, PunchDirection::NodeToClient));
}

#[test]
#[cfg_attr(feature = "rig-proof", ignore = "binds the wildcard address")]
fn live_punch_hint_ipv6_exchanges_verified_d2pn_datagrams_on_dual_stack_socket() {
    let Ok(peer_udp) = UdpSocket::bind("[::1]:0") else {
        return;
    };
    peer_udp.set_read_timeout(Some(WAIT)).unwrap();
    let peer_addr = peer_udp.local_addr().unwrap();

    let node_identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let hub = hub_for(&node_identity);
    let node = start_node(&hub, &node_identity);

    let (mut conn, hello) = HubConn::accept(&hub);
    conn.welcome(&hello, 1);
    assert!(matches!(
        conn.next_raw(),
        ControlFrame::GamesSnapshot { .. }
    ));
    conn.ack_first_heartbeat();
    wait_unfenced(&node);

    let hub_now = unix_ms();
    let nonce = [0xA5u8; 16];
    let hash = nonce_hash(&nonce);
    conn.send(&ControlFrame::SeatOffer(SeatOffer {
        lease_id: 43,
        lease_epoch: 1,
        game_uid: GAME,
        request_id: 10,
        offer_expires_hub_ms: hub_now + 30_000,
        account_ref: [0x43; 16],
        identity_ref: identity_ref_from_user_hash(&USER_HASH),
        account: "Acct43".into(),
        character: "PuncherV6".into(),
        edition: 1,
        mode_flags: 0,
        requires_stash: false,
        ticket_nonce_hash: hash,
    }));

    conn.send(&ControlFrame::PunchHint(PunchHint {
        lease_id: 43,
        lease_epoch: 1,
        game_uid: GAME,
        ticket_nonce_hash: hash,
        punch_peer: peer_addr,
        punch_start_hub_ms: hub_now,
    }));

    let mut buf = [0u8; 64];
    let (n, node_addr) = peer_udp.recv_from(&mut buf).unwrap();
    assert!(
        node_addr.is_ipv6(),
        "expected IPv6 source from dual-stack socket, got {node_addr}"
    );
    assert_eq!(n, PUNCH_PACKET_LEN);
    assert!(verify_punch_packet(
        &buf[..n],
        &hash,
        PunchDirection::NodeToClient
    ));

    let reply = encode_punch_packet(&hash, PunchDirection::ClientToNode);
    peer_udp.send_to(&reply, node_addr).unwrap();

    let (n2, from2) = peer_udp.recv_from(&mut buf).unwrap();
    assert_eq!(from2, node_addr);
    assert_eq!(n2, PUNCH_PACKET_LEN);
    assert!(verify_punch_packet(
        &buf[..n2],
        &hash,
        PunchDirection::NodeToClient
    ));

    // Verify the node processed ClientToNode and stopped bursting rather than sending all 8 bursts.
    peer_udp
        .set_read_timeout(Some(Duration::from_millis(450)))
        .unwrap();
    let mut extra = 0usize;
    while peer_udp.recv_from(&mut buf).is_ok() {
        extra += 1;
        assert!(extra <= 1, "node continued bursting after ClientToNode");
    }
}

#[test]
fn live_dual_stack_ipv6_link_probes_ipv4_alt_family_echo_on_same_endpoint() {
    let node_identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let hub_identity = Identity::generate_self_signed(&["hub.test".to_owned()]).unwrap();
    let allowlist = NodeCertAllowlist::from_fingerprints([node_identity.fingerprint()]);
    let Ok((hub_endpoint, hub_listener)) = QuicEndpoint::server(ServerEndpointConfig::node(
        "[::]:0".parse().unwrap(),
        hub_identity.clone(),
        allowlist,
    )) else {
        return;
    };
    let hub_local = hub_endpoint.local_addr().unwrap();
    if !hub_local.is_ipv6() {
        return;
    }
    let echo_key = [0x5Cu8; 32];
    hub_endpoint.enable_reach_echo(echo_key);
    let hub = Hub {
        _endpoint: hub_endpoint,
        listener: hub_listener,
        addr: hub_local,
        identity: hub_identity,
    };
    let hub_v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), hub_local.port());
    let hub_v4 = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), hub_local.port());

    let Ok((node_endpoint, _node_listener)) = QuicEndpoint::server(ServerEndpointConfig::new(
        "[::]:0".parse().unwrap(),
        node_identity.clone(),
        vec![ALPN_GS.to_vec(), ALPN_PING.to_vec()],
    )) else {
        return;
    };
    let node_local = node_endpoint.local_addr().unwrap();
    if !node_local.is_ipv6() {
        return;
    }
    let node_port = node_local.port();

    let cfg = LinkConfig {
        node_id: "node-v6".into(),
        build: "live-test".into(),
        protocol: 1,
        data_hash: [1; 32],
        manifest: MANIFEST,
        edition_mask: 1,
        max_seats: 8,
        endpoint: d2_realm::GsEndpoint {
            player_hosted: false,
            candidates: vec![SocketAddr::new(Ipv6Addr::LOCALHOST.into(), node_port)],
            node_cert_sha256: node_identity.fingerprint(),
        },
        boot_id: [9; 16],
        gsid: 7,
        local_hub: true,
    };
    let trust = ServerTrust::Pinned {
        fingerprint: hub.identity.fingerprint(),
    };
    let target = LinkTarget {
        hub_addrs: vec![hub_v6, hub_v4],
        trust,
        identity: node_identity.clone(),
        endpoint: Arc::clone(&node_endpoint),
    };
    let node = LinkBackend::start(cfg, target).unwrap();

    let (mut conn, hello) = HubConn::accept(&hub);
    assert_eq!(
        canonical_addr(conn.conn.remote_address()),
        SocketAddr::new(Ipv6Addr::LOCALHOST.into(), node_port)
    );
    conn.welcome(&hello, 1);
    assert!(matches!(
        conn.next_raw(),
        ControlFrame::GamesSnapshot { .. }
    ));
    conn.ack_first_heartbeat();
    wait_unfenced(&node);

    let att = node_endpoint
        .probe_alt_family_echo(&[hub_v6, hub_v4], true, Duration::from_secs(2))
        .expect("alt IPv4 D2RC attestation on node :4000 socket");
    assert_eq!(
        att.observed_addr,
        SocketAddr::new(Ipv4Addr::LOCALHOST.into(), node_port)
    );
    let now_secs = unix_ms() / 1_000;
    assert!(verify_echo_attestation(
        &echo_key,
        &att,
        now_secs,
        ECHO_DEFAULT_MAX_AGE_SECS,
        ECHO_DEFAULT_MAX_FUTURE_SKEW_SECS,
    ));

    // Confirm the IPv6 d2-node/1 control stream remains healthy after the IPv4 D2RC probe.
    node.open_game(
        GameOpen {
            game_uid: GAME,
            local_id: 1,
            mgen: 0,
            name: "echo-ok".into(),
            difficulty: 0,
            game_flags: 1,
            creator_level: 1,
            level_difference: 0,
            max_players: 8,
        },
        [0; 32],
    )
    .unwrap();
    assert!(matches!(conn.next(), ControlFrame::GameOpen(g) if g.game_uid == GAME));
}
