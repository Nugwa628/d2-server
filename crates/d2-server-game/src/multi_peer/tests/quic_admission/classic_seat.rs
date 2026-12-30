// SPDX-License-Identifier: AGPL-3.0-or-later
//! The admission of a 1.14d seat: the proof its ticket names, once, on this connection.

use d2_gs::{
    d2gs::Position,
    d2r::{EXTENDED_CAPABILITIES, EXTENDED_STASH_CAPABILITIES, SeatProofOutcome, negotiate_client_seat_proof_and_mods},
    movement::MoveCommand,
    stash::{Action, Request},
};
use d2_tickets::{ProofBinding, SessionKey};

use std::sync::atomic::AtomicBool;

use super::*;
use crate::{
    multi_peer::{ClaimedSeat, InputBatch, LeaseRef, TicketReject},
    realm_proof::QuicAdmission,
    session::pong,
};

const PHONE: u8 = 3;

type Spoil = fn(&mut ProofBinding, &mut Vec<u8>);

/// A client that signs with `key`; `alter` can spoil what it signs.
fn dial(
    realm: &Realm,
    client: &QuicEndpoint,
    ticket: &TicketSpec,
    key: &SessionKey,
    alter: impl FnOnce(&mut ProofBinding, &mut Vec<u8>),
) -> (QuicConn, PeerStream, Result<SeatProofOutcome, ProofAndModsError>) {
    dial_as(realm, client, profile(), ticket, key, alter)
}

fn dial_as(
    realm: &Realm,
    client: &QuicEndpoint,
    profile: Profile,
    ticket: &TicketSpec,
    key: &SessionKey,
    alter: impl FnOnce(&mut ProofBinding, &mut Vec<u8>),
) -> (QuicConn, PeerStream, Result<SeatProofOutcome, ProofAndModsError>) {
    let (conn, mut stream) = realm.connect(client);
    GsPreface::with_ticket(ticket.raw()).write_to(&mut stream).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let exporter = conn.channel_binding().unwrap();
    let outcome = negotiate_client_seat_proof_and_mods(&mut stream, profile, &[], |challenge| {
        let (mut binding, mut signed) = (ProofBinding { exporter, nonce: challenge.nonce }, ticket.raw());
        alter(&mut binding, &mut signed);
        Ok(key.sign_seat(&binding, &signed))
    });
    (conn, stream, outcome)
}

fn phone(lease: u8, identity: u8) -> TicketSpec {
    TicketSpec { classic: PHONE, ..TicketSpec::valid(lease, identity) }
}

fn status<T>(outcome: Result<T, ProofAndModsError>) -> ProofStatus {
    match outcome {
        Err(ProofAndModsError::Proof(ProofNegotiationError::Rejected(result))) => result.status,
        Err(other) => panic!("another refusal: {other}"),
        Ok(_) => panic!("admitted"),
    }
}

#[test]
fn a_session_key_opens_the_seat_of_its_ticket_without_a_realm_proof() {
    let (realm, gate) = Realm::ticket_realm(HD, GAME);
    let client = client();
    let (_conn, mut stream, outcome) = dial(&realm, &client, &phone(1, 7), &session_key(PHONE), |_, _| {});
    outcome.unwrap();
    read_greeting(&mut stream);
    send_join_as(&mut stream, CHARACTER, GAME_ID);
    let mut logon = realm.logons.recv_timeout(WAIT).unwrap();
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 0);
    gate.expect(&[
        Event::StageA,
        MockGate::stage_b(0),
        Event::Take { game_id: GAME_ID, digest: vanilla_digest(), user_hash: NO_LOGIN },
    ]);
    let lease = logon.connection.take_lease().unwrap();
    assert_eq!((lease.lease().grant, lease.lease().dev_menu), (classic_grant(PHONE), false));

    // The account's D2R client cannot join beside its 1.14d seat, which stays in the game.
    let (_second, _stream, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(2, 7), 7);
    assert_eq!(status(outcome), ProofStatus::DuplicateIdentity);
    gate.expect(&[Event::StageA, MockGate::abort(2, SEAT_ABORT_PROOF)]);
    drop((lease, logon));
    gate.expect(&[MockGate::abort(1, SEAT_ABORT_UNATTACHED)]);

    // Once that seat ended the D2R client gets in, and then the 1.14d one does not.
    let (_third, _pc, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(3, 7), 7);
    outcome.unwrap();
    let (_fourth, _stream, outcome) = dial(&realm, &client, &phone(4, 7), &session_key(PHONE), |_, _| {});
    assert_eq!(status(outcome), ProofStatus::DuplicateIdentity);
}

