//! The multi-node realm host: the ticket gate that admits seats the hub offered, and the world side of the
//! whole-game save-group barrier.

use std::{
    collections::{BTreeSet, VecDeque},
    sync::atomic::AtomicBool,
};

use d2_bnet::mcp_client::char_flags;
use d2_link::{
    AuditEvent, AuditEventKind, LinkBundle, MAX_AUDIT_CHARACTER_LEN,
    control::{CreateGameRequest, GameOpen},
    streams::{SaleBlock, SaveReason},
};
use d2_realm::control::{ControlPacket, GsControl, encode_gs_control};
use d2_transport::ServerTrust;
use sha2::{Digest, Sha256};

use super::link_backend::{
    self as lb, AdmissionError, ExitReason, GameError, LinkBackend, LinkConfig, LinkSignal, LinkTarget, SeatIdentity,
    SeatImage, StageBError, TargetGame,
};
use super::*;
use crate::{
    character::live_world::{AuditDrain, AuditItemDrop},
    multi_peer::{ClaimedSeat, LeaseRef, TakenLease, TicketAdmissionGate, TicketReject, seat_allows_edition},
    realm_proof::{QuicAdmission, VerifiedLogin},
    shared_stash::StashImage,
};

use super::backend::SojCursor;

/// How long stage A waits for the hub's `SeatClaimAck`, the same bound as the take.
const CLAIM_TIMEOUT: Duration = Duration::from_millis(d2_link::TAKE_ACK_DEADLINE_MS as u64);
/// How long a clean shutdown waits for queued save groups to commit.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a clean shutdown waits for final D2JR audit records to flush before Goodbye.
const JOURNAL_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// How often the shutdown drain looks at the link's signals while saves are outstanding.
const DRAIN_SLICE: Duration = Duration::from_millis(100);
/// How long the goodbye gets to reach the hub before the endpoint closes.
const GOODBYE_FLUSH: Duration = Duration::from_millis(1_500);
/// The longest a Stone of Jordan enroll or poll may stay unanswered before the game asks again.
const SOJ_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// The most Stone of Jordan requests in flight at once across the hosted games.
const MAX_IN_FLIGHT_SOJ_POLLS: usize = 16;
/// The most sale notices one poll answer turns into.
const SOJ_PAGE_LIMIT: u64 = 64;
/// The most notices kept for a game whose mailbox is full.
const SOJ_READY_LIMIT: usize = 256;
/// The least time between two polls of one game's Stone of Jordan ledger.
const SOJ_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Resolved save groups the receipt book remembers for a registration that arrives late.
const RESOLVED_MEMORY: usize = 64;
/// How long a departure or sale waits at the barrier for the hub's save queue to free a slot.
const DEPART_BACKPRESSURE_WAIT: Duration = Duration::from_millis(500);
/// The pause between two tries of a departure or sale the hub's queue could not take yet.
const BACKPRESSURE_STEP: Duration = Duration::from_millis(5);
/// `GsControl::GameReply.result` of a `CreateGame` reply, as `d2-gateway` reads it.
const CREATE_REFUSED: u32 = 1;
const CREATE_NAME_TAKEN: u32 = 2;
const CREATE_SERVER_FULL: u32 = 3;
/// The D2CS <-> D2GS packet type of a create reply.
const CREATE_REPLY_PACKET: u16 = 0x20;

/// `game_flags` as `d2-gateway` packs them: `d2_bnet` character flags in bits 0..16, edition in 16..24, terror opt-in at 24.
pub(super) const GAME_FLAG_EXPANSION: u32 = char_flags::EXPANSION as u32;
pub(super) const GAME_FLAG_HARDCORE: u32 = char_flags::HARDCORE as u32;
pub(super) const GAME_FLAG_LADDER: u32 = char_flags::LADDER as u32;
const GAME_FLAG_EDITION_SHIFT: u32 = 16;
pub(super) const GAME_FLAG_TERROR: u32 = 1 << 24;

/// Why a `CreateGame` was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CreateRefusal {
    Refused,
    /// A game of that name is already open.
    NameTaken,
    /// This node cannot take another game now, so the gateway asks another one.
    ServerFull,
}

impl CreateRefusal {
    fn result(self) -> u32 {
        match self {
            Self::Refused => CREATE_REFUSED,
            Self::NameTaken => CREATE_NAME_TAKEN,
            Self::ServerFull => CREATE_SERVER_FULL,
        }
    }
}

/// What a ticket is checked against: a hosted game's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HostedGameMeta {
    pub local_game_id: u16,
    pub edition: u8,
    pub hardcore: bool,
    pub ladder: bool,
    /// The create request named a password; the digest itself never crosses the link.
    pub password_present: bool,
}

/// The games this node hosts, by the gateway-reserved `game_uid`.
pub(super) type HostedGames = Arc<Mutex<BTreeMap<u64, HostedGameMeta>>>;

/// The settings a `game_flags` word carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct UnpackedFlags {
    pub expansion: bool,
    pub hardcore: bool,
    pub ladder: bool,
    /// The native edition, `0` when the creator named none.
    pub edition: u8,
    pub terror: bool,
}

pub(super) fn unpack_game_flags(flags: u32) -> UnpackedFlags {
    UnpackedFlags {
        expansion: flags & GAME_FLAG_EXPANSION != 0,
        hardcore: flags & GAME_FLAG_HARDCORE != 0,
        ladder: flags & GAME_FLAG_LADDER != 0,
        edition: ((flags >> GAME_FLAG_EDITION_SHIFT) & 0xff) as u8,
        terror: flags & GAME_FLAG_TERROR != 0,
    }
}

pub(super) fn create_from_request(request: &CreateGameRequest) -> wire::Create {
    let flags = unpack_game_flags(request.game_flags);
    wire::Create {
        ladder: flags.ladder,
        expansion: flags.expansion,
        difficulty: request.difficulty,
        hardcore: flags.hardcore,
        edition: if flags.edition == 0 { LiveGameSettings::default_edition(flags.expansion) } else { flags.edition },
        game_name: request.name.clone(),
        password: Vec::new(),
        description: Vec::new(),
        zone_creator: None,
    }
}

/// Why the process must exit once the link ended: 75 superseded, 76 fresh hello expired, 78 version refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkExit {
    pub code: i32,
    pub reason: String,
}

impl LinkExit {
    fn from_reason(reason: &ExitReason) -> Self {
        let text = match reason {
            ExitReason::Superseded => "this node was superseded by another process with the same identity".to_owned(),
            ExitReason::FreshHelloExpired => "the hub did not welcome this fresh node in time".to_owned(),
            ExitReason::VersionRefused(why) => format!("the hub refused this node's version: {why}"),
        };
        Self { code: reason.code(), reason: text }
    }
}

/// What the hosted games do about a link signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SignalEffect {
    None,
    /// Disconnect the game's players and drop its world.
    HaltGame(u64),
    /// Drop every world.
    HaltAll,
    /// Disconnect the seat of this lease.
    LoseSeat(u64),
    /// Stop every game; the process exits with the host's exit status.
    Exit,
}

/// Everything a link-mode control thread keeps beside its [`Control`].
pub(super) struct LinkHost {
    pub(super) backend: LinkBackend,
    pub(super) games: HostedGames,
    /// The hub asked this node to stop taking new games.
    pub(super) draining: bool,
    pub(super) exit: Option<LinkExit>,
    /// The receipts of every game the hub still knows, which outlive the frame thread until the hub closes or aborts it.
    receipt_books: BTreeMap<u64, Arc<LinkGameShared>>,
    /// Games opened on the hub that neither closed nor aborted yet.
    open: BTreeSet<u64>,
    /// The hub's Stone of Jordan ledger position, by `game_uid`.
    soj: BTreeMap<u64, SojProgress>,
}

/// How a clean shutdown ended on the link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Shutdown {
    /// Every save group resolved and the goodbye went out.
    Drained,
    /// The saves did not resolve in time; the listed games were aborted on the link.
    Incomplete(Vec<u64>),
    /// The hub ended the link (superseded or refused), so there was nothing left to drain.
    Exited,
}

/// What the one request in flight to the hub is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SojRequest {
    Enroll,
    Poll,
}

/// The ledger position of one game's Stone of Jordan sales on the hub, and its request in flight.
#[derive(Default)]
struct SojProgress {
    since_seq: u64,
    sold: u64,
    epoch: u32,
    next_poll: Option<Instant>,
    /// At most one enroll or poll is out at a time: the hub's answers carry no request id.
    flight: Option<(SojRequest, Instant)>,
    /// First players waiting for the enroll answer; each holds its game's entry until the walk epoch is known.
    enrolling: Vec<super::soj::Occupied>,
    /// Notices the hub counted that the game's mailbox has not taken yet.
    ready: Vec<SojCursor>,
}

impl SojProgress {
    fn cursor(&self) -> SojCursor {
        SojCursor { sold: u32::try_from(self.sold).unwrap_or(u32::MAX), epoch: self.epoch }
    }

    /// Takes the hub's answer and returns one notice per newly counted sale, the last one carrying a walk.
    fn advance(&mut self, seq: u64, sold_total: u64, spawned: bool) -> Vec<SojCursor> {
        self.since_seq = self.since_seq.max(seq);
        let first = self.sold.saturating_add(1).max(sold_total.saturating_sub(SOJ_PAGE_LIMIT - 1));
        let mut page: Vec<SojCursor> = (first..=sold_total)
            .map(|sold| SojCursor { sold: u32::try_from(sold).unwrap_or(u32::MAX), epoch: self.epoch })
            .collect();
        if spawned {
            self.epoch = self.epoch.saturating_add(1);
            match page.last_mut() {
                Some(last) => last.epoch = self.epoch,
                None => page.push(SojCursor { sold: u32::try_from(self.sold.max(sold_total)).unwrap_or(u32::MAX), epoch: self.epoch }),
            }
        }
        self.sold = self.sold.max(sold_total);
        page
    }

    /// Lets the waiting first players in at the position this node knows.
    fn resolve_enrolling(&mut self) {
        let cursor = self.cursor();
        for entry in self.enrolling.drain(..) {
            let _ = entry.resolve(|_| Ok(cursor));
        }
    }

    /// The request in flight will not be answered (link lost, fenced or too slow): nobody waits for it any more.
    fn abandon(&mut self) {
        self.flight = None;
        self.resolve_enrolling();
    }

    /// Takes the answer of the request in flight; an answer nobody waits for is dropped.
    fn on_answer(&mut self, seq: u64, sold_total: u64, spawned: bool) {
        match self.flight.take().map(|(request, _)| request) {
            Some(SojRequest::Enroll) => {
                self.since_seq = self.since_seq.max(seq);
                self.sold = self.sold.max(sold_total);
                self.resolve_enrolling();
            }
            Some(SojRequest::Poll) => {
                let page = self.advance(seq, sold_total, spawned);
                self.ready.extend(page);
                let excess = self.ready.len().saturating_sub(SOJ_READY_LIMIT);
                self.ready.drain(..excess);
            }
            None => {}
        }
    }
}

/// Drains the link's saves and says goodbye, and only then closes the endpoint the link shares with the game listener.
pub(super) fn shutdown(link: Option<&mut LinkHost>, close_endpoint: impl FnOnce()) -> (Shutdown, Option<LinkExit>) {
    let outcome = match link {
        Some(link) => (link.finish(), link.take_exit()),
        None => (Shutdown::Drained, None),
    };
    close_endpoint();
    outcome
}

/// What `serve` returns: a terminal link exit wins over any cleanup error, an incomplete drain is an error.
pub(super) fn settle(served: io::Result<()>, drained: Shutdown, exit: Option<LinkExit>) -> io::Result<Option<LinkExit>> {
    if let Some(exit) = exit {
        return Ok(Some(exit));
    }
    served?;
    match drained {
        Shutdown::Incomplete(games) => {
            Err(io::Error::other(format!("link shutdown: the saves of games {games:?} did not commit in time")))
        }
        Shutdown::Drained | Shutdown::Exited => Ok(None),
    }
}

/// Rejects a link-mode configuration that could run without the proof, the QUIC listener or whole-game saves.
pub(super) fn check_start(config: &Config, has_realm_proof: bool) -> io::Result<()> {
    if !has_realm_proof {
        return Err(invalid_input("link mode requires a realm proof profile"));
    }
    if !matches!(config.transport, Transport::QuicOnly(_)) {
        return Err(invalid_input("link mode requires --quic-only"));
    }
    if !config.live_world || !config.write_saves {
        return Err(invalid_input("link mode requires a writable live world"));
    }
    Ok(())
}

impl LinkHost {
    /// Loads the bundle and starts the link from the node's own `:4000` endpoint.
    pub(super) fn start(
        gsid: u32,
        transport: &Transport,
        max_seats: usize,
        bundle_path: &Path,
        endpoint: Arc<d2_transport::quic::QuicEndpoint>,
        endpoint_record: &[u8],
        data_hash: [u8; 32],
        classic_seats: bool,
    ) -> io::Result<Self> {
        let bundle = LinkBundle::load_file(bundle_path).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let Transport::QuicOnly(quic) = transport else {
            return Err(invalid_input("link mode requires --quic-only"));
        };
        if bundle.gsid != gsid {
            return Err(invalid_input("--link-bundle belongs to another --gsid"));
        }
        let identity = quic_identity(&quic.identity)?;
        if identity.fingerprint() != bundle.node_cert_sha256 {
            return Err(invalid_input("--link-bundle belongs to another node certificate"));
        }
        let manifest = crate::realm_proof::canonical_mod_manifest_digest(&crate::mods::active_mod_manifest());
        let max_seats = u16::try_from(max_seats).map_err(|_| invalid_input("too many link seats"))?;
        let link_cfg = LinkConfig {
            node_id: bundle.node_id.clone(),
            build: env!("CARGO_PKG_VERSION").to_owned(),
            protocol: u32::from(d2_link::LINK_PROTOCOL_VERSION),
            data_hash,
            manifest,
            edition_mask: edition_mask(classic_seats),
            max_seats,
            endpoint: d2_realm::decode_gs_endpoint(endpoint_record)?,
            boot_id: d2_link::random_boot_id().map_err(|e| io::Error::other(e.to_string()))?,
            gsid,
            local_hub: bundle.hub_addrs.iter().all(|addr| addr.ip().to_canonical().is_loopback()),
        };
        let target = LinkTarget {
            hub_addrs: bundle.hub_addrs.clone(),
            trust: ServerTrust::Pinned { fingerprint: bundle.hub_cert_sha256 },
            identity,
            endpoint,
        };
        Ok(Self::new(LinkBackend::start(link_cfg, target)?, HostedGames::default()))
    }

    pub(super) fn new(backend: LinkBackend, games: HostedGames) -> Self {
        Self {
            backend,
            games,
            draining: false,
            exit: None,
            receipt_books: BTreeMap::new(),
            open: BTreeSet::new(),
            soj: BTreeMap::new(),
        }
    }

    pub(super) fn gate(&self) -> Arc<LinkTicketGate> {
        Arc::new(LinkTicketGate::new(self.backend.clone(), Arc::clone(&self.games)))
    }

    /// The exit status the link demands: the one a signal recorded, else the backend's own.
    pub(super) fn take_exit(&mut self) -> Option<LinkExit> {
        self.exit.take().or_else(|| self.backend.exit_reason().map(|reason| LinkExit::from_reason(&reason)))
    }

    pub(super) fn begin_shutdown(&mut self) {
        self.draining = true;
        self.clear();
        self.refuse_pending_creates();
    }

    fn refuse_pending_creates(&self) {
        while let Some((request_id, _)) = self.backend.pop_create_game() {
            self.refuse_create(request_id, CreateRefusal::ServerFull);
        }
    }

    /// Lets queued save groups commit before the node says goodbye, applying the link's signals meanwhile.
    pub(super) fn finish(&mut self) -> Shutdown {
        self.finish_within(DRAIN_TIMEOUT)
    }

