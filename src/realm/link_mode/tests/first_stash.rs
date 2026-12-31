// SPDX-License-Identifier: AGPL-3.0-or-later
//! The account stash of a linked game: a joiner who has none yet, and items sent to it over the mod channel.
use std::path::Path;

use d2_gs::{d2gs::GameLogon, d2gs_messages::ClientMessage, stash::{Action, Inbox, Request, Snapshot, Tab, Update}};
use d2_mod::net::builtin_wire::stash_send::{self as wire_send, SendStatus};
use d2_save::{d2r::D2rSave, stash::Stash};
use d2_tickets::{SeatCapabilities, SeatGrant, seat_channel_bit};

use super::{
    save_isolation::{Data, HERO, LATE, MATE, Rig, late_leaves_unchanged_and_the_others_play_on, vanilla},
    seat_end::{classic_grant, end, take_classic_granted, take_classic_record, with_a_classic_player_on},
    *,
};
use crate::{DataProfile, RuntimeProfile, character::native_starter, mods::{ServerMods, channel_for_mod, init_server_mods}};

const ROTW_DLC: u32 = 4;
const CLASS: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Client {
    D2r,
    Classic,
    /// A 1.14d seat whose grant has the shared stash and the send channel.
    Granted,
}

fn stash_grant() -> SeatGrant {
    let grant = classic_grant(LATE as u8);
    let mod_channels = ["stash-send", "stash-tabs"].map(|name| seat_channel_bit(name).unwrap()).iter().sum();
    SeatGrant { capabilities: SeatCapabilities { mod_channels, ..grant.capabilities }, ..grant }
}

/// The profile alone decides which empty stash a new account gets, so the installed tables serve here too.
fn extended() -> Option<Data> {
    let (root, _) = vanilla()?;
    Some((
        root.with_data_profile(DataProfile::D2r34Extended).unwrap(),
        RuntimeProfile::d2r34_classic_113c(),
    ))
}

/// A third player through the real claim, with the offer the hub makes for an account without a stash.
fn claim_new_account(rig: &mut Rig<'_>, client: Client) -> (Peer, Vec<u8>) {
    let mut source = rig.root.open(true).unwrap();
    let image =
        native_starter::create_for_edition(&mut source, "Late", CLASS, 3, false, false, 1, 1)
            .unwrap();
    let record = SeatRecord {
        lease_id: LATE,
        lease_epoch: 1,
        game_uid: GAME,
        char_rev: 10,
        char_sha256: sha(&image),
        char_image: image.clone(),
        stash: Some((0, [0; 32], Vec::new())),
    };
    let (taken, login) = match client {
        Client::D2r => {
            let ticket = offer_record(&mut rig.f, "Late", 1, false, record);
            let login = VerifiedLogin {
                entitlements: ROTW_DLC,
                user_hash: USER_HASH,
            };
            (take_ticket(&mut rig.f, "Late", ticket).1, Some(login))
        }
        Client::Classic => (take_classic_record(&mut rig.f, "Late", record), None),
        Client::Granted => (take_classic_granted(&mut rig.f, "Late", stash_grant(), record).1, None),
    };
    (join_taken(rig, taken, login), image)
}

/// The world's claim of the taken seat of "Late".
pub(super) fn join_taken(rig: &mut Rig<'_>, taken: LeaseRef, login: Option<VerifiedLogin>) -> Peer {
    let gate: Arc<dyn TicketAdmissionGate> = Arc::new(LinkTicketGate::new(
        rig.f.node.clone(),
        Arc::clone(&rig.f.games),
    ));
    let mut lease = Some(TakenLease::new(gate, taken));
    let connection = ConnectionId(3);
    let logon = GameLogon {
        game_hash: 0,
        game_token: 1,
        character_class: CLASS,
        locale: 0,
        character_name: "Late",
    };
    let ClientMessage::JoinGame(request) = ClientMessage::decode(&logon.encode().unwrap()).unwrap()
    else {
        panic!("expected GAMELOGON");
    };
    let claimed = rig
        .app
        .claim_realm_with_lease(
            connection,
            &request,
            &SEAT_IDENTITIES[2..3],
            login.as_ref(),
            &mut lease,
        )
        .unwrap();
    let RealmClaim::Accepted(authorized) = claimed else {
        panic!("the joiner was refused")
    };
    Peer {
        identity: authorized.identity,
        connection,
    }
}

fn late_stash(group: &SaveGroup) -> (u64, [u8; 32], &[u8]) {
    let seat = group
        .seats
        .iter()
        .find(|seat| seat.lease_id == LATE)
        .expect("the seat of the joiner");
    let stash = seat.stash.as_ref().unwrap();
    (stash.base_rev, stash.base_sha256, &stash.image)
}

