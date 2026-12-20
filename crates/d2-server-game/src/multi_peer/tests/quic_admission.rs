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
    d2gs_messages::{ClientMessage, c2s},
    d2r::{
        ALL_CAPABILITIES, MACHINE_HASH_SIZE, ModHandshake, ModNegotiationError, PROFILE_LEN, PROOF_SIZE, Profile,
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

use crate::{
    host::StopHandle,
    multi_peer::{
        ADMISSION_REJECTED_CODE, CONNECTION_CAP_CODE, PREFACE_REJECTED_CODE, RealmLogon, quic_admission,
        route_realm_logons, route_realm_logons_with_proof,
    },
    realm_proof::{
        BanList, DEFAULT_CHALLENGE_TTL_SECS, RealmProofGate, RealmProofVerifier, SessionRegistry, VerifiedLogin,
    },
    session::{ADMISSION_TIMEOUT, QUIC_ADMISSION_TIMEOUT, admission_timeout},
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
                route_realm_logons_with_proof(
                    listener,
                    Compression::Raw,
                    None,
                    8,
                    &stop,
                    Some(profile()),
                    Some(gate),
                    &mut route,
                )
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