    pub(super) fn finish_within(&mut self, timeout: Duration) -> Shutdown {
        self.draining = true;
        self.pump_signals();
        if self.backend.exit_reason().is_some() {
            return Shutdown::Exited;
        }
        self.refuse_pending_creates();
        let deadline = Instant::now() + timeout;
        let drained = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if self.backend.wait_saves_drained(left.min(DRAIN_SLICE)) {
                break true;
            }
            self.pump_signals();
            if self.backend.exit_reason().is_some() {
                return Shutdown::Exited;
            }
            self.refuse_pending_creates();
            if left.is_zero() {
                break false;
            }
        };
        self.pump_signals();
        self.refuse_pending_creates();
        let outcome = if drained {
            Shutdown::Drained
        } else {
            let stuck: Vec<u64> = self.open.iter().copied().filter(|uid| self.backend.game_view(*uid).is_some()).collect();
            for uid in &stuck {
                self.backend.abort_game(*uid, "shutdown: saves did not commit in time");
            }
            eprintln!("realm link shutdown: saves did not commit within {timeout:?}; aborted games {stuck:?}");
            self.pump_signals();
            Shutdown::Incomplete(stuck)
        };
        let _ = self.backend.wait_journal_drained(JOURNAL_DRAIN_TIMEOUT);
        self.backend.goodbye(0);
        // The hub's ack ends the connection, which the driver reports as a lost link.
        let flush_by = Instant::now() + GOODBYE_FLUSH;
        loop {
            let left = flush_by.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let ended = self
                .backend
                .wait_signals(left)
                .into_iter()
                .map(|signal| self.apply(signal))
                .any(|effect| effect == SignalEffect::Exit)
                || self.backend.exit_reason().is_some();
            if ended || !matches!(self.backend.state(), lb::LinkState::Linked | lb::LinkState::Degraded) {
                break;
            }
        }
        // Whatever receipt is still waiting now will never resolve.
        self.retire_all_receipts();
        self.clear();
        outcome
    }

    fn pump_signals(&mut self) {
        for signal in self.backend.poll_signals() {
            self.apply(signal);
        }
    }

    pub(super) fn register(&self, game_uid: u64, meta: HostedGameMeta) {
        if let Ok(mut games) = self.games.lock() {
            games.insert(game_uid, meta);
        }
    }

    pub(super) fn unregister(&self, game_uid: u64) {
        if let Ok(mut games) = self.games.lock() {
            games.remove(&game_uid);
        }
    }

    pub(super) fn clear(&self) {
        if let Ok(mut games) = self.games.lock() {
            games.clear();
        }
    }

    /// Follows a game the hub knows: its receipts reach the game's book until the hub closes or aborts the game.
    pub(super) fn track(&mut self, game_uid: u64, shared: Arc<LinkGameShared>) {
        self.open.insert(game_uid);
        self.receipt_books.insert(game_uid, shared);
        self.soj.entry(game_uid).or_default();
    }

    /// The frame thread ended: no ticket joins the game any more, its receipts stay until the hub closes it.
    pub(super) fn close_admissions(&mut self, game_uid: u64) {
        self.unregister(game_uid);
        self.soj.remove(&game_uid);
        match self.backend.close_game(game_uid) {
            Ok(()) => {}
            // An aborted game is gone from the link already, with its queued saves.
            Err(GameError::UnknownGame) => self.retire_receipts(game_uid),
            Err(error) => {
                eprintln!("realm link game close refused: {error}; aborting game {game_uid}");
                self.backend.abort_game(game_uid, "game closed with attached seats");
                self.retire_receipts(game_uid);
            }
        }
    }

    /// Forgets a game the hub finished with; a handle still waiting then fails.
    fn retire_receipts(&mut self, game_uid: u64) {
        self.open.remove(&game_uid);
        if let Some(shared) = self.receipt_books.remove(&game_uid) {
            shared.fail_receipts();
        }
    }

    fn retire_all_receipts(&mut self) {
        self.open.clear();
        for shared in std::mem::take(&mut self.receipt_books).into_values() {
            shared.fail_receipts();
        }
    }

    fn abandon_soj_requests(&mut self) {
        self.soj.values_mut().for_each(SojProgress::abandon);
    }

    /// Takes a link signal into account and says what the games must do about it.
    pub(super) fn apply(&mut self, signal: LinkSignal) -> SignalEffect {
        match signal {
            LinkSignal::GameAborted { game_uid, .. } => {
                self.retire_receipts(game_uid);
                self.soj.remove(&game_uid);
                self.unregister(game_uid);
                SignalEffect::HaltGame(game_uid)
            }
            LinkSignal::Fenced => {
                self.abandon_soj_requests();
                self.retire_all_receipts();
                self.clear();
                SignalEffect::HaltAll
            }
            LinkSignal::Exit(reason) => {
                self.exit = Some(LinkExit::from_reason(&reason));
                self.abandon_soj_requests();
                self.retire_all_receipts();
                self.clear();
                SignalEffect::Exit
            }
            LinkSignal::LinkLost => {
                self.abandon_soj_requests();
                SignalEffect::None
            }
            LinkSignal::Drain { .. } => {
                self.draining = true;
                SignalEffect::None
            }
            LinkSignal::SeatLost { lease_id, .. } => SignalEffect::LoseSeat(lease_id),
            LinkSignal::SeatEnd { game_uid, lease_id } => {
                if let Some(shared) = self.receipt_books.get(&game_uid) {
                    shared.end_seat(lease_id);
                }
                SignalEffect::None
            }
            LinkSignal::SaveCommitted { game_uid, group_id } => {
                if let Some(shared) = self.receipt_books.get(&game_uid) {
                    shared.on_save_committed(group_id);
                }
                SignalEffect::None
            }
            LinkSignal::SaveDiscarded { game_uid, group_id } => {
                if let Some(shared) = self.receipt_books.get(&game_uid) {
                    shared.on_save_discarded(group_id);
                }
                SignalEffect::None
            }
            LinkSignal::GameClosed { game_uid } => {
                self.retire_receipts(game_uid);
                self.soj.remove(&game_uid);
                SignalEffect::None
            }
            LinkSignal::SojAnswer { game_uid, seq, sold_total, spawned } => {
                if let Some(progress) = self.soj.get_mut(&game_uid) {
                    progress.on_answer(seq, sold_total, spawned);
                    self.soj_step(game_uid, Instant::now());
                }
                SignalEffect::None
            }
            LinkSignal::Linked { .. }
            | LinkSignal::GameOpened { .. }
            | LinkSignal::SeatReleased { .. }
            | LinkSignal::SeatTakeActive { .. } => SignalEffect::None,
        }
    }

    pub(super) fn has_open_local_id(&self, local_id: u16) -> bool {
        self.backend.has_open_local_id(local_id)
    }

    /// Announces a game the node created for a gateway-reserved `game_uid`.
    ///
    /// The digest is `[0; 32]` on purpose: `CreateGameRequest` carries only `password_present`, so the node never learns it.
    /// `d2-gateway` reconciles `GamesSnapshot` and must keep the digest `T-GAME-RESERVE` stored in
    /// `d2link.games.password_digest` whenever the game has one, never overwrite it with the snapshot's.
    pub(super) fn open_game(&self, game_uid: u64, game_id: u16, request: &CreateGameRequest) -> Result<(), GameError> {
        self.open_game_with_digest(game_uid, game_id, request, [0; 32])
    }

    fn open_game_with_digest(
        &self,
        game_uid: u64,
        game_id: u16,
        request: &CreateGameRequest,
        password_digest: [u8; 32],
    ) -> Result<(), GameError> {
        self.backend.open_game(
            GameOpen {
                game_uid,
                local_id: game_id,
                mgen: 0,
                name: request.name.clone(),
                difficulty: request.difficulty,
                game_flags: request.game_flags,
                creator_level: request.creator_level,
                level_difference: request.level_difference,
                max_players: request.max_players,
            },
            password_digest,
        )
    }

    pub(super) fn accept_create(&self, request_id: u64, game_id: u16) {
        let _ = self.backend.put_link_reply(
            request_id,
            d2_link::control::REQUEST_KIND_CREATE_GAME,
            create_game_reply(request_id, SUCCESS, game_id),
        );
    }

    pub(super) fn refuse_create(&self, request_id: u64, refusal: CreateRefusal) {
        let _ = self.backend.put_link_reply(
            request_id,
            d2_link::control::REQUEST_KIND_CREATE_GAME,
            create_game_reply(request_id, refusal.result(), 0),
        );
    }

    /// Enrolls the hosted game `game_id` without waiting; `entry` resolves once the hub answered or the request was lost.
    pub(super) fn soj_enroll(&mut self, game_id: u16, entry: super::soj::Occupied) -> io::Result<()> {
        let progress = self.soj_game(game_id).and_then(|game_uid| self.soj.get_mut(&game_uid).map(|p| (game_uid, p)));
        let Some((game_uid, progress)) = progress else {
            return entry.resolve(|_| Ok(SojCursor { sold: 0, epoch: 0 }));
        };
        progress.enrolling.push(entry);
        self.soj_step(game_uid, Instant::now());
        Ok(())
    }

    /// The hosted game's `game_uid`.
    fn soj_game(&self, game_id: u16) -> Option<u64> {
        self.games.lock().ok()?.iter().find(|(_, meta)| meta.local_game_id == game_id).map(|(uid, _)| *uid)
    }

    /// The notices the hub counted for `game_uid` since the last call.
    pub(super) fn take_soj_notices(&mut self, game_uid: u64) -> Vec<SojCursor> {
        self.soj.get_mut(&game_uid).map(|progress| std::mem::take(&mut progress.ready)).unwrap_or_default()
    }

    /// Sends what the game's Stone of Jordan ledger needs next, if anything is due; never waits for the hub.
    pub(super) fn soj_step(&mut self, game_uid: u64, now: Instant) {
        let seat = self.receipt_books.get(&game_uid).and_then(|shared| shared.soj_seat());
        let in_flight = self.soj.values().filter(|progress| progress.flight.is_some()).count();
        let Some(progress) = self.soj.get_mut(&game_uid) else {
            return;
        };
        if progress.flight.is_some_and(|(_, sent)| now.saturating_duration_since(sent) >= SOJ_REQUEST_TIMEOUT) {
            progress.abandon();
        }
        if progress.flight.is_some() {
            return;
        }
        if !progress.enrolling.is_empty() {
            let sent = seat.is_some_and(|(lease_id, lease_epoch)| self.backend.send_soj_enroll(lease_id, lease_epoch, game_uid, 0));
            if sent {
                progress.flight = Some((SojRequest::Enroll, now));
            } else {
                progress.resolve_enrolling();
            }
            return;
        }
        if progress.next_poll.is_some_and(|due| now < due) || in_flight >= MAX_IN_FLIGHT_SOJ_POLLS {
            return;
        }
        progress.next_poll = Some(now + SOJ_POLL_INTERVAL);
        if self.backend.send_soj_poll(game_uid, progress.since_seq) {
            progress.flight = Some((SojRequest::Poll, now));
        }
    }
}

/// The `GameReply` a refused `CreateGame` is answered with: the result `d2-gateway` decodes as a refusal.
fn create_game_reply(request_id: u64, result: u32, gameid: u16) -> Vec<u8> {
    encode_gs_control(&ControlPacket {
        packet_type: CREATE_REPLY_PACKET,
        seqno: u32::try_from(request_id).unwrap_or_default(),
        body: GsControl::GameReply { result, gameid: u32::from(gameid) },
    })
}

/// The edition bits (`1 << (edition - 1)`) of the native editions this node hosts: classic, expansion and Reign of the Warlock.
const EDITION_MASK_NATIVE: u16 = 0b111;

fn edition_mask(classic_seats: bool) -> u16 {
    let classic = d2_link::EDITION_MASK_CLASSIC_SEATS | d2_link::EDITION_MASK_CLASSIC_CLASS7;
    EDITION_MASK_NATIVE | if classic_seats { classic } else { 0 }
}

pub(super) fn data_hash(build: Option<u32>, profile: RuntimeProfile) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"d2-server/data/v1\0");
    hash.update(build.unwrap_or_default().to_le_bytes());
    hash.update(profile.to_string().as_bytes());
    hash.finalize().into()
}

/// Whether a send failed only because the hub link is down or fenced right now.
pub(super) fn is_link_down(error: &io::Error) -> bool {
    use io::ErrorKind::{BrokenPipe, NotConnected, PermissionDenied, WouldBlock};

    matches!(error.kind(), NotConnected | WouldBlock | BrokenPipe | PermissionDenied)
}

/// What the control thread keeps for one link game.
pub(super) struct GameLink {
    pub(super) game_uid: u64,
    pub(super) shared: Arc<LinkGameShared>,
}

/// A durability handle that waits for the hub's receipt of its save group.
pub(super) enum Receipt {
    Stash(StashImage),
    Sale(SaleHandle),
    Audit { backend: LinkBackend, events: Vec<AuditEvent> },
}

/// The seller's receipt channel; the contribution keeps its sale slot until the receipt resolves.
pub(super) struct SaleHandle {
    receipt: SyncSender<()>,
    _contribution: super::soj::Contribution,
}

impl SaleHandle {
    pub(super) fn new(receipt: SyncSender<()>, contribution: super::soj::Contribution) -> Self {
        Self { receipt, _contribution: contribution }
    }
}

impl Receipt {
    fn confirm(self) {
        match self {
            Self::Stash(image) => image.confirm(),
            Self::Sale(handle) => {
                let _ = handle.receipt.try_send(());
            }
            Self::Audit { backend, events } => {
                for event in events {
                    backend.emit_audit(event);
                }
            }
        }
    }

    /// A dropped sale sender tells the seller its sale never committed.
    fn fail(self) {
        if let Self::Stash(image) = self {
            image.fail();
        }
    }
}

/// The receipts waiting for their save group, and how the groups that resolved before registration ended.
#[derive(Default)]
struct ReceiptBook {
    pending: BTreeMap<[u8; 16], Vec<Receipt>>,
    committed: VecDeque<[u8; 16]>,
    discarded: VecDeque<[u8; 16]>,
    /// The game ended: later registrations fail at once.
    closed: bool,
}

impl ReceiptBook {
    fn remember(memory: &mut VecDeque<[u8; 16]>, group_id: [u8; 16]) {
        if memory.len() == RESOLVED_MEMORY {
            memory.pop_front();
        }
        memory.push_back(group_id);
    }

    fn take(memory: &mut VecDeque<[u8; 16]>, group_id: &[u8; 16]) -> bool {
        memory.iter().position(|id| id == group_id).and_then(|at| memory.remove(at)).is_some()
    }

    fn register(&mut self, group_id: [u8; 16], receipts: Vec<Receipt>) {
        if receipts.is_empty() {
            return;
        }
        if self.closed || Self::take(&mut self.discarded, &group_id) {
            receipts.into_iter().for_each(Receipt::fail);
        } else if Self::take(&mut self.committed, &group_id) {
            receipts.into_iter().for_each(Receipt::confirm);
        } else {
            self.pending.entry(group_id).or_default().extend(receipts);
        }
    }

    fn on_committed(&mut self, group_id: [u8; 16]) {
        match self.pending.remove(&group_id) {
            Some(receipts) => receipts.into_iter().for_each(Receipt::confirm),
            None => Self::remember(&mut self.committed, group_id),
        }
    }

    fn on_discarded(&mut self, group_id: [u8; 16]) {
        match self.pending.remove(&group_id) {
            Some(receipts) => receipts.into_iter().for_each(Receipt::fail),
            None => Self::remember(&mut self.discarded, group_id),
        }
    }

    fn fail_all(&mut self) {
        self.closed = true;
        std::mem::take(&mut self.pending).into_values().flatten().for_each(Receipt::fail);
    }
}

/// What the control and the frame thread share for one link game.
#[derive(Default)]
pub(super) struct LinkGameShared {
    /// The hub aborted the game, or the link fenced: the frame thread stops without saving.
    aborted: AtomicBool,
    /// Leases the hub revoked; the frame thread disconnects their seats.
    lost: Mutex<Vec<u64>>,
    /// Leases whose player the hub wants gone, kept until the seat has departed.
    ending: Mutex<BTreeSet<u64>>,
    receipts: Mutex<ReceiptBook>,
    /// The lease of the first seat that attached, which enrolls the game in the Stone of Jordan ledger.
    soj_seat: Mutex<Option<(u64, u64)>>,
}

impl LinkGameShared {
    pub(super) fn abort(&self) {
        self.aborted.store(true, Ordering::Release);
        self.fail_receipts();
    }

    pub(super) fn lose(&self, lease_id: u64) {
        if let Ok(mut lost) = self.lost.lock() {
            lost.push(lease_id);
        }
    }

    /// The frame thread lets this one player leave with a final save. The hub repeats the request, so it may be known.
    pub(super) fn end_seat(&self, lease_id: u64) {
        if let Ok(mut ending) = self.ending.lock() {
            ending.insert(lease_id);
        }
    }

    fn is_ending(&self) -> bool {
        self.ending.lock().is_ok_and(|ending| !ending.is_empty())
    }

    /// Forgets the ending leases whose seat is no longer `attached` and returns the others.
    fn retain_ending(&self, attached: impl Fn(u64) -> bool) -> Vec<u64> {
        let Ok(mut ending) = self.ending.lock() else {
            return Vec::new();
        };
        ending.retain(|&lease_id| attached(lease_id));
        ending.iter().copied().collect()
    }

    fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }

    fn take_lost(&self) -> Vec<u64> {
        self.lost.lock().map(|mut lost| std::mem::take(&mut *lost)).unwrap_or_default()
    }

    fn with_receipts(&self, run: impl FnOnce(&mut ReceiptBook)) {
        if let Ok(mut book) = self.receipts.lock() {
            run(&mut book);
        }
    }

    fn register_receipts(&self, group_id: [u8; 16], receipts: Vec<Receipt>) {
        match self.receipts.lock() {
            Ok(mut book) => book.register(group_id, receipts),
            Err(_) => receipts.into_iter().for_each(Receipt::fail),
        }
    }

    pub(super) fn on_save_committed(&self, group_id: [u8; 16]) {
        self.with_receipts(|book| book.on_committed(group_id));
    }

    pub(super) fn on_save_discarded(&self, group_id: [u8; 16]) {
        self.with_receipts(|book| book.on_discarded(group_id));
    }

    /// Fails every receipt still waiting: the game aborted, fenced or ended.
    pub(super) fn fail_receipts(&self) {
        self.with_receipts(ReceiptBook::fail_all);
    }

    fn note_seat(&self, lease_id: u64, lease_epoch: u64) {
        if let Ok(mut seat) = self.soj_seat.lock() {
            seat.get_or_insert((lease_id, lease_epoch));
        }
    }

    pub(super) fn soj_seat(&self) -> Option<(u64, u64)> {
        self.soj_seat.lock().ok().and_then(|seat| *seat)
    }
}

impl Drop for LinkGameShared {
    fn drop(&mut self) {
        if let Ok(book) = self.receipts.get_mut() {
            book.fail_all();
        }
    }
}

/// The ticket seam between the QUIC admission and the hub link.
pub(super) struct LinkTicketGate {
    link: LinkBackend,
    games: HostedGames,
}

impl LinkTicketGate {
    pub(super) fn new(link: LinkBackend, games: HostedGames) -> Self {
        Self { link, games }
    }
}

fn reject_of_ticket(reject: &lb::TicketReject) -> TicketReject {
    use d2_tickets::TicketError as E;

    match reject {
        lb::TicketReject::Fenced => TicketReject::Lost,
        lb::TicketReject::NotLinked | lb::TicketReject::NoHubClock | lb::TicketReject::ReplayBusy => TicketReject::Busy,
        lb::TicketReject::Replayed | lb::TicketReject::NoMatchingOffer | lb::TicketReject::OfferExpired => {
            TicketReject::Invalid
        }
        lb::TicketReject::Ticket(error) => match error {
            E::WrongNode
            | E::WrongNodeCert
            | E::WrongGsid
            | E::WrongIncarnation
            | E::WrongEdition
            | E::WrongHardcore
            | E::WrongLadder
            | E::WrongGameUid => TicketReject::WrongGame,
            E::WrongManifest => TicketReject::ManifestMismatch,
            E::WrongIdentity => TicketReject::IdentityMismatch,
            _ => TicketReject::Invalid,
        },
    }
}

fn reject_of_admission(error: AdmissionError) -> TicketReject {
    match error {
        AdmissionError::Rejected(reject) => reject_of_ticket(&reject),
        AdmissionError::Lost(Some(lb::SeatOutcome::IdentityMismatch)) => TicketReject::IdentityMismatch,
        AdmissionError::Lost(_) | AdmissionError::Seat(_) => TicketReject::Lost,
        AdmissionError::TimedOut => TicketReject::Timeout,
    }
}

fn reject_of_stage_b(error: &StageBError) -> TicketReject {
    match error {
        StageBError::Manifest => TicketReject::ManifestMismatch,
        StageBError::Identity => TicketReject::IdentityMismatch,
        StageBError::Entitlements => TicketReject::EntitlementMissing,
        StageBError::UnknownSeat | StageBError::NotAdmitting => TicketReject::Lost,
    }
}

/// The zero-padded `JoinGame` name against a character, ASCII case-insensitively.
fn names_character(client_name: &[u8], character: &str) -> bool {
    let end = client_name.iter().position(|&byte| byte == 0).unwrap_or(client_name.len());
    !character.is_empty() && client_name[..end].eq_ignore_ascii_case(character.as_bytes())
}

/// What the connection proved, for the hub: the realm proof's login, or the session key that the ticket names.
fn seat_identity(claim: &ClaimedSeat, login: Option<&VerifiedLogin>) -> Result<SeatIdentity, TicketReject> {
    match (login, claim.grant.as_ref()) {
        (Some(login), None) => {
            Ok(SeatIdentity::Owner { user_hash: login.user_hash, entitlements: login.entitlements })
        }
        (None, Some(grant)) => Ok(SeatIdentity::Classic { session_key: *grant.session_key() }),
        _ => Err(TicketReject::IdentityMismatch),
    }
}

/// Whether the 1.14d client can play this save: class 7 only if granted, and only the towns of its five acts.
fn classic_client_plays(char_image: &[u8], class7: bool) -> bool {
    use d2_save::layout::d2r_head::{D2rHead, Params, Reader};

    const CLASSES: u8 = 7;
    const ACTS: u8 = 5;
    D2rHead::read(&mut Reader::new(char_image), &Params {})
        .is_ok_and(|head| {
            let class = head.header.class;
            (class < CLASSES || (class7 && class == CLASSES)) && head.header.town.iter().all(|town| town & 0x7F < ACTS)
        })
}

impl TicketAdmissionGate for LinkTicketGate {
    fn stage_a_claim(&self, raw_ticket: &[u8]) -> Result<ClaimedSeat, TicketReject> {
        if !self.link.fence_guard() {
            return Err(TicketReject::Lost);
        }
        // Only to find the game: `claim_ticket` checks the signature, and refuses a 1.14d seat unless this node takes them.
        let game_uid = d2_tickets::DecodedTicket::decode(raw_ticket)
            .map(|ticket| ticket.body.game_uid)
            .or_else(|_| d2_tickets::SeatTicketBody::decode_unverified(raw_ticket).map(|seat| seat.ticket.game_uid))
            .map_err(|_| TicketReject::Invalid)?;
        let meta = self
            .games
            .lock()
            .map_err(|_| TicketReject::Busy)?
            .get(&game_uid)
            .copied()
            .ok_or(TicketReject::WrongGame)?;
        let target = TargetGame { game_uid, edition: meta.edition, hardcore: meta.hardcore, ladder: meta.ladder };
        let grant = self.link.claim_ticket(raw_ticket, target, CLAIM_TIMEOUT).map_err(reject_of_admission)?;
        Ok(ClaimedSeat {
            lease_id: grant.lease_id,
            lease_epoch: grant.lease_epoch,
            game_uid: grant.game_uid,
            local_game_id: meta.local_game_id,
            attempt_id: grant.attempt_id,
            character: grant.character,
            account: grant.account,
            edition: grant.edition,
            hardcore: meta.hardcore,
            ladder: meta.ladder,
            mod_manifest_sha256: grant.mod_manifest_sha256,
            identity_ref: grant.identity_ref,
            // Signed either way: FLAG_DEV_MENU for a D2R seat, the grant's `dev-menu` channel for a 1.14d one.
            dev_menu: grant.dev_menu,
            grant: grant.grant,
        })
    }

    fn stage_b_verify(&self, claim: &ClaimedSeat, admission: &QuicAdmission) -> Result<(), TicketReject> {
        let login = admission.login.as_ref();
        if !seat_allows_edition(claim.grant.as_ref(), login, claim.edition) {
            return Err(TicketReject::EntitlementMissing);
        }
        let identity = seat_identity(claim, login)?;
        self.link
            .verify_stage_b(claim.lease_id, claim.lease_epoch, admission.manifest_digest, identity, 0)
            .map_err(|error| reject_of_stage_b(&error))?;
        // The server's own save, before the take: a refusal here writes nothing and leaves the character free.
        if let Some(grant) = &claim.grant {
            let record = self
                .link
                .admission_seat(&claim.account, &claim.character)
                .filter(|record| record.lease_id == claim.lease_id)
                .ok_or(TicketReject::Lost)?;
            let class7 = grant.capabilities.flags & d2_tickets::SEAT_CAP_CLASS7 != 0;
            if !classic_client_plays(&record.char_image, class7) {
                return Err(TicketReject::ClassicUnsupported);
            }
        }
        Ok(())
    }