#[test]
fn a_signature_that_is_not_for_this_ticket_and_connection_is_refused() {
    let (realm, gate) = Realm::ticket_realm(HD, GAME);
    let client = client();
    let spoiled: [(&str, u8, Spoil); 4] = [
        ("another session", 4, |_, _| {}),
        ("another connection", PHONE, |binding, _| binding.exporter[0] ^= 1),
        ("an old challenge", PHONE, |binding, _| binding.nonce[31] ^= 1),
        ("another ticket", PHONE, |_, ticket| ticket[0] ^= 1),
    ];
    for (name, key, alter) in spoiled {
        let (conn, mut stream, outcome) = dial(&realm, &client, &phone(1, 7), &session_key(key), alter);
        assert_eq!(status(outcome), ProofStatus::InvalidProof, "{name}");
        expect_rejected(&conn, &mut stream, ADMISSION_REJECTED_CODE);
        gate.expect(&[Event::StageA, MockGate::abort(1, SEAT_ABORT_PROOF)]);
    }
    assert_eq!(realm.gate.connections().total(), 0);
}

#[test]
fn neither_proof_stands_in_for_the_other() {
    let (realm, gate) = Realm::ticket_realm(HD, GAME);
    let client = client();
    // A realm proof where the ticket names a session key.
    let (conn, stream, outcome) = realm.dial_ticket(&client, &phone(1, 7), 7);
    assert!(outcome.is_err());
    drop((conn, stream));
    gate.expect(&[Event::StageA, MockGate::abort(1, SEAT_ABORT_PROOF)]);
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 0);
    // A session key where a D2R client's ticket asks for the realm proof.
    let native = TicketSpec::valid(2, 7);
    let (conn, stream, outcome) = dial(&realm, &client, &native, &session_key(PHONE), |_, _| {});
    assert!(outcome.is_err());
    drop((conn, stream));
    gate.expect(&[Event::StageA, MockGate::abort(2, SEAT_ABORT_PROOF)]);
    // The proof it names opens it.
    let (_conn, _stream, outcome) = realm.dial_ticket(&client, &TicketSpec { lease: 3, ..native }, 7);
    outcome.unwrap();
    gate.expect(&[Event::StageA, MockGate::stage_b(7)]);
}

#[test]
fn a_ban_covers_both_seats_of_a_bound_account_and_no_other_account() {
    let (realm, gate) = Realm::ticket_realm(HD, GAME);
    let client = client();
    let aborted = |lease| [Event::StageA, MockGate::abort(lease, SEAT_ABORT_PROOF)];
    realm.bans.ban(user_hash(7));
    let (_conn, _stream, outcome) = dial(&realm, &client, &phone(1, 7), &session_key(PHONE), |_, _| {});
    assert_eq!(status(outcome), ProofStatus::InvalidProof, "1.14d");
    gate.expect(&aborted(1));
    let (_conn, _stream, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(2, 7), 7);
    assert_eq!(status(outcome), ProofStatus::InvalidProof, "D2R");
    gate.expect(&aborted(2));
    // Another bound account, and one that no D2R client ever signed in to.
    for (lease, identity) in [(3, 8), (4, UNBOUND | 7)] {
        let (conn, stream, outcome) = dial(&realm, &client, &phone(lease, identity), &session_key(PHONE), |_, _| {});
        outcome.unwrap();
        gate.expect(&[Event::StageA, MockGate::stage_b(0)]);
        drop((conn, stream));
        gate.expect(&[MockGate::abort(lease, SEAT_ABORT_DISCONNECT)]);
    }
    // Only the ban kept the first one out.
    assert!(realm.bans.unban(&user_hash(7)));
    let (_conn, _stream, outcome) = dial(&realm, &client, &phone(5, 7), &session_key(PHONE), |_, _| {});
    outcome.unwrap();
}

