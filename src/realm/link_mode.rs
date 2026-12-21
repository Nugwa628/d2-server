//! The multi-node realm host: the ticket gate that admits seats the hub offered, and the world side of the
//! whole-game save-group barrier.

use std::{
    collections::{BTreeSet, VecDeque},
    sync::atomic::AtomicBool,
};

use d2_link::{
    LinkBundle,
    control::{CreateGameRequest, GameOpen},
    streams::{SaleBlock, SaveReason},
};
use d2_transport::ServerTrust;
use sha2::{Digest, Sha256};

use super::link_backend::{
    self as lb, AdmissionError, ExitReason, GameError, LinkBackend, LinkConfig, LinkSignal, LinkTarget, SeatImage,
    StageBError, TargetGame,
};
use super::*;
use crate::{
    multi_peer::{ClaimedSeat, LeaseRef, TakenLease, TicketAdmissionGate, TicketReject},
    realm_proof::{QuicAdmission, VerifiedLogin},
    shared_stash::StashImage,
};

use super::backend::SojCursor;

/// How long stage A waits for the hub's `SeatClaimAck`, the same bound as the take.
const CLAIM_TIMEOUT: Duration = Duration::from_millis(d2_link::TAKE_ACK_DEADLINE_MS as u64);
/// How long a clean shutdown waits for queued save groups to commit.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the shutdown drain looks at the link's signals while saves are outstanding.
const DRAIN_SLICE: Duration = Duration::from_millis(100);
/// How long the goodbye gets to reach the hub before the endpoint closes.
const GOODBYE_FLUSH: Duration = Duration::from_millis(1_500);
/// How long a hub answer to a Stone of Jordan enroll or poll may take on the control thread.
const SOJ_ANSWER_TIMEOUT: Duration = Duration::from_millis(250);
/// The most sale notices one poll answer turns into.
const SOJ_PAGE_LIMIT: u64 = 64;
/// The least time between two polls of one game's Stone of Jordan ledger.
const SOJ_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Event captures the barrier keeps while the hub's queue is full; departures and sales always stay.
const MAX_PENDING_EVENTS: usize = 4;
/// Resolved save groups the receipt book remembers for a registration that arrives late.
const RESOLVED_MEMORY: usize = 64;
/// The pause between submission retries of a departure the hub's queue could not take yet.
const PENDING_RETRY_PAUSE: Duration = Duration::from_millis(5);
/// `Reply.payload` of a refused `CreateGame`.
const CREATE_REFUSED: u8 = 1;

/// `CreateGameRequest.game_flags` and `GameOpen.game_flags`: bit 0 expansion, bit 1 hardcore, bit 2 ladder, bits 8..16 edition.
pub(super) const GAME_FLAG_EXPANSION: u32 = 1;
pub(super) const GAME_FLAG_HARDCORE: u32 = 1 << 1;
pub(super) const GAME_FLAG_LADDER: u32 = 1 << 2;
const GAME_FLAG_EDITION_SHIFT: u32 = 8;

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

