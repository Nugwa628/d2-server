// SPDX-License-Identifier: AGPL-3.0-or-later
//! A 1.14d seat has the developer menu by the `dev-menu` channel of its signed grant, and by nothing else.
use d2_tickets::{SeatCapabilities, SeatGrant, seat_channel_bit};

use super::{
    first_stash::join_taken,
    save_isolation::{LATE, vanilla},
    seat_end::{classic_grant, offer_classic_record, take_classic_granted, with_a_classic_player_on},
    *,
};
use crate::{builtins::dev_menu::{DEV_MENU_NAME, VerifiedSeat}, character::native_starter, dev_menu_accounts::DevMenuAccounts};

fn granted(lease: u64, menu: bool) -> SeatGrant {
    let grant = classic_grant(lease as u8);
    let mod_channels = if menu { seat_channel_bit(DEV_MENU_NAME).unwrap() } else { 0 };
    SeatGrant { capabilities: SeatCapabilities { mod_channels, ..grant.capabilities }, ..grant }
}

fn record(lease: u64, image: Vec<u8>, stash: (u64, [u8; 32], Vec<u8>)) -> SeatRecord {
    SeatRecord {
        lease_id: lease,
        lease_epoch: 1,
        game_uid: GAME,
        char_rev: 10,
        char_sha256: sha(&image),
        char_image: image,
        stash: Some(stash),
    }
}

// Needs no installed data, unlike the test below.
#[test]
fn the_claim_carries_the_menu_of_the_grant() {
    let mut f = linked_for(EDITION_MASK_NATIVE | d2_link::EDITION_MASK_CLASSIC_SEATS);
    for (lease, menu) in [(1, true), (2, false)] {
        let stash = d2_save::stash::Stash::empty_bytes();
        let record = record(lease, vec![lease as u8; 32], (1, sha(&stash), stash));
        let ticket = offer_classic_record(&mut f, "Hero", granted(lease, menu), record);
        assert!(matches!(f.conn.next(), ControlFrame::SeatOfferAck { ok: true, .. }));
        assert_eq!(claim(&mut f, ticket).dev_menu, menu);
    }
}

#[test]
fn the_installed_seat_has_the_menu_of_its_grant_and_never_of_the_operator_list() {
    for menu in [true, false] {
        with_a_classic_player_on(vanilla(), |rig, _| {
            rig.app.dev_menu_accounts = Arc::new(DevMenuAccounts::from_canonical(&[format!("acct{LATE}")]).unwrap());
            let mut source = rig.root.open(true).unwrap();
            let image = native_starter::create_for_edition(&mut source, "Late", 4, 3, false, false, 1, 1).unwrap();
            let record = record(LATE, image, (0, [0; 32], Vec::new()));
            let (claimed, taken) = take_classic_granted(&mut rig.f, "Late", granted(LATE, menu), record);
            assert_eq!((claimed.dev_menu, taken.dev_menu), (menu, menu));
            let peer = join_taken(rig, taken, None);
            let seat = rig.app.character(peer).unwrap();
            assert_eq!(seat.dev_menu, menu);
            assert_eq!(seat.verified_seat(), VerifiedSeat { account: format!("acct{LATE}"), dev_menu: menu });
        });
    }
}