#[test]
fn an_unbound_account_plays_one_session_at_a_time() {
    let (realm, _gate) = Realm::ticket_realm(HD, GAME);
    let client = client();
    let (_first, _stream, outcome) = dial(&realm, &client, &phone(1, UNBOUND | 7), &session_key(PHONE), |_, _| {});
    outcome.unwrap();
    let (_second, _stream, outcome) = dial(&realm, &client, &phone(2, UNBOUND | 7), &session_key(4), |_, _| {});
    assert_eq!(status(outcome), ProofStatus::InvalidProof, "the ticket names another key");
    let (_third, _stream, outcome) = dial(&realm, &client, &phone(3, UNBOUND | 7), &session_key(PHONE), |_, _| {});
    assert_eq!(status(outcome), ProofStatus::DuplicateIdentity);
}

// ---- a node with the shared stash ----

fn stash_node() -> Profile {
    Profile::new(95032, EXTENDED_STASH_CAPABILITIES).with_realm_proof()
}

/// What a 1.14d client without the shared stash selects.
fn phone_profile() -> Profile {
    Profile::new(95032, EXTENDED_CAPABILITIES).with_realm_proof()
}

const STASH_SEND: u32 = 1 << 2;
const STASH_TABS: u32 = 1 << 3;

/// The mock gate, with these mod channels on every 1.14d grant.
struct Granted {
    gate: Arc<MockGate>,
    channels: u32,
}

impl TicketAdmissionGate for Granted {
    fn stage_a_claim(&self, raw_ticket: &[u8]) -> Result<ClaimedSeat, TicketReject> {
        let mut seat = self.gate.stage_a_claim(raw_ticket)?;
        if let Some(grant) = &mut seat.grant {
            grant.capabilities.mod_channels = self.channels;
        }
        Ok(seat)
    }

    fn stage_b_verify(&self, claim: &ClaimedSeat, admission: &QuicAdmission) -> Result<(), TicketReject> {
        self.gate.stage_b_verify(claim, admission)
    }

    fn take_seat(
        &self,
        claim: &ClaimedSeat,
        request: &c2s::JoinGame,
        login: Option<&VerifiedLogin>,
        manifest_digest: [u8; 32],
    ) -> Result<LeaseRef, TicketReject> {
        self.gate.take_seat(claim, request, login, manifest_digest)
    }

    fn abort_seat(&self, lease_id: u64, lease_epoch: u64, attempt_id: [u8; 16], reason: u8) {
        self.gate.abort_seat(lease_id, lease_epoch, attempt_id, reason);
    }
}

fn stash_realm(channels: u32) -> (Realm, Arc<MockGate>) {
    let gate = MockGate::new(GAME);
    let tickets = Arc::new(Granted { gate: Arc::clone(&gate), channels }) as Arc<dyn TicketAdmissionGate>;
    (Realm::start_profile(stash_node(), HD, false, None, Some(tickets)), gate)
}

fn hello(realm: &Realm, client: &QuicEndpoint, ticket: &TicketSpec) -> [u8; PROFILE_LEN] {
    let (_conn, mut stream) = realm.connect(client);
    GsPreface::with_ticket(ticket.raw()).write_to(&mut stream).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut hello = [0; PROFILE_LEN];
    stream.read_exact(&mut hello).unwrap();
    hello
}

#[test]
fn only_a_d2r_or_stash_tabs_seat_is_told_of_the_shared_stash() {
    let client = client();
    for (channels, expected) in [
        (0, phone_profile()),
        (0xB3, phone_profile()),
        (STASH_SEND, phone_profile()),
        (STASH_TABS, stash_node()),
        (STASH_SEND | STASH_TABS, stash_node()),
    ] {
        let (realm, _gate) = stash_realm(channels);
        assert_eq!(hello(&realm, &client, &phone(1, 7)), expected.hello().unwrap(), "{channels:#x}");
        assert_eq!(hello(&realm, &client, &TicketSpec::valid(3, 9)), stash_node().hello().unwrap(), "D2R");
    }

    for (channels, profile) in [(0, phone_profile()), (STASH_TABS, stash_node())] {
        let (realm, _gate) = stash_realm(channels);
        let (_phone, _stream, outcome) = dial_as(&realm, &client, profile, &phone(4, 7), &session_key(PHONE), |_, _| {});
        outcome.unwrap();
        let (_pc, _stream, outcome) = realm.dial_ticket_as(&client, stash_node(), &TicketSpec::valid(6, 9), 9);
        outcome.unwrap();
    }
}