pub(super) fn create_from_request(request: &CreateGameRequest) -> wire::Create {
    let flags = request.game_flags;
    let edition = (flags >> GAME_FLAG_EDITION_SHIFT) as u8;
    wire::Create {
        ladder: flags & GAME_FLAG_LADDER != 0,
        expansion: flags & GAME_FLAG_EXPANSION != 0,
        difficulty: request.difficulty,
        hardcore: flags & GAME_FLAG_HARDCORE != 0,
        edition: if edition == 0 { LiveGameSettings::default_edition(flags & GAME_FLAG_EXPANSION != 0) } else { edition },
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
    /// What the frame threads share, by `game_uid`, until the game closes.
    shared: BTreeMap<u64, Arc<LinkGameShared>>,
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

/// The ledger position of one game's Stone of Jordan sales on the hub.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SojProgress {
    since_seq: u64,
    sold: u64,
    epoch: u32,
    next_poll: Option<Instant>,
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
            edition_mask: EDITION_MASK_NATIVE,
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
            shared: BTreeMap::new(),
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

    /// Lets queued save groups commit before the node says goodbye, applying the link's signals meanwhile.
    pub(super) fn finish(&mut self) -> Shutdown {
        self.finish_within(DRAIN_TIMEOUT)
    }

    pub(super) fn finish_within(&mut self, timeout: Duration) -> Shutdown {
        self.pump_signals();
        if self.backend.exit_reason().is_some() {
            return Shutdown::Exited;
        }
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
            if left.is_zero() {
                break false;
            }
        };
        self.pump_signals();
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

    /// Follows a game the hub knows: its receipts reach `shared` until the game closes.
    pub(super) fn track(&mut self, game_uid: u64, shared: Arc<LinkGameShared>) {
        self.open.insert(game_uid);
        self.shared.insert(game_uid, shared);
        self.soj.entry(game_uid).or_default();
    }

    /// The frame thread of this game has ended: no receipt can matter to it any more.
    pub(super) fn untrack(&mut self, game_uid: u64) {
        self.unregister(game_uid);
        self.soj.remove(&game_uid);
        if let Some(shared) = self.shared.remove(&game_uid) {
            shared.fail_receipts();
        }
    }

    fn fail_all_receipts(&mut self) {
        for shared in self.shared.values() {
            shared.fail_receipts();
        }
    }

    /// Takes a link signal into account and says what the games must do about it.
    pub(super) fn apply(&mut self, signal: LinkSignal) -> SignalEffect {
        match signal {
            LinkSignal::GameAborted { game_uid, .. } => {
                if let Some(shared) = self.shared.get(&game_uid) {
                    shared.fail_receipts();
                }
                self.open.remove(&game_uid);
                self.unregister(game_uid);
                SignalEffect::HaltGame(game_uid)
            }
            LinkSignal::Fenced => {
                self.fail_all_receipts();
                self.clear();
                SignalEffect::HaltAll
            }
            LinkSignal::Exit(reason) => {
                self.exit = Some(LinkExit::from_reason(&reason));
                self.fail_all_receipts();
                self.clear();
                SignalEffect::Exit
            }
            LinkSignal::Drain { .. } => {
                self.draining = true;
                SignalEffect::None
            }
            LinkSignal::SeatLost { lease_id, .. } => SignalEffect::LoseSeat(lease_id),
            LinkSignal::SaveCommitted { game_uid, group_id } => {
                if let Some(shared) = self.shared.get(&game_uid) {
                    shared.on_save_committed(group_id);
                }
                SignalEffect::None
            }
            LinkSignal::SaveDiscarded { game_uid, group_id } => {
                if let Some(shared) = self.shared.get(&game_uid) {
                    shared.on_save_discarded(group_id);
                }
                SignalEffect::None
            }
            LinkSignal::GameClosed { game_uid } => {
                self.open.remove(&game_uid);
                SignalEffect::None
            }
            LinkSignal::Linked { .. }
            | LinkSignal::LinkLost
            | LinkSignal::GameOpened { .. }
            | LinkSignal::SeatReleased { .. }
            | LinkSignal::SeatTakeActive { .. } => SignalEffect::None,
        }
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

    pub(super) fn refuse_create(&self, request_id: u64) {
        let _ = self
            .backend
            .put_link_reply(request_id, d2_link::control::REQUEST_KIND_CREATE_GAME, vec![CREATE_REFUSED]);
    }

    /// The Stone of Jordan position of the hosted game `game_id` after its first player entered; never fails.
    pub(super) fn soj_enroll(&mut self, game_id: u16) -> SojCursor {
        let Some((game_uid, seat)) = self.soj_game(game_id) else {
            return SojCursor { sold: 0, epoch: 0 };
        };
        let progress = self.soj.entry(game_uid).or_default();
        if let Some((lease_id, lease_epoch)) = seat {
            match self.backend.soj_enroll_game(lease_id, lease_epoch, game_uid, 0, SOJ_ANSWER_TIMEOUT) {
                Ok(answer) => {
                    progress.since_seq = progress.since_seq.max(answer.seq);
                    progress.sold = progress.sold.max(answer.sold_total);
                }
                Err(error) => eprintln!("realm link Stone enroll failed: {error}"),
            }
        }
        progress.cursor()
    }

    /// The hosted game's `game_uid` and the lease its first seat holds.
    fn soj_game(&self, game_id: u16) -> Option<(u64, Option<(u64, u64)>)> {
        let game_uid = self.games.lock().ok()?.iter().find(|(_, meta)| meta.local_game_id == game_id).map(|(uid, _)| *uid)?;
        Some((game_uid, self.shared.get(&game_uid).and_then(|shared| shared.soj_seat())))
    }

    /// The new sale notices of `game_uid` since its last poll; a down link yields none and is tried again later.
    pub(super) fn soj_poll(&mut self, game_uid: u64, now: Instant) -> Vec<SojCursor> {
        let Some(progress) = self.soj.get_mut(&game_uid) else {
            return Vec::new();
        };
        if progress.next_poll.is_some_and(|due| now < due) || !self.backend.fence_guard() {
            return Vec::new();
        }
        progress.next_poll = Some(now + SOJ_POLL_INTERVAL);
        match self.backend.soj_poll_game(game_uid, progress.since_seq, SOJ_ANSWER_TIMEOUT) {
            Ok(answer) => progress.advance(answer.seq, answer.sold_total, answer.spawned),
            Err(_) => Vec::new(),
        }
    }
}

/// The edition bits (`1 << (edition - 1)`) of the native editions this node hosts: classic, expansion and Reign of the Warlock.
const EDITION_MASK_NATIVE: u16 = 0b111;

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

impl TicketAdmissionGate for LinkTicketGate {
    fn stage_a_claim(&self, raw_ticket: &[u8]) -> Result<ClaimedSeat, TicketReject> {
        if !self.link.fence_guard() {
            return Err(TicketReject::Lost);
        }
        let decoded = d2_tickets::DecodedTicket::decode(raw_ticket).map_err(|_| TicketReject::Invalid)?;
        let game_uid = decoded.body.game_uid;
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
        })
    }

    fn stage_b_verify(&self, claim: &ClaimedSeat, admission: &QuicAdmission) -> Result<(), TicketReject> {
        if !admission.login.allows_native_edition(claim.edition) {
            return Err(TicketReject::EntitlementMissing);
        }
        self.link
            .verify_stage_b(
                claim.lease_id,
                claim.lease_epoch,
                admission.manifest_digest,
                admission.login.user_hash,
                admission.login.entitlements,
                0,
            )
            .map_err(|error| reject_of_stage_b(&error))
    }

    fn take_seat(
        &self,
        claim: &ClaimedSeat,
        request: &JoinGame,
        login: &VerifiedLogin,
        manifest_digest: [u8; 32],
    ) -> Result<LeaseRef, TicketReject> {
        if !names_character(&request.client_name, &claim.character) {
            return Err(TicketReject::WrongCharacter);
        }
        if request.game_id != claim.local_game_id {
            return Err(TicketReject::WrongGame);
        }
        self.link
            .take_seat(claim.lease_id, claim.lease_epoch, login.user_hash, login.entitlements, manifest_digest)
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
    /// The last image handed to the hub (or offered by it): the next capture is dirty when it differs.
    last_char: Vec<u8>,
    checksum: u32,
    last_stash: Option<Vec<u8>>,
    /// The world has admitted the player, so its state can be sealed.
    live: bool,
}

/// A whole-game capture the hub's queue could not take yet, with everything that must not be lost.
pub(super) struct PendingCapture {
    reason: SaveReason,
    sealed: Vec<Sealed>,
    /// The leaving seat's lease: its final image stays here until the hub accepts it.
    depart: Option<u64>,
}

impl PendingCapture {
    fn fail(self) {
        self.sealed.into_iter().for_each(Sealed::fail);
    }
}

/// The save-group barrier of one link game: what the frame thread knows of the hub's view of its seats.
pub(super) struct LinkBarrier {
    pub(super) link: LinkBackend,
    pub(super) game_uid: u64,
    pub(super) shared: Arc<LinkGameShared>,
    pub(super) seats: [Option<LinkSeat>; MAX_REALM_SEATS],
    /// Captures the link refused for a full queue, oldest first.
    pending_captures: VecDeque<PendingCapture>,
    /// A capture whose sealing failed: the next barrier seals again.
    retry_seal: Option<SaveReason>,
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
            pending_captures: VecDeque::new(),
            retry_seal: None,
        }
    }
}