    fn take_seat(
        &self,
        claim: &ClaimedSeat,
        request: &JoinGame,
        login: Option<&VerifiedLogin>,
        manifest_digest: [u8; 32],
    ) -> Result<LeaseRef, TicketReject> {
        if !names_character(&request.client_name, &claim.character) {
            return Err(TicketReject::WrongCharacter);
        }
        if request.game_id != claim.local_game_id {
            return Err(TicketReject::WrongGame);
        }
        self.link
            .take_seat(claim.lease_id, claim.lease_epoch, seat_identity(claim, login)?, manifest_digest)
            .map_err(reject_of_admission)?;
        Ok(LeaseRef {
            lease_id: claim.lease_id,
            lease_epoch: claim.lease_epoch,
            game_uid: claim.game_uid,
            local_game_id: claim.local_game_id,
            attempt_id: claim.attempt_id,
            character: claim.character.clone(),
            account: claim.account.clone(),
            negotiated_manifest: manifest_digest,
            dev_menu: claim.dev_menu,
            grant: claim.grant,
        })
    }

    fn abort_seat(&self, lease_id: u64, lease_epoch: u64, attempt_id: [u8; 16], reason: u8) {
        let _ = self.link.abort_seat(lease_id, lease_epoch, attempt_id, reason);
    }
}

/// One seat of a link game on its frame thread.
pub(super) struct LinkSeat {
    lease_id: u64,
    lease_epoch: u64,
    account_ref: [u8; 16],
    character: String,
    /// The last image handed to the hub (or offered by it): the next capture is dirty when it differs.
    last_char: Vec<u8>,
    checksum: u32,
    last_stash: Option<Vec<u8>>,
    /// The world has admitted the player and the hub has not taken its final image, so its state can be sealed.
    live: bool,
    /// The live state could not be sealed: the seat keeps its last image to the end and its player is disconnected.
    held: bool,
    join_audited: bool,
    leave_audited: bool,
    last_level: u8,
    last_xp: u32,
    last_gold: i64,
    last_stash_gold: i64,
}

impl LinkSeat {
    fn audit_event(&self, game_uid: u64, kind: AuditEventKind) -> AuditEvent {
        let mut event = AuditEvent::new(kind, 0, game_uid);
        event.lease_id = self.lease_id;
        event.account_ref = self.account_ref;
        event.character = self.character.clone();
        event
    }
}

pub(super) fn shared_stash_total_gold(stash: &d2_save::stash::Stash) -> i64 {
    let pages: i64 = stash.pages.iter().map(|tab| i64::from(tab.gold)).sum();
    pages.saturating_add(i64::from(stash.materials.gold))
}

fn sanitize_audit_token(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, ';' | '=') {
            continue;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

fn item_drop_fingerprint(drop: &AuditItemDrop) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET_BASIS;
    for bytes in [
        drop.item_guid.to_le_bytes(),
        drop.code.to_le_bytes(),
        drop.init_seed.to_le_bytes(),
        drop.mod_seed.to_le_bytes(),
        drop.quality.to_le_bytes(),
        drop.file_index.to_le_bytes(),
    ] {
        for byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    }
    hash
}

fn world_audit_events<'a>(
    game_uid: u64,
    drain: AuditDrain,
    resolve_seat: impl Fn(usize) -> Option<&'a LinkSeat>,
) -> Vec<AuditEvent> {
    let mut events = Vec::with_capacity(
        drain.item_drops.len() + drain.trades.len() + drain.boss_kills.len(),
    );
    for drop in drain.item_drops {
        let mut event = match drop.client.and_then(&resolve_seat) {
            Some(seat) => seat.audit_event(game_uid, AuditEventKind::ItemDrop),
            None => AuditEvent::new(AuditEventKind::ItemDrop, 0, game_uid),
        };
        event.item_fingerprint = item_drop_fingerprint(&drop);
        event.amount_delta = i64::from(drop.gold_amount);
        event.detail = format!("code={:08x};q={};ilvl={}", drop.code, drop.quality, drop.item_level).into_bytes();
        events.push(event);
    }
    for trade in drain.trades {
        let mut event = match resolve_seat(trade.seat_a) {
            Some(seat) => seat.audit_event(game_uid, AuditEventKind::ItemTrade),
            None => AuditEvent::new(AuditEventKind::ItemTrade, 0, game_uid),
        };
        let peer_b = resolve_seat(trade.seat_b)
            .map(|seat| sanitize_audit_token(&seat.character, MAX_AUDIT_CHARACTER_LEN))
            .unwrap_or_default();
        event.item_fingerprint = trade.item_fingerprint;
        event.amount_delta = i64::from(trade.gold_a_to_b) - i64::from(trade.gold_b_to_a);
        event.detail = format!(
            "peer={peer_b};ab={};ba={};gab={};gba={}",
            trade.items_a_to_b, trade.items_b_to_a, trade.gold_a_to_b, trade.gold_b_to_a
        )
        .into_bytes();
        events.push(event);
    }
    for kill in drain.boss_kills {
        let mut event = match kill.killer_client.and_then(&resolve_seat) {
            Some(seat) => seat.audit_event(game_uid, AuditEventKind::BossKill),
            None => AuditEvent::new(AuditEventKind::BossKill, 0, game_uid),
        };
        event.item_fingerprint = kill.victim_class_id as u64;
        event.amount_delta = i64::from(kill.victim_level);
        event.detail = format!(
            "cls={};boss={};pe={};su={}",
            kill.victim_class_id,
            kill.boss_no,
            u8::from(kill.is_prime_evil),
            u8::from(kill.is_superunique)
        )
        .into_bytes();
        events.push(event);
    }
    events
}

/// One whole-game capture on its way into the hub's save queue.
struct Capture {
    reason: SaveReason,
    sealed: Vec<Sealed>,
    /// The leaving seat's lease: its image is final.
    depart: Option<u64>,
}

impl Capture {
    fn fail(self) {
        self.sealed.into_iter().for_each(Sealed::fail);
    }

    /// The capture did not enter the queue: its handles fail, except a periodic capture's, which just lapse.
    fn lapse(self) {
        if self.reason != SaveReason::Periodic {
            self.fail();
        }
    }

    /// A departure or a sale cannot be sealed again later, so it must enter the queue or give the game up.
    fn must_enter(&self) -> bool {
        self.depart.is_some() || self.sealed.iter().any(|s| s.sale.is_some())
    }
}

/// The save-group barrier of one link game; the hub's per-game queue is the only queue, so nothing is held back here.
pub(super) struct LinkBarrier {
    pub(super) link: LinkBackend,
    pub(super) game_uid: u64,
    pub(super) shared: Arc<LinkGameShared>,
    pub(super) seats: [Option<LinkSeat>; MAX_REALM_SEATS],
    /// A capture whose sealing or queueing failed: the next barrier seals it again.
    retry_seal: Option<SaveReason>,
    /// Items or gold changed hands since the hub took the last capture: every image must be from after that.
    exchanged: bool,
    /// How long a departure or sale waits for a free slot in the hub's queue.
    backpressure_wait: Duration,
}

/// A link game as its frame thread sees it.
pub(super) struct LinkGame<'a> {
    pub(super) barrier: LinkBarrier,
    pub(super) tables: &'a Tables,
    pub(super) settings: Game,
    pub(super) shared_stash: bool,
}

impl std::ops::Deref for LinkGame<'_> {
    type Target = LinkBarrier;

    fn deref(&self) -> &LinkBarrier {
        &self.barrier
    }
}

impl std::ops::DerefMut for LinkGame<'_> {
    fn deref_mut(&mut self) -> &mut LinkBarrier {
        &mut self.barrier
    }
}

impl<'a> LinkGame<'a> {
    pub(super) fn new(
        link: LinkBackend,
        game_uid: u64,
        tables: &'a Tables,
        settings: Game,
        shared_stash: bool,
        shared: Arc<LinkGameShared>,
    ) -> Self {
        Self { barrier: LinkBarrier::new(link, game_uid, shared), tables, settings, shared_stash }
    }
}

impl LinkBarrier {
    pub(super) fn new(link: LinkBackend, game_uid: u64, shared: Arc<LinkGameShared>) -> Self {
        Self {
            link,
            game_uid,
            shared,
            seats: [const { None }; MAX_REALM_SEATS],
            retry_seal: None,
            exchanged: false,
            backpressure_wait: DEPART_BACKPRESSURE_WAIT,
        }
    }
}

/// What the frame thread does after a capture attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Submit {
    Done,
    /// The link fenced or the game was given up: the game stops and saves nothing more.
    Stop,
}

/// How one attempt to hand a capture to the link ended.
enum Attempt {
    Accepted,
    /// The hub's queue is full.
    Busy,
    Fenced,
    /// The hub holds nothing this capture could be about: no game, no attached seat or no leaving seat.
    Nothing,
    /// An attached seat has no image in the capture.
    Incomplete,
    /// The hub refused the capture as it is.
    Refused(GameError),
}

impl LinkBarrier {
    fn halted(&self) -> bool {
        !self.link.fence_guard() || self.shared.is_aborted()
    }

    /// One whole-game capture of `sealed`; a dirty-only capture is skipped when nothing changed.
    /// A departure or sale waits here for a queue slot and gives the game up if none frees; other captures never queue here.
    pub(super) fn submit(&mut self, reason: SaveReason, sealed: Vec<Sealed>, depart: Option<u64>, dirty_only: bool) -> Submit {
        let mut capture = Capture { reason, sealed, depart };
        if self.halted() {
            capture.fail();
            return Submit::Done;
        }
        if dirty_only && !capture.sealed.iter().any(|s| s.dirty) {
            return Submit::Done;
        }
        let until = Instant::now() + self.backpressure_wait;
        loop {
            match self.attempt(&mut capture) {
                Attempt::Accepted => return Submit::Done,
                Attempt::Busy if capture.must_enter() => {
                    if self.halted() || Instant::now() >= until {
                        return self.give_up(capture, "capture could not enter the hub's save queue in time");
                    }
                    thread::sleep(BACKPRESSURE_STEP);
                }
                Attempt::Busy => {
                    self.retry_event(capture);
                    return Submit::Done;
                }
                Attempt::Fenced => {
                    capture.fail();
                    self.shared.abort();
                    return Submit::Stop;
                }
                Attempt::Nothing if capture.must_enter() => return self.give_up(capture, "capture has no seat left on the link"),
                Attempt::Incomplete if capture.must_enter() => return self.give_up(capture, "capture lacks an attached seat's image"),
                Attempt::Refused(error) if capture.must_enter() => {
                    eprintln!("realm link capture refused: {error}");
                    return self.give_up(capture, "capture refused by the link");
                }
                Attempt::Nothing => {
                    drop(capture);
                    return Submit::Done;
                }
                Attempt::Incomplete => {
                    self.link.capture_failed(self.game_uid);
                    self.retry_event(capture);
                    return Submit::Done;
                }
                Attempt::Refused(error) => {
                    eprintln!("realm link capture refused: {error}");
                    capture.lapse();
                    return Submit::Done;
                }
            }
        }
    }

    /// A Stone sale's capture; one that cannot be taken gives the game up, so the changed inventory never persists without it.
    pub(super) fn submit_sale(&mut self, sealed: io::Result<Vec<Sealed>>) -> Submit {
        match sealed {
            Ok(sealed) => self.submit(SaveReason::Sale, sealed, None, false),
            Err(error) => {
                eprintln!("realm link sale capture failed: {error}");
                self.abort_game("stone sale capture failed");
                Submit::Stop
            }
        }
    }

    /// An event that did not enter the queue is sealed again at the next barrier;
    /// drop temporary handles without poisoning `SharedStash` while retry remains possible.
    fn retry_event(&mut self, capture: Capture) {
        let reason = capture.reason;
        drop(capture);
        if reason != SaveReason::Periodic {
            self.retry_seal = Some(reason);
        }
    }

    /// The capture can never enter the queue: its handles fail and the game is given up with no ghost lease.
    fn give_up(&mut self, capture: Capture, why: &str) -> Submit {
        eprintln!("realm link: {why}; aborting game {}", self.game_uid);
        capture.fail();
        self.abort_game(why);
        Submit::Stop
    }

    /// Gives the whole game up on the link: no capture of it can run after this.
    pub(super) fn abort_game(&mut self, reason: &str) {
        self.shared.abort();
        self.link.abort_game(self.game_uid, reason);
    }

    /// Rolls a seat back whose attachment could not be completed on this side.
    pub(super) fn rollback_attach(&mut self) {
        self.abort_game("post-attach installation failed");
    }

    fn attempt(&mut self, capture: &mut Capture) -> Attempt {
        let Some(view) = self.link.game_view(self.game_uid) else {
            return Attempt::Nothing;
        };
        let required: Vec<u64> = view.seats.iter().filter(|s| s.pending_final.is_none()).map(|s| s.lease_id).collect();
        if required.is_empty() || capture.depart.is_some_and(|lease| !required.contains(&lease)) {
            return Attempt::Nothing;
        }
        // A seat that already departed is final on the hub: its image is no part of later groups.
        capture.sealed.retain(|s| required.contains(&s.lease_id));
        if required.iter().any(|lease| !capture.sealed.iter().any(|s| s.lease_id == *lease)) {
            return Attempt::Incomplete;
        }
        let images = capture
            .sealed
            .iter()
            .map(|s| SeatImage {
                lease_id: s.lease_id,
                char_image: s.char_image.clone(),
                stash_image: s.stash.clone(),
                sale: s.sale.as_ref().map(|(block, _)| *block),
            })
            .collect();
        let result = match capture.depart {
            Some(lease) => self.link.depart_seat(self.game_uid, lease, capture.reason, images),
            None => self.link.capture(self.game_uid, capture.reason, images),
        };
        match result {
            Ok(group_id) => {
                self.accepted(group_id, capture);
                Attempt::Accepted
            }
            Err(GameError::QueueFull | GameError::TooManyQueuedBytes) => Attempt::Busy,
            Err(GameError::Fenced) => Attempt::Fenced,
            Err(GameError::UnknownGame | GameError::NoSeats | GameError::UnknownSeat) => Attempt::Nothing,
            Err(error) => Attempt::Refused(error),
        }
    }

    /// The link queued the group: its images are the next baseline and its handles wait for the hub's receipt.
    fn accepted(&mut self, group_id: [u8; 16], capture: &mut Capture) {
        self.exchanged = false;
        let mut receipts = Vec::new();
        let mut audit_events = Vec::new();
        for s in std::mem::take(&mut capture.sealed) {
            if let Some(seat) = self.seats.iter_mut().flatten().find(|seat| seat.lease_id == s.lease_id) {
                let prev_stash_len = seat.last_stash.as_ref().map_or(0, Vec::len);
                seat.last_char = s.char_image.clone();
                seat.checksum = s.checksum;
                seat.last_stash = s.stash.clone();
                if let Some((level, xp, total_gold)) = s.audit_vitals {
                    if xp > seat.last_xp || level > seat.last_level {
                        let mut event = seat.audit_event(self.game_uid, AuditEventKind::XpGain);
                        event.amount_delta = i64::from(xp.saturating_sub(seat.last_xp));
                        event.detail = format!("lvl:{}->{}", seat.last_level, level).into_bytes();
                        audit_events.push(event);
                        seat.last_level = level;
                        seat.last_xp = xp;
                    } else if xp < seat.last_xp {
                        seat.last_xp = xp;
                    }
                    let gold_delta = total_gold.saturating_sub(seat.last_gold);
                    if gold_delta != 0 {
                        let mut event = seat.audit_event(self.game_uid, AuditEventKind::GoldDelta);
                        event.amount_delta = gold_delta;
                        audit_events.push(event);
                        seat.last_gold = total_gold;
                    }
                }
                if s.stash_dirty {
                    let stash_len = s.stash.as_ref().map_or(0, Vec::len);
                    let gold_delta = match s.audit_stash_gold {
                        Some(new_stash_gold) => {
                            let delta = new_stash_gold.saturating_sub(seat.last_stash_gold);
                            seat.last_stash_gold = new_stash_gold;
                            delta
                        }
                        None => 0,
                    };
                    let mut event = seat.audit_event(self.game_uid, AuditEventKind::StashDelta);
                    event.amount_delta = if gold_delta != 0 {
                        gold_delta
                    } else {
                        (stash_len as i64).saturating_sub(prev_stash_len as i64)
                    };
                    event.detail = format!("bytes:{stash_len}").into_bytes();
                    audit_events.push(event);
                }
                if capture.depart == Some(seat.lease_id) {
                    seat.live = false;
                    if !seat.leave_audited {
                        seat.leave_audited = true;
                        audit_events.push(seat.audit_event(self.game_uid, AuditEventKind::SeatLeave));
                    }
                }
            }
            receipts.extend(s.stash_handle.map(Receipt::Stash));
            receipts.extend(s.sale.map(|(_, handle)| Receipt::Sale(handle)));
        }
        if !audit_events.is_empty() {
            receipts.push(Receipt::Audit { backend: self.link.clone(), events: audit_events });
        }
        self.shared.register_receipts(group_id, receipts);
    }
}

/// One seat's images for a capture, sealed at the world-tick barrier.
pub(super) struct Sealed {
    lease_id: u64,
    char_image: Vec<u8>,
    checksum: u32,
    stash: Option<Vec<u8>>,
    /// The stash handshake handle, confirmed once the hub committed the group.
    stash_handle: Option<StashImage>,
    /// The Stone of Jordan sale this seat's group carries, confirmed once the hub committed it.
    sale: Option<(SaleBlock, SaleHandle)>,
    dirty: bool,
    stash_dirty: bool,
    audit_vitals: Option<(u8, u32, i64)>,
    audit_stash_gold: Option<i64>,
}

impl Sealed {
    fn unchanged(seat: &LinkSeat) -> Self {
        Self {
            lease_id: seat.lease_id,
            char_image: seat.last_char.clone(),
            checksum: seat.checksum,
            stash: seat.last_stash.clone(),
            stash_handle: None,
            sale: None,
            dirty: false,
            stash_dirty: false,
            audit_vitals: None,
            audit_stash_gold: None,
        }
    }

    fn fail(self) {
        self.stash_handle.into_iter().for_each(|handle| Receipt::Stash(handle).fail());
        self.sale.into_iter().for_each(|(_, handle)| Receipt::Sale(handle).fail());
    }
}

