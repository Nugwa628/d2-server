//! QUIC realm admission over localhost: the GS preface, the native realm proof, prefix caps and migration.

use std::{
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use d2_gs::{
    d2gs_messages::{ClientMessage, ServerMessage, c2s, s2c},
    d2r::{
        ALL_CAPABILITIES, ClientModEntry, MACHINE_HASH_SIZE, ModHandshake, ModManifest, ModManifestEntry,
        ModNegotiationError, PROFILE_LEN, PROOF_SIZE, Profile,
        ProofAndModsError, ProofNegotiationError, ProofOutcome, ProofPresentation, ProofStatus,
        exchange_client_mods, negotiate_client_proof_and_mods,
    },
};
use d2_transport::{
    PeerStream, ServerTrust,
    preface::{GsPreface, PREFACE_DEADLINE},
    quic::{
        ALPN_GS, ClientEndpointConfig, FIRST_STREAM_DEADLINE, Identity, QuicConn, QuicEndpoint, QuicListener,
        STREAM_ROLE_ERROR_CODE, ServerEndpointConfig,
    },
};

mod classic_seat;

use crate::{
    host::StopHandle,
    multi_peer::{
        ADMISSION_REJECTED_CODE, AuthorizedPeer, CONNECTION_CAP_CODE, ClaimedSeat, ConnectionId, LeaseRef,
        MultiPeerApplication, PREFACE_REJECTED_CODE, Peer, PeerIdentity, PeerInput, PeerReply, RealmClaim,
        RealmLogon, SEAT_ABORT_CHARACTER, SEAT_ABORT_DISCONNECT, SEAT_ABORT_PROOF, SEAT_ABORT_STAGE_B,
        SEAT_ABORT_TAKE, SEAT_ABORT_UNATTACHED, TICKET_REJECTED_CODE, TakenLease, TicketAdmissionGate,
        TicketReject, quic_admission, route_realm_logons, route_realm_logons_with_proof,
        route_realm_logons_with_ticket_gate, run_realm_routed,
    },
    realm_proof::{
        BanList, DEFAULT_CHALLENGE_TTL_SECS, RealmProofGate, RealmProofVerifier, SessionRegistry, VerifiedLogin,
        canonical_mod_handshake_digest, canonical_mod_manifest_digest,
    },
    session::{ADMISSION_TIMEOUT, ApplicationLoad, JoinTicket, QUIC_ADMISSION_TIMEOUT, admission_timeout},
    transport::Compression,
};

const WAIT: Duration = Duration::from_secs(10);
const HD: u32 = 1;
const ROTW_DLC: u32 = 4;

fn addr(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

fn profile() -> Profile {
    Profile::new(95032, ALL_CAPABILITIES).with_realm_proof()
}

fn user_hash(who: u8) -> [u8; 32] {
    [who; 32]
}

/// Accepts every proof whose token starts with `who`, as the user `[who; 32]`, and records its exporter.
struct Verifier {
    entitlements: u32,
    exporters: Mutex<Vec<[u8; 32]>>,
    calls: AtomicUsize,
}

impl Verifier {
    fn new(entitlements: u32) -> Arc<Self> {
        Arc::new(Self { entitlements, exporters: Mutex::new(Vec::new()), calls: AtomicUsize::new(0) })
    }
}

impl RealmProofVerifier for Verifier {
    fn run_challenge(
        &self,
        exporter: [u8; 32],
        _ttl: Duration,
        exchange: &mut dyn FnMut(
            [u8; 32],
            &mut dyn FnMut(&[u8], &[u8], &[u8]) -> Result<VerifiedLogin, u32>,
        ) -> io::Result<()>,
    ) -> io::Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.exporters.lock().unwrap().push(exporter);
        let mut authorize = |_proof: &[u8], token: &[u8], _machine_hash: &[u8]| {
            Ok(VerifiedLogin { entitlements: self.entitlements, user_hash: user_hash(token[0]) })
        };
        exchange([0x5C; 32], &mut authorize)
    }
}

/// A QUIC realm node on localhost routing its admitted logons to `logons`.
struct Realm {
    _endpoint: Arc<QuicEndpoint>,
    addr: SocketAddr,
    identity: Identity,
    gate: Arc<RealmProofGate>,
    verifier: Arc<Verifier>,
    sessions: Arc<SessionRegistry>,
    bans: Arc<BanList>,
    stop: StopHandle,
    logons: Receiver<RealmLogon>,
    router: Option<thread::JoinHandle<io::Result<()>>>,
}

impl Realm {
    fn start(entitlements: u32, require_rotw: bool, cap: Option<usize>) -> Self {
        Self::start_with(entitlements, require_rotw, cap, None)
    }

    fn start_with(
        entitlements: u32,
        require_rotw: bool,
        cap: Option<usize>,
        tickets: Option<Arc<dyn TicketAdmissionGate>>,
    ) -> Self {
        Self::start_profile(profile(), entitlements, require_rotw, cap, tickets)
    }

    fn start_profile(
        profile: Profile,
        entitlements: u32,
        require_rotw: bool,
        cap: Option<usize>,
        tickets: Option<Arc<dyn TicketAdmissionGate>>,
    ) -> Self {
        let verifier = Verifier::new(entitlements);
        let sessions = Arc::new(SessionRegistry::new());
        let bans = Arc::new(BanList::new());
        let mut gate = RealmProofGate::quic_with_verifier(
            Arc::clone(&verifier) as Arc<dyn RealmProofVerifier>,
            Arc::clone(&sessions),
            Arc::clone(&bans),
            require_rotw,
            DEFAULT_CHALLENGE_TTL_SECS,
        )
        .unwrap();
        if let Some(cap) = cap {
            gate = gate.with_connection_cap(NonZeroUsize::new(cap).unwrap());
        }
        let gate = Arc::new(gate);
        let (endpoint, listener, identity) = serve();
        let addr = endpoint.local_addr().unwrap();
        let stop = StopHandle::default();
        let (tx, logons) = mpsc::channel();
        let router = {
            let (gate, stop) = (Arc::clone(&gate), stop.clone());
            thread::spawn(move || {
                let mut route = |logon: RealmLogon| tx.send(logon).map_err(|error| error.0);
                match tickets {
                    Some(tickets) => route_realm_logons_with_ticket_gate(
                        listener,
                        Compression::Raw,
                        None,
                        8,
                        &stop,
                        profile,
                        gate,
                        tickets,
                        &mut route,
                    ),
                    None => route_realm_logons_with_proof(
                        listener,
                        Compression::Raw,
                        None,
                        8,
                        &stop,
                        Some(profile),
                        Some(gate),
                        &mut route,
                    ),
                }
            })
        };
        Self { _endpoint: endpoint, addr, identity, gate, verifier, sessions, bans, stop, logons, router: Some(router) }
    }

    fn trust(&self) -> ServerTrust {
        ServerTrust::Pinned { fingerprint: self.identity.fingerprint() }
    }

    fn connect(&self, client: &QuicEndpoint) -> (QuicConn, PeerStream) {
        let conn = client.connect(self.addr, ALPN_GS, &self.trust(), None).unwrap();
        let stream = PeerStream::from(conn.open_bi().unwrap());
        (conn, stream)
    }

    /// Dials, sends the preface and runs the proof as `who`.
    fn join(&self, client: &QuicEndpoint, who: u8) -> (QuicConn, PeerStream, Result<ProofOutcome, ProofAndModsError>) {
        let (conn, mut stream) = self.connect(client);
        GsPreface::empty().write_to(&mut stream).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        let outcome = negotiate_client_proof_and_mods(&mut stream, profile(), &[], |_| Ok(presentation(who)));
        (conn, stream, outcome)
    }

    /// Completes a join up to the routed logon and returns the client side with it.
    fn route(&self, client: &QuicEndpoint, who: u8) -> (QuicConn, PeerStream, RealmLogon) {
        let (conn, mut stream, outcome) = self.join(client, who);
        outcome.unwrap();
        read_greeting(&mut stream);
        send_join(&mut stream);
        (conn, stream, self.logons.recv_timeout(WAIT).expect("the logon is routed"))
    }
}

impl Drop for Realm {
    fn drop(&mut self) {
        self.stop.request_stop();
        if let Some(router) = self.router.take() {
            let _ = router.join();
        }
    }
}

fn serve() -> (Arc<QuicEndpoint>, QuicListener, Identity) {
    let identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
    let config = ServerEndpointConfig::new(addr("127.0.0.1:0"), identity.clone(), vec![ALPN_GS.to_vec()]);
    let (endpoint, listener) = QuicEndpoint::server(config).unwrap();
    (endpoint, listener, identity)
}

fn client() -> Arc<QuicEndpoint> {
    QuicEndpoint::client(ClientEndpointConfig { bind_addr: Some(addr("127.0.0.1:0")), ..Default::default() }).unwrap()
}

fn presentation(who: u8) -> ProofPresentation {
    ProofPresentation::new(vec![0x5A; PROOF_SIZE], vec![who; 128], [0x11; MACHINE_HASH_SIZE])
}

fn read_greeting(stream: &mut PeerStream) {
    let mut greeting = [0; 2];
    stream.read_exact(&mut greeting).unwrap();
    assert_eq!(greeting, [0xAF, 0x00]);
}

fn send_join(stream: &mut PeerStream) {
    let mut name = [0; 16];
    name[..5].copy_from_slice(b"Scout");
    let join = ClientMessage::JoinGame(c2s::JoinGame {
        token: 42,
        game_id: 42,
        class_id: 1,
        version: 14,
        product_constant: 0,
        join_constant: 0,
        locale: 0,
        client_name: name.to_vec(),
    });
    stream.write_all(&join.encode()).unwrap();
    stream.flush().unwrap();
}

/// Reads until the connection closes and returns the elapsed time; the close must carry application code `code`.
fn expect_closed(stream: &mut PeerStream, code: u32, within: Duration) -> Duration {
    let started = Instant::now();
    stream.set_read_timeout(Some(within)).unwrap();
    let mut sink = [0; 64];
    let error = loop {
        match stream.read(&mut sink) {
            Ok(0) => panic!("a clean end of stream where the connection should close with code {code}"),
            Ok(_) => {}
            Err(error) => break error,
        }
    };
    assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted, "{error}");
    assert!(error.to_string().contains(&format!("(code {code})")), "expected code {code}: {error}");
    started.elapsed()
}

