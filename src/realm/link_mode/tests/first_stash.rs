// SPDX-License-Identifier: AGPL-3.0-or-later
//! A joiner whose account has no stash yet leaves before entering the world: the save of the whole game stays valid.
use d2_gs::{d2gs::GameLogon, d2gs_messages::ClientMessage};

use super::{
    save_isolation::{Data, LATE, Rig, late_leaves_unchanged_and_the_others_play_on, vanilla},
    seat_end::{end, take_classic_record, with_a_classic_player_on},
    *,
};
use crate::{DataProfile, RuntimeProfile, character::native_starter};

const ROTW_DLC: u32 = 4;
const CLASS: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Client {
    D2r,
    Classic,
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
}
