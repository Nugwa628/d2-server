//! The Scroll of Resistance grants one bonus per difficulty. Only the current quest
//! record changes during play, so retain the other two difficulties' contribution.

use crate::{
    DataProfile,
    egress::writers,
    monster::states::{Expire, StatList},
    quest::{Record, a5q3, get, qs, real},
};
use d2_gs::d2gs_messages::{ServerMessage, s2c};

const RESISTANCES: [u8; 4] = [39, 41, 43, 45];

pub(crate) fn other_difficulties(banks: &[Record; 3], current: usize) -> u8 {
    let mut records = banks.each_ref();
    records[current] = &[0; 48];
    a5q3::bonus_resistances(records).unwrap_or_default() as u8
}

pub(crate) fn on_join(expansion: bool, other: u8, current: &Record) -> u8 {
    if !expansion {
        return 0;
    }
    if get(current, real::PRISON_OF_ICE, qs::STEP7) {
        other + a5q3::RESISTANCE_PER_SCROLL
    } else {
        other
    }
}

fn stat_list(guid: u32, value: u8) -> StatList {
    let mut list = StatList::new(0, 0, u32::from(super::pickup::UNIT_PLAYER), guid);
    list.expire = Expire::NoCallback;
    for stat in RESISTANCES {
        list.set_stat(u32::from(stat), i32::from(value), 0);
    }
    list
}

/// Attach a fresh bonus list and encode the four 0x1D owner resistance packets for `profile`.
pub(crate) fn grant(profile: DataProfile, guid: u32, value: u8) -> (StatList, [Vec<u8>; 4]) {
    let list = stat_list(guid, value);
    let updates = RESISTANCES.map(|stat| {
        writers::set_attribute(profile, u16::from(stat), u32::from(value))
            .expect("resistance stat ID fits every data profile")
    });
    (list, updates)
}

/// Bootstrap variant for JoinAct; `queue_load_into` encodes these per `client.data_profile`.
pub(crate) fn grant_bootstrap(guid: u32, value: u8) -> (StatList, [ServerMessage; 4]) {
    let list = stat_list(guid, value);
    let updates = RESISTANCES.map(|stat| ServerMessage::StatByte(s2c::StatByte { stat, value }));
    (list, updates)
}

#[test]
fn resistance_scroll_counts_only_used_scrolls_in_expansion_games_on_join() {
    for mask in 0u8..8 {
        let mut banks = [[0; 48]; 3];
        for (i, bank) in banks.iter_mut().enumerate() {
            bank[36] = 1 << 7;
            bank[37] = 0xff7f | (u16::from((mask >> i) & 1) << 7);
            bank[38] = 1 << 7;
        }
        for (i, current) in banks.iter().enumerate() {
            let other = other_difficulties(&banks, i);
            assert_eq!(on_join(true, other, current), mask.count_ones() as u8 * 10);
            assert_eq!(on_join(false, other, current), 0);
        }
    }
}

#[test]
fn resistance_scroll_grant_packets_decode_for_vanilla_and_extended_profiles() {
    use d2_gs::d2gs::{WorldEvent, decode_world_for_profile};

    for bonus in [10u8, 20, 30] {
        for profile in [DataProfile::Legacy114d, DataProfile::D2r34Vanilla, DataProfile::D2r34Extended] {
            let (list, packets) = grant(profile, 7, bonus);
            for stat in RESISTANCES {
                assert_eq!(list.base(u32::from(stat)), i32::from(bonus));
            }
            let stream = packets.concat();
            let mut offset = 0;
            for (packet, stat) in packets.iter().zip(RESISTANCES) {
                let (event, len) = decode_world_for_profile(&stream[offset..], profile).unwrap().unwrap();
                if profile.is_extended() {
                    assert_eq!(packet.as_slice(), &[0x1D, stat, 0, bonus]);
                    assert_eq!((event, len), (WorldEvent::WideAttribute { id: u16::from(stat), raw: u32::from(bonus) }, 4));
                } else {
                    assert_eq!(packet.as_slice(), &[0x1D, stat, bonus]);
                    assert_eq!((event, len), (WorldEvent::Attribute { id: stat, raw: u32::from(bonus) }, 3));
                }
                offset += len;
            }
            assert_eq!(offset, stream.len());
        }
    }
}
