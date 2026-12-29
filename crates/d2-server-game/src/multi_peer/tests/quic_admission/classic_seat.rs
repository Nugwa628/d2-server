// SPDX-License-Identifier: AGPL-3.0-or-later
//! The admission of a 1.14d seat: the proof its ticket names, once, on this connection.

use d2_gs::d2r::{SeatProofOutcome, negotiate_client_seat_proof_and_mods};
use d2_tickets::{DeviceKey, ProofBinding};

use super::*;

const PHONE: u8 = 3;

/// A client that signs with `key`; `alter` can spoil what it signs.
fn dial(
    realm: &Realm,
    client: &QuicEndpoint,
    ticket: &TicketSpec,
    key: &DeviceKey,
    alter: impl FnOnce(&mut ProofBinding, &mut Vec<u8>),
) -> (QuicConn, PeerStream, Result<SeatProofOutcome, ProofAndModsError>) {
    let (conn, mut stream) = realm.connect(client);
    GsPreface::with_ticket(ticket.raw()).write_to(&mut stream).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let exporter = conn.channel_binding().unwrap();
    let outcome = negotiate_client_seat_proof_and_mods(&mut stream, profile(), &[], |challenge| {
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
fn a_device_key_opens_the_seat_of_its_ticket_without_a_realm_proof() {
    let (realm, gate) = Realm::ticket_realm(HD, GAME);
    let client = client();
    let (_conn, mut stream, outcome) = dial(&realm, &client, &phone(1, 7), &device_key(PHONE), |_, _| {});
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

    // The owner's PC cannot join beside their own phone, which stays in the game.
    let (_second, _stream, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(2, 7), 7);
    assert_eq!(status(outcome), ProofStatus::DuplicateIdentity);
    gate.expect(&[Event::StageA, MockGate::abort(2, SEAT_ABORT_PROOF)]);
    drop((lease, logon));
    gate.expect(&[MockGate::abort(1, SEAT_ABORT_UNATTACHED)]);

    // Once the phone's seat ended the PC gets in, and then the phone does not.
    let (_third, _pc, outcome) = realm.dial_ticket(&client, &TicketSpec::valid(3, 7), 7);
    outcome.unwrap();
    let (_fourth, _stream, outcome) = dial(&realm, &client, &phone(4, 7), &device_key(PHONE), |_, _| {});
    assert_eq!(status(outcome), ProofStatus::DuplicateIdentity);
}

#[test]
fn a_signature_that_is_not_for_this_ticket_and_connection_is_refused() {
    let (realm, gate) = Realm::ticket_realm(HD, GAME);
    let client = client();
    let spoiled: [(&str, u8, fn(&mut ProofBinding, &mut Vec<u8>)); 4] = [
        ("another device", 4, |_, _| {}),
        ("another connection", PHONE, |binding, _| binding.exporter[0] ^= 1),
        ("an old challenge", PHONE, |binding, _| binding.nonce[31] ^= 1),
        ("another ticket", PHONE, |_, ticket| ticket[0] ^= 1),
    ];
    for (name, key, alter) in spoiled {
        let (conn, mut stream, outcome) = dial(&realm, &client, &phone(1, 7), &device_key(key), alter);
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
    // An owner's realm proof where the ticket names a device.
    let (conn, stream, outcome) = realm.dial_ticket(&client, &phone(1, 7), 7);
    assert!(outcome.is_err());
    drop((conn, stream));
    gate.expect(&[Event::StageA, MockGate::abort(1, SEAT_ABORT_PROOF)]);
    assert_eq!(realm.verifier.calls.load(Ordering::SeqCst), 0);
    // A device where the ticket names the realm proof.
    let owner = TicketSpec { classic: OWNER_PROOF, ..TicketSpec::valid(2, 7) };
    let (conn, stream, outcome) = dial(&realm, &client, &owner, &device_key(PHONE), |_, _| {});
    assert!(outcome.is_err());
    drop((conn, stream));
    gate.expect(&[Event::StageA, MockGate::abort(2, SEAT_ABORT_PROOF)]);
    // The proof it names opens it.
    let (_conn, _stream, outcome) = realm.dial_ticket(&client, &TicketSpec { lease: 3, ..owner }, 7);
    outcome.unwrap();
    gate.expect(&[Event::StageA, MockGate::stage_b(7)]);
}

#[test]
fn a_ban_of_the_owner_covers_their_phone() {
    let (realm, gate) = Realm::ticket_realm(HD, GAME);
    let client = client();
    realm.bans.ban(user_hash(7));
    let (_conn, _stream, outcome) = dial(&realm, &client, &phone(1, 7), &device_key(PHONE), |_, _| {});
    assert_eq!(status(outcome), ProofStatus::InvalidProof);
    gate.expect(&[Event::StageA, MockGate::abort(1, SEAT_ABORT_PROOF)]);
    let (_conn, _stream, outcome) = dial(&realm, &client, &phone(2, 8), &device_key(PHONE), |_, _| {});
    outcome.unwrap();
}
