//! Per-game membership barriers, the capture FIFO and the revision chain (§3.6, §R4.1, §R4.2, §R5.5).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use d2_link::control::{
    ControlFrame, GameOpen, HeartbeatGame, HeartbeatSeat, HeldLease, LocalSeatState, SaveOutcome,
    SaveReceipt, SnapshotGame, SnapshotSeat,
};
use d2_link::streams::{SaleBlock, SaveReason, SeatSave, StashImage};
use d2_link::{DIRTY_EXHAUSTION_MS, FenceClock, SaveGroup, ZERO_GROUP_ID};
use sha2::{Digest, Sha256};

use super::fsm::{Effect, GameAbortReason, LinkCore, LinkSignal, SeatLostReason};

const MAX_QUEUED_CAPTURES: usize = 8;
const MAX_QUEUED_BYTES: usize = 256 * 1024 * 1024;
const MAX_CAPTURE_FAILURES: u8 = 3;
const BUSY_BACKOFF_MS: [u64; 3] = [1_000, 2_000, 4_000];

/// Why a barrier operation was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GameError {
    Fenced,
    UnknownGame,
    DuplicateGame,
    UnknownSeat,
    SeatNotReady,
    SeatsStillAttached,
    /// The images do not cover exactly the seats the capture requires (counts as a capture failure).
    SeatSetMismatch,
    MissingStash,
    NoSeats,
    QueueFull,
    TooManyQueuedBytes,
    Invalid(&'static str),
}

impl std::fmt::Display for GameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for GameError {}

/// One seat's images for a capture; the core decides `final` and chains the revisions.
#[derive(Clone, Debug)]
pub(crate) struct SeatImage {
    pub lease_id: u64,
    pub char_image: Vec<u8>,
    pub stash_image: Option<Vec<u8>>,
    pub sale: Option<SaleBlock>,
}

/// What a seat's next capture derives from: the predecessor capture's revision and digest.
#[derive(Clone, Copy, Debug)]
pub(super) struct Chain {
    pub(super) char_rev: u64,
    pub(super) char_sha: [u8; 32],
    pub(super) stash: Option<(u64, [u8; 32])>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeatPhase {
    Attached,
    PendingFinal { final_group_id: [u8; 16] },
}

struct Seat {
    lease_id: u64,
    lease_epoch: u64,
    attached_mgen: u64,
    phase: SeatPhase,
    requires_stash: bool,
    save_seq: u64,
    acked_save_seq: u64,
    chain: Chain,
}

struct Capture {
    group: Arc<SaveGroup>,
    bytes: usize,
    captured_ms: u64,
    /// `(connection id, send time)` while the group is in flight on a live connection.
    sent: Option<(u64, u64)>,
    busy_retries: u32,
    retry_at_ms: Option<u64>,
}

struct Game {
    open: GameOpen,
    password_digest: [u8; 32],
    mgen: u64,
    seats: Vec<Seat>,
    queue: VecDeque<Capture>,
    last_group_seq: u64,
    last_group_id: [u8; 16],
    capture_failures: u8,
    closing: bool,
}

#[derive(Default)]
pub(super) struct Games {
    by_uid: BTreeMap<u64, Game>,
    queued_bytes: usize,
    pub(super) pending_aborts: BTreeSet<u64>,
    pub(super) pending_closed: BTreeSet<u64>,
}

impl Games {
    pub(super) fn next_wake_ms(&self, receipt_timeout_ms: u64) -> Option<u64> {
        let mut wake = Vec::new();
        for game in self.by_uid.values() {
            if let Some(head) = game.queue.front() {
                wake.push(head.captured_ms + u64::from(DIRTY_EXHAUSTION_MS));
                wake.extend(head.sent.map(|(_, at)| at + receipt_timeout_ms));
                wake.extend(head.retry_at_ms);
            }
        }
        wake.into_iter().min()
    }

    /// The in-flight head groups are no longer on a live connection.
    pub(super) fn mark_unsent(&mut self) {
        for head in self
            .by_uid
            .values_mut()
            .filter_map(|game| game.queue.front_mut())
        {
            head.sent = None;
        }
    }