impl RealmApplication<'_> {
    fn link_seat_of(&self, peer: Peer) -> Option<&LinkSeat> {
        let index = seat_index(peer.identity).ok()?;
        self.link.as_ref()?.seats[index].as_ref()
    }

    pub(super) fn has_link_seat(&self, peer: Peer) -> bool {
        self.link_seat_of(peer).is_some()
    }

    /// Admits the ticket seat the connection carries: the hub's offered character becomes the seat's baseline.
    pub(super) fn link_claim(
        &mut self,
        connection: ConnectionId,
        request: &JoinGame,
        available: &[PeerIdentity],
        login: Option<&VerifiedLogin>,
        lease: &mut Option<TakenLease>,
    ) -> io::Result<RealmClaim> {
        let Some(game) = self.link.as_ref() else {
            return Ok(RealmClaim::Rejected);
        };
        let Some(taken) = lease.as_ref() else {
            return Ok(RealmClaim::Rejected);
        };
        let seat = taken.lease();
        if login.is_some() == seat.grant.is_some() {
            return Ok(RealmClaim::Rejected);
        }
        let lease_epoch = seat.lease_epoch;
        if request.game_id != self.game_id
            || self.promotion.is_sealed()
            || self.stop.is_requested()
            || !game.link.fence_guard()
            || game.shared.is_aborted()
            || seat.game_uid != game.game_uid
            || seat.local_game_id != self.game_id
            || !names_character(&request.client_name, &seat.character)
            || !seat_allows_edition(seat.grant.as_ref(), login, self.game_edition)
        {
            return Ok(RealmClaim::Rejected);
        }
        let Some(record) = game.link.admission_seat(&seat.account, &seat.character) else {
            return Ok(RealmClaim::Rejected);
        };
        if record.lease_id != seat.lease_id
            || record.lease_epoch != seat.lease_epoch
            || record.game_uid != seat.game_uid
            || record.stash.is_some() != game.shared_stash
        {
            return Ok(RealmClaim::Rejected);
        }
        let (ticket, mut application) = match Admission::from_realm_mode_save(
            record.char_image.clone(),
            self.game_id,
            &seat.character,
            game.settings.expansion,
            game.settings.hardcore,
            game.settings.difficulty,
            game.settings.ladder,
            game.settings.edition,
            game.tables,
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                eprintln!("realm save refused: {error}");
                return Ok(RealmClaim::Rejected);
            }
        };
        if let Some((revision, _, stash)) = &record.stash
            && let Err(error) = application.attach_stash(stash.clone(), Some(*revision))
        {
            eprintln!("realm stash refused: {error}");
            return Ok(RealmClaim::Rejected);
        }
        // The offer of an account without a stash is empty, and the hub takes no empty image back.
        let last_stash = application.stash().map(|stash| stash.image().bytes.to_vec());
        let ticket = match ticket.with_game_name(game.settings.name.as_bytes()) {
            Ok(ticket) => ticket,
            Err(error) => {
                eprintln!("realm game name refused: {error}");
                return Ok(RealmClaim::Rejected);
            }
        };
        let unit_id = NonZeroU32::new(self.next_unit_id.load(Ordering::Relaxed))
            .ok_or_else(|| io::Error::other("realm unit IDs exhausted"))?;
        let account_slot = match self.account_caps.try_acquire(&seat.account) {
            Some(slot) => slot,
            None => return Ok(RealmClaim::Rejected),
        };
        let mut bank = match self.bank.try_lock() {
            Ok(bank) => bank,
            Err(TryLockError::WouldBlock) => return Ok(RealmClaim::Deferred),
            Err(TryLockError::Poisoned(_)) => return Err(io::Error::other("realm seat lock poisoned")),
        };
        let now = Instant::now();
        let taken_character = |bank: &SeatBank<Admission>| {
            bank.slots[..bank.capacity].iter().any(|slot| {
                slot.identity().is_some_and(|identity| identity.character.eq_ignore_ascii_case(&seat.character))
            })
        };
        let index = SEAT_IDENTITIES[..bank.capacity].iter().enumerate().find_map(|(index, identity)| {
            (available.contains(identity) && matches!(bank.slots[index], Seat::Unissued)).then_some(index)
        });
        let Some(index) = index.filter(|_| !bank.closed && !taken_character(&bank)) else {
            return Ok(RealmClaim::Rejected);
        };
        if self.attached[index].is_some() {
            return Err(io::Error::other("realm attempted to replace an attached connection"));
        }
        bank.slots[index] = Seat::Pending(Vouch {
            identity: RealmIdentity { account: seat.account.clone(), character: seat.character.clone() },
            saved: LoadedSave { revision: record.char_rev, baseline: None },
            ticket,
            application,
            expires: now + VOUCH_LIFETIME,
        });
        let Some(claim) = bank.attach(index, connection, request, now) else {
            bank.slots[index] = Seat::Unissued;
            return Ok(RealmClaim::Rejected);
        };
        // The hub learns of the seat at this barrier; a refusal leaves nothing attached.
        if game.link.attach_seat(seat.game_uid, seat.lease_id, seat.lease_epoch).is_err() {
            bank.slots[index] = Seat::Unissued;
            return Ok(RealmClaim::Rejected);
        }
        // The hub-offered seat is the game's vouch: the unvouched-create expiry no longer applies.
        bank.initial_frame_window.finish();
        drop(bank);
        let dev_menu = seat_dev_menu(Some(seat.dev_menu), &self.dev_menu_accounts, &seat.account);
        let character_name = seat.character.clone();
        let account_ref = game.link.seat_account_ref(seat.lease_id).unwrap_or([0; 16]);
        let attached = lease.take().map(TakenLease::into_attached).expect("checked above");
        let checksum = match &claim.application {
            Admission::Classic(_) => crate::character::RealmSaveImage::loaded_checksum(&record.char_image),
            Admission::Native(_) => 0,
        };
        let seat_state = LinkSeat {
            lease_id: attached.lease_id,
            lease_epoch,
            account_ref,
            character: character_name,
            last_char: record.char_image,
            checksum,
            last_stash,
            live: false,
            held: false,
            join_audited: false,
            leave_audited: false,
            last_level: 0,
            last_xp: 0,
            last_gold: 0,
            last_stash_gold: 0,
        };
        let verified_entitlements = login.map(|login| login.entitlements);
        let claimed = match self.install_claim(index, connection, claim, verified_entitlements, now, account_slot, unit_id, dev_menu) {
            Ok(claimed) => claimed,
            Err(error) => {
                self.link_rollback_attach(index);
                return Err(error);
            }
        };
        if let Some(game) = self.link.as_mut() {
            game.shared.note_seat(seat_state.lease_id, seat_state.lease_epoch);
            game.seats[index] = Some(seat_state);
        }
        Ok(claimed)
    }

    /// The hub already counts the seat, but it could not be installed here: the game is given up and the seat slot freed.
    fn link_rollback_attach(&mut self, index: usize) {
        if let Some(game) = self.link.as_mut() {
            game.barrier.rollback_attach();
        }
        if let Ok(mut bank) = self.bank.lock() {
            bank.slots[index] = Seat::Unissued;
        }
        self.stop.request_stop();
    }

    /// The world admitted the seat's player: later captures seal its live state.
    pub(super) fn link_seat_live(&mut self, peer: Peer, live: bool) {
        if let Ok(index) = seat_index(peer.identity)
            && let Some(game) = self.link.as_mut()
        {
            let barrier = &mut game.barrier;
            let game_uid = barrier.game_uid;
            if let Some(seat) = barrier.seats[index].as_mut() {
                seat.live = live;
                if live && !seat.join_audited {
                    seat.join_audited = true;
                    let event = seat.audit_event(game_uid, AuditEventKind::SeatJoin);
                    barrier.link.emit_audit(event);
                }
            }
        }
    }

    pub(super) fn link_seed_audit_baseline(
        &mut self,
        peer: Peer,
        level: u8,
        xp: u32,
        gold: i64,
        stash_gold: i64,
    ) {
        if let Ok(index) = seat_index(peer.identity)
            && let Some(Some(seat)) = self.link.as_mut().map(|game| &mut game.seats[index])
        {
            seat.last_level = level;
            seat.last_xp = xp;
            seat.last_gold = gold;
            seat.last_stash_gold = stash_gold;
        }
    }

    pub(super) fn link_emit_world_audit(&self, drain: AuditDrain) {
        let Some(game) = self.link.as_ref() else {
            return;
        };
        let world = self.live.as_ref().and_then(|live| live.world.as_ref());
        let events = world_audit_events(game.game_uid, drain, |client| {
            let peer = world?.peer_of_client(client)?;
            let index = seat_index(peer.identity).ok()?;
            game.seats[index].as_ref()
        });
        for event in events {
            game.link.emit_audit(event);
        }
    }

    /// Frees the seat. One the hub still counts as attached departs first with its last image, as when its player
    /// drops before entering the world: without that no later capture of the others is complete. A player still in the
    /// world has newer items than that image, so theirs is never saved beside the others' newer ones.
    pub(super) fn link_retire(&mut self, peer: Peer) {
        let Ok(index) = seat_index(peer.identity) else {
            return;
        };
        let undeparted = self.link.as_ref().and_then(|game| {
            let seat = game.seats[index].as_ref().filter(|seat| !seat.live || seat.held)?;
            let view = game.link.game_view(game.game_uid)?;
            view.seats.iter().any(|s| s.lease_id == seat.lease_id && s.pending_final.is_none()).then(|| Sealed::unchanged(seat))
        });
        if let Some(own) = undeparted
            && !self.link_halted()
        {
            let lease_id = own.lease_id;
            let reason = if self.stop.is_requested() { SaveReason::Shutdown } else { SaveReason::Leave };
            let _ = match self.link_seal_others(Some(index)) {
                Ok(mut sealed) => {
                    sealed.push(own);
                    self.link_submit(reason, sealed, Some(lease_id), false)
                }
                Err(error) => {
                    eprintln!("realm link departure capture failed: {error}");
                    self.link_abort_game("departure capture failed");
                    Ok(())
                }
            };
        }
        if let Some(game) = self.link.as_mut() {
            game.seats[index] = None;
        }
    }

    /// Stops the game when the hub aborted it or the link fenced: nothing more is saved.
    pub(super) fn link_halted(&mut self) -> bool {
        let Some(game) = &self.link else {
            return false;
        };
        let halted = game.shared.is_aborted() || !game.link.fence_guard();
        if halted {
            self.stop.request_stop();
        }
        halted
    }

    /// The seats the hub revoked: their players disconnect without a save.
    pub(super) fn link_lost_peers(&mut self) -> Vec<(Peer, u8)> {
        let Some(game) = self.link.as_mut() else {
            return Vec::new();
        };
        let lost = game.shared.take_lost();
        // A seat that the hub ends leaves like a player who quits: announced, with one final save.
        let mut peers: Vec<_> =
            self.link_ending_peers().into_iter().map(|peer| (peer, multi_peer::DISCONNECT_LEFT)).collect();
        let Some(game) = self.link.as_mut() else {
            return peers;
        };
        for lease_id in lost {
            let Some(index) = game.seats.iter().position(|s| s.as_ref().is_some_and(|s| s.lease_id == lease_id)) else {
                continue;
            };
            if let Some(character) = self.attached[index].as_ref() {
                peers.push((character.peer, multi_peer::DISCONNECT_TIMED_OUT));
            }
        }
        peers
    }

    /// The players whose seat the hub ends, again in every frame until the seat departs.
    pub(super) fn link_ending_peers(&mut self) -> Vec<Peer> {
        let Some(game) = self.link.as_ref() else {
            return Vec::new();
        };
        let Some(view) = game.shared.is_ending().then(|| game.link.game_view(game.game_uid)).flatten() else {
            return Vec::new();
        };
        let attached = |lease_id| view.seats.iter().any(|seat| seat.lease_id == lease_id && seat.pending_final.is_none());
        game.shared
            .retain_ending(attached)
            .into_iter()
            .filter_map(|lease_id| {
                let index = game.seats.iter().position(|seat| seat.as_ref().is_some_and(|seat| seat.lease_id == lease_id))?;
                Some(self.attached[index].as_ref()?.peer)
            })
            .collect()
    }

    /// Seals one seat. A seat whose live state cannot be sealed keeps its last image, so the others still save.
    fn link_seal(&mut self, index: usize, refresh: bool) -> io::Result<Sealed> {
        match self.link_seal_live(index, refresh) {
            Err(error) => self.link_hold(index, error),
            sealed => sealed,
        }
    }

    /// Holds a seat at its last image, unless that image would duplicate or lose an exchange not saved yet.
    fn link_hold(&mut self, index: usize, error: io::Error) -> io::Result<Sealed> {
        let world = self.live.as_mut().and_then(LiveRealm::installed);
        let (Some(world), Some(game), Some(character)) = (world, self.link.as_mut(), self.attached[index].as_ref()) else {
            return Err(error);
        };
        let exchanged = game.exchanged || world.exchange_pending();
        let Some(seat) = game.seats[index].as_mut().filter(|_| !exchanged) else {
            return Err(error);
        };
        eprintln!(
            "realm link: seat {index} ({}, lease {}) cannot be saved, it keeps its last save and leaves the game: {error}",
            seat.character, seat.lease_id
        );
        seat.held = true;
        if let Some(stash) = character.application.stash() {
            stash.image().fail();
        }
        world.retire_unsaved(character.peer);
        Ok(Sealed::unchanged(seat))
    }

    /// Finds out whether a leaving player can be saved while the world can still take back what they dropped.
    pub(super) fn link_check_leaver(&mut self, leaver: Peer) {
        if !self.link_halted()
            && let Ok(index) = seat_index(leaver.identity)
        {
            let _ = self.link_seal(index, true);
        }
    }

    /// A Stone sale whose snapshot failed: the seller goes back to the last save, which still has the Stone.
    pub(super) fn link_refuse_sale(&mut self, seller: Peer, error: io::Error) {
        let held = seat_index(seller.identity).is_ok_and(|index| self.link_hold(index, error).is_ok());
        if !held {
            self.link_abort_game("stone sale could not be captured");
        }
    }

    /// Items or gold changed hands: the next accepted capture must show every seat after that.
    pub(super) fn link_exchanged(&mut self) {
        if let Some(game) = self.link.as_mut() {
            game.barrier.exchanged = true;
        }
    }

    /// Seals one seat's live state at this barrier, or its last image while the world has not admitted it or it is held.
    fn link_seal_live(&mut self, index: usize, refresh: bool) -> io::Result<Sealed> {
        let Some(game) = self.link.as_ref() else {
            return Err(io::Error::other("not a link game"));
        };
        let Some(seat) = game.seats[index].as_ref() else {
            return Err(io::Error::other("no link seat"));
        };
        let unchanged = Sealed::unchanged(seat);
        let Some(character) = self.attached[index].as_mut().filter(|_| seat.live && !seat.held) else {
            return Ok(unchanged);
        };
        let peer = character.peer;
        let Some(world) = self.live.as_mut().and_then(LiveRealm::installed) else {
            return Ok(unchanged);
        };
        if refresh {
            character.application.set_live_save(world.save_state(peer));
        }
        let image = character
            .application
            .realm_save_image()
            .ok_or_else(|| io::Error::other("a link seat has no save image"))?;
        let (char_image, checksum, char_dirty) = match image.seal_with_checksum(&seat.last_char, seat.checksum, SystemTime::now())? {
            Some((bytes, checksum)) => (bytes, checksum, true),
            None => (seat.last_char.clone(), seat.checksum, false),
        };
        let (stash, stash_handle) = match (&image, seat.last_stash.is_some()) {
            (RealmSaveImage::Native { stash: Some(handle), .. }, true) => (Some(handle.bytes.to_vec()), Some(handle.clone())),
            (_, false) => (None, None),
            _ => return Err(io::Error::other("a link seat lost its account stash")),
        };
        let stash_dirty = stash.as_deref() != seat.last_stash.as_deref();
        let audit_vitals = match &image {
            RealmSaveImage::Native { snapshot, .. } => Some(snapshot.audit_vitals()),
            RealmSaveImage::Classic(_) => None,
        };
        let audit_stash_gold = character
            .application
            .stash()
            .map(|shared| shared_stash_total_gold(&shared.value));
        Ok(Sealed {
            lease_id: seat.lease_id,
            char_image,
            checksum,
            stash,
            stash_handle,
            sale: None,
            dirty: char_dirty || stash_dirty,
            stash_dirty,
            audit_vitals,
            audit_stash_gold,
        })
    }

    fn link_held(&self, index: usize) -> bool {
        self.link.as_ref().and_then(|game| game.seats[index].as_ref()).is_some_and(|seat| seat.held)
    }

    /// Seals every seat but `skip` (the leaving one), in seat order.
    fn link_seal_others(&mut self, skip: Option<usize>) -> io::Result<Vec<Sealed>> {
        let indexes: Vec<usize> = (0..MAX_REALM_SEATS)
            .filter(|index| Some(*index) != skip && self.link.as_ref().is_some_and(|g| g.seats[*index].is_some()))
            .collect();
        indexes.into_iter().map(|index| self.link_seal(index, true)).collect()
    }

    /// Submits one whole-game capture: every seat the hub counts as attached, or a failed capture when one is missing.
    fn link_submit(
        &mut self,
        reason: SaveReason,
        sealed: Vec<Sealed>,
        depart: Option<u64>,
        dirty_only: bool,
    ) -> io::Result<()> {
        if let Some(game) = self.link.as_mut()
            && game.barrier.submit(reason, sealed, depart, dirty_only) == Submit::Stop
        {
            self.stop.request_stop();
        }
        Ok(())
    }

    fn link_capture_failed(&self) {
        if let Some(game) = &self.link {
            game.link.capture_failed(game.game_uid);
        }
    }

    /// A sealing failure: the next barrier seals again, and the hub counts the failure (the third aborts the game).
    fn link_seal_failed(&mut self, reason: SaveReason, error: &io::Error) {
        eprintln!("realm link capture failed: {error}");
        self.link_capture_failed();
        if let Some(game) = self.link.as_mut() {
            game.barrier.retry_seal = Some(reason);
        }
    }

    /// A capture that can never complete (a departure or a sale): the game is given up so the hub holds no ghost lease.
    pub(super) fn link_abort_game(&mut self, why: &str) {
        if let Some(game) = self.link.as_mut() {
            game.barrier.abort_game(why);
        }
        self.stop.request_stop();
    }

    /// An event capture of the whole game at this barrier (death, stash action, trade, item move).
    pub(super) fn link_event_capture(&mut self, reason: SaveReason) -> io::Result<()> {
        if self.link_halted() {
            return Ok(());
        }
        match self.link_seal_others(None) {
            Ok(sealed) => self.link_submit(reason, sealed, None, false),
            Err(error) => {
                self.link_seal_failed(reason, &error);
                Ok(())
            }
        }
    }

    /// A Stone of Jordan sale: the whole game at this barrier, the seller's group carrying the sale, which
    /// confirms only once the hub committed the group. The caller already set the seller's live save.
    pub(super) fn link_sale_capture(&mut self, seller: Peer, block: SaleBlock, handle: SaleHandle) -> io::Result<()> {
        let Ok(index) = seat_index(seller.identity) else {
            return Ok(());
        };
        if self.link_halted() {
            return Ok(());
        }
        let sealed = match self.link_seal_others(Some(index)) {
            Ok(mut sealed) => match self.link_seal(index, false) {
                // The seller's last image still has the Stone: dropping the sale's handle retires the seller.
                Ok(own) if self.link_held(index) => {
                    sealed.push(own);
                    return self.link_submit(SaveReason::Periodic, sealed, None, true);
                }
                Ok(mut own) => {
                    own.sale = Some((block, handle));
                    sealed.push(own);
                    Ok(sealed)
                }
                Err(error) => {
                    sealed.into_iter().for_each(Sealed::fail);
                    Err(error)
                }
            },
            Err(error) => Err(error),
        };
        if let Some(game) = self.link.as_mut()
            && game.barrier.submit_sale(sealed) == Submit::Stop
        {
            self.stop.request_stop();
        }
        Ok(())
    }

    /// The periodic frame hook: a retried sealing first, else a dirty-only capture on the cadence.
    pub(super) fn link_checkpoint(&mut self, ordinary: bool) -> io::Result<()> {
        if self.link_halted() {
            return Ok(());
        }
        if let Some(reason) = self.link.as_mut().and_then(|game| game.barrier.retry_seal.take()) {
            return self.link_event_capture(reason);
        }
        if !ordinary {
            return Ok(());
        }
        match self.link_seal_others(None) {
            Ok(sealed) => self.link_submit(SaveReason::Periodic, sealed, None, true),
            Err(error) => {
                self.link_seal_failed(SaveReason::Periodic, &error);
                Ok(())
            }
        }
    }

    /// The survivors' images, taken before the leaver's cleanup changes them.
    pub(super) fn link_survivors(&mut self, leaver: Peer) -> Option<Vec<Sealed>> {
        if self.link_halted() {
            return None;
        }
        let index = seat_index(leaver.identity).ok()?;
        self.link_seal_others(Some(index)).inspect_err(|error| eprintln!("realm link capture failed: {error}")).ok()
    }

    /// The leaver's image, sealed before the world forgets the player.
    fn link_seal_leaver(&mut self, leaver: Peer, index: usize) -> io::Result<Sealed> {
        let saved = self.live.as_mut().and_then(LiveRealm::installed).map(|world| world.save_state(leaver));
        if let Some(save) = saved
            && let Some(character) = self.attached[index].as_mut()
        {
            character.application.set_live_save(save);
        }
        let own = self.link_seal(index, false);
        if let Some(world) = self.live.as_mut().and_then(LiveRealm::installed) {
            world.forget(leaver);
        }
        own
    }

    /// The leaver departs: one capture of the whole game with its seat final, kept until the hub takes it.
    pub(super) fn link_depart(&mut self, leaver: Peer, survivors: Option<Vec<Sealed>>) -> io::Result<()> {
        let Ok(index) = seat_index(leaver.identity) else {
            return Ok(());
        };
        let Some(lease_id) = self.link_seat_of(leaver).map(|seat| seat.lease_id) else {
            return Ok(());
        };
        if self.link_halted() {
            return Ok(());
        }
        let reason = if self.stop.is_requested() { SaveReason::Shutdown } else { SaveReason::Leave };
        let survivors = match survivors {
            Some(sealed) => Ok(sealed),
            None => self.link_seal_others(Some(index)),
        };
        let sealed = survivors.and_then(|mut sealed| match self.link_seal_leaver(leaver, index) {
            Ok(own) => {
                sealed.push(own);
                Ok(sealed)
            }
            Err(error) => {
                sealed.into_iter().for_each(Sealed::fail);
                Err(error)
            }
        });
        match sealed {
            Ok(sealed) => self.link_submit(reason, sealed, Some(lease_id), false),
            Err(error) => {
                eprintln!("realm link departure capture failed: {error}");
                self.link_abort_game("departure capture failed");
                Ok(())
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use d2_link::{
        SaveGroup, SeatRecord,
        control::{
            ControlFrame, SaveOutcome, SaveReceipt, SaveRejectReason, SeatClaimVerdict, SeatOffer, SeatTakeVerdict,
        },
    };
    use d2_realm::control::{Dialect, decode_gs_control};
    use d2_tickets::{
        TICKET_TTL_MS, TicketBody, encode_character_name, encode_node_id, identity_ref_from_user_hash, nonce_hash,
    };
    use d2_transport::quic::{Identity, LINK_SUPERSEDED_ERROR_CODE};

    use super::super::link_backend::live_tests::{
        GAME, Hub, HubConn, MANIFEST, USER_HASH, WAIT, hub_for, sha, signer, start_node, start_node_for, unix_ms, wait_unfenced,
    };
    use super::*;

    mod classic_dev_menu;
    mod first_stash;
    mod save_isolation;
    mod seat_end;

    struct Fixture {
        _hub: Hub,
        conn: HubConn,
        node: LinkBackend,
        identity: Identity,
        gate: LinkTicketGate,
        games: HostedGames,
    }

    impl Fixture {
        /// The hub loses the link and takes the node back with every seat it held.
        fn reconnect(&mut self, gen_: u64) {
            self.conn.conn.close(u32::from_be_bytes(*b"LBYE"), b"bye");
            let (mut conn, hello) = HubConn::accept(&self._hub);
            conn.welcome(&hello, gen_);
            assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { .. }));
            self.conn = conn;
        }
    }

    fn open_message(game_uid: u64, local_id: u16) -> GameOpen {
        GameOpen {
            game_uid,
            local_id,
            mgen: 0,
            name: "g".into(),
            difficulty: 0,
            game_flags: GAME_FLAG_EXPANSION,
            creator_level: 1,
            level_difference: 0,
            max_players: 8,
        }
    }

    fn linked() -> Fixture {
        linked_for(1)
    }

    fn linked_for(edition_mask: u16) -> Fixture {
        let identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
        let hub = hub_for(&identity);
        let node = start_node_for(&hub, &identity, edition_mask);
        let (mut conn, hello) = HubConn::accept(&hub);
        conn.welcome(&hello, 1);
        assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { games } if games.is_empty()));
        conn.ack_first_heartbeat();
        wait_unfenced(&node);
        let games = HostedGames::default();
        games
            .lock()
            .unwrap()
            .insert(GAME, HostedGameMeta { local_game_id: 1, edition: 1, hardcore: false, ladder: false, password_present: false });
        node.open_game(open_message(GAME, 1), [0; 32]).unwrap();
        assert!(matches!(conn.next(), ControlFrame::GameOpen(g) if g.game_uid == GAME));
        let gate = LinkTicketGate::new(node.clone(), Arc::clone(&games));
        Fixture { _hub: hub, conn, node, identity, gate, games }
    }

    /// The hub offers lease `lease` to `character` in `game_uid` and signs the ticket for `edition`.
    fn offer(f: &mut Fixture, lease: u64, character: &str, game_uid: u64, edition: u8) -> Vec<u8> {
        offer_with_dev_menu(f, lease, character, game_uid, edition, false)
    }

    fn offer_with_dev_menu(f: &mut Fixture, lease: u64, character: &str, game_uid: u64, edition: u8, dev_menu: bool) -> Vec<u8> {
        offer_with_options(f, lease, character, game_uid, edition, dev_menu, None)
    }

    fn offer_with_options(
        f: &mut Fixture,
        lease: u64,
        character: &str,
        game_uid: u64,
        edition: u8,
        dev_menu: bool,
        stash: Option<Vec<u8>>,
    ) -> Vec<u8> {
        let image = vec![lease as u8; 32];
        let record = SeatRecord {
            lease_id: lease,
            lease_epoch: 1,
            game_uid,
            char_rev: 10,
            char_sha256: sha(&image),
            char_image: image,
            stash: stash.map(|bytes| (1, sha(&bytes), bytes)),
        };
        offer_record(f, character, edition, dev_menu, record)
    }

    /// The hub offers the seat of `record` to `character` and signs the ticket for `edition`.
    fn offer_record(f: &mut Fixture, character: &str, edition: u8, dev_menu: bool, record: SeatRecord) -> Vec<u8> {
        let (lease, game_uid) = (record.lease_id, record.game_uid);
        let hub_now = unix_ms();
        let nonce = [lease as u8; 16];
        let identity_ref = identity_ref_from_user_hash(&USER_HASH);
        let body = TicketBody {
            hardcore: false,
            ladder: false,
            edition,
            issued_ms: hub_now,
            ttl_ms: TICKET_TTL_MS,
            nonce,
            lease_id: lease,
            lease_epoch: 1,
            node_id: encode_node_id("node-a").unwrap(),
            node_cert_sha256: f.identity.fingerprint(),
            gsid: 7,
            game_uid,
            request_id: lease as u16,
            account_ref: [1; 16],
            character: encode_character_name(character).unwrap(),
            mod_manifest_sha256: MANIFEST,
            incarnation: [0x44; 16],
            identity_ref,
            dev_menu,
        };
        let ticket = signer().sign(&body).unwrap().to_vec();
        f.conn.send(&ControlFrame::SeatOffer(SeatOffer {
            lease_id: lease,
            lease_epoch: 1,
            game_uid,
            request_id: lease as u16,
            offer_expires_hub_ms: hub_now + 30_000,
            account_ref: [1; 16],
            identity_ref,
            account: format!("Acct{lease}"),
            character: character.into(),
            edition,
            mode_flags: 0,
            requires_stash: record.stash.is_some(),
            ticket_nonce_hash: nonce_hash(&nonce),
        }));
        f.conn.send_uni(&record.encode().unwrap());
        assert!(matches!(f.conn.next(), ControlFrame::SeatOfferAck { ok: true, .. }));
        ticket
    }

    /// Stage A on another thread while the hub answers the claim.
    fn claim(f: &mut Fixture, ticket: Vec<u8>) -> ClaimedSeat {
        let gate = LinkTicketGate::new(f.node.clone(), Arc::clone(&f.games));
        let claiming = std::thread::spawn(move || gate.stage_a_claim(&ticket));
        let ControlFrame::SeatClaim { lease_id, lease_epoch, attempt_id, .. } = f.conn.next() else {
            panic!("no claim")
        };
        f.conn.send(&ControlFrame::SeatClaimAck {
            lease_id,
            lease_epoch,
            attempt_id,
            verdict: SeatClaimVerdict::Admitting,
        });
        claiming.join().unwrap().unwrap()
    }

    fn admission(user_hash: [u8; 32], entitlements: u32, manifest: [u8; 32]) -> QuicAdmission {
        let registry = Arc::new(crate::realm_proof::SessionRegistry::new());
        QuicAdmission {
            login: Some(VerifiedLogin { entitlements, user_hash }),
            session_guard: registry.try_acquire(user_hash).unwrap(),
            mod_handshake: Default::default(),
            manifest_digest: manifest,
        }
    }

    fn join(name: &str, game_id: u16) -> JoinGame {
        let mut client_name = vec![0; 16];
        client_name[..name.len()].copy_from_slice(name.as_bytes());
        JoinGame {
            token: 0,
            game_id,
            class_id: 1,
            version: 14,
            product_constant: 0,
            join_constant: 0,
            locale: 0,
            client_name,
        }
    }

    fn login() -> VerifiedLogin {
        VerifiedLogin { entitlements: 0, user_hash: USER_HASH }
    }

    /// The whole admission of `lease`, then the attach the world performs at its barrier.
    fn attach(f: &mut Fixture, lease: u64, character: &str) -> ClaimedSeat {
        let ticket = offer(f, lease, character, GAME, 1);
        attach_ticket(f, lease, character, ticket).0
    }

    /// Stage A to the attach of a signed `ticket`; returns the claim and the lease the take produced.
    fn attach_ticket(f: &mut Fixture, lease: u64, character: &str, ticket: Vec<u8>) -> (ClaimedSeat, LeaseRef) {
        let seat = take_ticket(f, character, ticket);
        f.node.attach_seat(GAME, lease, 1).unwrap();
        seat
    }

    /// Stage A to the take of a signed `ticket`; the world has not attached the seat.
    fn take_ticket(f: &mut Fixture, character: &str, ticket: Vec<u8>) -> (ClaimedSeat, LeaseRef) {
        let claimed = claim(f, ticket);
        f.gate.stage_b_verify(&claimed, &admission(USER_HASH, 0, MANIFEST)).unwrap();
        let gate = LinkTicketGate::new(f.node.clone(), Arc::clone(&f.games));
        let (taken, request) = (claimed.clone(), join(character, 1));
        let taking = std::thread::spawn(move || gate.take_seat(&taken, &request, Some(&login()), MANIFEST));
        let ControlFrame::SeatTake { lease_id, lease_epoch, attempt_id, .. } = f.conn.next() else {
            panic!("no take")
        };
        f.conn.send(&ControlFrame::SeatTakeAck {
            lease_id,
            lease_epoch,
            attempt_id,
            verdict: SeatTakeVerdict::Active,
        });
        let taken = taking.join().unwrap().unwrap();
        (claimed, taken)
    }

    #[test]
    fn the_signed_ticket_dev_menu_claim_rides_the_claim_and_the_take() {
        let mut f = linked();
        let granted = offer_with_dev_menu(&mut f, 1, "Hero", GAME, 1, true);
        let (claimed, lease) = attach_ticket(&mut f, 1, "Hero", granted);
        assert!(claimed.dev_menu);
        assert!(lease.dev_menu);
        let plain = offer_with_dev_menu(&mut f, 2, "Mate", GAME, 1, false);
        let (claimed, lease) = attach_ticket(&mut f, 2, "Mate", plain);
        assert!(!claimed.dev_menu);
        assert!(!lease.dev_menu);
    }

    #[test]
    fn the_ticket_gate_claims_verifies_takes_and_aborts_seats() {
        let mut f = linked();

        // Stage A: a ticket for another edition or another game never reaches the hub (R3(b')).
        let wrong_edition = offer(&mut f, 3, "Hero", GAME, 3);
        assert_eq!(f.gate.stage_a_claim(&wrong_edition).unwrap_err(), TicketReject::WrongGame);
        let elsewhere = offer(&mut f, 4, "Hero", GAME + 1, 1);
        assert_eq!(f.gate.stage_a_claim(&elsewhere).unwrap_err(), TicketReject::WrongGame);
        assert_eq!(f.gate.stage_a_claim(b"short").unwrap_err(), TicketReject::Invalid);

        // A valid ticket claims the seat the hub offered.
        let valid = offer(&mut f, 1, "Hero", GAME, 1);
        let claimed = claim(&mut f, valid);
        assert_eq!(
            (claimed.lease_id, claimed.game_uid, claimed.local_game_id, claimed.character.as_str(), claimed.edition),
            (1, GAME, 1, "Hero", 1)
        );
        assert_eq!(claimed.mod_manifest_sha256, MANIFEST);

        // Stage B: the manifest (R3(c)), the identity (R3(d)) and the entitlement are each refused.
        assert_eq!(
            f.gate.stage_b_verify(&claimed, &admission(USER_HASH, 0, [9; 32])),
            Err(TicketReject::ManifestMismatch)
        );
        assert_eq!(
            f.gate.stage_b_verify(&claimed, &admission([0x66; 32], 0, MANIFEST)),
            Err(TicketReject::IdentityMismatch)
        );
        let warlock = ClaimedSeat { edition: 3, ..claimed.clone() };
        assert_eq!(
            f.gate.stage_b_verify(&warlock, &admission(USER_HASH, 0, MANIFEST)),
            Err(TicketReject::EntitlementMissing)
        );
        f.gate.stage_b_verify(&claimed, &admission(USER_HASH, 0, MANIFEST)).unwrap();

        // The take: another character (R3(e)) or game is refused before any `SeatTake`.
        assert_eq!(
            f.gate.take_seat(&claimed, &join("Other", 1), Some(&login()), MANIFEST),
            Err(TicketReject::WrongCharacter)
        );
        assert_eq!(
            f.gate.take_seat(&claimed, &join("hero", 2), Some(&login()), MANIFEST),
            Err(TicketReject::WrongGame)
        );
        let gate = LinkTicketGate::new(f.node.clone(), Arc::clone(&f.games));
        let (taken, request) = (claimed.clone(), join("hero", 1));
        let taking = std::thread::spawn(move || gate.take_seat(&taken, &request, Some(&login()), MANIFEST));
        let ControlFrame::SeatTake { lease_id, lease_epoch, attempt_id, user_hash, negotiated_manifest, .. } =
            f.conn.next()
        else {
            panic!("the refused takes sent a frame")
        };
        assert_eq!((lease_id, user_hash, negotiated_manifest), (1, USER_HASH, MANIFEST));
        f.conn.send(&ControlFrame::SeatTakeAck { lease_id, lease_epoch, attempt_id, verdict: SeatTakeVerdict::Active });
        let lease = taking.join().unwrap().unwrap();
        assert_eq!(
            (lease.lease_id, lease.game_uid, lease.local_game_id, lease.account.as_str(), lease.negotiated_manifest),
            (1, GAME, 1, "Acct1", MANIFEST)
        );

        // Dropping a claim that never took compensates with `SeatAbort`.
        let second = offer(&mut f, 2, "Mate", GAME, 1);
        let second = claim(&mut f, second);
        f.gate.abort_seat(second.lease_id, second.lease_epoch, second.attempt_id, crate::multi_peer::SEAT_ABORT_DISCONNECT);
        let ControlFrame::SeatAbort { lease_id, attempt_id, reason, .. } = f.conn.next() else {
            panic!("no abort")
        };
        assert_eq!(
            (lease_id, attempt_id, reason),
            (2, second.attempt_id, crate::multi_peer::SEAT_ABORT_DISCONNECT)
        );
    }

    fn sealed(lease_id: u64, image: &[u8], dirty: bool) -> Sealed {
        Sealed {
            lease_id,
            char_image: image.to_vec(),
            checksum: 0,
            stash: None,
            stash_handle: None,
            sale: None,
            dirty,
            stash_dirty: false,
            audit_vitals: None,
            audit_stash_gold: None,
        }
    }

    fn seat_state(lease_id: u64, image: &[u8]) -> LinkSeat {
        LinkSeat {
            lease_id,
            lease_epoch: 1,
            account_ref: [lease_id as u8; 16],
            character: format!("Hero{lease_id}"),
            last_char: image.to_vec(),
            checksum: 0,
            last_stash: None,
            live: true,
            held: false,
            join_audited: false,
            leave_audited: false,
            last_level: 1,
            last_xp: 0,
            last_gold: 0,
            last_stash_gold: 0,
        }
    }

    fn two_seat_barrier(f: &mut Fixture) -> LinkBarrier {
        attach(f, 1, "Hero");
        attach(f, 2, "Mate");
        let mut barrier = LinkBarrier::new(f.node.clone(), GAME, Arc::default());
        barrier.seats[0] = Some(seat_state(1, &[1; 32]));
        barrier.seats[1] = Some(seat_state(2, &[2; 32]));
        barrier
    }

    fn next_group(f: &mut Fixture) -> SaveGroup {
        next_group_with_stash(f, |_| Ok(false))
    }

    fn next_group_with_stash(
        f: &mut Fixture,
        has_stash: impl Fn(u64) -> d2_link::LinkResult<bool>,
    ) -> SaveGroup {
        loop {
            let mut stream = f.conn.conn.accept_uni_timeout(WAIT).unwrap();
            let bytes = stream.read_to_end(d2_link::MAX_SAVE_GROUP_LEN, WAIT).unwrap();
            if bytes.starts_with(b"D2JR") {
                continue;
            }
            return SaveGroup::decode(&bytes, &has_stash).unwrap();
        }
    }

    #[test]
    fn periodic_captures_are_dirty_only_and_always_cover_the_whole_game() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);

        // Nothing changed: no group, however many barriers pass.
        for _ in 0..3 {
            let unchanged = vec![sealed(1, &[1; 32], false), sealed(2, &[2; 32], false)];
            assert_eq!(barrier.submit(SaveReason::Periodic, unchanged, None, true), Submit::Done);
        }
        assert_eq!(f.node.game_view(GAME).unwrap().queued, 0);

        // One seat changed: the group still carries both seats (the world's one barrier).
        let changed = vec![sealed(1, &[1; 32], false), sealed(2, &[9; 32], true)];
        assert_eq!(barrier.submit(SaveReason::Periodic, changed, None, true), Submit::Done);
        let group = next_group(&mut f);
        assert_eq!(group.reason, SaveReason::Periodic);
        let seats: Vec<_> = group.seats.iter().map(|seat| (seat.lease_id, seat.is_final, seat.char_image[0])).collect();
        assert_eq!(seats, [(1, false, 1), (2, false, 9)]);
        // The submitted image is the next baseline: the same state is clean again.
        assert_eq!(barrier.seats[1].as_ref().unwrap().last_char, vec![9; 32]);
    }

    #[test]
    fn a_missing_image_fails_the_capture_and_the_third_failure_aborts_the_game() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        f.node.poll_signals();
        for _ in 0..3 {
            let only_one = vec![sealed(1, &[1; 32], true)];
            assert_eq!(barrier.submit(SaveReason::Death, only_one, None, false), Submit::Done);
        }
        assert_eq!(f.node.game_view(GAME).map(|view| view.queued), None, "the aborted game is gone");
        // The driver thread delivers the signal.
        let mut aborted = false;
        for _ in 0..50 {
            aborted = f.node.wait_signals(Duration::from_millis(200)).into_iter().any(|signal| {
                matches!(signal, LinkSignal::GameAborted { game_uid: GAME, reason: lb::GameAbortReason::CaptureFailed, .. })
            });
            if aborted {
                break;
            }
        }
        assert!(aborted);
    }

    #[test]
    fn a_departure_is_one_capture_with_the_leaver_final_and_an_abort_stops_all_saves() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let both = || vec![sealed(1, &[1; 32], true), sealed(2, &[2; 32], false)];
        assert_eq!(barrier.submit(SaveReason::Leave, both(), Some(1), false), Submit::Done);
        let group = next_group(&mut f);
        assert_eq!(group.reason, SaveReason::Leave);
        let finals: Vec<_> = group.seats.iter().map(|seat| (seat.lease_id, seat.is_final)).collect();
        assert_eq!(finals, [(1, true), (2, false)]);
        let view = f.node.game_view(GAME).unwrap();
        assert!(view.seats.iter().any(|seat| seat.lease_id == 1 && seat.pending_final.is_some()));

        // A halted game saves nothing more, and a leaver the hub no longer counts adds nothing.
        barrier.shared.abort();
        assert_eq!(barrier.submit(SaveReason::Periodic, vec![sealed(2, &[7; 32], true)], None, false), Submit::Done);
        assert_eq!(f.node.game_view(GAME).unwrap().queued, 1, "only the leaver's group is queued");
    }

    #[test]
    fn signals_halt_games_lose_seats_drain_and_exit_75() {
        let f = linked();
        let games = Arc::clone(&f.games);
        let mut host = LinkHost::new(f.node.clone(), games);
        let aborted = LinkSignal::GameAborted {
            game_uid: GAME,
            local_id: 1,
            reason: lb::GameAbortReason::HubVerdict,
            leases: Vec::new(),
        };
        assert_eq!(host.apply(aborted), SignalEffect::HaltGame(GAME));
        assert!(host.games.lock().unwrap().is_empty(), "no ticket claims an aborted game");
        host.register(GAME, HostedGameMeta { local_game_id: 1, edition: 1, hardcore: false, ladder: false, password_present: false });
        assert_eq!(host.apply(LinkSignal::Fenced), SignalEffect::HaltAll);
        assert!(host.games.lock().unwrap().is_empty());
        assert_eq!(
            host.apply(LinkSignal::SeatLost { lease_id: 4, lease_epoch: 1, reason: lb::SeatLostReason::Revoked }),
            SignalEffect::LoseSeat(4)
        );
        assert_eq!(host.apply(LinkSignal::Drain { reason: 0, message: String::new() }), SignalEffect::None);
        assert!(host.draining);

        // The hub's superseding close ends the process with 75.
        f.conn.conn.close(LINK_SUPERSEDED_ERROR_CODE, b"superseded");
        let mut effect = SignalEffect::None;
        for _ in 0..50 {
            for signal in f.node.wait_signals(Duration::from_millis(200)) {
                if matches!(signal, LinkSignal::Exit(_)) {
                    effect = host.apply(signal);
                }
            }
            if effect == SignalEffect::Exit {
                break;
            }
        }
        assert_eq!(effect, SignalEffect::Exit);
        assert_eq!(host.exit.as_ref().map(|exit| exit.code), Some(75));
    }

    #[test]
    fn link_mode_refuses_to_start_without_its_requirements() {
        let proofless = check_start_config();
        assert_eq!(check_start(&proofless, false).unwrap_err().to_string(), "link mode requires a realm proof profile");
        check_start(&proofless, true).unwrap();
        let mut tcp = check_start_config();
        tcp.transport = Transport::Tcp { advertised: None };
        assert_eq!(check_start(&tcp, true).unwrap_err().to_string(), "link mode requires --quic-only");
        let mut readonly = check_start_config();
        readonly.write_saves = false;
        assert_eq!(check_start(&readonly, true).unwrap_err().to_string(), "link mode requires a writable live world");
        let mut sales = check_start_config();
        sales.soj_threshold = NonZeroU32::new(3);
        check_start(&sales, true).unwrap();
    }

    fn commit_group(f: &mut Fixture, host: &mut LinkHost, group_id: [u8; 16]) {
        f.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
            group_id,
            outcome: SaveOutcome::Committed,
            reject_reason: SaveRejectReason::None,
            revisions: Vec::new(),
        }));
        wait_for_signal(&f.node, host, |signal| {
            matches!(signal, LinkSignal::SaveCommitted { group_id: id, .. } if *id == group_id)
        });
    }

    /// Applies the link's signals to `host` until `wanted` matched one of them.
    fn wait_for_signal(node: &LinkBackend, host: &mut LinkHost, wanted: impl Fn(&LinkSignal) -> bool) {
        for _ in 0..50 {
            let mut hit = false;
            for signal in node.wait_signals(Duration::from_millis(200)) {
                hit |= wanted(&signal);
                host.apply(signal);
            }
            if hit {
                return;
            }
        }
        panic!("the awaited link signal never arrived");
    }

    fn fill_queue(barrier: &mut LinkBarrier) {
        let both = || vec![sealed(1, &[1; 32], true), sealed(2, &[2; 32], true)];
        for _ in 0..8 {
            assert_eq!(barrier.submit(SaveReason::Death, both(), None, false), Submit::Done);
        }
        assert_eq!(barrier.link.game_view(GAME).unwrap().queued, 8);
    }

    fn sale_handle() -> (SaleHandle, Receiver<()>) {
        let create = wire::Create {
            ladder: false,
            expansion: true,
            difficulty: 2,
            hardcore: false,
            edition: 3,
            game_name: "g".into(),
            password: Vec::new(),
            description: Vec::new(),
            zone_creator: None,
        };
        let (_, participant) = super::super::soj::Relay::new(NonZeroU32::new(3).unwrap()).open(&create).unwrap();
        let (receipt, waiting) = sync_channel(1);
        (SaleHandle::new(receipt, participant.contribution(1).unwrap()), waiting)
    }

    fn receipt_for(f: &mut Fixture, group_id: [u8; 16]) {
        f.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
            group_id,
            outcome: SaveOutcome::Committed,
            reject_reason: SaveRejectReason::None,
            revisions: Vec::new(),
        }));
    }

    /// Runs a barrier submission on its own thread while the hub commits its oldest unread group, which frees a slot.
    fn submit_while_hub_commits_oldest(
        f: &mut Fixture,
        barrier: &mut LinkBarrier,
        reason: SaveReason,
        sealed: Vec<Sealed>,
        depart: Option<u64>,
    ) -> Submit {
        std::thread::scope(|scope| {
            let submitting = scope.spawn(move || barrier.submit(reason, sealed, depart, false));
            let oldest = next_group(f);
            receipt_for(f, oldest.group_id);
            submitting.join().unwrap()
        })
    }

    fn attached_leases(f: &Fixture) -> Vec<u64> {
        let view = f.node.game_view(GAME).expect("the game is still on the link");
        view.seats.iter().filter(|seat| seat.pending_final.is_none()).map(|seat| seat.lease_id).collect()
    }

    #[test]
    fn a_departure_waits_at_the_barrier_for_the_hub_queue_and_commits_with_exact_membership() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        fill_queue(&mut barrier);

        // Seat 1 leaves while all eight slots are taken: it waits at the barrier, nothing is queued on the side.
        let stash = StashImage::probe(1);
        let mut leaver = sealed(1, &[0xAA; 32], true);
        leaver.stash_handle = Some(stash.clone());
        let leave = vec![leaver, sealed(2, &[2; 32], false)];
        let submitted = submit_while_hub_commits_oldest(&mut f, &mut barrier, SaveReason::Leave, leave, Some(1));
        assert_eq!(submitted, Submit::Done);
        assert_eq!(f.node.game_view(GAME).unwrap().queued, 8, "the freed slot took the final group");
        assert_eq!(attached_leases(&f), [2], "the hub counts exactly the surviving seat as attached");
        let final_group = loop {
            let group = next_group(&mut f);
            if group.reason == SaveReason::Leave {
                break group;
            }
            receipt_for(&mut f, group.group_id);
        };
        let finals: Vec<_> = final_group.seats.iter().map(|seat| (seat.lease_id, seat.is_final, seat.char_image[0])).collect();
        assert_eq!(finals, [(1, true, 0xAA), (2, false, 2)]);
        assert_eq!(stash.outcome(), (false, false), "queued is not durable");
        assert!(!barrier.shared.is_aborted());
    }

    #[test]
    fn overlapping_departure_attach_and_departure_through_a_full_queue_leave_no_ghost_lease() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));
        fill_queue(&mut barrier);

        // A departs into the full queue and enters it once the hub commits a group.
        let a_stash = StashImage::probe(1);
        let mut a = sealed(1, &[0xAA; 32], true);
        a.stash_handle = Some(a_stash.clone());
        let a_leaves = vec![a, sealed(2, &[2; 32], false)];
        assert_eq!(submit_while_hub_commits_oldest(&mut f, &mut barrier, SaveReason::Leave, a_leaves, Some(1)), Submit::Done);
        assert_eq!(attached_leases(&f), [2]);

        // C attaches and A's seat state is retired, as the world does after the departure.
        attach(&mut f, 3, "Cee");
        barrier.seats[2] = Some(seat_state(3, &[3; 32]));
        barrier.seats[0] = None;
        assert_eq!(attached_leases(&f), [2, 3]);

        // C departs into the full queue; the stale image of A is no part of the group.
        let c_stash = StashImage::probe(2);
        let mut c = sealed(3, &[0xCC; 32], true);
        c.stash_handle = Some(c_stash.clone());
        let c_leaves = vec![sealed(1, &[0xAA; 32], false), sealed(2, &[2; 32], false), c];
        assert_eq!(submit_while_hub_commits_oldest(&mut f, &mut barrier, SaveReason::Leave, c_leaves, Some(3)), Submit::Done);
        assert_eq!(attached_leases(&f), [2], "every departure the barrier saw is final on the hub, none is dropped");
        assert!(!barrier.shared.is_aborted());
        // The hub takes one group at a time: both departures arrive complete and in order behind the earlier groups.
        let mut shapes: Vec<Vec<(u64, bool)>> = Vec::new();
        while shapes.len() < 2 {
            let group = next_group(&mut f);
            if group.reason == SaveReason::Leave {
                shapes.push(group.seats.iter().map(|s| (s.lease_id, s.is_final)).collect());
            }
            receipt_for(&mut f, group.group_id);
        }
        assert_eq!(shapes, [vec![(1, true), (2, false)], vec![(2, false), (3, true)]]);
        assert_eq!((a_stash.outcome(), c_stash.outcome()), ((false, false), (false, false)));
    }

    #[test]
    fn a_departure_that_never_gets_a_slot_aborts_the_game_and_fails_its_handles() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        barrier.backpressure_wait = Duration::from_millis(40);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));
        fill_queue(&mut barrier);
        let stash = StashImage::probe(1);
        let mut leaver = sealed(1, &[0xAA; 32], true);
        leaver.stash_handle = Some(stash.clone());
        let submitted = barrier.submit(SaveReason::Shutdown, vec![leaver, sealed(2, &[2; 32], false)], Some(1), false);
        assert_eq!(submitted, Submit::Stop);
        assert!(barrier.shared.is_aborted());
        assert_eq!(f.node.game_view(GAME), None, "no ghost lease stays attached on the link");
        assert_eq!(stash.outcome(), (false, true));
        wait_for_signal(&f.node, &mut host, |signal| {
            matches!(signal, LinkSignal::GameAborted { reason: lb::GameAbortReason::Local(_), .. })
        });
    }

    #[test]
    fn a_second_departure_into_a_queue_that_stays_full_aborts_cleanly() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        fill_queue(&mut barrier);
        let a_leaves = vec![sealed(1, &[0xAA; 32], true), sealed(2, &[2; 32], false)];
        assert_eq!(submit_while_hub_commits_oldest(&mut f, &mut barrier, SaveReason::Leave, a_leaves, Some(1)), Submit::Done);
        attach(&mut f, 3, "Cee");
        barrier.seats[2] = Some(seat_state(3, &[3; 32]));
        barrier.backpressure_wait = Duration::from_millis(40);

        // The queue is full again and the hub frees nothing: C's departure gives the game up, never silently vanishes.
        let stash = StashImage::probe(2);
        let mut c = sealed(3, &[0xCC; 32], true);
        c.stash_handle = Some(stash.clone());
        let c_leaves = vec![sealed(2, &[2; 32], false), c];
        assert_eq!(barrier.submit(SaveReason::Leave, c_leaves, Some(3), false), Submit::Stop);
        assert!(barrier.shared.is_aborted());
        assert_eq!(f.node.game_view(GAME), None, "the hub keeps no attached lease of an aborted game");
        assert_eq!(stash.outcome(), (false, true));
        // Nothing more can be captured for the aborted game.
        assert_eq!(barrier.submit(SaveReason::Leave, vec![sealed(2, &[2; 32], true)], Some(2), false), Submit::Done);
        assert!(!f.node.has_unresolved_saves());
    }

    #[test]
    fn an_event_capture_the_full_queue_refuses_is_sealed_again_never_queued_on_the_side() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        fill_queue(&mut barrier);
        let stash = StashImage::probe(1);
        let mut one = sealed(1, &[7; 32], true);
        one.stash_handle = Some(stash.clone());
        let both = vec![one, sealed(2, &[2; 32], true)];
        assert_eq!(barrier.submit(SaveReason::Stash, both, None, false), Submit::Done);
        // Transient queue saturation does NOT poison the shared stash handle while retry remains possible.
        assert_eq!(stash.outcome(), (false, false), "retryable saturation leaves stash unpoisoned");
        assert_eq!(barrier.retry_seal, Some(SaveReason::Stash));
        assert_eq!(f.node.game_view(GAME).unwrap().queued, 8);

        // Once the head commits and frees a slot, re-sealing confirms the stash handle cleanly.
        let head = next_group(&mut f);
        receipt_for(&mut f, head.group_id);
        let deadline = Instant::now() + WAIT;
        while f.node.game_view(GAME).unwrap().queued > 7 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(f.node.game_view(GAME).unwrap().queued, 7);
        let mut retry_one = sealed(1, &[7; 32], true);
        retry_one.stash_handle = Some(stash.clone());
        assert_eq!(barrier.submit(SaveReason::Stash, vec![retry_one, sealed(2, &[2; 32], true)], None, false), Submit::Done);
        for _ in 0..8 {
            let group = next_group(&mut f);
            receipt_for(&mut f, group.group_id);
        }
        let deadline = Instant::now() + WAIT;
        while stash.outcome() != (true, false) && Instant::now() < deadline {
            for signal in f.node.poll_signals() {
                if let LinkSignal::SaveCommitted { group_id, .. } = signal {
                    barrier.shared.on_save_committed(group_id);
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(stash.outcome(), (true, false));

        // A periodic capture is optional: it neither retries nor fails its handles.
        fill_queue(&mut barrier);
        let lapsing = StashImage::probe(2);
        let mut periodic = sealed(1, &[8; 32], true);
        periodic.stash_handle = Some(lapsing.clone());
        barrier.retry_seal = None;
        assert_eq!(barrier.submit(SaveReason::Periodic, vec![periodic, sealed(2, &[2; 32], true)], None, true), Submit::Done);
        assert_eq!((barrier.retry_seal, lapsing.outcome()), (None, (false, false)));
    }

    #[test]
    fn a_failed_stone_sale_capture_aborts_the_game_and_no_departure_captures_afterwards() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));

        // The seller's inventory could not be sealed: the game is given up, not captured without the sale.
        assert_eq!(barrier.submit_sale(Err(io::Error::other("seal failed"))), Submit::Stop);
        assert!(barrier.shared.is_aborted());
        assert_eq!(f.node.game_view(GAME), None);
        wait_for_signal(&f.node, &mut host, |signal| {
            matches!(signal, LinkSignal::GameAborted { reason: lb::GameAbortReason::Local(why), .. } if why == "stone sale capture failed")
        });

        // The seller's disconnect departs it afterwards: nothing is captured, so no inventory persists without its sale.
        let leave = vec![sealed(1, &[9; 32], true), sealed(2, &[2; 32], false)];
        assert_eq!(barrier.submit(SaveReason::Leave, leave, Some(1), false), Submit::Done);
        assert!(!f.node.has_unresolved_saves());
        assert_eq!(f.node.game_view(GAME), None);
    }

    #[test]
    fn a_stone_sale_the_full_queue_never_takes_aborts_the_game_and_fails_the_sale() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        barrier.backpressure_wait = Duration::from_millis(40);
        fill_queue(&mut barrier);
        let (stash, (sale, sold)) = (StashImage::probe(1), sale_handle());
        let mut seller = sealed(1, &[3; 32], true);
        seller.stash_handle = Some(stash.clone());
        seller.sale = Some((SaleBlock { sale_id: [7; 16], count: 1 }, sale));
        let sealed_all = Ok(vec![seller, sealed(2, &[2; 32], false)]);
        assert_eq!(barrier.submit_sale(sealed_all), Submit::Stop);
        assert!(barrier.shared.is_aborted());
        assert_eq!(f.node.game_view(GAME), None);
        assert_eq!(stash.outcome(), (false, true));
        assert_eq!(sold.try_recv(), Err(TryRecvError::Disconnected));
    }

    #[test]
    fn a_failed_departure_capture_or_attachment_gives_the_game_up_on_the_link() {
        for rollback in [false, true] {
            let mut f = linked();
            let mut barrier = two_seat_barrier(&mut f);
            let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
            if rollback {
                barrier.rollback_attach();
            } else {
                barrier.abort_game("departure capture failed");
            }
            assert!(barrier.shared.is_aborted());
            assert_eq!(f.node.game_view(GAME), None, "zero ghost leases");
            let expected = if rollback { "post-attach installation failed" } else { "departure capture failed" };
            wait_for_signal(&f.node, &mut host, |signal| {
                matches!(signal, LinkSignal::GameAborted { reason: lb::GameAbortReason::Local(why), .. } if why == expected)
            });
        }
    }

    #[test]
    fn stash_and_sale_handles_confirm_only_when_the_hub_commits_and_fail_when_it_discards() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));

        let (stash, (sale, sold)) = (StashImage::probe(1), sale_handle());
        let mut seller = sealed(1, &[1; 32], true);
        seller.stash_handle = Some(stash.clone());
        seller.sale = Some((SaleBlock { sale_id: [7; 16], count: 1 }, sale));
        assert_eq!(barrier.submit(SaveReason::Sale, vec![seller, sealed(2, &[2; 32], false)], None, false), Submit::Done);
        // The link accepted the capture, which is not a durable commit.
        assert_eq!(stash.outcome(), (false, false));
        assert_eq!(sold.try_recv(), Err(TryRecvError::Empty));
        let group = next_group(&mut f);
        assert_eq!(group.reason, SaveReason::Sale);
        assert_eq!(group.seats[0].sale, Some(SaleBlock { sale_id: [7; 16], count: 1 }));
        commit_group(&mut f, &mut host, group.group_id);
        assert_eq!(stash.outcome(), (true, false));
        assert_eq!(sold.try_recv(), Ok(()));

        // A discarded group fails its handles: the hub rejected it.
        let (stash, (sale, sold)) = (StashImage::probe(2), sale_handle());
        let mut seller = sealed(1, &[3; 32], true);
        seller.stash_handle = Some(stash.clone());
        seller.sale = Some((SaleBlock { sale_id: [8; 16], count: 1 }, sale));
        barrier.submit(SaveReason::Sale, vec![seller, sealed(2, &[2; 32], false)], None, false);
        let group = next_group(&mut f);
        f.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
            group_id: group.group_id,
            outcome: SaveOutcome::Stale,
            reject_reason: SaveRejectReason::None,
            revisions: Vec::new(),
        }));
        wait_for_signal(&f.node, &mut host, |signal| matches!(signal, LinkSignal::SaveDiscarded { .. }));
        assert_eq!(stash.outcome(), (false, true));
        assert_eq!(sold.try_recv(), Err(TryRecvError::Disconnected));
    }

    #[test]
    fn a_receipt_that_resolves_before_its_handles_register_still_settles_them() {
        let shared = LinkGameShared::default();
        let (committed, discarded, later) = (StashImage::probe(1), StashImage::probe(2), StashImage::probe(3));
        shared.on_save_committed([1; 16]);
        shared.on_save_discarded([2; 16]);
        shared.register_receipts([1; 16], vec![Receipt::Stash(committed.clone())]);
        shared.register_receipts([2; 16], vec![Receipt::Stash(discarded.clone())]);
        assert_eq!(committed.outcome(), (true, false));
        assert_eq!(discarded.outcome(), (false, true));
        // Registered and still waiting: dropping the game fails it, never confirms it.
        shared.register_receipts([3; 16], vec![Receipt::Stash(later.clone())]);
        assert_eq!(later.outcome(), (false, false));
        drop(shared);
        assert_eq!(later.outcome(), (false, true));
    }

    #[test]
    fn an_aborted_game_fails_waiting_receipts_and_every_later_registration() {
        let shared = LinkGameShared::default();
        let (waiting, after) = (StashImage::probe(1), StashImage::probe(2));
        shared.register_receipts([1; 16], vec![Receipt::Stash(waiting.clone())]);
        shared.abort();
        assert_eq!(waiting.outcome(), (false, true));
        shared.register_receipts([2; 16], vec![Receipt::Stash(after.clone())]);
        assert_eq!(after.outcome(), (false, true));
    }

    #[test]
    fn a_receipt_book_remembers_a_bounded_number_of_early_resolutions() {
        let mut book = ReceiptBook::default();
        for n in 0..=RESOLVED_MEMORY as u8 {
            book.on_committed([n; 16]);
        }
        let forgotten = StashImage::probe(1);
        book.register([0; 16], vec![Receipt::Stash(forgotten.clone())]);
        assert_eq!(forgotten.outcome(), (false, false), "the oldest resolution fell out of memory");
        let kept = StashImage::probe(2);
        book.register([RESOLVED_MEMORY as u8; 16], vec![Receipt::Stash(kept.clone())]);
        assert_eq!(kept.outcome(), (true, false));
    }

    #[test]
    fn a_superseded_host_exits_75_whatever_its_fenced_cleanup_reports() {
        let f = linked();
        let games = Arc::clone(&f.games);
        let mut host = LinkHost::new(f.node.clone(), games);
        host.track(GAME, Arc::default());
        f.conn.conn.close(LINK_SUPERSEDED_ERROR_CODE, b"superseded");
        wait_for_signal(&f.node, &mut host, |signal| matches!(signal, LinkSignal::Exit(_)));
        // A second view of the same link finds the exit in the backend even if no signal reached it.
        let mut other = LinkHost::new(f.node.clone(), Arc::default());
        assert_eq!(other.take_exit().map(|exit| exit.code), Some(75));
        let (drained, exit) = shutdown(Some(&mut host), || {});
        assert_eq!(drained, Shutdown::Exited);
        let cleanup: io::Result<()> = Err(io::Error::other("the close event failed while fenced"));
        let settled = settle(cleanup, drained, exit).unwrap();
        assert_eq!(settled.map(|exit| exit.code), Some(75));
        // Without an exit, the cleanup error and an incomplete drain both surface.
        assert!(settle(Err(io::Error::other("x")), Shutdown::Drained, None).is_err());
        assert!(settle(Ok(()), Shutdown::Incomplete(vec![GAME]), None).is_err());
        assert_eq!(settle(Ok(()), Shutdown::Drained, None).unwrap(), None);
    }

    #[test]
    fn a_down_or_fenced_link_is_not_a_reason_to_tear_down_the_host() {
        for kind in [io::ErrorKind::NotConnected, io::ErrorKind::WouldBlock, io::ErrorKind::BrokenPipe, io::ErrorKind::PermissionDenied] {
            assert!(is_link_down(&io::Error::new(kind, "x")), "{kind:?}");
        }
        assert!(!is_link_down(&io::Error::new(io::ErrorKind::InvalidInput, "an oversized event stays an error")));
    }

    #[test]
    fn shutdown_keeps_the_endpoint_until_the_outstanding_final_receipt_and_goodbye_went_through() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));
        let stash = StashImage::probe(1);
        let mut leaver = sealed(1, &[0xAA; 32], true);
        leaver.stash_handle = Some(stash.clone());
        barrier.submit(SaveReason::Shutdown, vec![leaver, sealed(2, &[2; 32], false)], Some(1), false);
        let group = next_group(&mut f);
        assert!(group.seats.iter().any(|seat| seat.lease_id == 1 && seat.is_final));

        let closed = Arc::new(AtomicBool::new(false));
        let shutting_down = {
            let closed = Arc::clone(&closed);
            std::thread::spawn(move || {
                let outcome = shutdown(Some(&mut host), || closed.store(true, Ordering::SeqCst));
                (outcome, host)
            })
        };
        // The hub holds the receipt: the node neither says goodbye nor closes the endpoint.
        std::thread::sleep(Duration::from_millis(250));
        assert!(!closed.load(Ordering::SeqCst), "the endpoint closed with a final save outstanding");
        assert!(f.node.has_unresolved_saves());

        f.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
            group_id: group.group_id,
            outcome: SaveOutcome::Committed,
            reject_reason: SaveRejectReason::None,
            revisions: Vec::new(),
        }));
        assert!(matches!(f.conn.next(), ControlFrame::Goodbye { reason: 0 }));
        f.conn.send(&ControlFrame::GoodbyeAck);
        let ((drained, exit), _host) = shutting_down.join().unwrap();
        assert_eq!((drained, exit), (Shutdown::Drained, None));
        assert!(closed.load(Ordering::SeqCst));
        assert_eq!(stash.outcome(), (true, false), "the final receipt confirmed the handle");
    }

    #[test]
    fn a_drain_that_times_out_aborts_the_unfinished_games_and_fails_their_handles() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));
        let (stash, (sale, sold)) = (StashImage::probe(1), sale_handle());
        let mut seller = sealed(1, &[1; 32], true);
        seller.stash_handle = Some(stash.clone());
        seller.sale = Some((SaleBlock { sale_id: [7; 16], count: 1 }, sale));
        barrier.submit(SaveReason::Sale, vec![seller, sealed(2, &[2; 32], false)], None, false);

        assert_eq!(host.finish_within(Duration::from_millis(200)), Shutdown::Incomplete(vec![GAME]));
        assert_eq!(f.node.game_view(GAME), None);
        assert_eq!(stash.outcome(), (false, true));
        assert_eq!(sold.try_recv(), Err(TryRecvError::Disconnected));
        loop {
            match f.conn.next() {
                ControlFrame::Goodbye { reason } => {
                    assert_eq!(reason, 0);
                    break;
                }
                ControlFrame::GameAbort { game_uid } => assert_eq!(game_uid, GAME),
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    #[test]
    fn a_reconnect_snapshot_echoes_the_password_digest_the_game_opened_with() {
        let identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
        let hub = hub_for(&identity);
        let node = start_node(&hub, &identity);
        let (mut conn, hello) = HubConn::accept(&hub);
        conn.welcome(&hello, 1);
        assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { games } if games.is_empty()));
        conn.ack_first_heartbeat();
        wait_unfenced(&node);
        let host = LinkHost::new(node.clone(), HostedGames::default());
        let request = CreateGameRequest {
            game_uid: GAME,
            name: "g".into(),
            difficulty: 0,
            game_flags: GAME_FLAG_EXPANSION,
            creator_level: 1,
            level_difference: 0,
            max_players: 8,
            password_present: true,
        };
        host.open_game_with_digest(GAME, 1, &request, [0x5A; 32]).unwrap();
        host.open_game(GAME + 1, 2, &request).unwrap();
        assert!(matches!(conn.next(), ControlFrame::GameOpen(g) if g.game_uid == GAME));
        assert!(matches!(conn.next(), ControlFrame::GameOpen(g) if g.game_uid == GAME + 1));

        conn.conn.close(u32::from_be_bytes(*b"LBYE"), b"bye");
        let (mut again, hello) = HubConn::accept(&hub);
        again.welcome(&hello, 2);
        let ControlFrame::GamesSnapshot { games } = again.next_raw() else { panic!("no snapshot") };
        let digest = |uid| games.iter().find(|game| game.game_uid == uid).map(|game| game.password_digest);
        assert_eq!(digest(GAME), Some([0x5A; 32]), "R1 reconnect echoes the digest the game opened with");
        assert_eq!(digest(GAME + 1), Some([0; 32]), "the node never learns a digest the link does not carry");
    }

    #[test]
    fn stone_sales_advance_the_ledger_one_notice_per_sale_with_the_walk_on_the_last() {
        let mut progress = SojProgress::default();
        assert!(progress.advance(1, 0, false).is_empty());
        let page = progress.advance(2, 2, false);
        assert_eq!(page, [SojCursor { sold: 1, epoch: 0 }, SojCursor { sold: 2, epoch: 0 }]);
        let page = progress.advance(3, 4, true);
        assert_eq!(page, [SojCursor { sold: 3, epoch: 0 }, SojCursor { sold: 4, epoch: 1 }]);
        assert!(progress.advance(3, 4, false).is_empty(), "the same answer adds nothing");
        assert_eq!(progress.cursor(), SojCursor { sold: 4, epoch: 1 });
        // A long gap keeps only the newest notices.
        assert_eq!(progress.advance(9, 4 + 1_000, false).len(), SOJ_PAGE_LIMIT as usize);
    }

    fn soj_game_entry(host: &mut LinkHost, lease: (u64, u64)) -> (super::super::soj::Participant, Peer, super::super::soj::Occupied) {
        let shared = Arc::new(LinkGameShared::default());
        shared.note_seat(lease.0, lease.1);
        host.track(GAME, shared);
        let create = wire::Create {
            ladder: false,
            expansion: true,
            difficulty: 2,
            hardcore: false,
            edition: 3,
            game_name: "g".into(),
            password: Vec::new(),
            description: Vec::new(),
            zone_creator: None,
        };
        let (_, mut participant) = super::super::soj::Relay::new(NonZeroU32::new(3).unwrap()).open(&create).unwrap();
        let peer = Peer { identity: SEAT_IDENTITIES[0], connection: ConnectionId(1) };
        let (lifecycle, events) = sync_channel(1);
        participant.entered(&[peer], &lifecycle).unwrap();
        let Lifecycle::SojOccupied(entry) = events.try_recv().unwrap() else { panic!("no occupancy event") };
        (participant, peer, entry)
    }

    #[test]
    fn a_soj_request_never_blocks_and_its_answer_arrives_as_a_signal() {
        let mut f = linked();
        let started = Instant::now();
        assert!(f.node.send_soj_poll(GAME, 3));
        assert!(f.node.send_soj_enroll(5, 1, GAME, 0));
        assert!(started.elapsed() < Duration::from_millis(200), "sending must not wait for the hub");
        assert!(matches!(f.conn.next(), ControlFrame::SojPoll { game_uid: GAME, since_seq: 3 }));
        assert!(matches!(f.conn.next(), ControlFrame::SojEnroll { lease_id: 5, lease_epoch: 1, game_uid: GAME, count: 0 }));
        f.conn.send(&ControlFrame::SojAnswer { game_uid: GAME, seq: 4, sold_total: 3, spawned: true });
        let mut answered = false;
        for _ in 0..50 {
            answered = f.node.wait_signals(Duration::from_millis(200)).into_iter().any(|signal| {
                matches!(signal, LinkSignal::SojAnswer { game_uid: GAME, seq: 4, sold_total: 3, spawned: true })
            });
            if answered {
                break;
            }
        }
        assert!(answered);
        // A fenced link refuses at once instead of waiting.
        f.conn.conn.close(u32::from_be_bytes(*b"LBYE"), b"bye");
        wait_for_signal(&f.node, &mut LinkHost::new(f.node.clone(), Arc::default()), |signal| matches!(signal, LinkSignal::LinkLost));
        assert!(!f.node.send_soj_poll(GAME, 4));
    }

    #[test]
    fn a_linked_game_enrolls_and_polls_the_hubs_stone_ledger_without_waiting() {
        let mut f = linked();
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        let (participant, peer, entry) = soj_game_entry(&mut host, (5, 1));

        let started = Instant::now();
        host.soj_enroll(1, entry).unwrap();
        assert!(started.elapsed() < Duration::from_millis(100), "the control thread never waits for the hub");
        assert!(participant.awaiting_entry(peer), "the first player waits for the hub's answer, not the control loop");
        assert!(matches!(f.conn.next(), ControlFrame::SojEnroll { lease_id: 5, lease_epoch: 1, game_uid: GAME, count: 0 }));
        f.conn.send(&ControlFrame::SojAnswer { game_uid: GAME, seq: 3, sold_total: 2, spawned: false });
        wait_for_signal(&f.node, &mut host, |signal| matches!(signal, LinkSignal::SojAnswer { .. }));
        assert!(!participant.awaiting_entry(peer));
        assert!(host.take_soj_notices(GAME).is_empty(), "the enroll answer is only a baseline");

        // The answer lets the next poll go out at once, from the baseline the enroll set.
        assert!(matches!(f.conn.next(), ControlFrame::SojPoll { game_uid: GAME, since_seq: 3 }));
        f.conn.send(&ControlFrame::SojAnswer { game_uid: GAME, seq: 4, sold_total: 3, spawned: true });
        wait_for_signal(&f.node, &mut host, |signal| matches!(signal, LinkSignal::SojAnswer { .. }));
        assert_eq!(host.take_soj_notices(GAME), [SojCursor { sold: 3, epoch: 1 }]);
        assert!(host.take_soj_notices(GAME).is_empty());
    }

    #[test]
    fn a_stone_request_in_flight_blocks_the_next_one_until_it_is_answered_abandoned_or_times_out() {
        let mut f = linked();
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        let (participant, peer, entry) = soj_game_entry(&mut host, (5, 1));
        let now = Instant::now();
        host.soj_step(GAME, now);
        assert!(matches!(f.conn.next(), ControlFrame::SojPoll { game_uid: GAME, since_seq: 0 }));
        // One request at a time: another step, even past the poll interval, sends nothing.
        host.soj_step(GAME, now + SOJ_POLL_INTERVAL * 2);
        assert!(host.soj[&GAME].flight.is_some_and(|(request, sent)| request == SojRequest::Poll && sent == now));
        // A first player arriving meanwhile waits for the poll's answer, then enrolls.
        host.soj_enroll(1, entry).unwrap();
        assert!(participant.awaiting_entry(peer));
        f.conn.send(&ControlFrame::SojAnswer { game_uid: GAME, seq: 1, sold_total: 0, spawned: false });
        wait_for_signal(&f.node, &mut host, |signal| matches!(signal, LinkSignal::SojAnswer { .. }));
        assert!(matches!(f.conn.next(), ControlFrame::SojEnroll { game_uid: GAME, .. }));

        // The hub never answers the enroll: after the timeout the player enters at the known position.
        host.soj_step(GAME, Instant::now() + SOJ_REQUEST_TIMEOUT + Duration::from_secs(1));
        assert!(!participant.awaiting_entry(peer));
        assert!(matches!(f.conn.next(), ControlFrame::SojPoll { game_uid: GAME, .. }), "polling resumes after the lost answer");
    }

    #[test]
    fn the_pool_never_has_more_stone_polls_in_flight_than_the_bound() {
        let f = linked();
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::default());
        let now = Instant::now();
        for uid in 1_000..1_000 + MAX_IN_FLIGHT_SOJ_POLLS as u64 {
            host.soj.insert(uid, SojProgress { flight: Some((SojRequest::Poll, now)), ..SojProgress::default() });
        }
        host.soj_step(GAME, now);
        assert!(host.soj[&GAME].flight.is_none(), "the pool is at its bound");
        host.soj.remove(&1_000);
        host.soj_step(GAME, now);
        assert!(host.soj[&GAME].flight.is_some());
    }

    #[test]
    fn a_lost_link_abandons_stone_requests_and_lets_waiting_players_in() {
        let f = linked();
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        let (participant, peer, entry) = soj_game_entry(&mut host, (5, 1));
        host.soj_enroll(1, entry).unwrap();
        assert!(participant.awaiting_entry(peer));
        assert_eq!(host.apply(LinkSignal::LinkLost), SignalEffect::None);
        assert!(!participant.awaiting_entry(peer));
        assert!(host.soj[&GAME].flight.is_none());
    }

    #[test]
    fn closing_admissions_keeps_the_final_receipts_until_the_hub_commits_and_closes_the_game() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));
        let stash = StashImage::probe(1);
        let mut first = sealed(1, &[0xAA; 32], true);
        first.stash_handle = Some(stash.clone());
        assert_eq!(barrier.submit(SaveReason::Leave, vec![first, sealed(2, &[2; 32], false)], Some(1), false), Submit::Done);
        let last_stash = StashImage::probe(2);
        let mut last = sealed(2, &[0xBB; 32], true);
        last.stash_handle = Some(last_stash.clone());
        assert_eq!(barrier.submit(SaveReason::Leave, vec![last], Some(2), false), Submit::Done);

        // The world worker exited with both final captures still on their way to the hub.
        host.close_admissions(GAME);
        assert!(host.games.lock().unwrap().is_empty(), "no new ticket joins a closing game");
        assert!(host.receipt_books.contains_key(&GAME));
        assert_eq!((stash.outcome(), last_stash.outcome()), ((false, false), (false, false)), "still pending, not failed");

        let one = next_group(&mut f);
        commit_group(&mut f, &mut host, one.group_id);
        assert_eq!((stash.outcome(), last_stash.outcome()), ((true, false), (false, false)));
        let two = next_group(&mut f);
        commit_group(&mut f, &mut host, two.group_id);
        assert_eq!(last_stash.outcome(), (true, false), "the final departure group confirmed its handle");
        if host.open.contains(&GAME) {
            wait_for_signal(&f.node, &mut host, |signal| matches!(signal, LinkSignal::GameClosed { game_uid: GAME }));
        }
        assert!(host.receipt_books.is_empty());
        assert!(!host.open.contains(&GAME));
    }

    #[test]
    fn an_abort_or_fence_after_closing_admissions_fails_the_waiting_receipts() {
        for fence in [false, true] {
            let mut f = linked();
            let mut barrier = two_seat_barrier(&mut f);
            let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
            host.track(GAME, Arc::clone(&barrier.shared));
            let stash = StashImage::probe(1);
            let mut first = sealed(1, &[0xAA; 32], true);
            first.stash_handle = Some(stash.clone());
            barrier.submit(SaveReason::Leave, vec![first, sealed(2, &[2; 32], false)], Some(1), false);
            barrier.submit(SaveReason::Leave, vec![sealed(2, &[2; 32], true)], Some(2), false);
            host.close_admissions(GAME);
            assert_eq!(stash.outcome(), (false, false));
            if fence {
                host.apply(LinkSignal::Fenced);
            } else {
                f.node.abort_game(GAME, "test");
                wait_for_signal(&f.node, &mut host, |signal| matches!(signal, LinkSignal::GameAborted { .. }));
            }
            assert_eq!(stash.outcome(), (false, true));
            assert!(host.receipt_books.is_empty());
        }
    }

    #[test]
    fn game_flags_follow_the_gateways_bit_layout() {
        use d2_bnet::mcp_client::char_flags;

        // `d2-gateway` packs the character flags in bits 0..16, the edition from bit 16 and the terror opt-in at bit 24.
        let packed = |flags: u16, edition: u8, terror: bool| {
            u32::from(flags) | u32::from(edition) << 16 | if terror { 1 << 24 } else { 0 }
        };
        assert_eq!((GAME_FLAG_HARDCORE, GAME_FLAG_EXPANSION, GAME_FLAG_LADDER), (0x0004, 0x0020, 0x0040));
        let request = |game_flags| CreateGameRequest {
            game_uid: GAME,
            name: "g".into(),
            difficulty: 2,
            game_flags,
            creator_level: 1,
            level_difference: 0,
            max_players: 8,
            password_present: false,
        };
        let all = packed(char_flags::HARDCORE | char_flags::LADDER | char_flags::EXPANSION, 3, true);
        let unpacked = unpack_game_flags(all);
        assert_eq!(unpacked, UnpackedFlags { expansion: true, hardcore: true, ladder: true, edition: 3, terror: true });
        let create = create_from_request(&request(all));
        assert_eq!((create.expansion, create.hardcore, create.ladder, create.edition), (true, true, true, 3));
        // No edition named: the default of the game's kind. Classic-era bits 1 and 2 are not flags any more.
        let plain = create_from_request(&request(packed(char_flags::EXPANSION, 0, false)));
        assert_eq!((plain.expansion, plain.edition), (true, LiveGameSettings::default_edition(true)));
        let classic = create_from_request(&request(packed(0, 1, false)));
        assert_eq!((classic.expansion, classic.hardcore, classic.ladder, classic.edition), (false, false, false, 1));
        let old_layout = create_from_request(&request(0b011 | 3 << 8));
        assert_eq!((old_layout.hardcore, old_layout.ladder, old_layout.edition), (false, false, 1));
        assert!(!unpack_game_flags(packed(char_flags::EXPANSION, 2, false)).terror);
    }

    #[test]
    fn a_refused_create_is_a_game_reply_the_gateway_reads_as_a_refusal() {
        let mut f = linked();
        let host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        for (refusal, result) in [
            (CreateRefusal::ServerFull, 3),
            (CreateRefusal::NameTaken, 2),
            (CreateRefusal::Refused, 1),
        ] {
            host.refuse_create(9, refusal);
            let ControlFrame::Reply(reply) = f.conn.next() else { panic!("no reply") };
            assert_eq!((reply.request_id, reply.kind), (9, d2_link::control::REQUEST_KIND_CREATE_GAME));
            let packet = decode_gs_control(&reply.payload, false, Dialect::Realmd).unwrap();
            assert!(matches!(packet.body, GsControl::GameReply { result: got, .. } if got == result), "{refusal:?}");
        }
    }

    #[test]
    fn an_accepted_create_sends_game_open_and_a_success_game_reply_to_complete_the_hub_rpc() {
        let mut f = linked();
        let host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        let uid = GAME + 1;
        let local_id = 40_002;
        let request = CreateGameRequest {
            game_uid: uid,
            name: "Arena".into(),
            difficulty: 0,
            game_flags: u32::from(char_flags::EXPANSION) | 2u32 << 16,
            creator_level: 1,
            level_difference: 99,
            max_players: 8,
            password_present: false,
        };
        host.open_game(uid, local_id, &request).unwrap();
        host.accept_create(17, local_id);
        let ControlFrame::GameOpen(open) = f.conn.next() else { panic!("expected GameOpen") };
        assert_eq!((open.game_uid, open.local_id), (uid, local_id));
        let ControlFrame::Reply(reply) = f.conn.next() else { panic!("expected Reply to complete hub RPC") };
        assert_eq!((reply.request_id, reply.kind), (17, d2_link::control::REQUEST_KIND_CREATE_GAME));
        let packet = decode_gs_control(&reply.payload, false, Dialect::Realmd).unwrap();
        assert!(matches!(packet.body, GsControl::GameReply { result: 0, gameid: 40_002 }));
    }

    fn check_start_config() -> Config {
        Config {
            data_root: crate::data_source::DataRoot::legacy("a data directory that does not exist"),
            runtime_profile: RuntimeProfile::legacy_114d(),
            store_addr: None,
            listen: "127.0.0.1:0".parse().unwrap(),
            transport: Transport::QuicOnly(QuicConfig {
                identity: PathBuf::from("node"),
                threads: None,
                congestion: Default::default(),
                advertise: Vec::new(),
            }),
            gsid: 7,
            game_id: 40_001,
            game_count: GameCount::Limited(NonZeroU16::MIN),
            labels: String::new(),
            exit_after: None,
            exit_on_input_end: false,
            exit_on_drain: false,
            classic_seats: false,
            seats: 1,
            game_slots: 1,
            compression: Compression::Raw,
            write_saves: true,
            public_d2gs_games: BTreeMap::new(),
            live_world: true,
            game_seed: None,
            soj_threshold: None,
            periodic_save_frames: LINK_PERIODIC_SAVE_FRAMES,
            link_bundle: Some(PathBuf::from("hub.bundle")),
            dev_menu_accounts: Vec::new(),
        }
    }

    pub(in crate::realm) struct DrainingLinkFixture {
        inner: Fixture,
    }

    impl DrainingLinkFixture {
        pub(in crate::realm) fn start(local_id: u16) -> (Self, LinkHost) {
            let identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
            let hub = hub_for(&identity);
            let node = start_node(&hub, &identity);
            let (mut conn, hello) = HubConn::accept(&hub);
            conn.welcome(&hello, 1);
            assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { games } if games.is_empty()));
            conn.ack_first_heartbeat();
            wait_unfenced(&node);
            let games = HostedGames::default();
            games.lock().unwrap().insert(
                GAME,
                HostedGameMeta {
                    local_game_id: local_id,
                    edition: 1,
                    hardcore: false,
                    ladder: false,
                    password_present: false,
                },
            );
            node.open_game(open_message(GAME, local_id), [0; 32]).unwrap();
            assert!(matches!(conn.next(), ControlFrame::GameOpen(g) if g.game_uid == GAME && g.local_id == local_id));
            let gate = LinkTicketGate::new(node.clone(), Arc::clone(&games));
            let mut inner = Fixture { _hub: hub, conn, node, identity, gate, games };

            let ticket = offer(&mut inner, 1, "Hero", GAME, 1);
            let claimed = claim(&mut inner, ticket);
            inner
                .gate
                .stage_b_verify(&claimed, &admission(USER_HASH, 0, MANIFEST))
                .unwrap();
            let gate = LinkTicketGate::new(inner.node.clone(), Arc::clone(&inner.games));
            let request = join("Hero", local_id);
            let taking = std::thread::spawn(move || gate.take_seat(&claimed, &request, Some(&login()), MANIFEST));
            let ControlFrame::SeatTake { lease_id, lease_epoch, attempt_id, .. } = inner.conn.next() else {
                panic!("no take")
            };
            inner.conn.send(&ControlFrame::SeatTakeAck {
                lease_id,
                lease_epoch,
                attempt_id,
                verdict: SeatTakeVerdict::Active,
            });
            taking.join().unwrap().unwrap();
            inner.node.attach_seat(GAME, 1, 1).unwrap();

            let mut barrier = LinkBarrier::new(inner.node.clone(), GAME, Arc::default());
            barrier.seats[0] = Some(seat_state(1, &[1; 32]));
            assert_eq!(
                barrier.submit(SaveReason::Leave, vec![sealed(1, &[0xAA; 32], true)], Some(1), false),
                Submit::Done
            );

            let mut host = LinkHost::new(inner.node.clone(), Arc::clone(&inner.games));
            host.track(GAME, Arc::clone(&barrier.shared));
            host.close_admissions(GAME);
            (Self { inner }, host)
        }

        pub(in crate::realm) fn next_open_and_reply(&mut self) -> (GameOpen, u64, u32, u32) {
            let open = match self.inner.conn.next() {
                ControlFrame::GameOpen(open) => open,
                other => panic!("expected GameOpen, got {other:?}"),
            };
            let (request_id, result, gameid) = self.next_reply();
            (open, request_id, result, gameid)
        }

        pub(in crate::realm) fn next_reply(&mut self) -> (u64, u32, u32) {
            let reply = match self.inner.conn.next() {
                ControlFrame::Reply(reply) => reply,
                other => panic!("expected Reply, got {other:?}"),
            };
            assert_eq!(reply.kind, d2_link::control::REQUEST_KIND_CREATE_GAME);
            let packet = decode_gs_control(&reply.payload, false, Dialect::Realmd).unwrap();
            let GsControl::GameReply { result, gameid } = packet.body else {
                panic!("expected GameReply, got {:?}", packet.body)
            };
            (reply.request_id, result, gameid)
        }

        pub(in crate::realm) fn finish_drain(&mut self, host: &mut LinkHost) {
            let group = next_group(&mut self.inner);
            self.inner.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
                group_id: group.group_id,
                outcome: SaveOutcome::Committed,
                reject_reason: SaveRejectReason::None,
                revisions: Vec::new(),
            }));
            wait_for_signal(&self.inner.node, host, |signal| {
                matches!(signal, LinkSignal::GameClosed { game_uid: GAME })
            });
            assert!(matches!(self.inner.conn.next(), ControlFrame::GameClosed { game_uid: GAME }));
        }

        pub(in crate::realm) fn commit_pending_save(&mut self) {
            let group = next_group(&mut self.inner);
            self.inner.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
                group_id: group.group_id,
                outcome: SaveOutcome::Committed,
                reject_reason: SaveRejectReason::None,
                revisions: Vec::new(),
            }));
        }

        pub(in crate::realm) fn expect_reply_ignoring_closes(&mut self) -> (u64, u32, u32) {
            loop {
                match self.inner.conn.next() {
                    ControlFrame::Reply(reply) => {
                        assert_eq!(reply.kind, d2_link::control::REQUEST_KIND_CREATE_GAME);
                        let packet = decode_gs_control(&reply.payload, false, Dialect::Realmd).unwrap();
                        let GsControl::GameReply { result, gameid } = packet.body else {
                            panic!("expected GameReply, got {:?}", packet.body)
                        };
                        return (reply.request_id, result, gameid);
                    }
                    ControlFrame::GameClosed { .. } | ControlFrame::Heartbeat(_) => {}
                    other => panic!("expected Reply, got {other:?}"),
                }
            }
        }

        pub(in crate::realm) fn send_create_request(&mut self, request_id: u64, request: &CreateGameRequest) {
            self.inner.conn.send(&ControlFrame::Request(d2_link::control::RpcBody {
                request_id,
                kind: d2_link::control::REQUEST_KIND_CREATE_GAME,
                payload: request.encode_payload().unwrap(),
            }));
        }

        pub(in crate::realm) fn expect_goodbye_and_ack(&mut self) {
            loop {
                match self.inner.conn.next() {
                    ControlFrame::Goodbye { reason: 0 } => {
                        self.inner.conn.send(&ControlFrame::GoodbyeAck);
                        return;
                    }
                    ControlFrame::Heartbeat(_) | ControlFrame::GameClosed { .. } => {}
                    other => panic!("expected Goodbye, got {other:?}"),
                }
            }
        }

        pub(in crate::realm) fn start_idle() -> (Self, LinkHost) {
            let identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
            let hub = hub_for(&identity);
            let node = start_node(&hub, &identity);
            let (mut conn, hello) = HubConn::accept(&hub);
            conn.welcome(&hello, 1);
            assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { games } if games.is_empty()));
            conn.ack_first_heartbeat();
            wait_unfenced(&node);
            let games = HostedGames::default();
            let gate = LinkTicketGate::new(node.clone(), Arc::clone(&games));
            let host = LinkHost::new(node.clone(), Arc::clone(&games));
            (Self { inner: Fixture { _hub: hub, conn, node, identity, gate, games } }, host)
        }

        pub(in crate::realm) fn send_drain(&mut self) {
            self.inner.conn.send(&ControlFrame::Drain { reason: 0, message: "maintenance".into() });
        }

        pub(in crate::realm) fn supersede(&self) {
            self.inner.conn.conn.close(LINK_SUPERSEDED_ERROR_CODE, b"superseded");
        }
    }

    #[test]
    fn begin_shutdown_blocks_new_tickets_and_refuses_late_creates_during_drain() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));
        let late = CreateGameRequest {
            game_uid: GAME + 2,
            name: "Late".into(),
            difficulty: 0,
            game_flags: GAME_FLAG_EXPANSION | 2u32 << 16,
            creator_level: 1,
            level_difference: 99,
            max_players: 8,
            password_present: false,
        };

        host.begin_shutdown();
        assert!(host.draining);
        assert!(f.games.lock().unwrap().is_empty());

        barrier.submit(SaveReason::Shutdown, vec![sealed(1, &[0xAA; 32], true), sealed(2, &[2; 32], false)], Some(1), false);
        let group = next_group(&mut f);
        let shutting_down = thread::spawn(move || shutdown(Some(&mut host), || {}));

        f.conn.send(&ControlFrame::Request(d2_link::control::RpcBody {
            request_id: 42,
            kind: d2_link::control::REQUEST_KIND_CREATE_GAME,
            payload: late.encode_payload().unwrap(),
        }));
        let ControlFrame::Reply(reply) = f.conn.next() else { panic!("expected Reply for late create") };
        assert_eq!((reply.request_id, reply.kind), (42, d2_link::control::REQUEST_KIND_CREATE_GAME));
        let packet = decode_gs_control(&reply.payload, false, Dialect::Realmd).unwrap();
        assert!(matches!(packet.body, GsControl::GameReply { result: CREATE_SERVER_FULL, gameid: 0 }));

        f.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
            group_id: group.group_id,
            outcome: SaveOutcome::Committed,
            reject_reason: SaveRejectReason::None,
            revisions: Vec::new(),
        }));
        assert!(matches!(f.conn.next(), ControlFrame::Goodbye { reason: 0 }));
        f.conn.send(&ControlFrame::GoodbyeAck);
        assert_eq!(shutting_down.join().unwrap(), (Shutdown::Drained, None));
    }

    fn next_audit_entry(f: &mut Fixture, verifier: &mut d2_link::AuditChainVerifier) -> d2_link::VerifiedAuditEntry {
        loop {
            let mut stream = f.conn.conn.accept_uni_timeout(WAIT).unwrap();
            let bytes = stream.read_to_end(d2_link::MAX_JOURNAL_LEN, WAIT).unwrap();
            if bytes.starts_with(b"D2JR") {
                return verifier.verify_wire(&bytes).unwrap();
            }
        }
    }

    #[test]
    fn seat_join_emits_once_and_verifies_on_hub() {
        let mut f = linked();
        let tables = crate::realm::tests::serial_admission_tables();
        let bank = Mutex::new(SeatBank::new(2));
        let promotion = PromotionGate::default();
        let stop = StopHandle::default();
        let window = Arc::new(InitialFrameWindow::default());
        let (lifecycle, _events) = sync_channel(4);
        let shared = Arc::new(LinkGameShared::default());
        let mut link_game = LinkGame::new(
            f.node.clone(),
            GAME,
            &tables,
            Game {
                name: "audit".into(),
                expansion: true,
                hardcore: false,
                difficulty: 0,
                ladder: false,
                edition: 2,
            },
            false,
            shared,
        );
        link_game.seats[0] = Some(seat_state(1, &[1; 32]));
        let mut app = RealmApplication {
            bank: &bank,
            promotion: &promotion,
            game_id: 1,
            game_edition: 2,
            catalogue: None,
            account_caps: Arc::default(),
            dev_menu_accounts: Arc::default(),
            attached: [const { None }; MAX_REALM_SEATS],
            next_unit_id: Arc::new(AtomicU32::new(1)),
            lifecycle,
            stop: &stop,
            window: &window,
            frames: AnnouncedRealmFrames::every(LINK_PERIODIC_SAVE_FRAMES),
            live: None,
            soj: None,
            link: Some(link_game),
        };
        let peer = Peer { identity: SEAT_IDENTITIES[0], connection: ConnectionId(1) };

        app.link_seat_live(peer, true);
        app.link_seat_live(peer, true);
        assert!(f.node.wait_journal_drained(WAIT));

        let mut verifier = d2_link::AuditChainVerifier::new();
        let entry = next_audit_entry(&mut f, &mut verifier);
        assert_eq!(entry.seq, 0);
        assert_eq!(entry.event.kind, AuditEventKind::SeatJoin);
        assert_eq!(entry.event.game_uid, GAME);
        assert_eq!(entry.event.lease_id, 1);
        assert_eq!(entry.event.account_ref, [1; 16]);
        assert_eq!(entry.event.character, "Hero1");
        assert!(f.conn.conn.accept_uni_timeout(Duration::from_millis(80)).is_err());
    }

    fn two_seat_barrier_with_stash(f: &mut Fixture, initial_stash: Vec<u8>) -> LinkBarrier {
        let ticket = offer_with_options(f, 1, "Hero", GAME, 1, false, Some(initial_stash.clone()));
        attach_ticket(f, 1, "Hero", ticket);
        attach(f, 2, "Mate");
        let mut barrier = LinkBarrier::new(f.node.clone(), GAME, Arc::default());
        let mut s1 = seat_state(1, &[1; 32]);
        s1.last_stash = Some(initial_stash);
        barrier.seats[0] = Some(s1);
        barrier.seats[1] = Some(seat_state(2, &[2; 32]));
        barrier
    }

    #[test]
    fn committed_save_emits_xp_gold_stash_and_seat_leave_and_flushes_before_goodbye() {
        let mut f = linked();
        let mut barrier = two_seat_barrier_with_stash(&mut f, vec![0u8; 16]);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));
        let seat1 = barrier.seats[0].as_mut().unwrap();
        seat1.last_level = 5;
        seat1.last_xp = 1_000;
        seat1.last_gold = 500;
        seat1.last_stash_gold = 10_000;

        let mut s1 = sealed(1, &[0xBB; 32], true);
        s1.stash = Some(vec![1u8; 24]);
        s1.stash_dirty = true;
        s1.audit_vitals = Some((6, 2_500, 1_250));
        s1.audit_stash_gold = Some(12_000);
        assert_eq!(
            barrier.submit(SaveReason::Leave, vec![s1, sealed(2, &[2; 32], false)], Some(1), false),
            Submit::Done
        );

        let group = next_group_with_stash(&mut f, |lease| Ok(lease == 1));
        assert!(f.conn.conn.accept_uni_timeout(Duration::from_millis(80)).is_err());

        let shutting_down = thread::spawn(move || shutdown(Some(&mut host), || {}));
        f.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
            group_id: group.group_id,
            outcome: SaveOutcome::Committed,
            reject_reason: SaveRejectReason::None,
            revisions: Vec::new(),
        }));
        assert!(matches!(f.conn.next(), ControlFrame::Goodbye { reason: 0 }));

        let mut verifier = d2_link::AuditChainVerifier::new();
        let mut events = Vec::new();
        for expected_seq in 0..4u64 {
            let entry = next_audit_entry(&mut f, &mut verifier);
            assert_eq!(entry.seq, expected_seq);
            events.push(entry.event);
        }
        assert_eq!(
            events.iter().map(|ev| ev.kind).collect::<Vec<_>>(),
            [
                AuditEventKind::XpGain,
                AuditEventKind::GoldDelta,
                AuditEventKind::StashDelta,
                AuditEventKind::SeatLeave,
            ]
        );
        assert_eq!(events[0].amount_delta, 1_500);
        assert_eq!(events[0].detail, b"lvl:5->6");
        assert_eq!(events[1].amount_delta, 750);
        assert_eq!(events[2].amount_delta, 2_000);
        assert_eq!(events[2].detail, b"bytes:24");
        assert_eq!((events[3].lease_id, events[3].character.as_str()), (1, "Hero1"));

        f.conn.send(&ControlFrame::GoodbyeAck);
        assert_eq!(shutting_down.join().unwrap(), (Shutdown::Drained, None));
    }

    #[test]
    fn discarded_save_emits_no_audit_events() {
        let mut f = linked();
        let mut barrier = two_seat_barrier_with_stash(&mut f, vec![0u8; 16]);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));

        let mut s1 = sealed(1, &[0xCC; 32], true);
        s1.stash = Some(vec![2u8; 32]);
        s1.stash_dirty = true;
        s1.audit_vitals = Some((9, 9_999, 4_000));
        s1.audit_stash_gold = Some(5_000);
        assert_eq!(
            barrier.submit(SaveReason::Leave, vec![s1, sealed(2, &[2; 32], false)], Some(1), false),
            Submit::Done
        );
        let group = next_group_with_stash(&mut f, |lease| Ok(lease == 1));
        f.conn.send(&ControlFrame::SaveReceipt(SaveReceipt {
            group_id: group.group_id,
            outcome: SaveOutcome::Stale,
            reject_reason: SaveRejectReason::None,
            revisions: Vec::new(),
        }));
        wait_for_signal(&f.node, &mut host, |signal| matches!(signal, LinkSignal::SaveDiscarded { .. }));
        assert!(f.node.wait_journal_drained(WAIT));
        assert!(f.conn.conn.accept_uni_timeout(Duration::from_millis(80)).is_err());
    }

    #[test]
    fn world_audit_events_cover_item_drop_trade_and_boss_kill() {
        use crate::character::live_world::{AuditBossKill, AuditTrade};

        let mut seat_a = seat_state(11, &[]);
        seat_a.character = "Alpha".into();
        let mut seat_b = seat_state(22, &[]);
        seat_b.character = "Beta;evil=\x01".into();

        let drop = AuditItemDrop {
            client: Some(0),
            item_guid: 77,
            code: 0x7269_6e20,
            class_id: 522,
            quality: 7,
            file_index: 122,
            item_level: 85,
            init_seed: 0x1122_3344,
            mod_seed: 0x5566_7788,
            gold_amount: 0,
        };
        let unattributed_drop = AuditItemDrop { client: None, gold_amount: 420, ..drop };
        let drain = AuditDrain {
            item_drops: vec![drop, unattributed_drop],
            trades: vec![AuditTrade {
                seat_a: 0,
                seat_b: 1,
                gold_a_to_b: 2_000,
                gold_b_to_a: 500,
                items_a_to_b: 2,
                items_b_to_a: 1,
                item_fingerprint: 0xdead_beef_cafe_babe,
            }],
            boss_kills: vec![AuditBossKill {
                killer_client: Some(1),
                victim_class_id: 243,
                victim_level: 87,
                boss_no: 23,
                is_prime_evil: true,
                is_superunique: false,
            }],
        };

        let events = world_audit_events(GAME, drain, |client| match client {
            0 => Some(&seat_a),
            1 => Some(&seat_b),
            _ => None,
        });
        assert_eq!(events.len(), 4);

        assert_eq!(events[0].kind, AuditEventKind::ItemDrop);
        assert_eq!((events[0].lease_id, events[0].account_ref, events[0].character.as_str()), (11, [11; 16], "Alpha"));
        assert_eq!(events[0].item_fingerprint, item_drop_fingerprint(&drop));
        assert_ne!(events[0].item_fingerprint, 0);
        assert_eq!(events[0].amount_delta, 0);
        assert_eq!(events[0].detail, b"code=72696e20;q=7;ilvl=85");

        assert_eq!(events[1].kind, AuditEventKind::ItemDrop);
        assert_eq!((events[1].lease_id, events[1].account_ref, events[1].character.as_str()), (0, [0; 16], ""));
        assert_eq!(events[1].amount_delta, 420);

        assert_eq!(events[2].kind, AuditEventKind::ItemTrade);
        assert_eq!((events[2].lease_id, events[2].character.as_str()), (11, "Alpha"));
        assert_eq!(events[2].item_fingerprint, 0xdead_beef_cafe_babe);
        assert_eq!(events[2].amount_delta, 1_500);
        assert_eq!(events[2].detail, b"peer=Betaevil;ab=2;ba=1;gab=2000;gba=500");

        assert_eq!(events[3].kind, AuditEventKind::BossKill);
        assert_eq!((events[3].lease_id, events[3].account_ref), (22, [22; 16]));
        assert_eq!(events[3].item_fingerprint, 243);
        assert_eq!(events[3].amount_delta, 87);
        assert_eq!(events[3].detail, b"cls=243;boss=23;pe=1;su=0");

        for event in &events {
            let mut copy = event.clone();
            copy.character = copy.character.chars().filter(|c| !c.is_control()).collect();
            let encoded = copy.encode_payload().unwrap();
            assert_eq!(AuditEvent::decode_payload(&encoded).unwrap(), copy);
        }
    }
}