fn stash_request() -> Request {
    Request { generation: 1, nonce: 1, action: Action::DepositAll }
}

/// The frames of the ordinary and of the final checkpoint.
fn stash_frames() -> [Vec<u8>; 2] {
    [false, true].map(|last| stash_request().result(1, last).unwrap())
}

/// A one-seat game with the shared stash that reports what the host asks of it.
struct StashApp {
    seat: LeaseApp,
    checkpointed: bool,
    calls: mpsc::Sender<&'static str>,
}

impl MultiPeerApplication for StashApp {
    fn claim_realm_with_lease(
        &mut self,
        connection: ConnectionId,
        request: &c2s::JoinGame,
        available: &[PeerIdentity],
        login: Option<&VerifiedLogin>,
        lease: &mut Option<TakenLease>,
    ) -> io::Result<RealmClaim> {
        self.seat.claim_realm_with_lease(connection, request, available, login, lease)
    }

    fn game_flags(&self, peer: Peer) -> s2c::GameFlags {
        self.seat.game_flags(peer)
    }

    fn load(&mut self, peer: Peer) -> io::Result<ApplicationLoad> {
        self.seat.load(peer)
    }

    fn advance(&mut self, _: u32, _: &[PeerInput]) -> io::Result<Vec<PeerReply>> {
        Ok(Vec::new())
    }

    fn save(&mut self, _: Peer) -> io::Result<()> {
        let _ = self.calls.send("save");
        Ok(())
    }

    fn stash_request(&mut self, _: Peer, _: Request) -> io::Result<()> {
        let _ = self.calls.send("request");
        Ok(())
    }

    fn stash_output(&mut self, _: Peer, final_save: bool) -> io::Result<Vec<Vec<u8>>> {
        if !final_save && std::mem::replace(&mut self.checkpointed, true) {
            return Ok(Vec::new());
        }
        let _ = self.calls.send(if final_save { "final" } else { "checkpoint" });
        Ok(vec![stash_frames()[usize::from(final_save)].clone()])
    }
}

/// A D2R client, or a 1.14d one whose grant holds these mod channels.
#[derive(Clone, Copy)]
enum Seat {
    D2r,
    Classic(u32),
}

fn sit(seat: Seat) -> (Realm, Arc<QuicEndpoint>, QuicConn, PeerStream) {
    let channels = match seat {
        Seat::D2r => 0,
        Seat::Classic(channels) => channels,
    };
    let (realm, _gate) = stash_realm(channels);
    let client = client();
    let (conn, stream) = match seat {
        Seat::D2r => {
            let (conn, stream, outcome) = realm.dial_ticket_as(&client, stash_node(), &TicketSpec::valid(1, 7), 7);
            outcome.unwrap();
            (conn, stream)
        }
        Seat::Classic(channels) => {
            let profile = if channels & STASH_TABS != 0 { stash_node() } else { phone_profile() };
            let (conn, stream, outcome) =
                dial_as(&realm, &client, profile, &phone(1, 7), &session_key(PHONE), |_, _| {});
            outcome.unwrap();
            (conn, stream)
        }
    };
    (realm, client, conn, stream)
}

fn join(stream: &mut PeerStream) {
    read_greeting(stream);
    send_join_as(stream, CHARACTER, GAME_ID);
    stream.write_all(&ClientMessage::JoinAct(c2s::JoinAct {}).encode()).unwrap();
    stream.flush().unwrap();
}