/// What the frame thread does after a capture attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Submit {
    Done,
    /// The link fenced: the game stops and saves nothing more.
    Stop,
}

/// How one attempt to hand a capture to the link ended.
enum Attempt {
    Accepted,
    /// The hub's queue is full: keep the capture and try again.
    Busy,
    Fenced,
    /// Nothing to send any more: the game or the leaving seat is gone from the link.
    Void,
    /// The images did not fit the hub's seats and cannot be sent as they are.
    Refused(GameError),
}

impl LinkBarrier {
    fn halted(&self) -> bool {
        !self.link.fence_guard() || self.shared.is_aborted()
    }

    /// One whole-game capture of `sealed`; a dirty-only capture is skipped when nothing changed.
    pub(super) fn submit(&mut self, reason: SaveReason, sealed: Vec<Sealed>, depart: Option<u64>, dirty_only: bool) -> Submit {
        if self.halted() {
            sealed.into_iter().for_each(Sealed::fail);
            self.halt_pending();
            return Submit::Done;
        }
        if dirty_only && !sealed.iter().any(|s| s.dirty) {
            return self.drain_pending();
        }
        // A periodic capture behind a stuck one adds nothing: the next one carries more.
        if reason == SaveReason::Periodic && !self.pending_captures.is_empty() {
            return self.drain_pending();
        }
        let capture = PendingCapture { reason, sealed, depart };
        if !self.pending_captures.is_empty() {
            self.retain(capture);
            return self.drain_pending();
        }
        self.send_or_retain(capture)
    }