fn drops_while_joining(data: Option<Data>, client: Client) {
    with_a_classic_player_on(data, |rig, _| {
        let (late, image) = claim_new_account(rig, client);
        late_leaves_unchanged_and_the_others_play_on(rig, late, &image);
    });
}

fn is_ended_while_joining(data: Option<Data>, client: Client) {
    with_a_classic_player_on(data, |rig, host| {
        let (late, image) = claim_new_account(rig, client);
        end(rig, host, LATE);
        assert_eq!(rig.app.take_ended_joiners(), [late]);
        late_leaves_unchanged_and_the_others_play_on(rig, late, &image);
    });
}

/// The others also save while the joiner still loads.
fn others_save_while_joining(data: Option<Data>, client: Client) {
    with_a_classic_player_on(data, |rig, _| {
        let (late, image) = claim_new_account(rig, client);
        let empty = rig.empty_stash.clone();
        rig.periodic();
        assert_eq!(
            rig.f.node.game_view(GAME).unwrap().queued,
            0,
            "a joiner alone is nothing to save"
        );
        rig.progress(0, 0x20);
        rig.periodic();
        let first = rig.group();
        assert_eq!(late_stash(&first), (0, [0; 32], empty.as_slice()));
        rig.app.link_event_capture(SaveReason::Trade).unwrap();
        let second = rig.group();
        assert_eq!(late_stash(&second), (1, sha(&empty), empty.as_slice()));
        late_leaves_unchanged_and_the_others_play_on(rig, late, &image);
    });
}

macro_rules! cases {
    ($($name:ident: $run:ident($data:ident, $client:ident);)*) => {
        $(#[test]
        fn $name() {
            $run($data(), Client::$client);
        })*
    };
}

cases! {
    a_new_d2r_account_drops_while_joining: drops_while_joining(vanilla, D2r);
    a_new_classic_account_drops_while_joining: drops_while_joining(vanilla, Classic);
    a_new_d2r_account_drops_while_joining_an_extended_game: drops_while_joining(extended, D2r);
    a_new_classic_account_drops_while_joining_an_extended_game: drops_while_joining(extended, Classic);
    a_new_d2r_account_is_ended_while_joining: is_ended_while_joining(vanilla, D2r);
    a_new_classic_account_is_ended_while_joining: is_ended_while_joining(vanilla, Classic);
    a_new_d2r_account_is_ended_while_joining_an_extended_game: is_ended_while_joining(extended, D2r);
    a_new_classic_account_is_ended_while_joining_an_extended_game: is_ended_while_joining(extended, Classic);
    the_others_save_while_a_new_d2r_account_joins: others_save_while_joining(vanilla, D2r);
    the_others_save_while_a_new_classic_account_joins: others_save_while_joining(vanilla, Classic);
    the_others_save_while_a_new_d2r_account_joins_an_extended_game: others_save_while_joining(extended, D2r);
    the_others_save_while_a_new_classic_account_joins_an_extended_game: others_save_while_joining(extended, Classic);
    a_new_granted_account_drops_while_joining: drops_while_joining(vanilla, Granted);
    a_new_granted_account_drops_while_joining_an_extended_game: drops_while_joining(extended, Granted);
    a_new_granted_account_is_ended_while_joining: is_ended_while_joining(vanilla, Granted);
    a_new_granted_account_is_ended_while_joining_an_extended_game: is_ended_while_joining(extended, Granted);
    the_others_save_while_a_new_granted_account_joins: others_save_while_joining(vanilla, Granted);
    the_others_save_while_a_new_granted_account_joins_an_extended_game: others_save_while_joining(extended, Granted);
}

const SEND_MOD: &str = "send";

/// The stash-send mod as a server loads it. The rig's lock keeps two of these from running at once.
fn send_mod(dir: &Path) -> (ServerMods, u16) {
    let package = dir.join(SEND_MOD);
    std::fs::create_dir(&package).unwrap();
    let manifest = "id = 'send'\nname = 'Send'\nversion = '0.1.0'\nbuiltin_plugin = 'stash-send'\n[config.stash-send]\nenabled = true\n";
    std::fs::write(package.join("mod.toml"), manifest).unwrap();
    let mods = init_server_mods(Some(dir), false, None).unwrap().unwrap();
    (mods, channel_for_mod(SEND_MOD).unwrap())
}