/// After the final `0xED` result the stream ends first; the connection then closes with application code `code`.
fn expect_rejected(conn: &QuicConn, stream: &mut PeerStream, code: u32) {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut sink = [0; 64];
    while stream.read(&mut sink).is_ok_and(|n| n > 0) {}
    let (tx, rx) = mpsc::channel();
    let conn = conn.clone();
    thread::spawn(move || tx.send(conn.accept_bi().err().map(|error| error.to_string())));
    let error = rx.recv_timeout(WAIT).expect("the rejected connection closes").expect("a closed connection accepts no stream");
    assert!(error.contains(&format!("(code {code})")), "expected code {code}: {error}");
}

fn loopback() -> IpAddr {
    Ipv4Addr::LOCALHOST.into()
}

#[test]
fn admission_timeout_follows_the_transport() {
    assert_eq!(admission_timeout(false), ADMISSION_TIMEOUT);
    assert_eq!(admission_timeout(false), Duration::from_secs(5));
    assert_eq!(admission_timeout(true), QUIC_ADMISSION_TIMEOUT);
    assert_eq!(QUIC_ADMISSION_TIMEOUT, Duration::from_secs(15));
    assert!(PREFACE_DEADLINE < QUIC_ADMISSION_TIMEOUT);
}

#[test]
fn native_proof_and_mods_run_over_quic_without_a_tls_bridge() {
    let realm = Realm::start(HD | ROTW_DLC, true, None);
    let client = client();
    let (conn, mut stream, outcome) = realm.join(&client, 7);
    let outcome = outcome.expect("the native proof and mods negotiation succeeds");
    assert_eq!(outcome.challenge.ttl_secs, DEFAULT_CHALLENGE_TTL_SECS);
    assert!(outcome.manifest_accepted.is_some(), "the mod handshake ran on the same QUIC stream");

    let exporters = realm.verifier.exporters.lock().unwrap().clone();
    assert_eq!(exporters, [conn.channel_binding().unwrap()], "the proof binds the QUIC connection's own exporter");
    assert_eq!(stream.channel_binding(), Some(exporters[0]));
    assert!(realm.sessions.is_active(&user_hash(7)));
    assert!(realm.gate.connections().count(loopback()) >= 1);

    read_greeting(&mut stream);
    send_join(&mut stream);
    let logon = realm.logons.recv_timeout(WAIT).expect("the logon is routed");
    assert_eq!(logon.game_id(), 42);
    assert_eq!(logon.connection.verified_login().unwrap().user_hash, user_hash(7));
    assert_eq!(realm.gate.connections().total(), 1);

    drop(logon);
    assert_eq!(realm.gate.connections().total(), 0, "the session releases its source prefix slot");
    assert!(!realm.sessions.is_active(&user_hash(7)));
}

#[test]
fn a_quic_only_gate_refuses_tcp_connections() {
    let realm = Realm::start(HD | ROTW_DLC, false, None);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (socket, _) = listener.accept().unwrap();
    let stop = StopHandle::default();
    let error = realm
        .gate
        .authenticate_and_bridge(
            socket,
            profile(),
            &d2_gs::d2r::ModManifest::default(),
            &stop,
            Instant::now() + Duration::from_secs(1),
        )
        .err()
        .expect("a QUIC-only gate refuses a TCP socket");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 0, "a refused TCP connection never reaches the verifier");
}