    pub(super) fn held_leases(&self) -> Vec<HeldLease> {
        let mut held = Vec::new();
        for game in self.by_uid.values() {
            for seat in &game.seats {
                let (local, final_group_id) = seat.wire_state();
                held.push(HeldLease {
                    lease_id: seat.lease_id,
                    lease_epoch: seat.lease_epoch,
                    last_acked_seq: seat.acked_save_seq,
                    local,
                    attached_mgen: seat.attached_mgen,
                    final_group_id,
                });
            }
        }
        held
    }

    pub(super) fn heartbeat_games(&self) -> Vec<HeartbeatGame> {
        self.by_uid
            .iter()
            .map(|(&game_uid, game)| HeartbeatGame {
                game_uid,
                mgen: game.mgen,
            })
            .collect()
    }

    pub(super) fn heartbeat_seats(&self) -> Vec<HeartbeatSeat> {
        self.by_uid
            .values()
            .flat_map(|game| &game.seats)
            .map(|seat| {
                let (local, final_group_id) = seat.wire_state();
                HeartbeatSeat {
                    lease_id: seat.lease_id,
                    lease_epoch: seat.lease_epoch,
                    local,
                    attached_mgen: seat.attached_mgen,
                    final_group_id,
                }
            })
            .collect()
    }

    fn find_seat(&self, lease_id: u64) -> Option<u64> {
        self.by_uid
            .iter()
            .find(|(_, game)| game.seats.iter().any(|seat| seat.lease_id == lease_id))
            .map(|(&uid, _)| uid)
    }

    pub(crate) fn game_count(&self) -> usize {
        self.by_uid.len()
    }

    pub(crate) fn has_open_local_id(&self, local_id: u16) -> bool {
        self.by_uid
            .values()
            .any(|game| game.open.local_id == local_id)
    }

    pub(crate) fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    pub(crate) fn has_unresolved(&self) -> bool {
        self.by_uid.values().any(|game| !game.queue.is_empty())
    }