/// Plays one session until the host stops, or until the client asks for something of the stash, and returns the bytes
/// after the greeting with the calls the game saw.
fn play(seat: Seat, asks: bool) -> (Vec<u8>, Vec<&'static str>) {
    let (mut realm, _client, _conn, mut stream) = sit(seat);
    let gets_frames = match seat {
        Seat::D2r => true,
        Seat::Classic(channels) => channels & STASH_TABS != 0,
    };
    let (calls, log) = mpsc::channel();
    let seat = LeaseApp { script: vec![Verdict::Accept { attach: true }], lent: Arc::default(), attached: Arc::default() };
    let mut app = StashApp { seat, checkpointed: false, calls };
    let (logons, stop) = (realm.hosted(), realm.stop.clone());
    let game = thread::spawn(move || run_realm_routed(logons, Compression::Raw, [PeerIdentity(1)], &mut app, &stop));

    join(&mut stream);
    let mut seen = vec![log.recv_timeout(WAIT).expect("the first checkpoint")];
    if asks {
        stream.write_all(&stash_request().encode().unwrap()).unwrap();
        stream.flush().unwrap();
        seen.push(log.recv_timeout(WAIT).expect("the request or the end of the session"));
    }
    let mut wire = Vec::new();
    let mut chunk = [0; 256];
    if !asks {
        // A stop drops what is still queued, so wait for the pong and, on a seat that gets it, the checkpoint.
        let checkpoint = stash_frames()[0].clone();
        stream.write_all(&ClientMessage::Move(MoveCommand::Ping { tick: 1, delay: 0 }).encode()).unwrap();
        stream.flush().unwrap();
        let pong = pong().encode();
        let has = |wire: &[u8], wanted: &[u8]| wire.windows(wanted.len()).any(|part| part == wanted);
        while !has(&wire, &pong) || (gets_frames && !has(&wire, &checkpoint)) {
            let read = stream.read(&mut chunk).unwrap();
            assert_ne!(read, 0, "the session ended early");
            wire.extend_from_slice(&chunk[..read]);
        }
    }
    realm.stop.request_stop();
    while let Ok(read @ 1..) = stream.read(&mut chunk) {
        wire.extend_from_slice(&chunk[..read]);
    }
    drop(stream);
    game.join().unwrap().unwrap();
    seen.extend(log.try_iter());
    (wire, seen)
}

#[test]
fn a_classic_seat_keeps_its_stash_checkpoints_but_never_sees_their_frames() {
    let (mut d2r, seen) = play(Seat::D2r, false);
    assert_eq!(seen[..2], ["checkpoint", "final"]);
    let (classic, classic_seen) = play(Seat::Classic(STASH_SEND), false);
    assert_eq!(classic_seen, seen, "the same saves at the same moments");
    for frame in stash_frames() {
        let at = d2r.windows(frame.len()).position(|part| part == frame).expect("a D2R client gets the frame");
        d2r.drain(at..at + frame.len());
    }
    assert_eq!(classic, d2r, "nothing else differs");
}

#[test]
fn a_classic_seat_cannot_ask_for_the_shared_stash() {
    assert_eq!(play(Seat::D2r, true).1[..2], ["checkpoint", "request"]);
    let seen = play(Seat::Classic(STASH_SEND), true).1;
    assert!(!seen.contains(&"request") && seen.contains(&"save"), "{seen:?}");
}

#[test]
fn a_granted_classic_seat_gets_its_stash_frames_and_may_ask() {
    let (mut d2r, seen) = play(Seat::D2r, false);
    let (mut classic, classic_seen) = play(Seat::Classic(STASH_TABS), false);
    assert_eq!(classic_seen, seen);
    // A frame may fall on either side of the pong, so each is taken out where it is.
    for frame in stash_frames() {
        for wire in [&mut d2r, &mut classic] {
            let at = wire.windows(frame.len()).position(|part| part == frame).expect("both get the frame");
            wire.drain(at..at + frame.len());
        }
    }
    assert_eq!(classic, d2r, "nothing else differs");
    assert_eq!(play(Seat::Classic(STASH_TABS), true).1[..2], ["checkpoint", "request"]);
}

// ---- input held while a stash write is pending ----

#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    Message(u8),
    Command(Vec<u8>),
    Request,
}

