// SPDX-License-Identifier: AGPL-3.0-or-later
//! The hub ends the seat of one 1.14d player: that player leaves with one final save, the other keeps playing.
use d2_link::control::{ClassicSeatOffer, SeatEnd, SeatEndReason};
use d2_save::layout::d2r_head::D2rHead;
use d2_tickets::{
    Principal, SEAT_CAP_CLASS7, SEAT_CAP_CLASSIC_114D, SEAT_CAP_EDITION3_WITHOUT_DLC, SeatCapabilities, SeatGrant,
    SeatProofKind, SeatTicketBody, SessionKey,
};

use super::{
    save_isolation::{
        Data, HERO, MATE, Rig, attach_native, join_late, refuse_load, reject, vanilla, with_two_seats_on, word,
    },
    *,
};
use crate::{character::native_starter, data_source::DataRoot};

const CLASSIC_NODE: u16 = EDITION_MASK_NATIVE | d2_link::EDITION_MASK_CLASSIC_SEATS;

pub(super) fn classic_grant(seed: u8) -> SeatGrant {
    SeatGrant {
        principal: Principal::Classic,
        proof: SeatProofKind::SessionKey(SessionKey::from_seed(&[seed; 32]).public()),
        capabilities: SeatCapabilities { flags: SEAT_CAP_CLASSIC_114D | SEAT_CAP_EDITION3_WITHOUT_DLC, mod_channels: 0 },
        entitlements: 0,
    }
}

/// The hub's offer of a classic seat, without the hero. Returns the signed ticket.
fn announce_classic(f: &mut Fixture, lease: u64, character: &str, grant: SeatGrant) -> Vec<u8> {
    let hub_now = unix_ms();
    let (nonce, identity_ref) = ([lease as u8; 16], [0x70 + lease as u8; 16]);
    let ticket = TicketBody {
        hardcore: false,
        ladder: false,
        edition: 1,
        issued_ms: hub_now,
        ttl_ms: TICKET_TTL_MS,
        nonce,
        lease_id: lease,
        lease_epoch: 1,
        node_id: encode_node_id("node-a").unwrap(),
        node_cert_sha256: f.identity.fingerprint(),
        gsid: 7,
        game_uid: GAME,
        request_id: lease as u16,
        account_ref: [lease as u8; 16],
        character: encode_character_name(character).unwrap(),
        mod_manifest_sha256: MANIFEST,
        incarnation: [0x44; 16],
        identity_ref,
        dev_menu: false,
    };
    let signed = signer().sign_seat(&SeatTicketBody { ticket, grant }).unwrap().to_vec();
    f.conn.send(&ControlFrame::ClassicSeatOffer(ClassicSeatOffer {
        offer: SeatOffer {
            lease_id: lease,
            lease_epoch: 1,
            game_uid: GAME,
            request_id: lease as u16,
            offer_expires_hub_ms: hub_now + 30_000,
            account_ref: [lease as u8; 16],
            identity_ref,
            account: format!("Acct{lease}"),
            character: character.into(),
            edition: 1,
            mode_flags: 0,
            requires_stash: true,
            ticket_nonce_hash: nonce_hash(&nonce),
        },
        grant,
    }));
    signed
}

/// The hub offers a classic seat for the hero in `image` and signs its ticket.
fn offer_classic(f: &mut Fixture, lease: u64, character: &str, grant: SeatGrant, image: Vec<u8>, stash: Vec<u8>) -> Vec<u8> {
    let record = SeatRecord {
        lease_id: lease,
        lease_epoch: 1,
        game_uid: GAME,
        char_rev: 10,
        char_sha256: sha(&image),
        char_image: image,
        stash: Some((1, sha(&stash), stash)),
    };
    offer_classic_record(f, character, grant, record)
}

pub(super) fn offer_classic_record(f: &mut Fixture, character: &str, grant: SeatGrant, record: SeatRecord) -> Vec<u8> {
    let signed = announce_classic(f, record.lease_id, character, grant);
    f.conn.send_uni(&record.encode().unwrap());
    signed
}

fn no_login() -> QuicAdmission {
    QuicAdmission { login: None, ..admission(USER_HASH, 0, MANIFEST) }
}

fn attach_classic(f: &mut Fixture, lease: u64, character: &str, image: Vec<u8>, stash: Vec<u8>) {
    let grant = classic_grant(lease as u8);
    let ticket = offer_classic(f, lease, character, grant, image, stash);
    take_classic(f, lease, character, grant, ticket);
    f.node.attach_seat(GAME, lease, 1).unwrap();
}

