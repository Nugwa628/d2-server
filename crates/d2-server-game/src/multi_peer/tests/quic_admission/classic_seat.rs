// SPDX-License-Identifier: AGPL-3.0-or-later
//! The admission of a 1.14d seat: the proof its ticket names, once, on this connection.

use d2_gs::{
    d2r::{EXTENDED_CAPABILITIES, EXTENDED_STASH_CAPABILITIES, SeatProofOutcome, negotiate_client_seat_proof_and_mods},
    movement::MoveCommand,
    stash::{Action, Request},
};
use d2_tickets::{ProofBinding, SessionKey};

use super::*;
use crate::session::pong;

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

/// What a 1.14d client selects; it never knows the shared stash.
fn phone_profile() -> Profile {
    Profile::new(95032, EXTENDED_CAPABILITIES).with_realm_proof()
}

fn stash_realm() -> (Realm, Arc<MockGate>) {
    let gate = MockGate::new(GAME);
    let tickets = Arc::clone(&gate) as Arc<dyn TicketAdmissionGate>;
    (Realm::start_profile(stash_node(), HD, false, None, Some(tickets)), gate)
}

#[test]
fn only_a_d2r_seat_is_told_of_the_shared_stash() {
    let (realm, _gate) = stash_realm();
    let client = client();
    for (name, ticket, expected) in [
        ("1.14d", phone(1, 7), phone_profile()),
        ("D2R", TicketSpec::valid(3, 9), stash_node()),
    ] {
        let (_conn, mut stream) = realm.connect(&client);
        GsPreface::with_ticket(ticket.raw()).write_to(&mut stream).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        let mut hello = [0; PROFILE_LEN];
        stream.read_exact(&mut hello).unwrap();
        assert_eq!(hello, expected.hello().unwrap(), "{name}");
    }

    let (_phone, _stream, outcome) = dial_as(&realm, &client, phone_profile(), &phone(4, 7), &session_key(PHONE), |_, _| {});
    outcome.unwrap();
    let (_pc, _stream, outcome) = realm.dial_ticket_as(&client, stash_node(), &TicketSpec::valid(6, 9), 9);
    outcome.unwrap();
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

/// Plays one session until the host stops, or until the client asks for something of the stash, and returns the bytes
/// after the greeting with the calls the game saw.
fn play(d2r: bool, asks: bool) -> (Vec<u8>, Vec<&'static str>) {
    let (mut realm, _gate) = stash_realm();
    let client = client();
    let (_conn, mut stream) = if d2r {
        let (conn, stream, outcome) = realm.dial_ticket_as(&client, stash_node(), &TicketSpec::valid(1, 7), 7);
        outcome.unwrap();
        (conn, stream)
    } else {
        let (conn, stream, outcome) =
            dial_as(&realm, &client, phone_profile(), &phone(1, 7), &session_key(PHONE), |_, _| {});
        outcome.unwrap();
        (conn, stream)
    };
    let (calls, log) = mpsc::channel();
    let seat = LeaseApp { script: vec![Verdict::Accept { attach: true }], lent: Arc::default(), attached: Arc::default() };
    let mut app = StashApp { seat, checkpointed: false, calls };
    let (logons, stop) = (realm.hosted(), realm.stop.clone());
    let game = thread::spawn(move || run_realm_routed(logons, Compression::Raw, [PeerIdentity(1)], &mut app, &stop));

    read_greeting(&mut stream);
    send_join_as(&mut stream, CHARACTER, GAME_ID);
    stream.write_all(&ClientMessage::JoinAct(c2s::JoinAct {}).encode()).unwrap();
    stream.flush().unwrap();
    let mut seen = vec![log.recv_timeout(WAIT).expect("the first checkpoint")];
    if asks {
        stream.write_all(&stash_request().encode().unwrap()).unwrap();
        stream.flush().unwrap();
        seen.push(log.recv_timeout(WAIT).expect("the request or the end of the session"));
    }
    let mut wire = Vec::new();
    let mut chunk = [0; 256];
    if !asks {
        // A stop drops what is still queued. The answer to a ping comes behind the checkpoint.
        stream.write_all(&ClientMessage::Move(MoveCommand::Ping { tick: 1, delay: 0 }).encode()).unwrap();
        stream.flush().unwrap();
        let pong = pong().encode();
        while !wire.windows(pong.len()).any(|part| part == pong) {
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
    let (mut d2r, seen) = play(true, false);
    assert_eq!(seen[..2], ["checkpoint", "final"]);
    let (classic, classic_seen) = play(false, false);
    assert_eq!(classic_seen, seen, "the same saves at the same moments");
    for frame in stash_frames() {
        let at = d2r.windows(frame.len()).position(|part| part == frame).expect("a D2R client gets the frame");
        d2r.drain(at..at + frame.len());
    }
    assert_eq!(classic, d2r, "nothing else differs");
}

#[test]
fn a_classic_seat_cannot_ask_for_the_shared_stash() {
    assert_eq!(play(true, true).1[..2], ["checkpoint", "request"]);
    let seen = play(false, true).1;
    assert!(!seen.contains(&"request") && seen.contains(&"save"), "{seen:?}");
}
