use std::time::{Duration, Instant};

use d2_save::{
    d2r::{EXTENDED_VERSION, FIRST_VERSION, LAST_VERSION},
    layout::d2r_head::{Header as D2rHeader, Params as D2rParams, Reader as D2rReader},
    save_header::{MAGIC, SaveHeader, checksum},
};
use d2_tables::profile::VANILLA_MAX_CHARACTER_LEVEL;

use crate::multi_peer::{Peer, PeerIdentity};

use super::{
    SEAT_IDENTITIES, seat_index,
    wire::{Membership, encode_game_info},
};

const PRESENT_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(super) struct Member {
    pub(super) peer: Peer,
    pub(super) account: String,
    pub(super) character: String,
    pub(super) level: u32,
    pub(super) class: u32,
}

pub(super) struct Event {
    pub(super) kind: Membership,
    pub(super) players: u32,
    pub(super) member: Member,
}

impl Event {
    pub(super) fn population_update(&self) -> Option<u32> {
        match self.kind {
            Membership::Enter | Membership::Leave => Some(self.players),
            Membership::Present => None,
        }
    }

    pub(super) fn encode(&self, seqno: u32, game_id: u16) -> Vec<u8> {
        encode_game_info(
            seqno,
            game_id,
            self.kind,
            self.players,
            &self.member.character,
            &self.member.account,
            self.member.level,
            self.member.class,
        )
    }
}

pub(super) struct Ledger {
    members: [Option<Member>; SEAT_IDENTITIES.len()],
    last_present: Option<Instant>,
    identity_offset: u16,
    max_level: u8,
}

impl Default for Ledger {
    fn default() -> Self {
        Self::with_limits(0, VANILLA_MAX_CHARACTER_LEVEL)
    }
}

impl Ledger {
    #[cfg(test)]
    pub(super) fn with_identity_offset(identity_offset: usize) -> Self {
        Self::with_limits(identity_offset, VANILLA_MAX_CHARACTER_LEVEL)
    }

    pub(super) fn with_limits(identity_offset: usize, max_level: u8) -> Self {
        Self {
            members: [const { None }; SEAT_IDENTITIES.len()],
            last_present: None,
            identity_offset: identity_offset as u16,
            max_level,
        }
    }

    fn index(&self, peer: Peer) -> Option<usize> {
        let identity = PeerIdentity(peer.identity.0.checked_sub(self.identity_offset)?);
        seat_index(identity).ok()
    }

    pub(super) fn enter(&mut self, member: Member, now: Instant) -> Option<Event> {
        let index = self.index(member.peer)?;
        let slot = &mut self.members[index];
        if slot.is_some() {
            return None;
        }
        *slot = Some(member.clone());
        self.last_present.get_or_insert(now);
        Some(Event {
            kind: Membership::Enter,
            players: self.players(),
            member,
        })
    }

    /// PRESENT and LEAVE use the level submitted by the save callback, even if
    /// storage has not confirmed the write. Keep the previous level if the new
    /// one would make the gateway discard the entire event, including a LEAVE.
    pub(super) fn record_save(&mut self, peer: Peer, bytes: &[u8]) {
        if let Some(index) = self.index(peer)
            && let Some(member) = &mut self.members[index]
            && member.peer == peer
            && let Some(level) = saved_level(bytes)
            && (1..=self.max_level).contains(&level)
        {
            member.level = u32::from(level);
        }
    }

    pub(super) fn leave(&mut self, peer: Peer) -> Option<Event> {
        let index = self.index(peer)?;
        let slot = &mut self.members[index];
        if slot.as_ref()?.peer != peer {
            return None;
        }
        let member = slot.take()?;
        let players = self.players();
        if players == 0 {
            self.last_present = None;
        }
        Some(Event {
            kind: Membership::Leave,
            players,
            member,
        })
    }

    pub(super) fn present(&mut self, now: Instant) -> Vec<Event> {
        if self
            .last_present
            .is_none_or(|last| now.saturating_duration_since(last) < PRESENT_INTERVAL)
        {
            return Vec::new();
        }
        self.last_present = Some(now);
        let players = self.players();
        self.members
            .iter()
            .flatten()
            .map(|member| Event {
                kind: Membership::Present,
                players,
                member: member.clone(),
            })
            .collect()
    }