/// The hub offers the seat of `record`, and the node takes it. The world has not attached it.
pub(super) fn take_classic_record(f: &mut Fixture, character: &str, record: SeatRecord) -> LeaseRef {
    let grant = classic_grant(record.lease_id as u8);
    take_classic_granted(f, character, grant, record).1
}

/// Like `take_classic_record`, under `grant`.
pub(super) fn take_classic_granted(f: &mut Fixture, character: &str, grant: SeatGrant, record: SeatRecord) -> (ClaimedSeat, LeaseRef) {
    let lease = record.lease_id;
    let ticket = offer_classic_record(f, character, grant, record);
    take_classic(f, lease, character, grant, ticket)
}

fn take_classic(f: &mut Fixture, lease: u64, character: &str, grant: SeatGrant, ticket: Vec<u8>) -> (ClaimedSeat, LeaseRef) {
    assert!(matches!(f.conn.next(), ControlFrame::SeatOfferAck { ok: true, .. }));
    let claimed = claim(f, ticket);
    assert_eq!(claimed.grant, Some(grant));
    f.gate.stage_b_verify(&claimed, &no_login()).unwrap();
    let gate = LinkTicketGate::new(f.node.clone(), Arc::clone(&f.games));
    let (taken, request) = (claimed.clone(), join(character, 1));
    let taking = std::thread::spawn(move || gate.take_seat(&taken, &request, None, MANIFEST));
    let ControlFrame::SeatTakeDevice(take) = f.conn.next() else { panic!("no classic take") };
    assert_eq!((take.lease_id, &take.device_key), (lease, grant.session_key()));
    f.conn.send(&ControlFrame::SeatTakeAck {
        lease_id: lease,
        lease_epoch: 1,
        attempt_id: take.attempt_id,
        verdict: SeatTakeVerdict::Active,
    });
    (claimed, taking.join().unwrap().unwrap())
}