    fn send_or_retain(&mut self, mut capture: PendingCapture) -> Submit {
        match self.attempt(&mut capture, false) {
            Attempt::Accepted | Attempt::Void => Submit::Done,
            Attempt::Busy => {
                self.retain(capture);
                Submit::Done
            }
            Attempt::Fenced => {
                capture.fail();
                self.halt_pending();
                Submit::Stop
            }
            Attempt::Refused(error) => {
                self.refused(capture, &error);
                Submit::Done
            }
        }
    }

    /// Keeps a refused capture for the next barrier: departures and sales always, other events up to a bound.
    fn retain(&mut self, capture: PendingCapture) {
        let must_keep = capture.depart.is_some() || capture.sealed.iter().any(|s| s.sale.is_some());
        let events = self.pending_captures.iter().filter(|c| c.depart.is_none()).count();
        if capture.reason == SaveReason::Periodic || (!must_keep && events >= MAX_PENDING_EVENTS) {
            return;
        }
        self.pending_captures.push_back(capture);
    }

    /// A capture the hub cannot take as it is: its handles fail, and a departure that can never be retried aborts the game.
    fn refused(&mut self, capture: PendingCapture, error: &GameError) {
        eprintln!("realm link capture refused: {error}");
        if capture.depart.is_some() {
            self.link.abort_game(self.game_uid, "departure capture refused");
            self.shared.abort();
        }
        capture.fail();
    }

    /// Hands the pending captures to the link in order, stopping at the first one the queue cannot take.
    pub(super) fn drain_pending(&mut self) -> Submit {
        while let Some(mut head) = self.pending_captures.pop_front() {
            if self.halted() {
                head.fail();
                self.halt_pending();
                return Submit::Done;
            }
            match self.attempt(&mut head, true) {
                Attempt::Accepted | Attempt::Void => {}
                Attempt::Busy => {
                    self.pending_captures.push_front(head);
                    return Submit::Done;
                }
                Attempt::Fenced => {
                    head.fail();
                    self.halt_pending();
                    return Submit::Stop;
                }
                Attempt::Refused(error) => self.refused(head, &error),
            }
        }
        Submit::Done
    }