#[test]
fn a_listener_without_a_proof_gate_still_requires_a_valid_preface_and_accepts_join() {
    let (endpoint, listener, identity) = serve();
    let addr = endpoint.local_addr().unwrap();
    let stop = StopHandle::default();
    let (tx, rx) = mpsc::channel();
    let router = {
        let stop = stop.clone();
        thread::spawn(move || {
            route_realm_logons(listener, Compression::Raw, None, 8, &stop, &mut |logon| {
                let _ = tx.send(logon);
                Ok(())
            })
        })
    };
    let client = client();
    let trust = ServerTrust::Pinned { fingerprint: identity.fingerprint() };
    // Malformed preface still closes with PREFACE_REJECTED_CODE even without a proof gate.
    let bad_conn = client.connect(addr, ALPN_GS, &trust, None).unwrap();
    let mut bad_stream = PeerStream::from(bad_conn.open_bi().unwrap());
    let mut bad = GsPreface::empty().encode().unwrap();
    bad[0] = b'X';
    bad_stream.write_all(&bad).unwrap();
    expect_closed(&mut bad_stream, PREFACE_REJECTED_CODE, WAIT);
    drop((bad_stream, bad_conn));

    // Valid preface without proof gate completes greeting + JoinGame cleanly.
    let conn = client.connect(addr, ALPN_GS, &trust, None).unwrap();
    let mut stream = PeerStream::from(conn.open_bi().unwrap());
    GsPreface::empty().write_to(&mut stream).unwrap();
    read_greeting(&mut stream);
    send_join(&mut stream);
    let logon = rx.recv_timeout(WAIT).unwrap();
    assert!(logon.connection.verified_login().is_none());
    drop((logon, stream, conn));
    stop.request_stop();
    router.join().unwrap().unwrap();
}

#[test]
fn malformed_prefaces_close_the_connection_with_a_nonzero_code() {
    let realm = Realm::start(HD | ROTW_DLC, false, None);
    let client = client();
    let valid = GsPreface::empty().encode().unwrap();
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    let mut bad_version = valid.clone();
    bad_version[4] = 2;
    let mut reserved_flags = valid.clone();
    reserved_flags[5] = 0x02;
    let mut oversize = valid.clone();
    oversize[6..8].copy_from_slice(&1017u16.to_le_bytes());
    let mut ticket_without_flag = GsPreface::with_ticket(vec![9; 4]).encode().unwrap();
    ticket_without_flag[5] = 0;
    for (name, bytes) in [
        ("bad magic", bad_magic),
        ("bad version", bad_version),
        ("reserved flags", reserved_flags),
        ("oversize", oversize),
        ("ticket flag mismatch", ticket_without_flag),
    ] {
        let (_conn, mut stream) = realm.connect(&client);
        stream.write_all(&bytes).unwrap();
        stream.flush().unwrap();
        expect_closed(&mut stream, PREFACE_REJECTED_CODE, WAIT);
        assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 0, "{name}: the proof never starts");
    }
    assert_eq!(realm.gate.connections().total(), 0, "every rejected connection releases its slot");
}

#[test]
fn a_non_empty_preface_ticket_is_rejected_in_phase_1() {
    let realm = Realm::start(HD | ROTW_DLC, false, None);
    let client = client();
    let (_conn, mut stream) = realm.connect(&client);
    let bytes = GsPreface::with_ticket(vec![0xAB; 16]).encode().unwrap();
    stream.write_all(&bytes).unwrap();
    stream.flush().unwrap();
    expect_closed(&mut stream, PREFACE_REJECTED_CODE, WAIT);
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 0, "a non-empty ticket never starts the proof");
    assert_eq!(realm.gate.connections().total(), 0, "rejected connection releases its slot");
}

#[test]
fn a_valid_preface_is_followed_by_the_proof() {
    let realm = Realm::start(HD | ROTW_DLC, false, None);
    let client = client();
    let (_conn, _stream, outcome) = realm.join(&client, 3);
    outcome.unwrap();
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_stalled_preface_times_out_at_the_preface_deadline_and_closes_nonzero() {
    let realm = Realm::start(HD | ROTW_DLC, false, None);
    let client = client();
    let (_conn, mut stalled) = realm.connect(&client);
    stalled.write_all(&GsPreface::empty().encode().unwrap()[..6]).unwrap();
    stalled.flush().unwrap();

    // The server is not blocked behind the stalled admission.
    let (_other_conn, _other, outcome) = realm.join(&client, 5);
    outcome.unwrap();

    let elapsed = expect_closed(&mut stalled, PREFACE_REJECTED_CODE, PREFACE_DEADLINE * 3);
    assert!(elapsed >= PREFACE_DEADLINE - Duration::from_secs(1), "closed after {elapsed:?}");
    assert!(elapsed < PREFACE_DEADLINE + Duration::from_secs(3), "closed after {elapsed:?}");
}

#[test]
fn a_silent_stream_zero_client_never_deadlocks_the_server() {
    let realm = Realm::start(HD | ROTW_DLC, false, None);
    let client = client();
    let (_conn, mut silent) = realm.connect(&client);

    // Opening a stream says nothing to the server until the opener writes: another client still gets through.
    let (_other_conn, _other, outcome) = realm.join(&client, 9);
    outcome.unwrap();

    let elapsed = expect_closed(&mut silent, STREAM_ROLE_ERROR_CODE, FIRST_STREAM_DEADLINE * 3);
    assert!(elapsed >= FIRST_STREAM_DEADLINE - Duration::from_secs(1), "closed after {elapsed:?}");
    assert_eq!(realm.gate.connections().total(), 1, "the silent connection never held a slot");
}

#[test]
fn read_preface_honours_a_shorter_budget_and_closes_the_connection() {
    let (_endpoint, listener, identity) = serve();
    let addr = _endpoint.local_addr().unwrap();
    let client = client();
    let conn = client.connect(addr, ALPN_GS, &ServerTrust::Pinned { fingerprint: identity.fingerprint() }, None).unwrap();
    let mut stream = PeerStream::from(conn.open_bi().unwrap());
    stream.write_all(&GsPreface::empty().encode().unwrap()[..3]).unwrap();
    let server_conn = listener.accept_conn().unwrap();
    let mut server_stream = PeerStream::from(server_conn.accept_bi().unwrap());

    let started = Instant::now();
    let error = quic_admission::read_preface(&mut server_stream, &server_conn, Duration::from_millis(300)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(started.elapsed() >= Duration::from_millis(300) && started.elapsed() < Duration::from_secs(2));
    expect_closed(&mut stream, PREFACE_REJECTED_CODE, WAIT);
}

#[test]
fn rejections_reach_the_client_before_the_connection_closes() {
    let realm = Realm::start(HD, true, None);
    let client = client();

    let (conn, mut stream, outcome) = realm.join(&client, 1);
    let Err(ProofAndModsError::Proof(ProofNegotiationError::Rejected(result))) = outcome else {
        panic!("a login without the DLC entitlement is rejected");
    };
    assert_eq!(result.status, ProofStatus::EntitlementMissing);
    expect_rejected(&conn, &mut stream, ADMISSION_REJECTED_CODE);

    let realm = Realm::start(HD | ROTW_DLC, true, None);
    let (_first_conn, _first, first_outcome) = realm.join(&client, 2);
    first_outcome.unwrap();
    assert!(realm.sessions.is_active(&user_hash(2)));
    let (dup_conn, mut duplicate, outcome) = realm.join(&client, 2);
    let Err(ProofAndModsError::Proof(ProofNegotiationError::Rejected(result))) = outcome else {
        panic!("a second session for one user_hash is rejected");
    };
    assert_eq!(result.status, ProofStatus::DuplicateIdentity);
    expect_rejected(&dup_conn, &mut duplicate, ADMISSION_REJECTED_CODE);
    assert!(realm.sessions.is_active(&user_hash(2)), "the first session is untouched");

    realm.bans.ban(user_hash(4));
    let (ban_conn, mut banned, outcome) = realm.join(&client, 4);
    let Err(ProofAndModsError::Proof(ProofNegotiationError::Rejected(result))) = outcome else {
        panic!("a banned user_hash is rejected");
    };
    assert_eq!(result.status, ProofStatus::InvalidProof);
    expect_rejected(&ban_conn, &mut banned, ADMISSION_REJECTED_CODE);
    assert!(!realm.sessions.is_active(&user_hash(4)));
}

#[test]
fn the_per_prefix_cap_is_enforced_and_released_on_drop() {
    let realm = Realm::start(HD | ROTW_DLC, false, Some(2));
    assert_eq!(realm.gate.connections().limit(), 2);
    let client = client();
    let (_first_conn, _first, first_logon) = realm.route(&client, 10);
    let (_second_conn, _second, second_logon) = realm.route(&client, 11);
    assert_eq!(realm.gate.connections().count(loopback()), 2);

    let (_third_conn, mut third) = realm.connect(&client);
    GsPreface::empty().write_to(&mut third).unwrap();
    expect_closed(&mut third, CONNECTION_CAP_CODE, WAIT);
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 2, "the capped connection never reaches the proof");

    drop(first_logon);
    assert_eq!(realm.gate.connections().count(loopback()), 1);
    let (_fourth_conn, _fourth, fourth_logon) = realm.route(&client, 12);
    assert_eq!(realm.gate.connections().count(loopback()), 2);
    drop((second_logon, fourth_logon));
    assert_eq!(realm.gate.connections().total(), 0);
}

#[test]
fn a_migrating_client_keeps_its_session_and_the_prefix_slot_of_its_accept_address() {
    let realm = Realm::start(HD | ROTW_DLC, false, None);
    let client = client();
    let (conn, mut stream, outcome) = realm.join(&client, 20);
    outcome.unwrap();
    read_greeting(&mut stream);
    assert_eq!(realm.gate.connections().count(loopback()), 1);

    client.rebind(Some(addr("127.0.0.1:0"))).unwrap();
    let alias = addr("127.0.0.2:0");
    let moved_address = UdpSocket::bind(alias).is_ok();
    if moved_address {
        client.rebind(Some(alias)).unwrap();
    }
    send_join(&mut stream);
    let logon = realm.logons.recv_timeout(WAIT).expect("the logon arrives over the migrated path");
    assert_eq!(logon.game_id(), 42);
    assert!(!conn.is_closed());
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 1, "migration never re-runs the proof");
    assert!(realm.sessions.is_active(&user_hash(20)));
    assert_eq!(realm.gate.connections().count(loopback()), 1, "the slot stays on the address seen at accept time");
    if moved_address {
        assert_eq!(realm.gate.connections().count(Ipv4Addr::new(127, 0, 0, 2).into()), 0);
    }

    drop(logon);
    assert_eq!(realm.gate.connections().total(), 0, "the exact accept-time prefix is released");
}