fn with_send_mod(run: impl FnOnce(&mut Rig<'_>, &mut LinkHost, u16)) {
    with_a_classic_player_on(vanilla(), |rig, host| {
        let dir = tempfile::tempdir().unwrap();
        let (_mods, channel) = send_mod(dir.path());
        run(rig, host, channel);
    });
}

fn ask(rig: &mut Rig<'_>, channel: u16, peer: Peer, guid: u32) -> SendStatus {
    let request = wire_send::Request { guid, tab: 0 };
    rig.app.mod_message_request(peer, channel, wire_send::encode_request(request)).unwrap();
    let frames = rig.app.take_mod_messages(peer);
    let [frame] = frames.as_slice() else { panic!("one reply: {frames:?}") };
    let reply = wire_send::parse_reply(&frame[5..]).unwrap();
    assert_eq!(reply.request, request);
    reply.status
}

/// Asks for every item of `carried` while the stash takes none; the bag has at least one of them.
fn refused(rig: &mut Rig<'_>, channel: u16, peer: Peer, carried: &[u32]) {
    let answers: Vec<_> = carried.iter().map(|&guid| ask(rig, channel, peer, guid)).collect();
    assert!(answers.iter().all(|status| matches!(status, SendStatus::Denied | SendStatus::NotInBackpack)), "{answers:?}");
    assert!(answers.contains(&SendStatus::Denied), "{answers:?}");
    assert_eq!(rig.world().carried_units(peer), carried);
}

/// Sends the first item of the bag of `peer`; the server refuses worn and belt items.
fn send_one(rig: &mut Rig<'_>, channel: u16, peer: Peer) -> u32 {
    let carried = rig.world().carried_units(peer);
    let sent = carried.into_iter().find(|&guid| match ask(rig, channel, peer, guid) {
        SendStatus::Sent => true,
        SendStatus::NotInBackpack => false,
        status => panic!("{status:?}"),
    });
    sent.expect("an item in the bag")
}

fn pending(rig: &Rig<'_>, peer: Peer) -> bool {
    matches!(rig.app.input_batch(peer), multi_peer::InputBatch::Deferred)
}

/// Items the character carries and items on the first shared page, as the group of the hub has them.
fn pair_in(rig: &Rig<'_>, group: &SaveGroup, lease: u64) -> (usize, usize) {
    let seat = group.seats.iter().find(|seat| seat.lease_id == lease).unwrap();
    let tables = rig.tables.save_tables();
    let hero = D2rSave::parse_native(&seat.char_image, tables).unwrap();
    let stash = Stash::parse_native(&seat.stash.as_ref().unwrap().image, tables).unwrap();
    (hero.items.player.items.len(), stash.pages[0].items.len())
}

/// The next group the hub received, not answered yet.
fn unanswered(rig: &mut Rig<'_>) -> SaveGroup {
    next_group_with_stash(&mut rig.f, |_| Ok(true))
}

fn updates(rig: &mut Rig<'_>, peer: Peer) -> Vec<Update> {
    let mut inbox = Inbox::realm();
    // The rig took the first snapshot when the player loaded.
    let first = Snapshot { generation: 1, final_save: false, character: Vec::new(), stash: rig.empty_stash.clone() };
    for frame in first.frames().unwrap() {
        inbox.push(&frame).unwrap();
    }
    rig.app.stash_output(peer, false).unwrap().iter().filter_map(|frame| inbox.push(frame).unwrap()).collect()
}

fn both_seats(rig: &Rig<'_>) -> [(Peer, u64); 2] {
    [(rig.peers[0], HERO), (rig.peers[1], MATE)]
}

#[test]
fn a_sent_item_is_saved_in_one_group_and_shown_only_after_the_hub_has_it() {
    with_send_mod(|rig, host, channel| {
        for (peer, lease) in both_seats(rig) {
            let carried = rig.world().carried_units(peer).len();
            let sent = send_one(rig, channel, peer);
            assert!(pending(rig, peer));
            assert!(updates(rig, peer).is_empty(), "a snapshot left before its write");
            let group = unanswered(rig);
            assert_eq!(group.reason, SaveReason::Stash);
            assert_eq!(pair_in(rig, &group, lease), (carried - 1, 1));
            assert!(updates(rig, peer).is_empty(), "a snapshot left before the hub answered");
            commit_group(&mut rig.f, host, group.group_id);
            assert!(!pending(rig, peer));
            let shown = updates(rig, peer);
            let [Update::Snapshot(snapshot)] = shown.as_slice() else { panic!("one snapshot: {shown:?}") };
            let image = &group.seats.iter().find(|seat| seat.lease_id == lease).unwrap().stash.as_ref().unwrap().image;
            assert_eq!(&snapshot.stash, image);
            assert!(!rig.world().carried_units(peer).contains(&sent));
        }
        assert_eq!(rig.f.node.game_view(GAME).unwrap().queued, 0, "one group per sent item");
    });
}

#[test]
fn a_second_send_or_request_before_the_write_changes_nothing() {
    with_send_mod(|rig, host, channel| {
        for (peer, lease) in both_seats(rig) {
            let carried = rig.world().carried_units(peer).len();
            send_one(rig, channel, peer);
            let left = rig.world().carried_units(peer);
            refused(rig, channel, peer, &left);
            let request = Request { nonce: 1, generation: 1, action: Action::Gold { tab: Tab::Shared(0), amount: 1 } };
            assert!(rig.app.stash_request(peer, request).is_err());
            assert_eq!(rig.world().carried_units(peer), left);
            let group = unanswered(rig);
            assert_eq!(pair_in(rig, &group, lease), (carried - 1, 1));
            assert_eq!(rig.f.node.game_view(GAME).unwrap().queued, 1);
            commit_group(&mut rig.f, host, group.group_id);
            assert_eq!(updates(rig, peer).len(), 1);
            rig.periodic();
            assert_eq!(rig.f.node.game_view(GAME).unwrap().queued, 0, "nothing else changed");
        }
    });
}

#[test]
fn a_send_the_hub_does_not_store_ends_the_session_with_the_last_pair_kept() {
    with_send_mod(|rig, host, channel| {
        let (peer, lease) = both_seats(rig)[0];
        let carried = rig.world().carried_units(peer).len();
        rig.progress(0, 0x20);
        rig.app.link_event_capture(SaveReason::Trade).unwrap();
        let before = unanswered(rig);
        commit_group(&mut rig.f, host, before.group_id);
        assert_eq!(pair_in(rig, &before, lease), (carried, 0));

        send_one(rig, channel, peer);
        let lost = unanswered(rig);
        rig.f.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
            group_id: lost.group_id,
            outcome: SaveOutcome::Stale,
            reject_reason: SaveRejectReason::None,
            revisions: Vec::new(),
        }));
        let node = rig.f.node.clone();
        wait_for_signal(&node, host, |signal| matches!(signal, LinkSignal::SaveDiscarded { .. }));
        // The error of the output is what closes the connection of the player.
        for last in [false, true] {
            assert!(rig.app.stash_output(peer, last).is_err());
        }
        let left = rig.world().carried_units(peer);
        refused(rig, channel, peer, &left);

        // A rejoin loads what the hub stored last: the item is in the bag alone.
        let seat = before.seats.iter().find(|seat| seat.lease_id == lease).unwrap();
        let tables = Tables::Native { rotw: Arc::clone(&rig.tables), base: Arc::clone(&rig.tables) };
        let (_, mut again) =
            Admission::from_realm_mode_save(seat.char_image.clone(), 1, "Hero", true, false, 0, false, 3, &tables).unwrap();
        again.attach_stash(seat.stash.as_ref().unwrap().image.clone(), Some(1)).unwrap();
        assert!(again.stash().unwrap().value.pages[0].items.is_empty());
    });
}

