//! Offers, ticket stage A and B, claim, take and abort (§4.4-§4.6, §R4.5), all behind the core's one lock.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use d2_link::control::{
    ControlFrame, HeartbeatSeat, HeldLease, LocalSeatState, SeatClaimVerdict, SeatOffer,
    SeatTakeDevice, SeatTakeVerdict, SnapshotSeat,
};
use d2_link::{
    ADMITTING_TTL_MS, EDITION_MASK_CLASSIC_SEATS, FenceClock, SeatRecord, TAKE_ACK_DEADLINE_MS,
    ZERO_GROUP_ID,
};
use d2_tickets::{
    AnyTicket, KeyState, PublicKeyEntry, ReplayCache, ReplayError, SeatGrant, TicketError,
    VerifierKeys, VerifyContext, encode_character_name, encode_node_id,
    identity_ref_from_user_hash, nonce_hash, verify_any_ticket, verify_ticket,
};

use super::fsm::{LinkConfig, LinkCore, LinkSignal, SeatLostReason, SeatOutcome};
use super::groups::Chain;
use crate::builtins::dev_menu::DEV_MENU_NAME;

const MAX_ABORTED_ATTEMPTS: usize = 256;
const MAX_ORPHAN_RECORDS: usize = 16;

/// `SeatAbort.reason` codes this node sends.
pub(crate) mod abort_reason {
    pub const FAILED: u8 = 1;
    pub const TIMEOUT: u8 = 2;
    pub const DISCONNECT: u8 = 3;
    pub const MANIFEST: u8 = 4;
    pub const IDENTITY: u8 = 5;
    /// The hub asked for the seat's end.
    pub const ENDED: u8 = 6;
}

/// Who the client proved to be on this connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeatIdentity {
    /// The realm proof.
    Owner { user_hash: [u8; 32], entitlements: u32 },
    /// A signature with the session key that a 1.14d seat's ticket names.
    Classic { session_key: [u8; 32] },
}