/// A QUIC listener with no proof gate that negotiates the plain native `profile`.
fn gateless_realm(profile: Profile) -> (SocketAddr, ServerTrust, StopHandle, thread::JoinHandle<io::Result<()>>) {
    let (endpoint, listener, identity) = serve();
    let addr = endpoint.local_addr().unwrap();
    let stop = StopHandle::default();
    let router = {
        let (stop, _endpoint) = (stop.clone(), endpoint);
        thread::spawn(move || {
            route_realm_logons_with_proof(listener, Compression::Raw, None, 8, &stop, Some(profile), None, &mut |_| Ok(()))
        })
    };
    (addr, ServerTrust::Pinned { fingerprint: identity.fingerprint() }, stop, router)
}

#[test]
fn a_gateless_listener_delivers_its_profile_and_mod_rejections_before_closing() {
    let plain = Profile::new(95032, ALL_CAPABILITIES);
    let (addr, trust, stop, router) = gateless_realm(plain);
    let client = client();
    let dial = || {
        let conn = client.connect(addr, ALPN_GS, &trust, None).unwrap();
        let mut stream = PeerStream::from(conn.open_bi().unwrap());
        GsPreface::empty().write_to(&mut stream).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        (conn, stream)
    };

    // A client that selects another D2RX profile reads the server's rejection RESULT first.
    for other in [Profile::new(93847, ALL_CAPABILITIES), Profile::new(95032, d2_gs::d2r::REQUIRED_CAPABILITIES)] {
        let (conn, mut stream) = dial();
        let mut hello = [0; PROFILE_LEN];
        stream.read_exact(&mut hello).unwrap();
        assert_eq!(hello, plain.hello().unwrap());
        stream.write_all(&other.select(&other.hello().unwrap()).unwrap()).unwrap();
        stream.flush().unwrap();
        let mut result = [0; PROFILE_LEN];
        stream.read_exact(&mut result).unwrap();
        assert_eq!(other.accepted(&result).unwrap_err().kind(), io::ErrorKind::ConnectionRefused);
        expect_rejected(&conn, &mut stream, ADMISSION_REJECTED_CODE);
    }

    // A client the mod manifest refuses reads the 0xEB rejection before the close.
    let (conn, mut stream) = dial();
    let refused = exchange_client_mods(&mut stream, plain, |_| ModHandshake {
        mods: Vec::new(),
        refusal_reason: Some("scripted refusal".to_owned()),
    });
    let Err(ModNegotiationError::Rejected(reject)) = refused else {
        panic!("the client's refusal must come back as an 0xEB rejection, not a reset");
    };
    assert!(!reject.accepted && reject.message.contains("scripted refusal"), "{reject:?}");
    expect_rejected(&conn, &mut stream, ADMISSION_REJECTED_CODE);

    stop.request_stop();
    router.join().unwrap().unwrap();
}

// ---- multi-node join tickets ----

const GAME_ID: u16 = 42;
const CHARACTER: &str = "Scout";
const ROTW_EDITION: u8 = 3;

/// The hosted game's edition and mode, which stage A checks a ticket against.
#[derive(Clone, Copy)]
struct Game {
    edition: u8,
    hardcore: bool,
    ladder: bool,
}

const GAME: Game = Game { edition: 2, hardcore: false, ladder: true };

/// What a scripted ticket claims; the mock gate decodes it back from the raw preface bytes.
#[derive(Clone, Copy)]
struct TicketSpec {
    lease: u8,
    node_ok: bool,
    game: Game,
    identity: u8,
    other_manifest: bool,
    /// 0 for a ticket of today; else the proof a 1.14d seat's ticket asks for.
    classic: u8,
}

/// `TicketSpec::classic` for the realm proof; any other value is the seed of the device key.
const OWNER_PROOF: u8 = 0xFF;

fn device_key(seed: u8) -> d2_tickets::DeviceKey {
    d2_tickets::DeviceKey::from_seed(&[seed; 32])
}