    /// The link is fenced or the game aborted: nothing pending will ever be sent.
    fn halt_pending(&mut self) {
        self.pending_captures.drain(..).for_each(PendingCapture::fail);
    }

    /// Whether a capture is still waiting for the hub's queue.
    pub(super) fn has_pending(&self) -> bool {
        !self.pending_captures.is_empty()
    }

    /// Keeps handing over the pending captures until the hub took them all; a deadline abort leaves no ghost lease.
    pub(super) fn finish_pending(&mut self, deadline: Duration) {
        let until = Instant::now() + deadline;
        while self.has_pending() {
            if self.drain_pending() == Submit::Stop || !self.has_pending() {
                return;
            }
            if Instant::now() >= until {
                eprintln!("realm link: a queued capture was not accepted in time; aborting game {}", self.game_uid);
                self.link.abort_game(self.game_uid, "pending capture not accepted before shutdown");
                self.shared.abort();
                self.halt_pending();
                return;
            }
            thread::sleep(PENDING_RETRY_PAUSE);
        }
    }

    /// Gives up the whole game on the link after a capture that can never be completed.
    pub(super) fn abort_game(&mut self, reason: &str) {
        self.link.capture_failed(self.game_uid);
        self.link.abort_game(self.game_uid, reason);
        self.shared.abort();
        self.halt_pending();
    }

    /// Rolls a seat back whose attachment could not be completed on this side.
    pub(super) fn rollback_attach(&mut self) {
        self.link.abort_game(self.game_uid, "post-attach installation failed");
        self.shared.abort();
        self.halt_pending();
    }

    fn attempt(&mut self, capture: &mut PendingCapture, refill: bool) -> Attempt {
        let Some(view) = self.link.game_view(self.game_uid) else {
            return Attempt::Void;
        };
        let required: Vec<u64> = view.seats.iter().filter(|s| s.pending_final.is_none()).map(|s| s.lease_id).collect();
        if required.is_empty() || capture.depart.is_some_and(|lease| !required.contains(&lease)) {
            return Attempt::Void;
        }
        capture.sealed.retain(|s| required.contains(&s.lease_id));
        for lease in &required {
            if capture.sealed.iter().any(|s| s.lease_id == *lease) {
                continue;
            }
            // A seat that attached while the capture waited is sealed at its last handed-over image.
            let baseline = refill.then(|| self.seats.iter().flatten().find(|seat| seat.lease_id == *lease)).flatten();
            match baseline {
                Some(seat) => capture.sealed.push(Sealed::unchanged(seat)),
                None => {
                    self.link.capture_failed(self.game_uid);
                    return Attempt::Void;
                }
            }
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
            Err(GameError::UnknownGame | GameError::NoSeats | GameError::UnknownSeat) => Attempt::Void,
            Err(error) => Attempt::Refused(error),
        }
    }