/// Defers its peer's input from the first mod message until the test releases it, like a pending stash write.
struct PendingApp {
    inner: StashApp,
    pending: Arc<AtomicBool>,
    log: mpsc::Sender<Call>,
    ticks: mpsc::Sender<()>,
    first: bool,
    /// The write of the first message is confirmed within its own frame.
    confirms_at_once: bool,
    replies: Vec<Vec<u8>>,
    snapshot: Option<Vec<u8>>,
}

impl MultiPeerApplication for PendingApp {
    fn claim_realm_with_lease(
        &mut self,
        connection: ConnectionId,
        request: &c2s::JoinGame,
        available: &[PeerIdentity],
        login: Option<&VerifiedLogin>,
        lease: &mut Option<TakenLease>,
    ) -> io::Result<RealmClaim> {
        self.inner.claim_realm_with_lease(connection, request, available, login, lease)
    }

    fn game_flags(&self, peer: Peer) -> s2c::GameFlags {
        self.inner.game_flags(peer)
    }

    fn load(&mut self, peer: Peer) -> io::Result<ApplicationLoad> {
        self.inner.load(peer)
    }

    fn input_batch(&self, _: Peer) -> InputBatch {
        if self.pending.load(Ordering::SeqCst) { InputBatch::Deferred } else { InputBatch::Normal }
    }

    fn advance(&mut self, _: u32, inputs: &[PeerInput]) -> io::Result<Vec<PeerReply>> {
        for input in inputs {
            let _ = self.log.send(Call::Command(input.frame.clone()));
        }
        let _ = self.ticks.send(());
        Ok(Vec::new())
    }

    fn save(&mut self, peer: Peer) -> io::Result<()> {
        self.inner.save(peer)
    }

    fn mod_message_request(&mut self, _: Peer, _: u16, payload: Vec<u8>) -> io::Result<()> {
        if std::mem::take(&mut self.first) {
            if self.confirms_at_once {
                self.replies.push(sent_reply());
                self.snapshot = Some(edit_snapshot());
            } else {
                self.pending.store(true, Ordering::SeqCst);
            }
        }
        let _ = self.log.send(Call::Message(payload[0]));
        Ok(())
    }

    fn stash_request(&mut self, _: Peer, _: Request) -> io::Result<()> {
        let _ = self.log.send(Call::Request);
        Ok(())
    }

    fn take_mod_messages(&mut self, _: Peer) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.replies)
    }

    fn stash_output(&mut self, peer: Peer, final_save: bool) -> io::Result<Vec<Vec<u8>>> {
        if !final_save && let Some(snapshot) = self.snapshot.take() {
            return Ok(vec![snapshot]);
        }
        self.inner.stash_output(peer, final_save)
    }
}

fn sent_reply() -> Vec<u8> {
    d2_gs::d2r::encode_mod_message(1, b"Sent").unwrap()
}

fn edit_snapshot() -> Vec<u8> {
    stash_request().result(2, false).unwrap()
}

fn mod_message(n: u8) -> Vec<u8> {
    d2_gs::d2r::encode_mod_message(1, &[n]).unwrap()
}

/// A D2R session on a `PendingApp`, loaded and past its first checkpoint.
struct PendingSession {
    realm: Realm,
    _client: Arc<QuicEndpoint>,
    _conn: QuicConn,
    stream: PeerStream,
    game: thread::JoinHandle<io::Result<()>>,
    pending: Arc<AtomicBool>,
    inner_log: mpsc::Receiver<&'static str>,
    seen: mpsc::Receiver<Call>,
    ticked: mpsc::Receiver<()>,
}