fn classic_grant(classic: u8) -> Option<d2_tickets::SeatGrant> {
    use d2_tickets::{Principal, SEAT_CAP_CLASSIC_114D, SeatCapabilities, SeatGrant, SeatProofKind};

    let (principal, proof) = match classic {
        0 => return None,
        OWNER_PROOF => (Principal::Owner, SeatProofKind::RealmProof),
        seed => (Principal::InvitedClassic, SeatProofKind::DeviceKey(device_key(seed).public())),
    };
    let capabilities = SeatCapabilities { flags: SEAT_CAP_CLASSIC_114D, mod_channels: 0 };
    Some(SeatGrant { principal, proof, capabilities, entitlements: 0 })
}

impl TicketSpec {
    fn valid(lease: u8, identity: u8) -> Self {
        Self { lease, node_ok: true, game: GAME, identity, other_manifest: false, classic: 0 }
    }

    fn raw(&self) -> Vec<u8> {
        vec![
            self.lease,
            u8::from(self.node_ok),
            self.game.edition,
            u8::from(self.game.hardcore),
            u8::from(self.game.ladder),
            self.identity,
            u8::from(self.other_manifest),
            self.classic,
        ]
    }
}

/// The user hash the gate's log shows for a seat with a device key.
const NO_LOGIN: [u8; 32] = [0; 32];

fn vanilla_digest() -> [u8; 32] {
    canonical_mod_manifest_digest(&ModManifest::default())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    StageA,
    StageB { digest: [u8; 32], user_hash: [u8; 32] },
    Take { game_id: u16, digest: [u8; 32], user_hash: [u8; 32] },
    Abort { lease_id: u64, attempt_id: [u8; 16], reason: u8 },
}

/// A scripted gateway: stage A checks the game, stage B the negotiation, the take returns `take_result`.
struct MockGate {
    game: Game,
    take_result: Mutex<Result<(), TicketReject>>,
    events: Mutex<mpsc::Sender<Event>>,
    log: Mutex<Receiver<Event>>,
}

impl MockGate {
    fn new(game: Game) -> Arc<Self> {
        let (tx, rx) = mpsc::channel();
        Arc::new(Self { game, take_result: Mutex::new(Ok(())), events: Mutex::new(tx), log: Mutex::new(rx) })
    }

    fn push(&self, event: Event) {
        self.events.lock().unwrap().send(event).unwrap();
    }

    /// The next events, in order, followed by silence.
    fn expect(&self, expected: &[Event]) {
        let log = self.log.lock().unwrap();
        for event in expected {
            assert_eq!(&log.recv_timeout(WAIT).expect("the gate saw the next call"), event);
        }
        if let Ok(extra) = log.try_recv() {
            panic!("unexpected gate call {extra:?}");
        }
    }

    fn abort(lease: u8, reason: u8) -> Event {
        Event::Abort { lease_id: lease.into(), attempt_id: [lease; 16], reason }
    }

    fn stage_b(who: u8) -> Event {
        Event::StageB { digest: vanilla_digest(), user_hash: user_hash(who) }
    }
}

impl TicketAdmissionGate for MockGate {
    fn stage_a_claim(&self, raw_ticket: &[u8]) -> Result<ClaimedSeat, TicketReject> {
        self.push(Event::StageA);
        let &[lease, node_ok, edition, hardcore, ladder, identity, other_manifest, classic] = raw_ticket else {
            return Err(TicketReject::Invalid);
        };
        if lease == 0 {
            return Err(TicketReject::Invalid);
        }
        let game = self.game;
        if node_ok == 0 || edition != game.edition || (hardcore != 0) != game.hardcore || (ladder != 0) != game.ladder {
            return Err(TicketReject::WrongGame);
        }
        Ok(ClaimedSeat {
            lease_id: lease.into(),
            lease_epoch: 1,
            game_uid: 7,
            local_game_id: GAME_ID,
            attempt_id: [lease; 16],
            character: CHARACTER.to_owned(),
            account: "account".to_owned(),
            edition,
            hardcore: hardcore != 0,
            ladder: ladder != 0,
            mod_manifest_sha256: if other_manifest != 0 { [0xEE; 32] } else { vanilla_digest() },
            identity_ref: d2_tickets::identity_ref_from_user_hash(&user_hash(identity)),
            dev_menu: false,
            grant: classic_grant(classic),
        })
    }

    fn stage_b_verify(
        &self,
        claim: &ClaimedSeat,
        admission: &crate::realm_proof::QuicAdmission,
    ) -> Result<(), TicketReject> {
        let Some(login) = admission.login.as_ref() else {
            assert!(claim.grant.as_ref().is_some_and(|grant| grant.device_key().is_some()), "the realm proof has a login");
            self.push(Event::StageB { digest: admission.manifest_digest, user_hash: NO_LOGIN });
            return Ok(());
        };
        self.push(Event::StageB { digest: admission.manifest_digest, user_hash: login.user_hash });
        assert_eq!(admission.manifest_digest, canonical_mod_handshake_digest(&admission.mod_handshake));
        if claim.mod_manifest_sha256 != admission.manifest_digest {
            return Err(TicketReject::ManifestMismatch);
        }
        if claim.identity_ref != d2_tickets::identity_ref_from_user_hash(&login.user_hash) {
            return Err(TicketReject::IdentityMismatch);
        }
        if claim.edition == ROTW_EDITION && !login.has_rotw_dlc() {
            return Err(TicketReject::EntitlementMissing);
        }
        Ok(())
    }

    fn take_seat(
        &self,
        claim: &ClaimedSeat,
        request: &c2s::JoinGame,
        login: Option<&VerifiedLogin>,
        manifest_digest: [u8; 32],
    ) -> Result<LeaseRef, TicketReject> {
        let user_hash = login.map_or(NO_LOGIN, |login| login.user_hash);
        self.push(Event::Take { game_id: request.game_id, digest: manifest_digest, user_hash });
        (*self.take_result.lock().unwrap())?;
        Ok(LeaseRef {
            lease_id: claim.lease_id,
            lease_epoch: claim.lease_epoch,
            game_uid: claim.game_uid,
            local_game_id: claim.local_game_id,
            attempt_id: claim.attempt_id,
            character: claim.character.clone(),
            account: claim.account.clone(),
            negotiated_manifest: manifest_digest,
            dev_menu: claim.dev_menu,
            grant: claim.grant,
        })
    }

    fn abort_seat(&self, lease_id: u64, _lease_epoch: u64, attempt_id: [u8; 16], reason: u8) {
        self.push(Event::Abort { lease_id, attempt_id, reason });
    }
}

impl Realm {
    fn ticket_realm(entitlements: u32, game: Game) -> (Self, Arc<MockGate>) {
        let gate = MockGate::new(game);
        (Self::start_with(entitlements, false, None, Some(Arc::clone(&gate) as Arc<dyn TicketAdmissionGate>)), gate)
    }

    /// Dials with a ticket and runs the proof as `proof_who`.
    fn dial_ticket(
        &self,
        client: &QuicEndpoint,
        ticket: &TicketSpec,
        proof_who: u8,
    ) -> (QuicConn, PeerStream, Result<ProofOutcome, ProofAndModsError>) {
        self.dial_ticket_as(client, profile(), ticket, proof_who)
    }