    /// The link queued the group: its images are the next baseline and its handles wait for the hub's receipt.
    fn accepted(&mut self, group_id: [u8; 16], capture: &mut PendingCapture) {
        let mut receipts = Vec::new();
        for s in std::mem::take(&mut capture.sealed) {
            if let Some(seat) = self.seats.iter_mut().flatten().find(|seat| seat.lease_id == s.lease_id) {
                seat.last_char = s.char_image.clone();
                seat.checksum = s.checksum;
                seat.last_stash = s.stash.clone();
            }
            receipts.extend(s.stash_handle.map(Receipt::Stash));
            receipts.extend(s.sale.map(|(_, handle)| Receipt::Sale(handle)));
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
        let (Some(login), Some(taken)) = (login, lease.as_ref()) else {
            return Ok(RealmClaim::Rejected);
        };
        let seat = taken.lease();
        let lease_epoch = seat.lease_epoch;
        if request.game_id != self.game_id
            || self.promotion.is_sealed()
            || self.stop.is_requested()
            || !game.link.fence_guard()
            || game.shared.is_aborted()
            || seat.game_uid != game.game_uid
            || seat.local_game_id != self.game_id
            || !names_character(&request.client_name, &seat.character)
            || !login.allows_native_edition(self.game_edition)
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
        let attached = lease.take().map(TakenLease::into_attached).expect("checked above");
        let checksum = match &claim.application {
            Admission::Classic(_) => crate::character::RealmSaveImage::loaded_checksum(&record.char_image),
            Admission::Native(_) => 0,
        };
        let seat_state = LinkSeat {
            lease_id: attached.lease_id,
            lease_epoch,
            last_char: record.char_image,
            checksum,
            last_stash: record.stash.map(|(_, _, bytes)| bytes),
            live: false,
        };
        let verified_entitlements = Some(login.entitlements);
        let claimed = match self.install_claim(index, connection, claim, verified_entitlements, now, account_slot, unit_id) {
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
            && let Some(Some(seat)) = self.link.as_mut().map(|game| &mut game.seats[index])
        {
            seat.live = live;
        }
    }

    pub(super) fn link_retire(&mut self, peer: Peer) {
        if let Ok(index) = seat_index(peer.identity)
            && let Some(game) = self.link.as_mut()
        {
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
        let mut peers = Vec::new();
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

    /// Seals one seat: its live state at this barrier, or its baseline while the world has not admitted it.
    fn link_seal(&mut self, index: usize, refresh: bool) -> io::Result<Sealed> {
        let Some(game) = self.link.as_ref() else {
            return Err(io::Error::other("not a link game"));
        };
        let Some(seat) = game.seats[index].as_ref() else {
            return Err(io::Error::other("no link seat"));
        };
        let unchanged = Sealed::unchanged(seat);
        let Some(character) = self.attached[index].as_mut().filter(|_| seat.live) else {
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
        Ok(Sealed {
            lease_id: seat.lease_id,
            char_image,
            checksum,
            stash,
            stash_handle,
            sale: None,
            dirty: char_dirty || stash_dirty,
        })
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

    /// A capture that can never complete (a departure): the game is given up so the hub holds no ghost lease.
    fn link_abort_game(&mut self, why: &str) {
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
        let sealed = self.link_seal_others(Some(index)).and_then(|mut sealed| {
            let mut own = self.link_seal(index, false)?;
            own.sale = Some((block, handle));
            sealed.push(own);
            Ok(sealed)
        });
        match sealed {
            Ok(sealed) => self.link_submit(SaveReason::Sale, sealed, None, false),
            Err(error) => {
                // A sale cannot be sealed again later: dropping its handle makes the seller reload.
                eprintln!("realm link sale capture failed: {error}");
                self.link_capture_failed();
                Ok(())
            }
        }
    }

    /// The periodic frame hook: pending captures first, then a retried sealing, else a dirty-only capture on the cadence.
    pub(super) fn link_checkpoint(&mut self, ordinary: bool) -> io::Result<()> {
        if self.link_halted() {
            return Ok(());
        }
        if self.link.as_mut().is_some_and(|game| game.barrier.drain_pending() == Submit::Stop) {
            self.stop.request_stop();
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
        let sealed = match survivors {
            Some(sealed) => Ok(sealed),
            None => self.link_seal_others(Some(index)),
        }
        .and_then(|mut sealed| {
            sealed.push(self.link_seal_leaver(leaver, index)?);
            Ok(sealed)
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

    /// The frame thread is ending: a departure the hub's queue refused is handed over before the thread exits.
    pub(super) fn link_finish(&mut self) {
        if let Some(game) = self.link.as_mut() {
            game.barrier.finish_pending(DRAIN_TIMEOUT);
        }
    }
}

#[cfg(test)]
mod tests {
    use d2_link::{
        SaveGroup, SeatRecord,
        control::{
            ControlFrame, SaveOutcome, SaveReceipt, SaveRejectReason, SeatClaimVerdict, SeatOffer, SeatTakeVerdict,
        },
    };
    use d2_tickets::{
        TICKET_TTL_MS, TicketBody, encode_character_name, encode_node_id, identity_ref_from_user_hash, nonce_hash,
    };
    use d2_transport::quic::{Identity, LINK_SUPERSEDED_ERROR_CODE};

    use super::super::link_backend::live_tests::{
        GAME, Hub, HubConn, MANIFEST, USER_HASH, WAIT, hub_for, sha, signer, start_node, unix_ms, wait_unfenced,
    };
    use super::*;

    struct Fixture {
        _hub: Hub,
        conn: HubConn,
        node: LinkBackend,
        identity: Identity,
        gate: LinkTicketGate,
        games: HostedGames,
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
        let identity = Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
        let hub = hub_for(&identity);
        let node = start_node(&hub, &identity);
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
            requires_stash: false,
            ticket_nonce_hash: nonce_hash(&nonce),
        }));
        let image = vec![lease as u8; 32];
        let record = SeatRecord {
            lease_id: lease,
            lease_epoch: 1,
            game_uid,
            char_rev: 10,
            char_sha256: sha(&image),
            char_image: image,
            stash: None,
        };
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
            login: VerifiedLogin { entitlements, user_hash },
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
        let claimed = claim(f, ticket);
        f.gate.stage_b_verify(&claimed, &admission(USER_HASH, 0, MANIFEST)).unwrap();
        let gate = LinkTicketGate::new(f.node.clone(), Arc::clone(&f.games));
        let (taken, request) = (claimed.clone(), join(character, 1));
        let taking = std::thread::spawn(move || gate.take_seat(&taken, &request, &login(), MANIFEST));
        let ControlFrame::SeatTake { lease_id, lease_epoch, attempt_id, .. } = f.conn.next() else {
            panic!("no take")
        };
        f.conn.send(&ControlFrame::SeatTakeAck {
            lease_id,
            lease_epoch,
            attempt_id,
            verdict: SeatTakeVerdict::Active,
        });
        taking.join().unwrap().unwrap();
        f.node.attach_seat(GAME, lease, 1).unwrap();
        claimed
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
            f.gate.take_seat(&claimed, &join("Other", 1), &login(), MANIFEST),
            Err(TicketReject::WrongCharacter)
        );
        assert_eq!(
            f.gate.take_seat(&claimed, &join("hero", 2), &login(), MANIFEST),
            Err(TicketReject::WrongGame)
        );
        let gate = LinkTicketGate::new(f.node.clone(), Arc::clone(&f.games));
        let (taken, request) = (claimed.clone(), join("hero", 1));
        let taking = std::thread::spawn(move || gate.take_seat(&taken, &request, &login(), MANIFEST));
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
        }
    }

    fn seat_state(lease_id: u64, image: &[u8]) -> LinkSeat {
        LinkSeat { lease_id, lease_epoch: 1, last_char: image.to_vec(), checksum: 0, last_stash: None, live: true }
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
        let mut stream = f.conn.conn.accept_uni_timeout(WAIT).unwrap();
        let bytes = stream.read_to_end(d2_link::MAX_SAVE_GROUP_LEN, WAIT).unwrap();
        SaveGroup::decode(&bytes, |_| Ok(false)).unwrap()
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
            for signal in node.wait_signals(Duration::from_millis(200)) {
                let hit = wanted(&signal);
                host.apply(signal);
                if hit {
                    return;
                }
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

    #[test]
    fn a_departure_the_full_queue_refuses_is_kept_and_commits_final_once_a_slot_frees() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        fill_queue(&mut barrier);

        // Seat 1 leaves while all eight slots are taken: its final image waits in the barrier.
        let stash = StashImage::probe(1);
        let mut leaver = sealed(1, &[0xAA; 32], true);
        leaver.stash_handle = Some(stash.clone());
        let leave = vec![leaver, sealed(2, &[2; 32], false)];
        assert_eq!(barrier.submit(SaveReason::Leave, leave, Some(1), false), Submit::Done);
        assert!(barrier.has_pending(), "the departure capture must not be lost");
        let view = f.node.game_view(GAME).unwrap();
        assert_eq!(view.queued, 8);
        assert!(view.seats.iter().all(|seat| seat.pending_final.is_none()), "the hub still counts the seat attached");
        // A periodic capture behind the stuck departure adds nothing.
        let both = vec![sealed(1, &[1; 32], true), sealed(2, &[2; 32], true)];
        assert_eq!(barrier.submit(SaveReason::Periodic, both, None, true), Submit::Done);
        assert_eq!(barrier.pending_captures.len(), 1);

        // Each committed group frees a slot; the departure goes in at the first barrier after that.
        let final_group = loop {
            let group = next_group(&mut f);
            if group.reason == SaveReason::Leave {
                break group;
            }
            commit_group(&mut f, &mut host, group.group_id);
            barrier.drain_pending();
        };
        assert!(!barrier.has_pending());
        let finals: Vec<_> = final_group.seats.iter().map(|seat| (seat.lease_id, seat.is_final, seat.char_image[0])).collect();
        assert_eq!(finals, [(1, true, 0xAA), (2, false, 2)]);
        assert_eq!(stash.outcome(), (false, false), "queued is not durable");
    }

    #[test]
    fn a_departure_that_never_gets_a_slot_aborts_the_game_and_fails_its_handles() {
        let mut f = linked();
        let mut barrier = two_seat_barrier(&mut f);
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        host.track(GAME, Arc::clone(&barrier.shared));
        fill_queue(&mut barrier);
        let stash = StashImage::probe(1);
        let mut leaver = sealed(1, &[0xAA; 32], true);
        leaver.stash_handle = Some(stash.clone());
        barrier.submit(SaveReason::Shutdown, vec![leaver, sealed(2, &[2; 32], false)], Some(1), false);
        assert!(barrier.has_pending());

        barrier.finish_pending(Duration::ZERO);
        assert!(!barrier.has_pending());
        assert!(barrier.shared.is_aborted());
        assert_eq!(f.node.game_view(GAME), None, "no ghost lease stays attached on the link");
        assert_eq!(stash.outcome(), (false, true));
        wait_for_signal(&f.node, &mut host, |signal| {
            matches!(signal, LinkSignal::GameAborted { reason: lb::GameAbortReason::Local(_), .. })
        });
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

    #[test]
    fn a_linked_game_enrolls_and_polls_the_hubs_stone_ledger() {
        let mut f = linked();
        let mut host = LinkHost::new(f.node.clone(), Arc::clone(&f.games));
        let shared = Arc::new(LinkGameShared::default());
        shared.note_seat(5, 1);
        host.track(GAME, shared);

        let hub = std::thread::scope(|scope| {
            let enrolling = scope.spawn(|| host.soj_enroll(1));
            assert!(matches!(f.conn.next(), ControlFrame::SojEnroll { lease_id: 5, lease_epoch: 1, game_uid: GAME, count: 0 }));
            f.conn.send(&ControlFrame::SojAnswer { game_uid: GAME, seq: 3, sold_total: 2, spawned: false });
            enrolling.join().unwrap()
        });
        assert_eq!(hub, SojCursor { sold: 2, epoch: 0 });

        let page = std::thread::scope(|scope| {
            let polling = scope.spawn(|| host.soj_poll(GAME, Instant::now()));
            assert!(matches!(f.conn.next(), ControlFrame::SojPoll { game_uid: GAME, since_seq: 3 }));
            f.conn.send(&ControlFrame::SojAnswer { game_uid: GAME, seq: 4, sold_total: 3, spawned: true });
            polling.join().unwrap()
        });
        assert_eq!(page, [SojCursor { sold: 3, epoch: 1 }]);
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
            game_count: NonZeroU16::MIN,
            labels: String::new(),
            exit_after: None,
            exit_on_input_end: false,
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
        }
    }
}