    fn players(&self) -> u32 {
        self.members.iter().flatten().count() as u32
    }
}

fn saved_level(bytes: &[u8]) -> Option<u8> {
    if let Ok(header) = SaveHeader::parse(bytes) {
        return Some(header.level);
    }
    if bytes.len() < 16 || bytes[..4] != MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if !(FIRST_VERSION..=LAST_VERSION).contains(&version) && version != EXTENDED_VERSION {
        return None;
    }
    let header = D2rHeader::read(&mut D2rReader::new(bytes), &D2rParams {}).ok()?;
    (header.size as usize == bytes.len() && header.checksum == checksum(bytes))
        .then_some(header.level)
}

#[cfg(test)]
mod tests {
    use crate::multi_peer::ConnectionId;

    use super::*;

    fn fixture_member(seat: u16, connection: u64, character: &str) -> Member {
        Member {
            peer: Peer {
                identity: PeerIdentity(seat),
                connection: ConnectionId(connection),
            },
            account: format!("Account{connection}"),
            character: character.into(),
            level: 27,
            class: 1,
        }
    }

    #[test]
    fn an_offset_ledger_keeps_exact_global_peers() {
        let start = Instant::now();
        let mut ledger = Ledger::with_identity_offset(SEAT_IDENTITIES.len());
        let member = fixture_member(9, 20, "SecondGame");
        let sibling_game = fixture_member(1, 20, "FirstGame");
        assert!(ledger.enter(sibling_game.clone(), start).is_none());
        assert_eq!(ledger.enter(member.clone(), start).unwrap().players, 1);
        assert!(ledger.leave(sibling_game.peer).is_none());
        let present = ledger.present(start + PRESENT_INTERVAL);
        assert_eq!(present[0].member.peer, member.peer);
        assert_eq!(ledger.leave(member.peer).unwrap().players, 0);
    }

    #[test]
    fn staggered_enters_keep_one_sixty_second_schedule_in_slot_order() {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        let first = fixture_member(2, 5, "First");
        let second = fixture_member(1, 6, "Second");

        let entered = ledger.enter(first.clone(), start).unwrap();
        assert!(matches!(entered.kind, Membership::Enter));
        assert_eq!(entered.players, 1);
        assert_eq!(entered.population_update(), Some(1));
        let entered = ledger
            .enter(second.clone(), start + Duration::from_secs(45))
            .unwrap();
        assert_eq!(entered.players, 2);
        let due = start + PRESENT_INTERVAL;
        assert!(ledger.present(due - Duration::from_millis(1)).is_empty());

        for boundary in [due, due + PRESENT_INTERVAL] {
            let events = ledger.present(boundary);
            assert_eq!(events.len(), 2);
            for (event, expected) in events.iter().zip([&second, &first]) {
                assert!(matches!(event.kind, Membership::Present));
                assert_eq!(event.players, 2);
                assert!(event.population_update().is_none());
                assert_eq!(event.member.peer, expected.peer);
                assert_eq!(event.member.account, expected.account);
                assert_eq!(event.member.character, expected.character);
                assert_eq!(event.member.level, expected.level);
                assert_eq!(event.member.class, expected.class);
            }
            assert!(ledger.present(boundary).is_empty());
        }
    }

    #[test]
    fn stale_departure_cannot_evict_a_rejoined_seat() {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        let first = fixture_member(1, 10, "First");
        let sibling = fixture_member(2, 11, "Sibling");
        let rejoined = fixture_member(1, 12, "First");
        ledger.enter(first.clone(), start).unwrap();
        ledger.enter(sibling, start).unwrap();
        assert!(ledger.enter(first.clone(), start).is_none());
        assert!(ledger.enter(rejoined.clone(), start).is_none());

        let departed = ledger.leave(first.peer).unwrap();
        assert!(matches!(departed.kind, Membership::Leave));
        assert_eq!(departed.players, 1);
        assert_eq!(departed.population_update(), Some(1));
        assert_eq!(departed.member.account, first.account);
        let entered = ledger
            .enter(rejoined.clone(), start + Duration::from_secs(20))
            .unwrap();
        assert_eq!(entered.players, 2);
        assert!(ledger.leave(first.peer).is_none());

        let events = ledger.present(start + PRESENT_INTERVAL);
        assert_eq!(events[0].member.peer, rejoined.peer);
        assert_eq!(events[0].member.account, rejoined.account);
        assert_eq!(events[0].players, 2);
    }