    fn dial_ticket_as(
        &self,
        client: &QuicEndpoint,
        profile: Profile,
        ticket: &TicketSpec,
        proof_who: u8,
    ) -> (QuicConn, PeerStream, Result<ProofOutcome, ProofAndModsError>) {
        let (conn, mut stream) = self.connect(client);
        GsPreface::with_ticket(ticket.raw()).write_to(&mut stream).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        let outcome = negotiate_client_proof_and_mods(&mut stream, profile, &[], |_| Ok(presentation(proof_who)));
        (conn, stream, outcome)
    }

    /// The router's logons, for a hosted game to take over.
    fn hosted(&mut self) -> Receiver<RealmLogon> {
        std::mem::replace(&mut self.logons, mpsc::channel().1)
    }
}

fn send_join_as(stream: &mut PeerStream, name: &str, game_id: u16) {
    let mut request = d2_gs::open_game::join_request(0, 1, true, 0, name.as_bytes());
    request.game_id = game_id;
    stream.write_all(&ClientMessage::JoinGame(request).encode()).unwrap();
    stream.flush().unwrap();
}

/// The connection must close with `code` without the server ever sending another byte.
fn expect_silent_close(stream: &mut PeerStream, code: u32) {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut sink = [0; 64];
    match stream.read(&mut sink) {
        Ok(read) => panic!("the server sent {read} bytes where the connection should close with code {code}"),
        Err(error) => assert!(error.to_string().contains(&format!("(code {code})")), "expected code {code}: {error}"),
    }
}

/// A refusal right after the proof closes the connection; the client sees either the clean proof then the close, or the close itself.
fn expect_closed_after_proof(outcome: Result<ProofOutcome, ProofAndModsError>, stream: &mut PeerStream, code: u32) {
    match outcome {
        Ok(_) => expect_silent_close(stream, code),
        Err(ProofAndModsError::Proof(ProofNegotiationError::Io(error)) | ProofAndModsError::Mods(ModNegotiationError::Io(error))) => {
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionAborted, "{error}");
            assert!(error.to_string().contains(&format!("(code {code})")), "expected code {code}: {error}");
        }
        Err(other) => panic!("expected the proof to pass or the connection to close with code {code}: {other}"),
    }
}

fn joined_realm(who: u8, lease: u8) -> (Realm, Arc<MockGate>, Arc<QuicEndpoint>, QuicConn, PeerStream) {
    let (realm, gate) = Realm::ticket_realm(HD | ROTW_DLC, GAME);
    let client = client();
    let (conn, mut stream, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(lease, who), who);
    outcome.expect("the proof passes");
    read_greeting(&mut stream);
    (realm, gate, client, conn, stream)
}

#[test]
fn a_ticket_that_does_not_fit_the_game_is_refused_at_stage_a_before_the_proof() {
    let (realm, gate) = Realm::ticket_realm(HD | ROTW_DLC, GAME);
    let client = client();
    let other_game = |edition, hardcore, ladder| TicketSpec { game: Game { edition, hardcore, ladder }, ..TicketSpec::valid(1, 7) };
    let tickets = [
        ("bad signature", TicketSpec { lease: 0, ..TicketSpec::valid(1, 7) }),
        ("wrong node", TicketSpec { node_ok: false, ..TicketSpec::valid(1, 7) }),
        ("wrong edition", other_game(1, false, true)),
        ("wrong hardcore", other_game(2, true, true)),
        ("wrong ladder", other_game(2, false, false)),
    ];
    for (name, ticket) in tickets {
        let (_conn, mut stream) = realm.connect(&client);
        GsPreface::with_ticket(ticket.raw()).write_to(&mut stream).unwrap();
        expect_silent_close(&mut stream, TICKET_REJECTED_CODE);
        gate.expect(&[Event::StageA]);
        assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 0, "{name}: 0xED is never challenged");
    }
    let (_conn, mut stream) = realm.connect(&client);
    GsPreface::empty().write_to(&mut stream).unwrap();
    expect_silent_close(&mut stream, TICKET_REJECTED_CODE);
    gate.expect(&[Event::StageA]);
    assert_eq!(realm.gate.connections().total(), 0, "a refused ticket releases its prefix slot");
}

#[test]
fn a_valid_ticket_runs_stage_a_the_proof_stage_b_and_the_take_in_order() {
    let (mut realm, gate, _client, _conn, mut stream) = joined_realm(7, 1);
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 1);
    send_join_as(&mut stream, "sCOUT", GAME_ID);
    let mut logon = realm.logons.recv_timeout(WAIT).expect("the logon is routed");
    gate.expect(&[
        Event::StageA,
        MockGate::stage_b(7),
        Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(7) },
    ]);
    assert!(realm.sessions.is_active(&user_hash(7)));

    let lease = logon.connection.take_lease().expect("the taken seat rides the connection");
    assert_eq!(
        lease.lease(),
        &LeaseRef {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: 7,
            local_game_id: GAME_ID,
            attempt_id: [1; 16],
            character: CHARACTER.to_owned(),
            account: "account".to_owned(),
            negotiated_manifest: vanilla_digest(),
            dev_menu: false,
            grant: None,
        }
    );
    // A seat the world never attaches is aborted when it drops.
    drop(lease);
    gate.expect(&[MockGate::abort(1, SEAT_ABORT_UNATTACHED)]);
    let _ = realm.hosted();
}

#[test]
fn an_attached_seat_is_never_aborted() {
    let (realm, gate, _client, _conn, mut stream) = joined_realm(7, 1);
    send_join_as(&mut stream, CHARACTER, GAME_ID);
    let mut logon = realm.logons.recv_timeout(WAIT).unwrap();
    let attached = logon.connection.take_lease().unwrap().into_attached();
    assert_eq!(attached.attempt_id, [1; 16]);
    drop((logon, stream));
    gate.expect(&[Event::StageA, MockGate::stage_b(7), Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(7) }]);
}

#[test]
fn stage_b_refuses_after_the_proof_and_aborts_the_claimed_seat() {
    let wrong_manifest = TicketSpec { other_manifest: true, ..TicketSpec::valid(1, 7) };
    let wrong_identity = TicketSpec::valid(1, 8);
    let rotw = TicketSpec { game: Game { edition: ROTW_EDITION, ..GAME }, ..TicketSpec::valid(1, 7) };
    let cases = [
        ("manifest differs from the negotiated mods", wrong_manifest, GAME, HD | ROTW_DLC),
        ("ticket belongs to another Battle.net identity", wrong_identity, GAME, HD | ROTW_DLC),
        ("Reign of the Warlock entitlement is missing", rotw, Game { edition: ROTW_EDITION, ..GAME }, HD),
    ];
    for (name, ticket, game, entitlements) in cases {
        let (realm, gate) = Realm::ticket_realm(entitlements, game);
        let client = client();
        let (_conn, mut stream, outcome) = realm.dial_ticket(&client, &ticket, 7);
        expect_closed_after_proof(outcome, &mut stream, TICKET_REJECTED_CODE);
        gate.expect(&[Event::StageA, MockGate::stage_b(7), MockGate::abort(1, SEAT_ABORT_STAGE_B)]);
        assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 1, "{name}");
        assert!(!realm.sessions.is_active(&user_hash(7)), "{name}: the session guard is released");
        assert_eq!(realm.gate.connections().total(), 0, "{name}");
    }
}