impl PendingSession {
    fn start(confirms_at_once: bool) -> Self {
        let (mut realm, client, conn, mut stream) = sit(Seat::D2r);
        let (calls, inner_log) = mpsc::channel();
        let (log, seen) = mpsc::channel();
        let (ticks, ticked) = mpsc::channel();
        let pending = Arc::new(AtomicBool::new(false));
        let seat = LeaseApp { script: vec![Verdict::Accept { attach: true }], lent: Arc::default(), attached: Arc::default() };
        let mut app = PendingApp {
            inner: StashApp { seat, checkpointed: false, calls },
            pending: Arc::clone(&pending),
            log,
            ticks,
            first: true,
            confirms_at_once,
            replies: Vec::new(),
            snapshot: None,
        };
        let (logons, stop) = (realm.hosted(), realm.stop.clone());
        let game = thread::spawn(move || run_realm_routed(logons, Compression::Raw, [PeerIdentity(1)], &mut app, &stop));
        join(&mut stream);
        inner_log.recv_timeout(WAIT).expect("the first checkpoint");
        Self { realm, _client: client, _conn: conn, stream, game, pending, inner_log, seen, ticked }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).unwrap();
        self.stream.flush().unwrap();
    }

    fn stop(self) {
        self.realm.stop.request_stop();
        drop(self.stream);
        self.game.join().unwrap().unwrap();
    }
}

/// Sends `bytes`, whose first mod message holds the peer's input, then a stash request. Returns the calls seen while
/// held, and then those after the release; `None` if the host closed the session instead.
fn hold(mut bytes: Vec<u8>) -> (Vec<Call>, Option<Vec<Call>>) {
    let mut session = PendingSession::start(false);
    bytes.extend(stash_request().encode().unwrap());
    session.send(&bytes);
    let mut held = Vec::new();
    while !matches!(held.last(), Some(Call::Message(_))) {
        held.push(session.seen.recv_timeout(WAIT).expect("the first message"));
    }
    while session.ticked.try_recv().is_ok() {}
    // A closed only seat ends the ticks.
    for _ in 0..5 {
        if session.ticked.recv_timeout(Duration::from_secs(1)).is_err() {
            break;
        }
    }
    held.extend(session.seen.try_iter());
    let closed = session.inner_log.try_iter().any(|call| call == "save");
    session.pending.store(false, Ordering::SeqCst);
    let released = (!closed).then(|| {
        let mut released = Vec::new();
        while released.last() != Some(&Call::Request) {
            released.push(session.seen.recv_timeout(WAIT).expect("the held input"));
        }
        released
    });
    session.stop();
    (held, released)
}

fn mod_messages(count: u8) -> Vec<u8> {
    (0..count).flat_map(mod_message).collect()
}

#[test]
fn input_behind_a_pending_write_waits_in_order() {
    let (held, released) = hold(mod_messages(65));
    assert_eq!(held, [Call::Message(0)]);
    let expected: Vec<Call> = (1..65).map(Call::Message).chain([Call::Request]).collect();
    assert_eq!(released, Some(expected));
}

#[test]
fn more_than_the_queue_cap_behind_a_pending_write_closes_the_session() {
    assert_eq!(hold(mod_messages(66)), (vec![Call::Message(0)], None));
}

#[test]
fn native_commands_and_mod_messages_keep_their_order_around_a_pending_write() {
    let command = |x| ClientMessage::Move(MoveCommand::Walk(Position { x, y: 1 })).encode();
    let bytes = [command(1), mod_message(0), command(2), mod_message(1), command(3), mod_message(2)].concat();
    let (held, released) = hold(bytes);
    assert_eq!(held, [Call::Command(command(1)), Call::Message(0)]);
    let expected = [
        Call::Command(command(2)),
        Call::Message(1),
        Call::Command(command(3)),
        Call::Message(2),
        Call::Request,
    ];
    assert_eq!(released.as_deref(), Some(&expected[..]));
}

#[test]
fn a_write_confirmed_within_its_frame_shows_its_snapshot_after_the_reply() {
    let mut session = PendingSession::start(true);
    session.send(&mod_message(0));
    let (reply, snapshot) = (sent_reply(), edit_snapshot());
    let find = |wire: &[u8], wanted: &[u8]| wire.windows(wanted.len()).position(|part| part == wanted);
    let (mut wire, mut chunk) = (Vec::new(), [0; 256]);
    while find(&wire, &reply).is_none() || find(&wire, &snapshot).is_none() {
        let read = session.stream.read(&mut chunk).unwrap();
        assert_ne!(read, 0, "the session ended early");
        wire.extend_from_slice(&chunk[..read]);
    }
    assert!(find(&wire, &reply) < find(&wire, &snapshot), "{wire:?}");
    session.stop();
}