    #[test]
    fn last_departure_clears_schedule_and_idle_time_cannot_create_presence() {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        let first = fixture_member(1, 1, "First");
        assert!(ledger.present(start).is_empty());
        ledger.enter(first.clone(), start).unwrap();
        let departed = ledger.leave(first.peer).unwrap();
        assert_eq!(departed.population_update(), Some(0));

        let reset_at = start + PRESENT_INTERVAL * 3;
        assert!(ledger.present(reset_at).is_empty());
        ledger
            .enter(fixture_member(1, 2, "Next"), reset_at)
            .unwrap();
        let next = reset_at + PRESENT_INTERVAL;
        assert!(ledger.present(next - Duration::from_millis(1)).is_empty());
        let events = ledger.present(next);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].member.character, "Next");
        assert_eq!(events[0].players, 1);
    }

    fn v96_save(level: u8) -> Vec<u8> {
        let len = d2_save::save_header::HEADER_LEN;
        let mut bytes = vec![0; len];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&d2_save::save_header::VERSION.to_le_bytes());
        bytes[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        bytes[0x2b] = level;
        let sum = checksum(&bytes);
        bytes[12..16].copy_from_slice(&sum.to_le_bytes());
        bytes
    }

    fn d2r_save(version: u32, level: u8) -> Vec<u8> {
        let len = 403;
        let mut bytes = vec![0; len];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&version.to_le_bytes());
        bytes[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        bytes[0x1b] = level;
        let sum = checksum(&bytes);
        bytes[12..16].copy_from_slice(&sum.to_le_bytes());
        bytes
    }

    #[test]
    fn record_save_tracks_v96_and_d2r_levels_within_profile_cap() {
        use d2_tables::DataProfile;

        let start = Instant::now();
        let member = fixture_member(1, 1, "Hero");

        let mut vanilla = Ledger::with_limits(0, DataProfile::D2r34Vanilla.max_character_level());
        vanilla.enter(member.clone(), start).unwrap();
        vanilla.record_save(member.peer, &v96_save(99));
        assert_eq!(vanilla.present(start + PRESENT_INTERVAL)[0].member.level, 99);
        vanilla.record_save(member.peer, &v96_save(100));
        assert_eq!(vanilla.present(start + PRESENT_INTERVAL * 2)[0].member.level, 99);
        vanilla.record_save(member.peer, &d2r_save(d2_save::d2r::DEFAULT_VERSION, 88));
        assert_eq!(vanilla.present(start + PRESENT_INTERVAL * 3)[0].member.level, 88);
        vanilla.record_save(member.peer, &d2r_save(d2_save::d2r::DEFAULT_VERSION, 100));
        assert_eq!(vanilla.present(start + PRESENT_INTERVAL * 4)[0].member.level, 88);

        let mut extended = Ledger::with_limits(0, DataProfile::D2r34Extended.max_character_level());
        extended.enter(member.clone(), start).unwrap();
        extended.record_save(member.peer, &d2r_save(EXTENDED_VERSION, 120));
        assert_eq!(extended.present(start + PRESENT_INTERVAL)[0].member.level, 120);
        extended.record_save(member.peer, &d2r_save(EXTENDED_VERSION, 127));
        assert_eq!(extended.present(start + PRESENT_INTERVAL * 2)[0].member.level, 127);
        extended.record_save(member.peer, &d2r_save(EXTENDED_VERSION, 128));
        assert_eq!(extended.present(start + PRESENT_INTERVAL * 3)[0].member.level, 127);
        let mut corrupted = d2r_save(EXTENDED_VERSION, 110);
        corrupted[12] ^= 1;
        extended.record_save(member.peer, &corrupted);
        assert_eq!(extended.present(start + PRESENT_INTERVAL * 4)[0].member.level, 127);
    }
}