#[test]
fn a_join_for_another_character_or_game_is_refused_without_a_take() {
    for (name, character, game_id) in [("character", "Mage", GAME_ID), ("game", CHARACTER, GAME_ID + 1)] {
        let (realm, gate, _client, _conn, mut stream) = joined_realm(7, 1);
        send_join_as(&mut stream, character, game_id);
        expect_silent_close(&mut stream, TICKET_REJECTED_CODE);
        gate.expect(&[Event::StageA, MockGate::stage_b(7), MockGate::abort(1, SEAT_ABORT_CHARACTER)]);
        assert!(realm.logons.try_recv().is_err(), "{name}: nothing is routed");
    }
}

#[test]
fn a_failed_or_late_take_aborts_the_seat_and_refuses_the_join() {
    for reject in [TicketReject::Timeout, TicketReject::Lost] {
        let (realm, gate, _client, _conn, mut stream) = joined_realm(7, 1);
        *gate.take_result.lock().unwrap() = Err(reject);
        send_join_as(&mut stream, CHARACTER, GAME_ID);
        expect_silent_close(&mut stream, TICKET_REJECTED_CODE);
        gate.expect(&[
            Event::StageA,
            MockGate::stage_b(7),
            Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(7) },
            MockGate::abort(1, SEAT_ABORT_TAKE),
        ]);
        assert!(realm.logons.try_recv().is_err(), "{reject:?}: nothing is routed");
    }
}

#[test]
fn a_proof_failure_after_the_claim_aborts_the_seat_promptly() {
    let (realm, gate) = Realm::ticket_realm(HD | ROTW_DLC, GAME);
    realm.bans.ban(user_hash(4));
    let client = client();
    let (conn, mut stream, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(1, 4), 4);
    let Err(ProofAndModsError::Proof(ProofNegotiationError::Rejected(result))) = outcome else {
        panic!("a banned user_hash is rejected");
    };
    assert_eq!(result.status, ProofStatus::InvalidProof);
    expect_rejected(&conn, &mut stream, ADMISSION_REJECTED_CODE);
    gate.expect(&[Event::StageA, MockGate::abort(1, SEAT_ABORT_PROOF)]);
}

#[test]
fn a_disconnect_or_host_stop_mid_greeting_aborts_the_seat() {
    let (_realm, gate, _client, conn, stream) = joined_realm(7, 1);
    drop(stream);
    conn.close(0, b"gone");
    gate.expect(&[Event::StageA, MockGate::stage_b(7), MockGate::abort(1, SEAT_ABORT_DISCONNECT)]);

    let (realm, gate, _client, _conn, _stream) = joined_realm(7, 2);
    realm.stop.request_stop();
    gate.expect(&[Event::StageA, MockGate::stage_b(7), MockGate::abort(2, SEAT_ABORT_DISCONNECT)]);
}

#[test]
fn the_session_guard_outlives_admission_and_refuses_a_second_session_mid_game() {
    let (realm, gate, client, _conn, mut stream) = joined_realm(7, 1);
    send_join_as(&mut stream, CHARACTER, GAME_ID);
    let mut logon = realm.logons.recv_timeout(WAIT).unwrap();
    let lease = logon.connection.take_lease().unwrap();
    assert!(realm.sessions.is_active(&user_hash(7)), "admission ended and the session still holds its guard");

    let (second, mut duplicate, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(2, 7), 7);
    let Err(ProofAndModsError::Proof(ProofNegotiationError::Rejected(result))) = outcome else {
        panic!("a second session for one user_hash is refused mid-game");
    };
    assert_eq!(result.status, ProofStatus::DuplicateIdentity);
    expect_rejected(&second, &mut duplicate, ADMISSION_REJECTED_CODE);
    gate.expect(&[
        Event::StageA,
        MockGate::stage_b(7),
        Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(7) },
        Event::StageA,
        MockGate::abort(2, SEAT_ABORT_PROOF),
    ]);

    drop((lease, logon));
    gate.expect(&[MockGate::abort(1, SEAT_ABORT_UNATTACHED)]);
    assert!(!realm.sessions.is_active(&user_hash(7)), "the first session ended");
    let (_third, _stream, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(3, 7), 7);
    outcome.expect("the same user_hash is admitted once its first session ended");
}

// ---- the hosted game's claim of a taken seat ----

enum Verdict {
    Defer,
    Reject,
    Accept { attach: bool },
}

/// A one-seat realm game whose claim follows a script and records the seats it was lent.
struct LeaseApp {
    script: Vec<Verdict>,
    lent: Arc<Mutex<Vec<bool>>>,
    attached: Arc<Mutex<Vec<LeaseRef>>>,
}

impl MultiPeerApplication for LeaseApp {
    fn claim_realm_with_lease(
        &mut self,
        _connection: ConnectionId,
        request: &c2s::JoinGame,
        available: &[PeerIdentity],
        _login: Option<&VerifiedLogin>,
        lease: &mut Option<TakenLease>,
    ) -> io::Result<RealmClaim> {
        self.lent.lock().unwrap().push(lease.is_some());
        match self.script.remove(0) {
            Verdict::Defer => Ok(RealmClaim::Deferred),
            Verdict::Reject => Ok(RealmClaim::Rejected),
            Verdict::Accept { attach } => {
                if attach {
                    self.attached.lock().unwrap().push(lease.take().unwrap().into_attached());
                }
                let ticket = JoinTicket::for_character(0, GAME_ID, CHARACTER, 1).unwrap();
                assert!(ticket.matches_realm_logon(request));
                Ok(RealmClaim::Accepted(AuthorizedPeer { identity: available[0], ticket }))
            }
        }
    }

    fn game_flags(&self, _: Peer) -> s2c::GameFlags {
        s2c::GameFlags::default()
    }

    fn load(&mut self, _: Peer) -> io::Result<ApplicationLoad> {
        Ok(ApplicationLoad::Ready(vec![ServerMessage::LoadComplete(s2c::LoadComplete {})]))
    }

    fn advance(&mut self, _: u32, _: &[PeerInput]) -> io::Result<Vec<PeerReply>> {
        Ok(Vec::new())
    }

    fn save(&mut self, _: Peer) -> io::Result<()> {
        Ok(())
    }
}

struct Hosted {
    lent: Arc<Mutex<Vec<bool>>>,
    attached: Arc<Mutex<Vec<LeaseRef>>>,
    game: thread::JoinHandle<io::Result<()>>,
}

fn host(realm: &mut Realm, script: Vec<Verdict>) -> Hosted {
    let logons = realm.hosted();
    let lent = Arc::new(Mutex::new(Vec::new()));
    let attached = Arc::new(Mutex::new(Vec::new()));
    let mut app = LeaseApp { script, lent: Arc::clone(&lent), attached: Arc::clone(&attached) };
    let stop = realm.stop.clone();
    let game = thread::spawn(move || {
        run_realm_routed(logons, Compression::Raw, [PeerIdentity(1)], &mut app, &stop)
    });
    Hosted { lent, attached, game }
}