/// The game a ticket is presented to: stage A checks the ticket against these flags before any proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TargetGame {
    pub game_uid: u64,
    pub edition: u8,
    pub hardcore: bool,
    pub ladder: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TicketReject {
    Fenced,
    NotLinked,
    /// No heartbeat or welcome has taught this node the hub's clock yet.
    NoHubClock,
    Ticket(TicketError),
    Replayed,
    ReplayBusy,
    NoMatchingOffer,
    OfferExpired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StageBError {
    UnknownSeat,
    NotAdmitting,
    Manifest,
    Identity,
    Entitlements,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SeatError {
    Fenced,
    NotLinked,
    UnknownSeat,
    NotAdmitting,
    StageBNotVerified,
    AttemptMismatch,
    AlreadyAttached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClaimHandle {
    pub lease_id: u64,
    pub lease_epoch: u64,
    pub attempt_id: [u8; 16],
    pub game_uid: u64,
}

/// What the hub granted at `SeatClaimAck(admitting)`; the admission proof then runs against it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClaimGrant {
    pub lease_id: u64,
    pub lease_epoch: u64,
    pub attempt_id: [u8; 16],
    pub game_uid: u64,
    pub account_ref: [u8; 16],
    pub account: String,
    pub character: String,
    pub edition: u8,
    pub requires_stash: bool,
    pub mod_manifest_sha256: [u8; 32],
    pub identity_ref: [u8; 16],
    /// The Ed25519-verified ticket's developer-menu claim.
    pub dev_menu: bool,
    /// The signed limits of a 1.14d seat.
    pub grant: Option<SeatGrant>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClaimStatus {
    Pending,
    Admitting(ClaimGrant),
    Failed(Option<SeatOutcome>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TakeStatus {
    Pending,
    Active,
    Failed(Option<SeatOutcome>),
}

#[derive(Clone, Copy, Debug)]
struct Facts {
    grant: Option<SeatGrant>,
    edition: u8,
    mod_manifest_sha256: [u8; 32],
    identity_ref: [u8; 16],
    dev_menu: bool,
}

#[derive(Clone, Copy, Debug)]
enum Stage {
    Offered,
    Claiming {
        attempt_id: [u8; 16],
        deadline_ms: u64,
    },
    Admitting {
        attempt_id: [u8; 16],
        deadline_ms: u64,
        stage_b: bool,
    },
    Taking {
        attempt_id: [u8; 16],
        deadline_ms: u64,
        conn_id: u64,
    },
    TakeActive {
        attempt_id: [u8; 16],
    },
    Aborting {
        attempt_id: [u8; 16],
    },
}

impl Stage {
    fn attempt_id(&self) -> Option<[u8; 16]> {
        match *self {
            Stage::Offered => None,
            Stage::Claiming { attempt_id, .. }
            | Stage::Admitting { attempt_id, .. }
            | Stage::Taking { attempt_id, .. }
            | Stage::TakeActive { attempt_id }
            | Stage::Aborting { attempt_id } => Some(attempt_id),
        }
    }

    fn deadline_ms(&self) -> Option<u64> {
        match *self {
            Stage::Claiming { deadline_ms, .. }
            | Stage::Admitting { deadline_ms, .. }
            | Stage::Taking { deadline_ms, .. } => Some(deadline_ms),
            _ => None,
        }
    }
}

struct PendingSeat {
    offer: SeatOffer,
    /// The limits of a 1.14d seat; `None` for a native one.
    grant: Option<SeatGrant>,
    record: Option<SeatRecord>,
    facts: Option<Facts>,
    stage: Stage,
}

pub(super) struct ReadySeat {
    pub(super) requires_stash: bool,
    pub(super) chain: Chain,
}

/// Verifier keys, the replay cache and every seat that is not yet attached.
pub(super) struct TicketState {
    keys: VerifierKeys,
    compromised: BTreeSet<u8>,
    replay: ReplayCache,
    seats: BTreeMap<(u64, u64), PendingSeat>,
    attached_account_refs: BTreeMap<u64, [u8; 16]>,
    orphan_records: BTreeMap<(u64, u64), SeatRecord>,
    aborted_attempts: VecDeque<[u8; 16]>,
    node_id: [u8; 16],
    node_cert_sha256: [u8; 32],
    gsid: u32,
    max_pending: usize,
    /// The node announced that it takes 1.14d seats.
    classic_seats: bool,
}

impl TicketState {
    pub(super) fn new(cfg: &LinkConfig) -> Result<Self, TicketError> {
        Ok(Self {
            keys: VerifierKeys::default(),
            compromised: BTreeSet::new(),
            replay: ReplayCache::default(),
            seats: BTreeMap::new(),
            attached_account_refs: BTreeMap::new(),
            orphan_records: BTreeMap::new(),
            aborted_attempts: VecDeque::new(),
            node_id: encode_node_id(&cfg.node_id)?,
            node_cert_sha256: cfg.endpoint.node_cert_sha256,
            gsid: cfg.gsid,
            max_pending: usize::from(cfg.max_seats) * 2 + 4,
            classic_seats: cfg.edition_mask & EDITION_MASK_CLASSIC_SEATS != 0,
        })
    }

    /// Replaces the verifier keys; every key id ever seen compromised stays compromised (Opus P2-L1 nit).
    pub(super) fn apply_keys(&mut self, entries: &[PublicKeyEntry]) -> bool {
        self.compromised.extend(
            entries
                .iter()
                .filter(|e| e.state == KeyState::Compromised)
                .map(|e| e.key_id),
        );
        let mut merged = entries.to_vec();
        for entry in &mut merged {
            if self.compromised.contains(&entry.key_id) {
                entry.state = KeyState::Compromised;
            }
        }
        match VerifierKeys::from_public_entries(&merged) {
            Ok(keys) => {
                self.keys = keys;
                true
            }
            Err(_) => false,
        }
    }

    pub(super) fn active_key(&self) -> Option<u8> {
        self.keys.active().map(|entry| entry.key_id)
    }

    /// The key id a `KeysAck` carries; zero says no usable active key.
    pub(super) fn active_key_id(&self) -> u8 {
        self.active_key().unwrap_or(0)
    }

    pub(super) fn compromised_keys(&self) -> &BTreeSet<u8> {
        &self.compromised
    }

    pub(super) fn takes_classic_seats(&self) -> bool {
        self.classic_seats
    }

    pub(super) fn pending_count(&self) -> usize {
        self.seats.len()
    }

    pub(super) fn held_leases(&self) -> Vec<HeldLease> {
        self.seats
            .iter()
            .map(|(&(lease_id, lease_epoch), seat)| HeldLease {
                lease_id,
                lease_epoch,
                last_acked_seq: 0,
                local: match seat.stage {
                    Stage::Offered => LocalSeatState::Offered,
                    Stage::Claiming { .. } | Stage::Admitting { .. } => LocalSeatState::Admitting,
                    Stage::Taking { .. } | Stage::TakeActive { .. } => LocalSeatState::Taking,
                    Stage::Aborting { .. } => LocalSeatState::Aborting,
                },
                attached_mgen: 0,
                final_group_id: ZERO_GROUP_ID,
            })
            .collect()
    }

    /// A seat in its take window is listed `taking`, so the hub never counts it unlisted (§R4.5).
    pub(super) fn heartbeat_seats(&self) -> Vec<HeartbeatSeat> {
        self.seats
            .iter()
            .filter(|(_, seat)| {
                matches!(seat.stage, Stage::Taking { .. } | Stage::TakeActive { .. })
            })
            .map(|(&(lease_id, lease_epoch), _)| HeartbeatSeat {
                lease_id,
                lease_epoch,
                local: LocalSeatState::Taking,
                attached_mgen: 0,
                final_group_id: ZERO_GROUP_ID,
            })
            .collect()
    }

    pub(super) fn taking_seats(&self, game_uid: u64) -> Vec<SnapshotSeat> {
        self.seats
            .iter()
            .filter(|(_, s)| {
                s.offer.game_uid == game_uid
                    && matches!(s.stage, Stage::Taking { .. } | Stage::TakeActive { .. })
            })
            .map(|(&(lease_id, lease_epoch), _)| SnapshotSeat {
                lease_id,
                lease_epoch,
                local: LocalSeatState::Taking,
            })
            .collect()
    }

    pub(super) fn finish_aborting(&mut self, lease_id: u64, lease_epoch: u64) {
        if self
            .seats
            .get(&(lease_id, lease_epoch))
            .is_some_and(|s| matches!(s.stage, Stage::Aborting { .. }))
        {
            self.seats.remove(&(lease_id, lease_epoch));
        }
    }

    pub(super) fn next_wake_ms(&self) -> Option<u64> {
        self.seats
            .values()
            .filter_map(|s| s.stage.deadline_ms())
            .min()
    }

    pub(super) fn take_ready_seat(
        &mut self,
        lease_id: u64,
        lease_epoch: u64,
        game_uid: u64,
    ) -> Option<ReadySeat> {
        let key = (lease_id, lease_epoch);
        let seat = self.seats.get(&key)?;
        if !matches!(seat.stage, Stage::TakeActive { .. }) || seat.offer.game_uid != game_uid {
            return None;
        }
        let seat = self.seats.remove(&key)?;
        let record = seat.record?;
        self.attached_account_refs
            .insert(lease_id, seat.offer.account_ref);
        Some(ReadySeat {
            requires_stash: seat.offer.requires_stash,
            chain: Chain {
                char_rev: record.char_rev,
                char_sha: record.char_sha256,
                stash: record.stash.as_ref().map(|(rev, sha, _)| (*rev, *sha)),
            },
        })
    }

    pub(super) fn has_active_seat(&self, lease_id: u64, lease_epoch: u64, game_uid: u64) -> bool {
        self.seats
            .get(&(lease_id, lease_epoch))
            .is_some_and(|seat| {
                seat.offer.game_uid == game_uid && !matches!(seat.stage, Stage::Aborting { .. })
            })
    }

    pub(super) fn account_ref(&self, lease_id: u64) -> Option<[u8; 16]> {
        self.seats
            .range((lease_id, 0)..=(lease_id, u64::MAX))
            .next_back()
            .map(|(_, seat)| seat.offer.account_ref)
            .or_else(|| self.attached_account_refs.get(&lease_id).copied())
    }

    pub(super) fn forget_attached_account_ref(&mut self, lease_id: u64) {
        self.attached_account_refs.remove(&lease_id);
    }

    fn remember_aborted(&mut self, attempt_id: [u8; 16]) {
        if self.aborted_attempts.len() >= MAX_ABORTED_ATTEMPTS {
            self.aborted_attempts.pop_front();
        }
        self.aborted_attempts.push_back(attempt_id);
    }

    fn was_aborted(&self, attempt_id: &[u8; 16]) -> bool {
        self.aborted_attempts.contains(attempt_id)
    }

    /// The character record of the admission in progress for `account`/`character`, for `load_character`.
    pub(super) fn record_for(&self, account: &str, character: &str) -> Option<&SeatRecord> {
        self.seats
            .values()
            .filter(|s| {
                matches!(
                    s.stage,
                    Stage::Admitting { .. } | Stage::Taking { .. } | Stage::TakeActive { .. }
                )
            })
            .find(|s| {
                s.offer.account.eq_ignore_ascii_case(account)
                    && s.offer.character.eq_ignore_ascii_case(character)
            })
            .and_then(|s| s.record.as_ref())
    }

    /// The `(lease, epoch)` an account's admission runs under, for entitlements.
    pub(super) fn lease_of_account(&self, account: &str) -> Option<(u64, u64)> {
        self.seats
            .iter()
            .find(|(_, s)| {
                s.offer.account.eq_ignore_ascii_case(account)
                    && !matches!(s.stage, Stage::Offered | Stage::Aborting { .. })
            })
            .map(|(&key, _)| key)
    }

    fn valid_record(offer: &SeatOffer, record: &SeatRecord) -> bool {
        record.lease_id == offer.lease_id
            && record.lease_epoch == offer.lease_epoch
            && record.game_uid == offer.game_uid
            && record.stash.is_some() == offer.requires_stash
    }

    /// Stage A: verify and bind a ticket to its pending offer, consuming both the offer and the nonce atomically.
    #[allow(clippy::too_many_arguments)]
    fn stage_a(
        &mut self,
        raw_ticket: &[u8],
        target: TargetGame,
        incarnation: [u8; 16],
        hub_now_ms: u64,
        deadline_ms: u64,
        attempt_id: [u8; 16],
    ) -> Result<(ClaimHandle, [u8; 16]), TicketReject> {
        // Both versions carry the key id behind the version byte, and nothing else is read before the signature check.
        if raw_ticket.get(1).is_some_and(|key_id| self.compromised.contains(key_id)) {
            return Err(TicketReject::Ticket(TicketError::KeyCompromised));
        }
        let mut ctx = VerifyContext::new(
            self.node_id,
            self.node_cert_sha256,
            self.gsid,
            incarnation,
            hub_now_ms,
        );
        ctx.expected_edition = Some(target.edition);
        ctx.expected_hardcore = Some(target.hardcore);
        ctx.expected_ladder = Some(target.ladder);
        ctx.expected_game_uid = Some(target.game_uid);
        let verified = if self.classic_seats {
            verify_any_ticket(raw_ticket, &self.keys, &ctx)
        } else {
            verify_ticket(raw_ticket, &self.keys, &ctx).map(AnyTicket::Native)
        }
        .map_err(TicketReject::Ticket)?;
        let body = verified.body();
        let key = (body.lease_id, body.lease_epoch);
        let seat = self
            .seats
            .get_mut(&key)
            .ok_or(TicketReject::NoMatchingOffer)?;
        if !matches!(seat.stage, Stage::Offered) || seat.record.is_none() {
            return Err(TicketReject::NoMatchingOffer);
        }
        let offer = &seat.offer;
        if offer.offer_expires_hub_ms <= hub_now_ms {
            self.seats.remove(&key);
            return Err(TicketReject::OfferExpired);
        }
        let character_matches =
            encode_character_name(&offer.character).is_ok_and(|c| c == body.character);
        let matches = offer.game_uid == body.game_uid
            && offer.request_id == body.request_id
            && offer.account_ref == body.account_ref
            && offer.identity_ref == body.identity_ref
            && character_matches
            && seat.grant.as_ref() == verified.grant()
            && offer.ticket_nonce_hash == nonce_hash(&body.nonce);
        if !matches {
            return Err(TicketReject::NoMatchingOffer);
        }
        self.replay
            .admit_any(&verified, hub_now_ms)
            .map_err(|e| match e {
                ReplayError::Replayed => TicketReject::Replayed,
                ReplayError::Busy => TicketReject::ReplayBusy,
            })?;
        seat.facts = Some(Facts {
            grant: verified.grant().copied(),
            edition: body.edition,
            mod_manifest_sha256: body.mod_manifest_sha256,
            identity_ref: body.identity_ref,
            dev_menu: body.dev_menu
                || verified
                    .grant()
                    .is_some_and(|grant| grant.capabilities.allows_channel(DEV_MENU_NAME)),
        });
        seat.stage = Stage::Claiming {
            attempt_id,
            deadline_ms,
        };
        Ok((
            ClaimHandle {
                lease_id: key.0,
                lease_epoch: key.1,
                attempt_id,
                game_uid: body.game_uid,
            },
            body.nonce,
        ))
    }
}

impl<C: FenceClock> LinkCore<C> {
    pub(crate) fn compromised_key_ids(&self) -> Vec<u8> {
        self.tickets.compromised_keys().iter().copied().collect()
    }

    pub(crate) fn pending_seat_count(&self) -> usize {
        self.tickets.pending_count()
    }

    pub(super) fn on_seat_offer(&mut self, offer: SeatOffer, grant: Option<SeatGrant>) {
        let key = (offer.lease_id, offer.lease_epoch);
        let acceptable = self.fence_guard()
            && !self.tickets.seats.contains_key(&key)
            && self.tickets.seats.len() < self.tickets.max_pending;
        if !acceptable {
            self.send(ControlFrame::SeatOfferAck {
                lease_id: key.0,
                lease_epoch: key.1,
                ok: false,
            });
            return;
        }
        let record = self.tickets.orphan_records.remove(&key);
        self.tickets.seats.insert(
            key,
            PendingSeat {
                offer,
                grant,
                record: None,
                facts: None,
                stage: Stage::Offered,
            },
        );
        if let Some(record) = record {
            self.attach_record(key, record);
        }
    }

    pub(super) fn on_seat_record_current(&mut self, record: SeatRecord) {
        let key = (record.lease_id, record.lease_epoch);
        match self.tickets.seats.get(&key) {
            Some(seat) if seat.record.is_none() && matches!(seat.stage, Stage::Offered) => {
                self.attach_record(key, record)
            }
            Some(_) => {}
            None => {
                if self.tickets.orphan_records.len() >= MAX_ORPHAN_RECORDS {
                    self.tickets.orphan_records.pop_first();
                }
                self.tickets.orphan_records.insert(key, record);
            }
        }
    }

    /// Pairs the `D2SR` record with its offer and acknowledges the offer.
    fn attach_record(&mut self, key: (u64, u64), record: SeatRecord) {
        let Some(seat) = self.tickets.seats.get_mut(&key) else {
            return;
        };
        let ok = TicketState::valid_record(&seat.offer, &record);
        if ok {
            seat.record = Some(record);
        } else {
            self.tickets.seats.remove(&key);
        }
        self.send(ControlFrame::SeatOfferAck {
            lease_id: key.0,
            lease_epoch: key.1,
            ok,
        });
    }

    /// Stage A, then `SeatClaim`; poll [`claim_status`](Self::claim_status) for the hub's answer.
    pub(crate) fn claim_ticket(
        &mut self,
        raw_ticket: &[u8],
        target: TargetGame,
    ) -> Result<ClaimHandle, TicketReject> {
        self.enforce_deadlines();
        if !self.fence_guard() {
            return Err(TicketReject::Fenced);
        }
        if self.welcomed_conn().is_none() {
            return Err(TicketReject::NotLinked);
        }
        let hub_now = self.hub_now_ms().ok_or(TicketReject::NoHubClock)?;
        let now = self.clock.now_ms();
        let attempt_id = self.ids.attempt_id();
        let (handle, nonce) = self.tickets.stage_a(
            raw_ticket,
            target,
            self.incarnation,
            hub_now,
            now + u64::from(TAKE_ACK_DEADLINE_MS),
            attempt_id,
        )?;
        self.send(ControlFrame::SeatClaim {
            lease_id: handle.lease_id,
            lease_epoch: handle.lease_epoch,
            nonce,
            attempt_id,
        });
        Ok(handle)
    }

    pub(crate) fn claim_status(&self, handle: &ClaimHandle) -> ClaimStatus {
        let key = (handle.lease_id, handle.lease_epoch);
        match self.tickets.seats.get(&key) {
            Some(seat) => match seat.stage {
                Stage::Claiming { .. } => ClaimStatus::Pending,
                Stage::Offered | Stage::Aborting { .. } => {
                    ClaimStatus::Failed(self.seat_outcome(key.0, key.1))
                }
                _ => match (&seat.facts, seat.stage.attempt_id()) {
                    (Some(facts), Some(attempt_id)) if attempt_id == handle.attempt_id => {
                        ClaimStatus::Admitting(ClaimGrant {
                            lease_id: key.0,
                            lease_epoch: key.1,
                            attempt_id,
                            game_uid: seat.offer.game_uid,
                            account_ref: seat.offer.account_ref,
                            account: seat.offer.account.clone(),
                            character: seat.offer.character.clone(),
                            edition: facts.edition,
                            requires_stash: seat.offer.requires_stash,
                            mod_manifest_sha256: facts.mod_manifest_sha256,
                            identity_ref: facts.identity_ref,
                            dev_menu: facts.dev_menu,
                            grant: facts.grant,
                        })
                    }
                    _ => ClaimStatus::Failed(self.seat_outcome(key.0, key.1)),
                },
            },
            None => ClaimStatus::Failed(self.seat_outcome(key.0, key.1)),
        }
    }

    pub(super) fn on_claim_ack(
        &mut self,
        lease_id: u64,
        lease_epoch: u64,
        attempt_id: [u8; 16],
        verdict: SeatClaimVerdict,
    ) {
        let key = (lease_id, lease_epoch);
        if self.tickets.was_aborted(&attempt_id) {
            return;
        }
        let now = self.clock.now_ms();
        let Some(seat) = self.tickets.seats.get_mut(&key) else {
            return;
        };
        let Stage::Claiming {
            attempt_id: expected,
            ..
        } = seat.stage
        else {
            return;
        };
        if expected != attempt_id {
            return;
        }
        match verdict {
            SeatClaimVerdict::Admitting => {
                seat.stage = Stage::Admitting {
                    attempt_id,
                    deadline_ms: now + u64::from(ADMITTING_TTL_MS),
                    stage_b: false,
                };
            }
            SeatClaimVerdict::Lost => {
                self.tickets.seats.remove(&key);
                self.record_outcome(lease_id, lease_epoch, SeatOutcome::ClaimLost);
            }
        }
    }

    /// Stage B: the negotiated manifest, the logged-in identity and the entitlements against the claimed ticket.
    pub(crate) fn verify_stage_b(
        &mut self,
        lease_id: u64,
        lease_epoch: u64,
        manifest_digest: [u8; 32],
        identity: SeatIdentity,
        required_entitlements: u32,
    ) -> Result<(), StageBError> {
        let seat = self
            .tickets
            .seats
            .get_mut(&(lease_id, lease_epoch))
            .ok_or(StageBError::UnknownSeat)?;
        let Stage::Admitting { stage_b, .. } = &mut seat.stage else {
            return Err(StageBError::NotAdmitting);
        };
        let facts = seat.facts.ok_or(StageBError::NotAdmitting)?;
        if manifest_digest != facts.mod_manifest_sha256 {
            return Err(StageBError::Manifest);
        }
        let (proven, entitlements) = match identity {
            SeatIdentity::Owner { user_hash, entitlements } => {
                (facts.grant.is_none() && identity_ref_from_user_hash(&user_hash) == facts.identity_ref, entitlements)
            }
            // The key signed this connection; the ticket ties it to the identity. It brings no entitlements.
            SeatIdentity::Classic { session_key } => {
                (facts.grant.is_some_and(|grant| *grant.session_key() == session_key), 0)
            }
        };
        if !proven {
            return Err(StageBError::Identity);
        }
        if entitlements & required_entitlements != required_entitlements {
            return Err(StageBError::Entitlements);
        }
        *stage_b = true;
        Ok(())
    }

    /// Marks the seat `taking` and sends `SeatTake`, or `SeatTakeDevice` for a 1.14d seat; the hub must answer within
    /// the 6 s take-ack deadline.
    pub(crate) fn take_seat(
        &mut self,
        lease_id: u64,
        lease_epoch: u64,
        identity: SeatIdentity,
        negotiated_manifest: [u8; 32],
    ) -> Result<(), SeatError> {
        self.enforce_deadlines();
        if !self.fence_guard() {
            return Err(SeatError::Fenced);
        }
        let conn_id = self.welcomed_conn().ok_or(SeatError::NotLinked)?;
        let now = self.clock.now_ms();
        let seat = self
            .tickets
            .seats
            .get_mut(&(lease_id, lease_epoch))
            .ok_or(SeatError::UnknownSeat)?;
        let attempt_id = match seat.stage {
            Stage::Admitting {
                attempt_id,
                stage_b: true,
                ..
            } => {
                seat.stage = Stage::Taking {
                    attempt_id,
                    deadline_ms: now + u64::from(TAKE_ACK_DEADLINE_MS),
                    conn_id,
                };
                attempt_id
            }
            Stage::Admitting { .. } => return Err(SeatError::StageBNotVerified),
            // A duplicate take re-sends the same attempt; the hub re-acks it idempotently.
            Stage::Taking {
                attempt_id,
                conn_id: taken_on,
                ..
            } if taken_on == conn_id => attempt_id,
            Stage::TakeActive { .. } => return Ok(()),
            _ => return Err(SeatError::NotAdmitting),
        };
        let identity_ref = seat.offer.identity_ref;
        self.send(match identity {
            SeatIdentity::Owner { user_hash, entitlements } => ControlFrame::SeatTake {
                lease_id,
                lease_epoch,
                attempt_id,
                user_hash,
                entitlements,
                negotiated_manifest,
            },
            SeatIdentity::Classic { session_key } => ControlFrame::SeatTakeDevice(SeatTakeDevice {
                lease_id,
                lease_epoch,
                attempt_id,
                identity_ref,
                device_key: session_key,
                negotiated_manifest,
            }),
        });
        Ok(())
    }

    pub(crate) fn take_status(&self, lease_id: u64, lease_epoch: u64) -> TakeStatus {
        match self
            .tickets
            .seats
            .get(&(lease_id, lease_epoch))
            .map(|s| s.stage)
        {
            Some(Stage::TakeActive { .. }) => TakeStatus::Active,
            Some(Stage::Taking { .. } | Stage::Admitting { .. } | Stage::Claiming { .. }) => {
                TakeStatus::Pending
            }
            _ => TakeStatus::Failed(self.seat_outcome(lease_id, lease_epoch)),
        }
    }

    pub(super) fn on_take_ack(
        &mut self,
        lease_id: u64,
        lease_epoch: u64,
        attempt_id: [u8; 16],
        verdict: SeatTakeVerdict,
    ) {
        let key = (lease_id, lease_epoch);
        // A late ack of an aborted attempt must never attach the seat (§R4.5).
        if self.tickets.was_aborted(&attempt_id) {
            return;
        }
        let current = self.current_conn_id();
        let Some(seat) = self.tickets.seats.get_mut(&key) else {
            return;
        };
        let Stage::Taking {
            attempt_id: expected,
            conn_id,
            ..
        } = seat.stage
        else {
            return;
        };
        if expected != attempt_id || Some(conn_id) != current {
            return;
        }
        match verdict {
            SeatTakeVerdict::Active => {
                seat.stage = Stage::TakeActive { attempt_id };
                self.emit(LinkSignal::SeatTakeActive {
                    lease_id,
                    lease_epoch,
                });
            }
            SeatTakeVerdict::Lost | SeatTakeVerdict::IdentityMismatch => {
                self.tickets.seats.remove(&key);
                let outcome = if verdict == SeatTakeVerdict::Lost {
                    SeatOutcome::TakeLost
                } else {
                    SeatOutcome::IdentityMismatch
                };
                self.record_outcome(lease_id, lease_epoch, outcome);
            }
        }
    }

    /// Compensation: an idempotent `SeatAbort` when the link is up, otherwise the seat is listed `aborting` in `Hello`.
    pub(crate) fn abort_seat(
        &mut self,
        lease_id: u64,
        lease_epoch: u64,
        attempt_id: [u8; 16],
        reason: u8,
    ) -> Result<(), SeatError> {
        let seat = self
            .tickets
            .seats
            .get(&(lease_id, lease_epoch))
            .ok_or(SeatError::UnknownSeat)?;
        match seat.stage.attempt_id() {
            Some(expected) if expected == attempt_id => {}
            Some(_) => return Err(SeatError::AttemptMismatch),
            None => return Err(SeatError::NotAdmitting),
        }
        self.abort_pending(lease_id, lease_epoch, reason, SeatOutcome::Aborted);
        Ok(())
    }

    fn abort_pending(&mut self, lease_id: u64, lease_epoch: u64, reason: u8, outcome: SeatOutcome) {
        let key = (lease_id, lease_epoch);
        let Some(attempt_id) = self
            .tickets
            .seats
            .get(&key)
            .and_then(|s| s.stage.attempt_id())
        else {
            return;
        };
        self.tickets.remember_aborted(attempt_id);
        let sent = self.send(ControlFrame::SeatAbort {
            lease_id,
            lease_epoch,
            attempt_id,
            reason,
        });
        if sent {
            self.tickets.seats.remove(&key);
        } else if let Some(seat) = self.tickets.seats.get_mut(&key) {
            seat.stage = Stage::Aborting { attempt_id };
        }
        self.record_outcome(lease_id, lease_epoch, outcome);
    }

    pub(super) fn tick_tickets(&mut self, now: u64) {
        let expired: Vec<(u64, u64)> = self
            .tickets
            .seats
            .iter()
            .filter(|(_, s)| s.stage.deadline_ms().is_some_and(|d| now >= d))
            .map(|(&key, _)| key)
            .collect();
        for (lease_id, lease_epoch) in expired {
            self.abort_pending(
                lease_id,
                lease_epoch,
                abort_reason::TIMEOUT,
                SeatOutcome::TimedOut,
            );
            self.emit(LinkSignal::SeatLost {
                lease_id,
                lease_epoch,
                reason: SeatLostReason::Timeout,
            });
        }
        if let Some(hub_now) = self.hub_now_ms() {
            self.tickets.seats.retain(|_, s| {
                !matches!(s.stage, Stage::Offered) || s.offer.offer_expires_hub_ms > hub_now
            });
        }
    }

    /// A seat whose claim or take was in flight cannot be resumed: it becomes `aborting` for the next `Hello`.
    pub(super) fn link_lost_tickets(&mut self) {
        let mut lost = Vec::new();
        for (&(lease_id, lease_epoch), seat) in &mut self.tickets.seats {
            if let Stage::Claiming { attempt_id, .. }
            | Stage::Taking { attempt_id, .. }
            | Stage::TakeActive { attempt_id } = seat.stage
            {
                seat.stage = Stage::Aborting { attempt_id };
                lost.push((lease_id, lease_epoch, attempt_id));
            }
        }
        for (lease_id, lease_epoch, attempt_id) in lost {
            self.tickets.remember_aborted(attempt_id);
            self.record_outcome(lease_id, lease_epoch, SeatOutcome::LinkLost);
            self.emit(LinkSignal::SeatLost {
                lease_id,
                lease_epoch,
                reason: SeatLostReason::LinkLost,
            });
        }
    }

    /// The hub revoked a seat that is not attached yet.
    pub(super) fn lose_ticket_seat(
        &mut self,
        lease_id: u64,
        lease_epoch: u64,
        why: SeatLostReason,
    ) {
        let key = (lease_id, lease_epoch);
        if let Some(seat) = self.tickets.seats.remove(&key) {
            if let Some(attempt_id) = seat.stage.attempt_id() {
                self.tickets.remember_aborted(attempt_id);
            }
            if !matches!(seat.stage, Stage::Offered) {
                self.record_outcome(lease_id, lease_epoch, SeatOutcome::Revoked);
                self.emit(LinkSignal::SeatLost {
                    lease_id,
                    lease_epoch,
                    reason: why,
                });
            }
        }
    }

    /// The hub ends a 1.14d seat that is not attached yet: today's abort of a pending seat. An
    /// offer nobody claimed has no attempt; the hub takes the zero id for it.
    pub(super) fn end_ticket_seat(&mut self, lease_id: u64, lease_epoch: u64) {
        let key = (lease_id, lease_epoch);
        let Some(seat) = self.tickets.seats.get(&key).filter(|seat| seat.grant.is_some()) else {
            return;
        };
        match seat.stage {
            Stage::Offered => {
                self.tickets.seats.remove(&key);
                self.send(ControlFrame::SeatAbort {
                    lease_id,
                    lease_epoch,
                    attempt_id: [0; 16],
                    reason: abort_reason::ENDED,
                });
            }
            // The abort already waits for the link.
            Stage::Aborting { .. } => {}
            _ => {
                self.abort_pending(lease_id, lease_epoch, abort_reason::ENDED, SeatOutcome::Revoked);
                self.emit(LinkSignal::SeatLost { lease_id, lease_epoch, reason: SeatLostReason::Revoked });
            }
        }
    }

    /// Fence: forget every offer and admission.
    pub(super) fn drop_all_seats(&mut self, why: SeatLostReason) {
        let seats = std::mem::take(&mut self.tickets.seats);
        self.tickets.attached_account_refs.clear();
        self.tickets.orphan_records.clear();
        for ((lease_id, lease_epoch), seat) in seats {
            if matches!(seat.stage, Stage::Offered) {
                continue;
            }
            if let Some(attempt_id) = seat.stage.attempt_id() {
                self.tickets.remember_aborted(attempt_id);
            }
            self.record_outcome(lease_id, lease_epoch, SeatOutcome::Fenced);
            self.emit(LinkSignal::SeatLost {
                lease_id,
                lease_epoch,
                reason: why,
            });
        }
    }

    /// `load_character` source: the record of the admission running for this account and character.
    pub(crate) fn admission_record(&self, account: &str, character: &str) -> Option<&SeatRecord> {
        self.tickets.record_for(account, character)
    }

    pub(crate) fn lease_of_account(&self, account: &str) -> Option<(u64, u64)> {
        self.tickets.lease_of_account(account)
    }

    pub(crate) fn seat_account_ref(&self, lease_id: u64) -> Option<[u8; 16]> {
        self.tickets.account_ref(lease_id)
    }
}