#[test]
fn a_send_during_an_open_sale_or_trade_moves_nothing() {
    with_send_mod(|rig, _, channel| {
        let [(peer, _), (mate, _)] = both_seats(rig);
        let carried = rig.world().carried_units(peer);
        let (_receipt, waiting) = sync_channel(1);
        rig.app.character_mut(peer).unwrap().sale = Some(waiting);
        // The mod still hears the message and answers it, only without a stash.
        refused(rig, channel, peer, &carried);
        rig.app.character_mut(peer).unwrap().sale = None;

        let other = rig.world().peer_unit_id(mate);
        let mut interact = vec![0x13];
        interact.extend(0u32.to_le_bytes());
        interact.extend(other.to_le_bytes());
        rig.world().apply(peer, &interact);
        for &guid in &carried {
            ask(rig, channel, peer, guid);
        }
        assert_eq!(rig.world().carried_units(peer), carried, "an item left during a trade request");
        assert!(!pending(rig, peer));
        rig.periodic();
        assert_eq!(rig.f.node.game_view(GAME).unwrap().queued, 0);
    });
}

#[test]
fn a_joiner_cannot_send_before_loading() {
    with_send_mod(|rig, _, channel| {
        let (late, image) = claim_new_account(rig, Client::Granted);
        let request = wire_send::encode_request(wire_send::Request { guid: 1, tab: 0 });
        rig.app.mod_message_request(late, channel, request).unwrap();
        assert!(rig.app.take_mod_messages(late).is_empty());
        assert!(!pending(rig, late));
        late_leaves_unchanged_and_the_others_play_on(rig, late, &image);
    });
}