#[test]
fn a_deferred_claim_keeps_the_seat_and_a_refusal_then_aborts_it() {
    let (mut realm, gate, _client, _conn, mut stream) = joined_realm(7, 1);
    let hosted = host(&mut realm, vec![Verdict::Defer, Verdict::Reject]);
    send_join_as(&mut stream, CHARACTER, GAME_ID);
    gate.expect(&[
        Event::StageA,
        MockGate::stage_b(7),
        Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(7) },
    ]);
    // The refusal came on the retry, so the deferral kept the seat on its connection.
    let log = gate.log.lock().unwrap();
    assert_eq!(log.recv_timeout(WAIT).unwrap(), MockGate::abort(1, SEAT_ABORT_UNATTACHED));
    assert!(log.try_recv().is_err());
    assert_eq!(*hosted.lent.lock().unwrap(), [true, true]);
    drop(log);
    realm.stop.request_stop();
    hosted.game.join().unwrap().unwrap();
}

#[test]
fn an_accepted_claim_attaches_the_seat_without_an_abort() {
    let (mut realm, gate, _client, _conn, mut stream) = joined_realm(7, 1);
    let hosted = host(&mut realm, vec![Verdict::Accept { attach: true }]);
    send_join_as(&mut stream, CHARACTER, GAME_ID);
    gate.expect(&[
        Event::StageA,
        MockGate::stage_b(7),
        Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(7) },
    ]);
    let started = Instant::now();
    let attached = loop {
        if let Some(lease) = hosted.attached.lock().unwrap().first().cloned() {
            break lease;
        }
        assert!(started.elapsed() < WAIT, "the host never attached the seat");
        thread::yield_now();
    };
    assert_eq!((attached.lease_id, attached.attempt_id), (1, [1; 16]));
    realm.stop.request_stop();
    hosted.game.join().unwrap().unwrap();
    gate.expect(&[]);
}

#[test]
fn accepting_a_ticket_seat_without_attaching_its_lease_fails_closed() {
    let (mut realm, gate, _client, _conn, mut stream) = joined_realm(7, 1);
    let hosted = host(&mut realm, vec![Verdict::Accept { attach: false }]);
    send_join_as(&mut stream, CHARACTER, GAME_ID);
    gate.expect(&[
        Event::StageA,
        MockGate::stage_b(7),
        Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(7) },
        MockGate::abort(1, SEAT_ABORT_UNATTACHED),
    ]);
    let error = hosted.game.join().unwrap().expect_err("the host refuses the unattached lease");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

// ---- the canonical manifest digest ----

fn manifest(mods: &[(&str, &str)]) -> ModManifest {
    ModManifest {
        mods: mods
            .iter()
            .zip(1u16..)
            .map(|(&(id, version), channel_id)| ModManifestEntry {
                channel_id,
                mod_id: id.to_owned(),
                min_version: version.to_owned(),
                required: true,
            })
            .collect(),
    }
}

fn handshake(mods: &[(&str, &str)]) -> ModHandshake {
    ModHandshake {
        mods: mods
            .iter()
            .map(|&(id, version)| ClientModEntry { mod_id: id.to_owned(), version: version.to_owned() })
            .collect(),
        refusal_reason: None,
    }
}

#[test]
fn the_canonical_digest_matches_between_manifest_and_handshake_and_ignores_order() {
    use sha2::{Digest, Sha256};

    let vanilla: [u8; 32] = Sha256::digest(b"d2-mod-manifest/v1\0\0\0").into();
    assert_eq!(canonical_mod_manifest_digest(&ModManifest::default()), vanilla);
    assert_eq!(canonical_mod_handshake_digest(&ModHandshake::default()), vanilla);

    let mods = [("beta", "1.2.0"), ("alpha", "2.0.0")];
    let reversed = [("alpha", "2.0.0"), ("beta", "1.2.0")];
    let digest = canonical_mod_manifest_digest(&manifest(&mods));
    assert_eq!(digest, canonical_mod_handshake_digest(&handshake(&mods)));
    assert_eq!(digest, canonical_mod_handshake_digest(&handshake(&reversed)));
    let with_wide_states = handshake(&[mods[0], (d2_gs::d2r::WIDE_STATES, "1.0.0"), mods[1]]);
    assert_eq!(digest, canonical_mod_handshake_digest(&with_wide_states), "the wide state answer is no mod");
    let with_missile_outcomes = handshake(&[mods[0], (d2_gs::d2r::MISSILE_OUTCOMES, "1.0.0"), mods[1]]);
    assert_eq!(digest, canonical_mod_handshake_digest(&with_missile_outcomes), "the missile outcomes answer is no mod");
    assert_ne!(digest, vanilla);
    assert_ne!(digest, canonical_mod_manifest_digest(&manifest(&[("beta", "1.2.1"), ("alpha", "2.0.0")])));

    let mut expected = Sha256::new();
    expected.update(b"d2-mod-manifest/v1\0");
    expected.update(2u16.to_le_bytes());
    for (id, version) in reversed {
        expected.update((id.len() as u16).to_le_bytes());
        expected.update(id.as_bytes());
        expected.update((version.len() as u16).to_le_bytes());
        expected.update(version.as_bytes());
    }
    assert_eq!(digest, <[u8; 32]>::from(expected.finalize()));
}

#[test]
fn quic_admission_negotiates_missile_outcomes_without_changing_realm_proof_digest() {
    let (realm, gate) = Realm::ticket_realm(HD | ROTW_DLC, GAME);
    let client = client();

    // Old client ignores the optional core-missile-outcomes offer in its ModHandshake.
    let (_old_conn, mut old_stream) = realm.connect(&client);
    GsPreface::with_ticket(TicketSpec::valid(1, 7).raw()).write_to(&mut old_stream).unwrap();
    old_stream.set_read_timeout(Some(WAIT)).unwrap();
    d2_gs::d2r::negotiate_client_profile_and_proof(&mut old_stream, profile(), |_| Ok(presentation(7))).unwrap();
    let offered = ModManifest::read_from(&mut old_stream).unwrap();
    assert!(offered.offers_missile_outcomes());
    old_stream.write_all(&ModHandshake::default().encode().unwrap()).unwrap();
    old_stream.flush().unwrap();
    assert!(d2_gs::d2r::ModReject::read_from(&mut old_stream).unwrap().accepted);
    read_greeting(&mut old_stream);
    send_join_as(&mut old_stream, CHARACTER, GAME_ID);
    let old_logon = realm.logons.recv_timeout(WAIT).expect("old client is admitted");
    assert!(!old_logon.connection.missile_outcomes);
    gate.expect(&[
        Event::StageA,
        MockGate::stage_b(7),
        Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(7) },
    ]);

    // New client echoes core-missile-outcomes and still produces the identical realm proof digest.
    let (_new_conn, mut new_stream, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(2, 8), 8);
    let outcome = outcome.expect("new client is admitted");
    assert!(outcome.manifest_accepted.expect("mod manifest accepted").offers_missile_outcomes());
    read_greeting(&mut new_stream);
    send_join_as(&mut new_stream, CHARACTER, GAME_ID);
    let new_logon = realm.logons.recv_timeout(WAIT).expect("new client logon is routed");
    assert!(new_logon.connection.missile_outcomes);
    gate.expect(&[
        Event::StageA,
        MockGate::stage_b(8),
        Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: user_hash(8) },
    ]);
}