    pub(crate) fn has_attached_seat(
        &self,
        game_uid: u64,
        lease_id: u64,
        lease_epoch: u64,
    ) -> bool {
        self.by_uid.get(&game_uid).is_some_and(|game| {
            game.seats.iter().any(|seat| {
                seat.lease_id == lease_id
                    && seat.lease_epoch == lease_epoch
                    && matches!(seat.phase, SeatPhase::Attached)
            })
        })
    }
}

impl Seat {
    fn wire_state(&self) -> (LocalSeatState, [u8; 16]) {
        match self.phase {
            SeatPhase::Attached => (LocalSeatState::Attached, ZERO_GROUP_ID),
            SeatPhase::PendingFinal { final_group_id } => {
                (LocalSeatState::PendingFinal, final_group_id)
            }
        }
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// A read-only view of a game for the world side and for tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GameView {
    pub mgen: u64,
    pub queued: usize,
    pub seats: Vec<SeatView>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SeatView {
    pub lease_id: u64,
    pub attached_mgen: u64,
    pub pending_final: Option<[u8; 16]>,
    pub save_seq: u64,
}

impl<C: FenceClock> LinkCore<C> {
    pub(crate) fn game_view(&self, game_uid: u64) -> Option<GameView> {
        let game = self.games.by_uid.get(&game_uid)?;
        Some(GameView {
            mgen: game.mgen,
            queued: game.queue.len(),
            seats: game
                .seats
                .iter()
                .map(|seat| SeatView {
                    lease_id: seat.lease_id,
                    attached_mgen: seat.attached_mgen,
                    pending_final: match seat.phase {
                        SeatPhase::Attached => None,
                        SeatPhase::PendingFinal { final_group_id } => Some(final_group_id),
                    },
                    save_seq: seat.save_seq,
                })
                .collect(),
        })
    }

    /// The `group_id` of every queued capture of the game, head first.
    pub(crate) fn queued_group_ids(&self, game_uid: u64) -> Vec<[u8; 16]> {
        self.games
            .by_uid
            .get(&game_uid)
            .map(|game| game.queue.iter().map(|c| c.group.group_id).collect())
            .unwrap_or_default()
    }

    pub(crate) fn has_open_local_id(&self, local_id: u16) -> bool {
        self.games.has_open_local_id(local_id)
    }

    pub(crate) fn open_game(
        &mut self,
        open: GameOpen,
        password_digest: [u8; 32],
    ) -> Result<(), GameError> {
        self.enforce_deadlines();
        if !self.fence_guard() {
            return Err(GameError::Fenced);
        }
        let taken = |g: &Game| g.open.game_uid == open.game_uid || g.open.local_id == open.local_id;
        if self.games.by_uid.values().any(taken) {
            return Err(GameError::DuplicateGame);
        }
        let game = Game {
            mgen: open.mgen,
            open: open.clone(),
            password_digest,
            seats: Vec::new(),
            queue: VecDeque::new(),
            last_group_seq: 0,
            last_group_id: ZERO_GROUP_ID,
            capture_failures: 0,
            closing: false,
        };
        self.games.by_uid.insert(open.game_uid, game);
        self.send(ControlFrame::GameOpen(open));
        Ok(())
    }

    /// Closes a game with no attached seats once every capture has resolved; sends `GameClosed` then.
    pub(crate) fn close_game(&mut self, game_uid: u64) -> Result<(), GameError> {
        let game = self
            .games
            .by_uid
            .get_mut(&game_uid)
            .ok_or(GameError::UnknownGame)?;
        if game
            .seats
            .iter()
            .any(|seat| seat.phase == SeatPhase::Attached)
        {
            return Err(GameError::SeatsStillAttached);
        }
        game.closing = true;
        self.try_finish_close(game_uid);
        Ok(())
    }

    fn try_finish_close(&mut self, game_uid: u64) {
        let done = self
            .games
            .by_uid
            .get(&game_uid)
            .is_some_and(|g| g.closing && g.queue.is_empty() && g.seats.is_empty());
        if !done {
            return;
        }
        self.games.by_uid.remove(&game_uid);
        if !self.send(ControlFrame::GameClosed { game_uid }) {
            self.games.pending_closed.insert(game_uid);
        }
        self.emit(LinkSignal::GameClosed { game_uid });
    }

    /// Attaches a seat whose take was acknowledged; call at a world-tick barrier. Returns the new `mgen`.
    pub(crate) fn attach_seat(
        &mut self,
        game_uid: u64,
        lease_id: u64,
        lease_epoch: u64,
    ) -> Result<u64, GameError> {
        self.enforce_deadlines();
        if !self.fence_guard() {
            return Err(GameError::Fenced);
        }
        if !self.games.by_uid.contains_key(&game_uid) {
            return Err(GameError::UnknownGame);
        }
        let ready = self
            .tickets
            .take_ready_seat(lease_id, lease_epoch, game_uid)
            .ok_or(GameError::SeatNotReady)?;
        let game = self
            .games
            .by_uid
            .get_mut(&game_uid)
            .ok_or(GameError::UnknownGame)?;
        game.mgen += 1;
        game.seats.push(Seat {
            lease_id,
            lease_epoch,
            attached_mgen: game.mgen,
            phase: SeatPhase::Attached,
            requires_stash: ready.requires_stash,
            save_seq: 0,
            acked_save_seq: 0,
            chain: ready.chain,
        });
        Ok(game.mgen)
    }

    /// A periodic or event capture of every attached seat.
    pub(crate) fn capture(
        &mut self,
        game_uid: u64,
        reason: SaveReason,
        images: Vec<SeatImage>,
    ) -> Result<[u8; 16], GameError> {
        self.build_capture(game_uid, reason, images, None)
    }

    /// Departs a seat at a barrier: `mgen` increments, the seat becomes `pending_final` and its final group is queued.
    pub(crate) fn depart_seat(
        &mut self,
        game_uid: u64,
        lease_id: u64,
        reason: SaveReason,
        images: Vec<SeatImage>,
    ) -> Result<[u8; 16], GameError> {
        self.build_capture(game_uid, reason, images, Some(lease_id))
    }

    /// The world could not build a required image: the whole capture fails; the third failure aborts the game.
    pub(crate) fn capture_failed(&mut self, game_uid: u64) {
        self.note_capture_failure(game_uid);
    }

    fn note_capture_failure(&mut self, game_uid: u64) {
        let Some(game) = self.games.by_uid.get_mut(&game_uid) else {
            return;
        };
        game.capture_failures += 1;
        if game.capture_failures >= MAX_CAPTURE_FAILURES {
            self.abort_game(game_uid, GameAbortReason::CaptureFailed, true);
        }
    }

    /// Whether the images cover exactly the required seats; the flag says the refusal counts as a capture failure.
    fn check_capture_inputs(
        &self,
        game_uid: u64,
        images: &[SeatImage],
        depart: Option<u64>,
    ) -> Result<(), (GameError, bool)> {
        let game = self
            .games
            .by_uid
            .get(&game_uid)
            .ok_or((GameError::UnknownGame, false))?;
        if let Some(lease_id) = depart
            && !game
                .seats
                .iter()
                .any(|s| s.lease_id == lease_id && s.phase == SeatPhase::Attached)
        {
            return Err((GameError::UnknownSeat, false));
        }
        let required: Vec<&Seat> = game
            .seats
            .iter()
            .filter(|s| s.phase == SeatPhase::Attached)
            .collect();
        if required.is_empty() {
            return Err((GameError::NoSeats, false));
        }
        if game.queue.len() >= MAX_QUEUED_CAPTURES {
            return Err((GameError::QueueFull, false));
        }
        let count = |lease_id: u64| images.iter().filter(|i| i.lease_id == lease_id).count();
        if images.len() != required.len() || required.iter().any(|seat| count(seat.lease_id) != 1) {
            return Err((GameError::SeatSetMismatch, true));
        }
        let stash_ok = required.iter().all(|seat| {
            images.iter().any(|i| {
                i.lease_id == seat.lease_id && i.stash_image.is_some() == seat.requires_stash
            })
        });
        if !stash_ok {
            return Err((GameError::MissingStash, true));
        }
        Ok(())
    }

    fn build_capture(
        &mut self,
        game_uid: u64,
        reason: SaveReason,
        images: Vec<SeatImage>,
        depart: Option<u64>,
    ) -> Result<[u8; 16], GameError> {
        self.enforce_deadlines();
        if !self.fence_guard() {
            return Err(GameError::Fenced);
        }
        let now = self.clock.now_ms();
        if let Err((error, counts)) = self.check_capture_inputs(game_uid, &images, depart) {
            if counts {
                self.note_capture_failure(game_uid);
            }
            return Err(error);
        }
        let game = self
            .games
            .by_uid
            .get(&game_uid)
            .ok_or(GameError::UnknownGame)?;
        let mut required: Vec<&Seat> = game
            .seats
            .iter()
            .filter(|s| s.phase == SeatPhase::Attached)
            .collect();
        required.sort_by_key(|seat| seat.lease_id);
        let mgen = game.mgen + u64::from(depart.is_some());
        let mut seats = Vec::with_capacity(required.len());
        let mut chains = Vec::with_capacity(required.len());
        let mut bytes = 0usize;
        for seat in &required {
            let image = images
                .iter()
                .find(|i| i.lease_id == seat.lease_id)
                .ok_or(GameError::SeatSetMismatch)?;
            bytes += image.char_image.len() + image.stash_image.as_ref().map_or(0, Vec::len);
            let stash = match (&seat.chain.stash, &image.stash_image) {
                (Some((rev, sha)), Some(stash_image)) => Some((
                    StashImage {
                        base_rev: *rev,
                        base_sha256: *sha,
                        image: stash_image.clone(),
                    },
                    (rev + 1, sha256(stash_image)),
                )),
                _ => None,
            };
            seats.push(SeatSave {
                lease_id: seat.lease_id,
                lease_epoch: seat.lease_epoch,
                save_seq: seat.save_seq + 1,
                attached_mgen: seat.attached_mgen,
                is_final: depart == Some(seat.lease_id),
                base_char_rev: seat.chain.char_rev,
                base_char_sha256: seat.chain.char_sha,
                char_image: image.char_image.clone(),
                stash: stash.as_ref().map(|(s, _)| s.clone()),
                sale: image.sale,
            });
            chains.push(Chain {
                char_rev: seat.chain.char_rev + 1,
                char_sha: sha256(&image.char_image),
                stash: stash.map(|(_, next)| next),
            });
        }
        if self.games.queued_bytes + bytes > MAX_QUEUED_BYTES {
            return Err(GameError::TooManyQueuedBytes);
        }
        let group_id = self.ids.group_id();
        let group = SaveGroup {
            incarnation: self.incarnation,
            game_uid,
            mgen,
            group_seq: game.last_group_seq + 1,
            prev_group_id: game.last_group_id,
            group_id,
            reason,
            seats,
        };
        group
            .validate()
            .map_err(|_| GameError::Invalid("save group violates its wire invariants"))?;

        let leases: Vec<u64> = required.iter().map(|seat| seat.lease_id).collect();
        let group = Arc::new(group);
        let game = self
            .games
            .by_uid
            .get_mut(&game_uid)
            .ok_or(GameError::UnknownGame)?;
        game.mgen = mgen;
        game.last_group_seq = group.group_seq;
        game.last_group_id = group_id;
        game.capture_failures = 0;
        for (lease_id, chain) in leases.iter().zip(chains) {
            if let Some(seat) = game.seats.iter_mut().find(|s| s.lease_id == *lease_id) {
                seat.save_seq += 1;
                seat.chain = chain;
                if depart == Some(*lease_id) {
                    seat.phase = SeatPhase::PendingFinal {
                        final_group_id: group_id,
                    };
                }
            }
        }
        game.queue.push_back(Capture {
            group,
            bytes,
            captured_ms: now,
            sent: None,
            busy_retries: 0,
            retry_at_ms: None,
        });
        self.games.queued_bytes += bytes;
        self.pump_game(game_uid);
        Ok(group_id)
    }

    /// Puts the head capture on the wire when the link is up, nothing is in flight and any retry delay has passed.
    pub(super) fn pump_game(&mut self, game_uid: u64) {
        if !self.fence_guard() {
            return;
        }
        let Some(conn_id) = self.welcomed_conn() else {
            return;
        };
        let now = self.clock.now_ms();
        let Some(head) = self
            .games
            .by_uid
            .get_mut(&game_uid)
            .and_then(|g| g.queue.front_mut())
        else {
            return;
        };
        if head.sent.is_some() || head.retry_at_ms.is_some_and(|at| now < at) {
            return;
        }
        head.sent = Some((conn_id, now));
        head.retry_at_ms = None;
        let group = Arc::clone(&head.group);
        self.effects.push(Effect::SendGroup { conn_id, group });
    }

    pub(super) fn pump_all_games(&mut self) {
        let uids: Vec<u64> = self.games.by_uid.keys().copied().collect();
        for uid in uids {
            self.pump_game(uid);
        }
    }

    pub(super) fn tick_games(&mut self, now: u64) {
        let uids: Vec<u64> = self.games.by_uid.keys().copied().collect();
        let mut stalled = false;
        for uid in uids {
            let Some(head) = self.games.by_uid.get(&uid).and_then(|g| g.queue.front()) else {
                continue;
            };
            if now >= head.captured_ms + u64::from(DIRTY_EXHAUSTION_MS) {
                self.abort_game(uid, GameAbortReason::DirtyExhaustion, true);
                continue;
            }
            let live = self.current_conn_id();
            stalled |= head.sent.is_some_and(|(conn, at)| {
                Some(conn) == live && now.saturating_sub(at) >= self.receipt_timeout_ms()
            });
        }
        if stalled {
            // §3.6 / V-NET-7: presume a half-open path, reconnect and resend the head unchanged; not terminal.
            self.close_current("receipt timeout");
            return;
        }
        self.pump_all_games();
    }

    pub(super) fn on_save_receipt(&mut self, receipt: SaveReceipt) {
        let found = self
            .games
            .by_uid
            .iter()
            .find(|(_, g)| {
                g.queue
                    .front()
                    .is_some_and(|head| head.group.group_id == receipt.group_id)
            })
            .map(|(&uid, _)| uid);
        let Some(uid) = found else {
            return;
        };
        match receipt.outcome {
            SaveOutcome::Committed | SaveOutcome::DuplicateOfCommitted => {
                self.commit_through(uid, receipt.group_id)
            }
            SaveOutcome::Stale | SaveOutcome::Rejected => {
                self.abort_game(uid, GameAbortReason::HubRejected(receipt.outcome), false);
            }
            SaveOutcome::Busy => {
                let now = self.clock.now_ms();
                if let Some(head) = self
                    .games
                    .by_uid
                    .get_mut(&uid)
                    .and_then(|g| g.queue.front_mut())
                {
                    head.busy_retries += 1;
                    let step = (head.busy_retries as usize - 1).min(BUSY_BACKOFF_MS.len() - 1);
                    head.retry_at_ms = Some(now + BUSY_BACKOFF_MS[step]);
                    head.sent = None;
                }
            }
        }
    }

    /// Pops and commits every capture up to and including `group_id` (each commit implies its predecessors').
    fn commit_through(&mut self, game_uid: u64, group_id: [u8; 16]) {
        let Some(game) = self.games.by_uid.get_mut(&game_uid) else {
            return;
        };
        if !game.queue.iter().any(|c| c.group.group_id == group_id) {
            return;
        }
        let mut released = Vec::new();
        let mut committed = Vec::new();
        while let Some(capture) = game.queue.pop_front() {
            self.games.queued_bytes -= capture.bytes;
            committed.push(capture.group.group_id);
            for saved in &capture.group.seats {
                if saved.is_final {
                    game.seats.retain(|seat| seat.lease_id != saved.lease_id);
                    released.push((saved.lease_id, saved.lease_epoch));
                } else if let Some(seat) =
                    game.seats.iter_mut().find(|s| s.lease_id == saved.lease_id)
                {
                    seat.acked_save_seq = seat.acked_save_seq.max(saved.save_seq);
                }
            }
            if capture.group.group_id == group_id {
                break;
            }
        }
        for group_id in committed {
            self.emit(LinkSignal::SaveCommitted { game_uid, group_id });
        }
        for (lease_id, lease_epoch) in released {
            self.emit(LinkSignal::SeatReleased {
                lease_id,
                lease_epoch,
                game_uid,
            });
        }
        self.pump_game(game_uid);
        self.try_finish_close(game_uid);
    }

    /// The hub says the seat's final group committed: pop it (and its predecessors) and release the seat.
    pub(super) fn release_by_final(&mut self, lease_id: u64, lease_epoch: u64) {
        let Some(uid) = self.games.find_seat(lease_id) else {
            return;
        };
        let final_group_id = self.games.by_uid.get(&uid).and_then(|g| {
            g.seats
                .iter()
                .find(|s| s.lease_id == lease_id)
                .and_then(|s| match s.phase {
                    SeatPhase::PendingFinal { final_group_id } => Some(final_group_id),
                    SeatPhase::Attached => None,
                })
        });
        let Some(final_group_id) = final_group_id else {
            return;
        };
        self.commit_through(uid, final_group_id);
        let still_held = self
            .games
            .by_uid
            .get(&uid)
            .is_some_and(|g| g.seats.iter().any(|s| s.lease_id == lease_id));
        if still_held {
            if let Some(game) = self.games.by_uid.get_mut(&uid) {
                game.seats.retain(|s| s.lease_id != lease_id);
            }
            self.emit(LinkSignal::SeatReleased {
                lease_id,
                lease_epoch,
                game_uid: uid,
            });
            self.try_finish_close(uid);
        }
    }

    /// The hub no longer honors a lease: an attached seat takes its whole game down, any other seat just ends.
    pub(super) fn lose_seat(&mut self, lease_id: u64, lease_epoch: u64, why: SeatLostReason) {
        match self.games.find_seat(lease_id) {
            Some(uid) => self.abort_game(uid, GameAbortReason::LeaseLost(lease_id), true),
            None => self.lose_ticket_seat(lease_id, lease_epoch, why),
        }
    }

    /// `SeatEnd`: a seat in a game leaves through the world, one that is not attached yet is aborted. An unknown lease
    /// or another epoch is nothing, and so is a seat whose final save is on its way.
    pub(super) fn on_seat_end(&mut self, lease_id: u64, lease_epoch: u64) {
        match self.games.find_seat(lease_id) {
            Some(game_uid) => {
                if self.games.has_attached_seat(game_uid, lease_id, lease_epoch) {
                    self.emit(LinkSignal::SeatEnd { game_uid, lease_id });
                }
            }
            None => self.end_ticket_seat(lease_id, lease_epoch),
        }
    }

    /// Discards every queued capture and tells the world to disconnect the players and drop the game.
    pub(super) fn abort_game(&mut self, game_uid: u64, reason: GameAbortReason, tell_hub: bool) {
        let Some(game) = self.games.by_uid.remove(&game_uid) else {
            return;
        };
        self.games.queued_bytes -= game.queue.iter().map(|c| c.bytes).sum::<usize>();
        for capture in &game.queue {
            self.emit(LinkSignal::SaveDiscarded {
                game_uid,
                group_id: capture.group.group_id,
            });
        }
        if tell_hub && !self.send(ControlFrame::GameAbort { game_uid }) {
            self.games.pending_aborts.insert(game_uid);
        }
        let leases = game
            .seats
            .iter()
            .map(|s| (s.lease_id, s.lease_epoch))
            .collect();
        self.emit(LinkSignal::GameAborted {
            game_uid,
            local_id: game.open.local_id,
            reason,
            leases,
        });
    }

    /// The world gives the game up: the hub is told, queued captures are discarded; false when the game is unknown.
    pub(crate) fn abort_game_local(&mut self, game_uid: u64, reason: String) -> bool {
        let known = self.games.by_uid.contains_key(&game_uid);
        self.abort_game(game_uid, GameAbortReason::Local(reason), true);
        known
    }

    /// Whether any save group is still queued, unsent or awaiting its receipt.
    pub(crate) fn has_unresolved_saves(&self) -> bool {
        self.games.has_unresolved()
    }

    pub(super) fn abort_all_games(&mut self, reason: GameAbortReason) {
        let uids: Vec<u64> = self.games.by_uid.keys().copied().collect();
        for uid in uids {
            self.abort_game(uid, reason.clone(), false);
        }
    }

    pub(super) fn snapshot_games(&self) -> Vec<SnapshotGame> {
        self.games
            .by_uid
            .iter()
            .map(|(&game_uid, game)| {
                let mut seats: Vec<SnapshotSeat> = game
                    .seats
                    .iter()
                    .map(|seat| SnapshotSeat {
                        lease_id: seat.lease_id,
                        lease_epoch: seat.lease_epoch,
                        local: seat.wire_state().0,
                    })
                    .collect();
                seats.extend(self.tickets.taking_seats(game_uid));
                SnapshotGame {
                    game_uid,
                    local_id: game.open.local_id,
                    mgen: game.mgen,
                    name: game.open.name.clone(),
                    password_digest: game.password_digest,
                    difficulty: game.open.difficulty,
                    game_flags: game.open.game_flags,
                    creator_level: game.open.creator_level,
                    level_difference: game.open.level_difference,
                    max_players: game.open.max_players,
                    seats,
                }
            })
            .collect()
    }
}