/// A 1.14d player ("Hero") and a D2R player ("Mate") in one game.
fn with_a_classic_player(run: impl FnOnce(&mut Rig<'_>, &mut LinkHost)) {
    with_a_classic_player_on(vanilla(), run);
}

/// Like `with_a_classic_player`, on the given data.
pub(super) fn with_a_classic_player_on(data: Option<Data>, run: impl FnOnce(&mut Rig<'_>, &mut LinkHost)) {
    with_two_seats_on(
        data,
        || linked_for(CLASSIC_NODE),
        |f, lease, name, image, stash| {
            let attach = if lease == HERO { attach_classic } else { attach_native };
            attach(f, lease, name, image, stash);
        },
        |rig| {
            let mut host = LinkHost::new(rig.f.node.clone(), Arc::clone(&rig.f.games));
            host.track(GAME, Arc::clone(&rig.app.link.as_ref().unwrap().shared));
            run(rig, &mut host);
        },
    );
}

fn seat_end(lease_id: u64) -> ControlFrame {
    ControlFrame::SeatEnd(SeatEnd { lease_id, lease_epoch: 1, reason: SeatEndReason::AccountClosed })
}

/// The hub ends `lease` and the host hands it to the game.
pub(super) fn end(rig: &mut Rig<'_>, host: &mut LinkHost, lease: u64) {
    rig.f.conn.send(&seat_end(lease));
    let node = rig.f.node.clone();
    wait_for_signal(&node, host, |signal| matches!(signal, LinkSignal::SeatEnd { lease_id, .. } if *lease_id == lease));
}

/// Nothing the hub repeats now reaches the game.
fn end_for_nothing(rig: &mut Rig<'_>, host: &mut LinkHost, lease: u64) {
    rig.f.conn.send(&seat_end(lease));
    for signal in rig.f.node.wait_signals(Duration::from_millis(300)) {
        assert!(!matches!(signal, LinkSignal::SeatEnd { .. } | LinkSignal::SeatLost { .. } | LinkSignal::GameAborted { .. }), "{signal:?}");
        host.apply(signal);
    }
    assert!(rig.app.take_disconnect_requests().is_empty());
    assert!(rig.app.take_ended_joiners().is_empty());
}

/// What the peer loop does with a player the application wants gone.
fn leave(rig: &mut Rig<'_>, peer: Peer) {
    assert_eq!(rig.app.take_disconnect_requests(), [(peer, multi_peer::DISCONNECT_LEFT)]);
    rig.app.live_remove(peer, multi_peer::LiveDeparture::Disconnected(multi_peer::DISCONNECT_LEFT));
    rig.app.save_on_cleanup(peer).unwrap();
    rig.app.retire(peer).unwrap();
}

/// The other player goes on and leaves later with everything.
fn mate_plays_on(rig: &mut Rig<'_>, carried: usize) {
    let mate = rig.peers[1];
    for round in 0..3 {
        rig.step();
        rig.progress(1, 0x70 + round);
        rig.periodic();
        let saved = rig.saved();
        assert_eq!(saved.keys().collect::<Vec<_>>(), [&MATE]);
        assert_eq!(word(&saved[&MATE]), 0x70 + round);
        assert_eq!(saved[&MATE].items.player.items.len(), carried);
    }
    rig.progress(1, 0x7F);
    rig.app.live_remove(mate, multi_peer::LiveDeparture::Left);
    rig.app.save_on_cleanup(mate).unwrap();
    assert_eq!(word(&rig.saved()[&MATE]), 0x7F);
    assert!(!rig.halted());
}

#[test]
fn a_player_in_the_world_leaves_with_one_final_save_however_often_the_hub_asks() {
    with_a_classic_player(|rig, host| {
        let [hero, mate] = rig.peers;
        let carried = [hero, mate].map(|peer| rig.world().carried_units(peer).len());
        rig.progress(0, 0x20);
        rig.progress(1, 0x40);
        end(rig, host, HERO);
        end(rig, host, HERO);
        // Asked again in every frame until the player is gone.
        assert_eq!(rig.app.take_disconnect_requests(), [(hero, multi_peer::DISCONNECT_LEFT)]);
        leave(rig, hero);
        end_for_nothing(rig, host, HERO);
        let saved = rig.saved();
        assert_eq!((word(&saved[&HERO]), word(&saved[&MATE])), (0x20, 0x40));
        assert_eq!([HERO, MATE].map(|lease| saved[&lease].items.player.items.len()), carried);
        end_for_nothing(rig, host, HERO);
        mate_plays_on(rig, carried[1]);
    });
}

#[test]
fn a_player_ended_during_a_save_leaves_with_the_newer_one() {
    with_a_classic_player(|rig, host| {
        let [hero, mate] = rig.peers;
        let carried = rig.world().carried_units(mate).len();
        rig.progress(0, 0x20);
        rig.progress(1, 0x40);
        rig.periodic();
        // The hub has not answered that save yet.
        rig.progress(0, 0x21);
        end(rig, host, HERO);
        leave(rig, hero);
        let first = rig.saved();
        assert_eq!((word(&first[&HERO]), word(&first[&MATE])), (0x20, 0x40));
        assert_eq!(word(&rig.saved()[&HERO]), 0x21);
        mate_plays_on(rig, carried);
    });
}

#[test]
fn a_player_ended_while_joining_departs_with_the_image_the_hub_sent() {
    const LATE: u64 = 3;
    with_a_classic_player(|rig, host| {
        let other = rig.peers[1];
        let carried = rig.world().carried_units(other).len();
        rig.progress(0, 0x30);
        rig.progress(1, 0x50);
        let (late, image) = join_late(rig, LATE, attach_classic);
        end(rig, host, LATE);
        assert_eq!(rig.app.take_ended_joiners(), [late]);
        rig.app.retire(late).unwrap();
        let group = next_group_with_stash(&mut rig.f, |_| Ok(true));
        receipt_for(&mut rig.f, group.group_id);
        assert_eq!(group.seats.iter().find(|seat| seat.lease_id == LATE).unwrap().char_image, image);
        end_for_nothing(rig, host, LATE);
        // The first player is still there and can be ended too.
        rig.progress(0, 0x31);
        end(rig, host, HERO);
        leave(rig, rig.peers[0]);
        assert_eq!(word(&rig.saved()[&HERO]), 0x31);
        mate_plays_on(rig, carried);
    });
}

/// When the hub's end arrives for a joiner whose save is refused.
#[derive(Clone, Copy, Debug, PartialEq)]
enum EndArrives {
    BeforeTheRefusal,
    BeforeTheSessionEnds,
    AfterTheSessionEnded,
}

fn a_refused_joiner_is_ended(arrives: EndArrives) {
    const LATE: u64 = 3;
    with_a_classic_player(|rig, host| {
        let other = rig.peers[1];
        let carried = rig.world().carried_units(other).len();
        rig.progress(0, 0x30);
        rig.progress(1, 0x50);
        let (late, image) = join_late(rig, LATE, attach_classic);
        if arrives == EndArrives::BeforeTheRefusal {
            end(rig, host, LATE);
        }
        reject(rig, late, &refuse_load);
        if arrives == EndArrives::BeforeTheSessionEnds {
            end(rig, host, LATE);
        }
        if arrives != EndArrives::AfterTheSessionEnded {
            assert_eq!(rig.app.take_ended_joiners(), [late], "{arrives:?}");
        }
        rig.step();
        rig.app.retire(late).unwrap();
        if arrives == EndArrives::AfterTheSessionEnded {
            end_for_nothing(rig, host, LATE);
        }
        let group = next_group_with_stash(&mut rig.f, |_| Ok(true));
        receipt_for(&mut rig.f, group.group_id);
        assert_eq!(group.reason, SaveReason::Leave);
        assert_eq!(group.seats.iter().find(|seat| seat.lease_id == LATE).unwrap().char_image, image);
        end_for_nothing(rig, host, LATE);
        assert!(!rig.halted(), "{arrives:?}");
        // The next group holds only the others: the refused player departed once.
        rig.progress(0, 0x31);
        end(rig, host, HERO);
        leave(rig, rig.peers[0]);
        let saved = rig.saved();
        assert_eq!(saved.keys().collect::<Vec<_>>(), [&HERO, &MATE], "{arrives:?}");
        assert_eq!(word(&saved[&HERO]), 0x31);
        mate_plays_on(rig, carried);
    });
}

#[test]
fn an_end_before_a_refusal_departs_the_joiner_once() {
    a_refused_joiner_is_ended(EndArrives::BeforeTheRefusal);
}

#[test]
fn an_end_right_after_a_refusal_departs_the_joiner_once() {
    a_refused_joiner_is_ended(EndArrives::BeforeTheSessionEnds);
}

#[test]
fn an_end_after_a_refused_joiner_departed_does_nothing() {
    a_refused_joiner_is_ended(EndArrives::AfterTheSessionEnded);
}

#[test]
fn an_end_that_finds_no_session_yet_waits_for_it() {
    const LATE: u64 = 3;
    with_a_classic_player(|rig, host| {
        let (late, _) = join_late(rig, LATE, attach_classic);
        let index = 2;
        let session = rig.app.attached[index].take();
        let seat = rig.app.link.as_mut().unwrap().seats[index].take();
        end(rig, host, LATE);
        assert!(rig.app.take_ended_joiners().is_empty());
        rig.app.attached[index] = session;
        rig.app.link.as_mut().unwrap().seats[index] = seat;
        assert_eq!(rig.app.take_ended_joiners(), [late]);
        rig.app.retire(late).unwrap();
        assert!(rig.app.take_ended_joiners().is_empty());
        assert!(!rig.halted());
    });
}

#[test]
fn the_other_player_is_never_ended_by_a_wrong_lease() {
    with_a_classic_player(|rig, host| {
        end_for_nothing(rig, host, 99);
        rig.f.conn.send(&ControlFrame::SeatEnd(SeatEnd { lease_id: HERO, lease_epoch: 2, reason: SeatEndReason::AccountClosed }));
        end_for_nothing(rig, host, 99);
        rig.progress(0, 0x22);
        rig.periodic();
        assert_eq!(word(&rig.saved()[&HERO]), 0x22);
    });
}

#[test]
fn an_end_repeated_after_a_reconnect_still_takes_the_player_out() {
    with_a_classic_player(|rig, host| {
        let [hero, mate] = rig.peers;
        let carried = rig.world().carried_units(mate).len();
        // Else the node sends the first save again, when the drop overtakes its receipt.
        assert!(rig.f.node.wait_saves_drained(WAIT));
        // The link drops with the first request on its way.
        rig.f.conn.send(&seat_end(HERO));
        rig.f.reconnect(2);
        end(rig, host, HERO);
        // It drops again before the final save arrives.
        rig.progress(0, 0x23);
        leave(rig, hero);
        rig.f.reconnect(3);
        let saved = rig.saved();
        assert_eq!(word(&saved[&HERO]), 0x23);
        mate_plays_on(rig, carried);
    });
}

#[test]
fn a_hero_the_1_14d_client_lacks_is_refused_before_the_take() {
    let Some(path) = std::env::var_os("D2_SERVER_TEST_DATA_D2R") else {
        eprintln!("skipped: no native D2R installation configured");
        return;
    };
    let mut source = DataRoot::native_d2r(path).open(true).unwrap();
    let mut f = linked_for(CLASSIC_NODE);
    for (lease, name, class, playable) in [(1, "Warlock", 7, false), (2, "Assassin", 6, true)] {
        let image = native_starter::create_for_edition(&mut source, name, class, 3, false, false, 1, 1).unwrap();
        let ticket = offer_classic(&mut f, lease, name, classic_grant(lease as u8), image, d2_save::stash::Stash::empty_bytes());
        assert!(matches!(f.conn.next(), ControlFrame::SeatOfferAck { ok: true, .. }));
        let claimed = claim(&mut f, ticket);
        let verdict = f.gate.stage_b_verify(&claimed, &no_login());
        assert_eq!(verdict.is_ok(), playable, "class {class}: {verdict:?}");
        if !playable {
            assert_eq!(verdict, Err(TicketReject::ClassicUnsupported));
        }
    }
}

fn class7_grant(seed: u8) -> SeatGrant {
    let mut grant = classic_grant(seed);
    grant.capabilities.flags |= SEAT_CAP_CLASS7;
    grant
}

fn warlock_record(act: Option<u8>) -> Option<SeatRecord> {
    let Some(path) = std::env::var_os("D2_SERVER_TEST_DATA_D2R") else {
        eprintln!("skipped: no native D2R installation configured");
        return None;
    };
    let mut source = DataRoot::native_d2r(path).open(true).unwrap();
    let mut image = native_starter::create_for_edition(&mut source, "Warlock", 7, 3, false, false, 1, 1).unwrap();
    if let Some(act) = act {
        let mut head = D2rHead::decode(&image).unwrap();
        head.header.town[0] = 0x80 | (act - 1);
        image = head.encode();
    }
    let stash = d2_save::stash::Stash::empty_bytes();
    Some(SeatRecord {
        lease_id: 1,
        lease_epoch: 1,
        game_uid: GAME,
        char_rev: 10,
        char_sha256: sha(&image),
        char_image: image,
        stash: Some((1, sha(&stash), stash)),
    })
}

fn refused_before_the_take(grant: SeatGrant, record: SeatRecord) {
    let mut f = linked_for(CLASSIC_NODE);
    let ticket = offer_classic_record(&mut f, "Warlock", grant, record);
    assert!(matches!(f.conn.next(), ControlFrame::SeatOfferAck { ok: true, .. }));
    let claimed = claim(&mut f, ticket);
    assert_eq!(f.gate.stage_b_verify(&claimed, &no_login()), Err(TicketReject::ClassicUnsupported));
    f.gate.abort_seat(claimed.lease_id, claimed.lease_epoch, claimed.attempt_id, multi_peer::SEAT_ABORT_DISCONNECT);
    let ControlFrame::SeatAbort { lease_id, attempt_id, .. } = f.conn.next() else { panic!("the hero was not freed") };
    assert_eq!((lease_id, attempt_id), (1, claimed.attempt_id));
}

#[test]
fn class7_seat_with_the_cap_is_taken() {
    let Some(record) = warlock_record(None) else { return };
    let mut f = linked_for(CLASSIC_NODE);
    let (_, lease) = take_classic_granted(&mut f, "Warlock", class7_grant(1), record);
    assert_eq!(lease.lease_id, 1);
}

#[test]
fn class7_seat_without_the_cap_is_refused_and_frees_the_hero() {
    let Some(record) = warlock_record(None) else { return };
    refused_before_the_take(classic_grant(1), record);
}

#[test]
fn class7_in_act_6_is_refused() {
    let Some(record) = warlock_record(Some(6)) else { return };
    refused_before_the_take(class7_grant(1), record);
}

#[test]
fn hello_has_class7_only_with_classic_seats() {
    for classic_seats in [false, true] {
        let identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
        let hub = hub_for(&identity);
        let _node = start_node_for(&hub, &identity, edition_mask(classic_seats));
        let (_conn, hello) = HubConn::accept(&hub);
        assert_eq!(hello.accepts_classic_class7(), classic_seats);
        assert_eq!(hello.edition_mask & d2_link::EDITION_MASK_CLASSIC_CLASS7 != 0, classic_seats);
    }
}

/// The hub never sends such a frame to a node that did not announce these seats. This node closes the link, as for
/// every frame it does not know.
#[test]
fn a_node_without_the_switch_takes_no_classic_frame() {
    let mut f = linked();
    let ticket = announce_classic(&mut f, 1, "Hero", classic_grant(1));
    let closed = f.conn.closed();
    assert!(closed.contains("unexpected frame"), "{closed}");
    assert!(f.gate.stage_a_claim(&ticket).is_err());
}
