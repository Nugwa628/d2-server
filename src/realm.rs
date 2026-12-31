use std::{
    collections::BTreeMap,
    fmt,
    io,
    net::{IpAddr, SocketAddr, SocketAddrV4, TcpListener},
    num::{NonZeroU16, NonZeroU32, NonZeroUsize},
    ops::RangeInclusive,
    path::PathBuf,
    str::FromStr,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::{
    RuntimeProfile,
    data_source::DataRoot,
    dev_menu_accounts::DevMenuAccounts,
    host::StopHandle,
    multi_peer::{
        self, AuthorizedPeer, ConnectionId, MAX_REALM_SEATS, MultiPeerApplication, Peer,
        PeerIdentity, PeerInput, PeerReply, RealmClaim,
    },
    session::{
        Application, ApplicationLoad, JoinTicket, RealmCatalogue, RealmFrameWindow,
        RealmSessionClaim, run_realm_once_with_game_clock_and_catalogue,
    },
    tick::FRAME_MILLIS,
    transport::Compression,
};
use d2_gs::{d2gs_messages::{ClientMessage, ServerMessage, c2s::JoinGame, s2c}};
use d2_realm::control::GsRecord;
use d2_transport::{PeerListener, TransportPolicy};

use crate::{
    admission::{Admission, RealmSaveImage, Tables},
    character::{PreparedCharacterTables, live_world::{LiveData, LiveWorld}, native_load::NativeTables},
};

#[cfg(test)]
use crate::tick::TickGate;

mod backend;
mod catalogue;
#[cfg(feature = "quic")]
pub(crate) mod link_backend;
#[cfg(feature = "quic")]
mod link_mode;
mod live_pool;
mod membership;
mod pool;
mod soj;
mod store;
mod wire;

use backend::{LoadedCharacter, RealmBackend, RespRealmBackend, SaveOutcome};
use catalogue::Catalogue;
use membership::{Event, Ledger, Member};
use wire::{DecodedRequest, Join, Request, RequestKind};

/// The admission probe's game slots.
pub const MAX_GAME_SLOTS: usize = 2;
pub use live_pool::MAX_LIVE_GAME_SLOTS;

const MAX_GAME_ID: u16 = u16::MAX - 1;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const VOUCH_LIFETIME: Duration = Duration::from_secs(60);
const INITIAL_EMPTY_CREATE_MILLIS: u32 = 300_000;
const CONTROL_POLL: Duration = Duration::from_millis(20);
const REQUESTS_PER_PASS: usize = 8;
const SUCCESS: u32 = 0;
const REFUSED: u32 = 1;
const SERVER_FULL: u32 = 3;
pub(crate) const SEAT_IDENTITIES: [PeerIdentity; MAX_REALM_SEATS] = [
    PeerIdentity(1),
    PeerIdentity(2),
    PeerIdentity(3),
    PeerIdentity(4),
    PeerIdentity(5),
    PeerIdentity(6),
    PeerIdentity(7),
    PeerIdentity(8),
];
// Each unreleased seat may post one attachment, periodic checkpoint, stash save,
// death save, final save, and retirement.
const LIFECYCLE_EVENTS_PER_SEAT: usize = 6;

/// Lifetime game creation limit for a realm host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameCount {
    Limited(NonZeroU16),
    Unlimited,
}

impl GameCount {
    pub const fn limited(count: NonZeroU16) -> Self {
        Self::Limited(count)
    }
}

impl fmt::Display for GameCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Limited(count) => write!(f, "{count}"),
            Self::Unlimited => f.write_str("unlimited"),
        }
    }
}

impl FromStr for GameCount {
    type Err = io::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.eq_ignore_ascii_case("unlimited") {
            return Ok(Self::Unlimited);
        }
        match value.parse::<u16>() {
            Ok(0) => Ok(Self::Unlimited),
            Ok(count @ 1..=MAX_GAME_ID) => Ok(Self::Limited(
                NonZeroU16::new(count).expect("nonzero u16"),
            )),
            _ => Err(invalid_input(
                "--game-count requires 1..=65534, 0, or unlimited",
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GameIdPool {
    Limited(RangeInclusive<u16>),
    Unlimited { start: u16, next: u16 },
}

impl GameIdPool {
    pub(crate) fn new(first: u16, count: GameCount) -> io::Result<(Self, RangeInclusive<u16>)> {
        if matches!(first, 0 | u16::MAX) {
            return Err(invalid_input("realm game ID range must stay in 1..=65534"));
        }
        match count {
            GameCount::Limited(count) => {
                let last = last_game_id(first, count)?;
                Ok((Self::Limited(first..=last), first..=last))
            }
            GameCount::Unlimited => Ok((
                Self::Unlimited {
                    start: first,
                    next: first,
                },
                first..=MAX_GAME_ID,
            )),
        }
    }

    pub(crate) fn allocate(&mut self, is_active: impl Fn(u16) -> bool) -> Option<u16> {
        match self {
            Self::Limited(range) => range.next(),
            Self::Unlimited { start, next } => {
                let (allocated, following) = find_available_game_id(*start, *next, is_active)?;
                *next = following;
                Some(allocated)
            }
        }
    }

    pub(crate) fn has_available(&self, is_active: impl Fn(u16) -> bool) -> bool {
        match self {
            Self::Limited(range) => !range.is_empty(),
            Self::Unlimited { start, next } => {
                find_available_game_id(*start, *next, is_active).is_some()
            }
        }
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        match self {
            Self::Limited(range) => range.is_empty(),
            Self::Unlimited { .. } => false,
        }
    }
}

fn find_available_game_id(
    start: u16,
    next: u16,
    is_active: impl Fn(u16) -> bool,
) -> Option<(u16, u16)> {
    let mut candidate = next;
    let total = usize::from(MAX_GAME_ID - start) + 1;
    for _ in 0..total {
        let following = if candidate == MAX_GAME_ID {
            start
        } else {
            candidate + 1
        };
        if !is_active(candidate) {
            return Some((candidate, following));
        }
        candidate = following;
    }
    None
}

pub struct Config {
    /// `--data-dir` and `--data`: the installed data every world of this host loads.
    pub data_root: DataRoot,
    pub runtime_profile: RuntimeProfile,
    /// The realm store; a link-mode host (`link_bundle`) talks to the hub instead and has none.
    pub store_addr: Option<SocketAddr>,
    pub listen: SocketAddr,
    pub transport: Transport,
    pub gsid: u32,
    pub game_id: u16,
    pub game_count: GameCount,
    pub labels: String,
    pub exit_after: Option<Duration>,
    /// Stop orderly once standard input reaches its end (the supervisor closed it).
    pub exit_on_input_end: bool,
    /// Exit cleanly once the hub requests drain and all active games have ended.
    pub exit_on_drain: bool,
    /// A link-mode host takes seats of 1.14d clients and says so to the hub.
    pub classic_seats: bool,
    pub seats: usize,
    pub game_slots: usize,
    pub compression: Compression,
    pub write_saves: bool,
    pub public_d2gs_games: BTreeMap<u16, String>,
    /// `--live-world`: each game runs the generated Act I world (`character::live_world`).
    pub live_world: bool,
    /// `--game-seed` fixes the live world's seed. `None` uses the clock.
    pub game_seed: Option<u32>,
    /// Sales per realm walk. Absent keeps the realm's vendor trigger disabled.
    pub soj_threshold: Option<NonZeroU32>,
    /// Frames between periodic saves of every seat.
    pub periodic_save_frames: NonZeroU32,
    /// `--link-bundle`: the multi-node `d2-node/1` link to the hub replaces the realm store.
    pub link_bundle: Option<PathBuf>,
    /// `--dev-menu-accounts`: gateway-vouched accounts with the developer menu on a non-link realm; empty grants none.
    pub dev_menu_accounts: Vec<String>,
}

/// The periodic save cadence of a link-mode host: a whole-game group about every 60 seconds.
pub const LINK_PERIODIC_SAVE_FRAMES: NonZeroU32 = NonZeroU32::new(1_500).unwrap();

impl Config {
    /// The periodic save cadence of single-host realms.
    pub const DEFAULT_PERIODIC_SAVE_FRAMES: NonZeroU32 = NonZeroU32::new(multi_peer::PERIODIC_SAVE_FRAMES).unwrap();

    /// Phase 1 of `--quic-only` talks to the realm store only over loopback; link mode has no store.
    pub fn check_quic_store(&self) -> io::Result<()> {
        match (self.link_bundle.is_some(), self.store_addr) {
            (true, Some(_)) => Err(invalid_input("--link-bundle cannot be combined with --store")),
            (true, None) => Ok(()),
            (false, None) => Err(invalid_input("a realm host needs a --store address")),
            (false, Some(store)) => {
                if matches!(self.transport, Transport::QuicOnly(_)) && !store.ip().to_canonical().is_loopback() {
                    return Err(invalid_input("--quic-only requires a loopback --store address"));
                }
                Ok(())
            }
        }
    }
}

/// How `serve-realm` accepts players.
pub enum Transport {
    /// The classic TCP game listener; `advertised` is the IPv4 endpoint the realm hands out.
    Tcp { advertised: Option<SocketAddrV4> },
    /// QUIC only: no TCP game listener is ever bound.
    QuicOnly(QuicConfig),
}

impl Transport {
    pub fn policy(&self) -> TransportPolicy {
        match self {
            Self::Tcp { .. } => TransportPolicy::Tcp,
            Self::QuicOnly(_) => TransportPolicy::QuicOnly,
        }
    }
}

pub struct QuicConfig {
    /// `<base>.crt` and `<base>.key`, created on first use: the node keeps one fingerprint across restarts.
    pub identity: PathBuf,
    pub threads: Option<NonZeroUsize>,
    #[cfg(feature = "quic")]
    pub congestion: d2_transport::quic::CongestionControl,
    /// The operator's allow-list of dial addresses (at most four); empty publishes the bound address.
    pub advertise: Vec<Advertise>,
}

/// One `--advertise` value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advertise {
    Endpoint(SocketAddr),
    /// A host that takes the bound port.
    Host(IpAddr),
}

struct Vouch<A> {
    identity: RealmIdentity,
    saved: LoadedSave,
    ticket: JoinTicket,
    application: A,
    expires: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RealmIdentity {
    account: String,
    character: String,
}

#[derive(Clone, PartialEq, Eq)]
struct SaveFence {
    identity: RealmIdentity,
    revision: u64,
}

struct LoadedSave {
    revision: u64,
    baseline: Option<Vec<u8>>,
}

struct ClaimedCharacter<A> {
    ticket: JoinTicket,
    application: A,
    fence: SaveFence,
    baseline: Option<Vec<u8>>,
}

impl RealmIdentity {
    fn member(self, peer: Peer, application: &Admission) -> Member {
        let (class, level) = application.saved_class_and_level();
        Member {
            peer,
            account: self.account,
            character: self.character,
            class: u32::from(class),
            level: u32::from(level),
        }
    }
}

enum Seat<A> {
    Unissued,
    Pending(Vouch<A>),
    Attached {
        fence: SaveFence,
        connection: ConnectionId,
        terminal_save_seen: bool,
    },
    Closed,
}

struct SeatBank<A> {
    slots: [Seat<A>; MAX_REALM_SEATS],
    capacity: usize,
    identity_offset: usize,
    closed: bool,
    initial_frame_window: Arc<InitialFrameWindow>,
}

#[derive(Default)]
struct EmptyGameAge {
    since_tick: u32,
}

#[derive(Default)]
struct InitialFrameWindow(AtomicU8);

#[cfg(test)]
#[derive(Default)]
struct InitialFrameClock {
    gate: TickGate,
    frame: u32,
    last_dispatch: u32,
    vacancy: EmptyGameAge,
}

struct AnnouncedRealmFrames {
    age: Option<u32>,
    checkpoint: bool,
    last_vacancy_dispatch: u32,
    vacancy: EmptyGameAge,
    /// Frames between periodic checkpoints.
    period: u32,
}

impl Default for AnnouncedRealmFrames {
    fn default() -> Self {
        Self::every(Config::DEFAULT_PERIODIC_SAVE_FRAMES)
    }
}

#[derive(Clone, Copy)]
struct OfferSlot {
    index: usize,
    refresh: bool,
}

struct PreparedOffer {
    slot: OfferSlot,
    ticket: JoinTicket,
    application: Admission,
    saved: LoadedSave,
}

struct ControlSeats<'a> {
    bank: &'a Mutex<SeatBank<Admission>>,
    lifecycle: &'a Receiver<Lifecycle>,
    promotion: Option<&'a PromotionGate>,
}

/// The orderly host stop: `--exit-after`, `--exit-on-input-end`, and OS signals.
#[derive(Clone, Copy, Default)]
pub(crate) struct StopAt<'a> {
    at: Option<Instant>,
    input_end: Option<&'static AtomicBool>,
    stop: Option<&'a StopHandle>,
}

impl StopAt<'_> {
    pub(crate) fn due(self, now: Instant) -> bool {
        self.at.is_some_and(|end| now >= end)
            || self.input_end.is_some_and(|ended| ended.load(Ordering::Acquire))
            || self.stop.is_some_and(StopHandle::is_requested)
    }
}

/// Drain standard input on a detached thread and flag its end (or a read error).
fn watch_input_end() -> io::Result<&'static AtomicBool> {
    static ENDED: AtomicBool = AtomicBool::new(false);
    thread::Builder::new()
        .name("d2r-realm-input-end".into())
        .spawn(|| {
            let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
            ENDED.store(true, Ordering::Release);
        })?;
    Ok(&ENDED)
}

#[derive(Default)]
struct PromotionGate(AtomicBool);

impl PromotionGate {
    fn is_sealed(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn seal(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Order the start of a successful ACK against closing the game.
    fn begin_ack(&self) -> bool {
        self.0
            .compare_exchange(false, false, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

enum Lifecycle {
    Attached {
        member: Member,
        at: Instant,
        committed: Option<CommittedSave>,
        verified_entitlements: Option<u32>,
    },
    Save(CapturedSave),
    Death(CapturedSave),
    Stash(CapturedSave),
    // Keep the conditional sweep in the departing seat's one terminal event.
    Cleanup(CapturedSave, Vec<CapturedSave>),
    // Only a successful atomic commit sends the receipt. A dropped sender also
    // covers early returns, failed offers and a closed controller.
    Sale(CapturedSave, soj::Contribution, SyncSender<()>),
    SojOccupied(soj::Occupied),
    Retired(Peer),
}

struct CaptureSaves {
    peer: Peer,
    fence: SaveFence,
    checkpoint_pending: Arc<AtomicBool>,
    death_pending: Arc<AtomicBool>,
}

struct CheckpointPermit(Arc<AtomicBool>);

enum SaveKind {
    Stash,
    Terminal,
    Periodic,
    Death,
    Cleanup,
    Sale(soj::Contribution, SyncSender<()>),
}

struct CapturedSave {
    peer: Peer,
    fence: SaveFence,
    image: RealmSaveImage,
    at: SystemTime,
    checkpoint: Option<CheckpointPermit>,
}

struct CommittedSave {
    peer: Peer,
    stash: Option<backend::LoadedStash>,
    fence: SaveFence,
    /// The revision and blob of the last confirmed write fence the next store request.
    revision: u64,
    stored: Vec<u8>,
    /// Compare new saves with the last image submitted, even if the write failed.
    cached: Vec<u8>,
    // The normalized hash the realm writer caches per client. It is seeded from the
    // delivered save and set before each database write.
    checksum: u32,
}

enum CommitResult {
    Skipped,
    ImageError(io::Error),
    Stored(u64),
    Stale,
    StoreError(io::Error),
}

impl CommitResult {
    fn delivered(&self) -> bool {
        matches!(self, Self::Stored(_) | Self::Stale | Self::StoreError(_))
    }
}

struct SingleRealmApplication {
    application: Admission,
    lifecycle: SyncSender<Lifecycle>,
    saves: Option<CaptureSaves>,
}

struct SingleRealmFrameWindow<'a> {
    window: &'a InitialFrameWindow,
    last_dispatch: u32,
    vacancy: EmptyGameAge,
}

impl RealmFrameWindow for SingleRealmFrameWindow<'_> {
    fn is_published(&self) -> bool {
        self.window.is_published()
    }

    fn finish_vacancy_frame(&mut self, age: u32, now: u32) {
        self.window
            .dispatch_vacancy(age, now, &mut self.last_dispatch, &mut self.vacancy);
    }
}

struct RealmApplication<'a> {
    bank: &'a Mutex<SeatBank<Admission>>,
    promotion: &'a PromotionGate,
    game_id: u16,
    game_edition: u8,
    catalogue: Option<Arc<Catalogue>>,
    account_caps: Arc<crate::realm_proof::AccountCaps>,
    /// The operator's non-link allowlist; a link game never consults it.
    dev_menu_accounts: Arc<DevMenuAccounts>,
    attached: [Option<AttachedCharacter>; MAX_REALM_SEATS],
    /// Player units and their corpses draw GUIDs from the same counter.
    next_unit_id: Arc<AtomicU32>,
    lifecycle: SyncSender<Lifecycle>,
    stop: &'a StopHandle,
    window: &'a InitialFrameWindow,
    frames: AnnouncedRealmFrames,
    live: Option<LiveRealm>,
    soj: Option<soj::Participant>,
    /// Set when the hub link, not the realm store, owns this game's saves.
    #[cfg(feature = "quic")]
    link: Option<link_mode::LinkGame<'a>>,
}

/// Build the live world off the frame thread. Frames run without a world until
/// the first JoinAct installs it. JoinAct waits while the build is in progress.
pub(crate) struct LiveRealm {
    zones: RealmZones,
    /// Hosted frames elapsed before the first JoinAct installs the world.
    initial_frame: u32,
    /// The builder's result until it arrives.
    building: Option<Receiver<io::Result<LiveWorld>>>,
    /// The built world, waiting for the first JoinAct.
    built: Option<io::Result<LiveWorld>>,
    world: Option<LiveWorld>,
}

/// Expansion mode, difficulty, ladder status and native edition from the create request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LiveGameSettings {
    pub(crate) expansion: bool,
    pub(crate) difficulty: u8,
    pub(crate) ladder: bool,
    pub(crate) edition: u8,
}

impl LiveGameSettings {
    pub(crate) const fn default_edition(expansion: bool) -> u8 {
        if expansion { 3 } else { 1 }
    }
}

/// The settings whose world data the data worker reads before it publishes the game: an
/// expansion game on Normal.
pub(crate) const PRELOADED_EXPANSION: bool = true;
pub(crate) const PRELOADED_DIFFICULTY: u8 = 0;
pub(crate) const PRELOADED_EDITION: u8 = 3;

enum RealmZones {
    Off,
    Pending(RealmIdentity),
    /// A link game whose creator opted in: the hub names no founder, so the first seat to attach becomes it.
    #[cfg(feature = "quic")]
    FirstSeat,
    Bound(ConnectionId),
}

impl RealmZones {
    fn claim(&mut self, identity: &RealmIdentity, connection: ConnectionId) {
        // Use the store keys vouched by the realm. A matching display name on
        // another account must not consume the choice or open the rotation.
        match self {
            #[cfg(feature = "quic")]
            Self::FirstSeat => *self = Self::Bound(connection),
            Self::Pending(expected) if expected == identity => *self = Self::Bound(connection),
            _ => {}
        }
    }

    fn choice(&self) -> (bool, Option<ConnectionId>) {
        match self {
            Self::Off => (false, None),
            Self::Pending(_) => (true, None),
            #[cfg(feature = "quic")]
            Self::FirstSeat => (true, None),
            Self::Bound(id) => (true, Some(*id)),
        }
    }
}

impl LiveRealm {
    pub(crate) fn new(building: Receiver<io::Result<LiveWorld>>) -> Self {
        Self {
            zones: RealmZones::Off,
            initial_frame: 0,
            building: Some(building),
            built: None,
            world: None,
        }
    }

    pub(crate) fn note_frame(&mut self, frame: u32) {
        if self.world.is_none() {
            self.initial_frame = frame;
        }
    }

    /// Whether the first JoinAct can run: the world is installed or built (a failed build
    /// counts, the JoinAct then reports it).
    pub(crate) fn ready(&mut self) -> io::Result<bool> {
        if self.world.is_some() || self.built.is_some() {
            return Ok(true);
        }
        let building = self
            .building
            .as_ref()
            .ok_or_else(|| io::Error::other("realm live world was not created"))?;
        match building.try_recv() {
            Ok(built) => {
                self.built = Some(built);
                self.building = None;
                Ok(true)
            }
            Err(TryRecvError::Empty) => Ok(false),
            Err(TryRecvError::Disconnected) => Err(builder_ended()),
        }
    }

    /// The installed world, or the built one waiting for the first JoinAct.
    pub(crate) fn world_mut(&mut self) -> Option<&mut LiveWorld> {
        match (&mut self.world, &mut self.built) {
            (Some(world), _) | (None, Some(Ok(world))) => Some(world),
            _ => None,
        }
    }

    /// The game's world, installed at the first JoinAct: it counts dead bodies on the seats'
    /// player GUID counter. Waits for a build that is still running.
    pub(crate) fn install(&mut self, player_guids: &Arc<AtomicU32>) -> io::Result<&mut LiveWorld> {
        if self.world.is_none() {
            let built = match self.built.take() {
                Some(built) => built,
                None => {
                    let building = self
                        .building
                        .take()
                        .ok_or_else(|| io::Error::other("realm live world was not created"))?;
                    building.recv().map_err(|_| builder_ended())?
                }
            };
            let mut world = built?;
            world.set_initial_frame(self.initial_frame);
            world.set_player_guid_counter(Arc::clone(player_guids));
            self.world = Some(world);
        }
        Ok(self.world.as_mut().expect("installed above"))
    }

    /// The world installed at the first JoinAct.
    pub(crate) fn installed(&mut self) -> Option<&mut LiveWorld> {
        self.world.as_mut()
    }

    pub(crate) fn installed_ref(&self) -> Option<&LiveWorld> {
        self.world.as_ref()
    }

    pub(crate) fn pong_pending(&self, peer: Peer) -> bool {
        self.world.as_ref().is_some_and(|world| world.pong_pending(peer))
    }
}

fn builder_ended() -> io::Error {
    io::Error::other("realm live world builder ended without a world")
}

/// Build a world with the preloaded settings before releasing `published`.
/// On creation, reuse it if the expansion mode and difficulty match, applying
/// the requested ladder flag. Otherwise reload the data and rebuild. Closing
/// the game before creation discards the world.
///
/// Only the seed, settings and installed data affect the build. The seed is
/// forced or drawn from the clock, and no player sees the world before JoinAct.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_live_world_builder<'scope>(
    scope: &'scope thread::Scope<'scope, '_>,
    data: crate::character::live_world::LiveData,
    data_root: DataRoot,
    runtime_profile: RuntimeProfile,
    forced_seed: u32,
    published: SyncSender<()>,
    created: Receiver<LiveGameSettings>,
    built: SyncSender<io::Result<LiveWorld>>,
) -> io::Result<()> {
    let preloaded = LiveGameSettings {
        expansion: PRELOADED_EXPANSION,
        difficulty: PRELOADED_DIFFICULTY,
        ladder: false,
        edition: PRELOADED_EDITION,
    };
    spawn_world_builder_for(
        scope, data, data_root, runtime_profile, forced_seed, preloaded, published, created, built,
    )
}

/// [`spawn_live_world_builder`] whose world is built first for `prebuilt` instead of the
/// preloaded settings: a host that knows its game's settings before the create request builds
/// that game's world at once.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_world_builder_for<'scope>(
    scope: &'scope thread::Scope<'scope, '_>,
    data: crate::character::live_world::LiveData,
    data_root: DataRoot,
    runtime_profile: RuntimeProfile,
    forced_seed: u32,
    prebuilt: LiveGameSettings,
    published: SyncSender<()>,
    created: Receiver<LiveGameSettings>,
    built: SyncSender<io::Result<LiveWorld>>,
) -> io::Result<()> {
    thread::Builder::new()
        .name("d2r-realm-world".into())
        .spawn_scoped(scope, move || {
            // Vendor sales cannot trigger Diablo Clone in realm games.
            build_world_for(
                data,
                None,
                &data_root,
                runtime_profile,
                forced_seed,
                prebuilt,
                None,
                false,
                d2_mod::SessionPolicy::ServerManaged,
                published,
                created,
                built,
            );
        })
        .map(drop)
}

/// The body of [`spawn_world_builder_for`] on the calling thread. `prepared` is a world built
/// before for `prebuilt` by [`LiveWorld::create_game`] with `forced_seed`; it stands in for
/// the first build. `diablo_clone_trigger` selects whether local vendor sales of a Stone of
/// Jordan trigger the standalone Diablo Clone event (`false` for realm games, `true` for
/// direct TCP/IP games). `session_policy` tells mods who owns the game (`ServerManaged` for realms).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_world_for(
    data: crate::character::live_world::LiveData,
    base_data: Option<crate::character::live_world::LiveData>,
    data_root: &DataRoot,
    runtime_profile: RuntimeProfile,
    forced_seed: u32,
    prebuilt: LiveGameSettings,
    prepared: Option<LiveWorld>,
    diablo_clone_trigger: bool,
    session_policy: d2_mod::SessionPolicy,
    published: SyncSender<()>,
    created: Receiver<LiveGameSettings>,
    built: SyncSender<io::Result<LiveWorld>>,
) {
    let prebuilt_root = data_root.for_native_edition(prebuilt.edition);
    let live_for = |edition: u8| {
        if data_root.is_native_d2r() && edition != 3 {
            base_data.clone()
        } else {
            Some(data.clone())
        }
    };
    let prepared = prepared.filter(|world| {
        world.built_for(&prebuilt_root, prebuilt.expansion, prebuilt.difficulty)
            && world.runtime_profile() == runtime_profile
    });
    let world = match prepared {
        Some(world) => Ok(world),
        None => {
            let started = std::time::Instant::now();
            let world = LiveWorld::create_game_with_profile(
                live_for(prebuilt.edition),
                &prebuilt_root,
                runtime_profile,
                prebuilt.expansion,
                prebuilt.difficulty,
                prebuilt.ladder,
                forced_seed,
            );
            eprintln!("game world built in {} ms", started.elapsed().as_millis());
            world
        }
    };
    drop(published);
    let Ok(settings) = created.recv() else {
        return;
    };
    let prebuilt_settings = (prebuilt.expansion, prebuilt.difficulty, prebuilt.edition);
    let prebuilt = world;
    let world = if (settings.expansion, settings.difficulty, settings.edition) == prebuilt_settings {
        prebuilt.map(|mut world| {
            world.set_ladder(settings.ladder);
            world
        })
    } else {
        drop(prebuilt);
        let target_root = data_root.for_native_edition(settings.edition);
        LiveWorld::create_game_with_profile(
            live_for(settings.edition),
            &target_root,
            runtime_profile,
            settings.expansion,
            settings.difficulty,
            settings.ladder,
            forced_seed,
        )
    };
    let world = world.map(|mut world| {
        world.set_diablo_clone_trigger(diablo_clone_trigger);
        world.set_session_policy(session_policy);
        world
    });
    // The frame thread may have stopped first; then the world is dropped here.
    let _ = built.send(world);
}

struct AttachedCharacter {
    peer: Peer,
    pending_unit_id: Option<NonZeroU32>,
    /// The unit ID of the accepted load.
    unit_id: Option<NonZeroU32>,
    application: Admission,
    saves: Option<CaptureSaves>,
    /// One in-flight payment per connection. No later commands can spend unconfirmed gold.
    sale: Option<Receiver<()>>,
    /// Latest death save captured while a previous death save was still queued.
    pending_death_save: Option<RealmSaveImage>,
    /// Egress can remove the player before the terminal writer finishes.
    cleanup_result: Option<io::Result<()>>,
    /// The account of the realm join, which the live-world client carries into the 0x5A join
    /// and departure events.
    account: String,
    /// Set once at admission from the ticket or the Phase-1 list; dies with the seat's `AttachedCharacter`.
    dev_menu: bool,
    _account_slot: Option<crate::realm_proof::AccountSlot>,
}

struct Game {
    name: String,
    expansion: bool,
    hardcore: bool,
    difficulty: u8,
    ladder: bool,
    edition: u8,
}

struct Control {
    backend: Box<dyn RealmBackend>,
    shared_stash: bool,
    gsid: u32,
    heartbeat: GsRecord,
    /// The encoded `GsEndpoint` written beside every heartbeat of a QUIC host.
    endpoint: Option<Vec<u8>>,
    event_sequence: u32,
    write_saves: bool,
    catalogue: Option<Arc<Catalogue>>,
    /// Realm events held back on the exit path, written with the final heartbeat in one
    /// round trip (each sequential store reply waits on the realm store).
    exit_events: Option<Vec<Vec<u8>>>,
    /// The installed data of a `--live-world` host, its runtime profile, and its forced game seed.
    live_world: Option<(DataRoot, RuntimeProfile, u32)>,
    /// The current live-world game's builder, which the create request starts.
    live_create: Option<SyncSender<LiveGameSettings>>,
    /// Frames between the periodic saves of every game.
    periodic_save_frames: NonZeroU32,
    /// The operator's Phase-1 dev-menu allowlist, shared with every game's application.
    dev_menu_accounts: Arc<DevMenuAccounts>,
    /// The hub link of a multi-node host.
    #[cfg(feature = "quic")]
    link: Option<link_mode::LinkHost>,
}

struct HostedGame {
    game_id: u16,
    game: Option<Game>,
    membership: Ledger,
    committed: [Option<CommittedSave>; MAX_REALM_SEATS],
}

fn lifecycle_capacity(seats: usize) -> usize {
    // Keep the original buffer size for one- and two-seat hosts.
    LIFECYCLE_EVENTS_PER_SEAT * seats.max(2)
}

pub fn serve(config: Config) -> io::Result<()> {
    serve_with_options(config, false, None).map(drop)
}

/// Serve an explicitly negotiated 3.4 private realm with paired account storage.
pub fn serve_with_stash(config: Config, shared_stash: bool) -> io::Result<()> {
    serve_with_options(config, shared_stash, None).map(drop)
}

#[cfg(feature = "quic")]
pub use link_mode::LinkExit;

/// Why a host that has no link never reports an exit status.
#[cfg(not(feature = "quic"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkExit {
    pub code: i32,
    pub reason: String,
}

/// The hex SHA-256 of the node's certificate, for `d2-server node-identity --print-fp`; creates the identity if absent.
#[cfg(feature = "quic")]
pub fn node_identity_fingerprint(identity_base: &Path) -> io::Result<String> {
    link_backend::node_identity_fingerprint(identity_base)
}

/// Serve a private realm with optional shared storage and an optional TLS 1.3 + `bnet-crypt-vm`
/// realm proof gate (`CAP_REALM_PROOF`). A link-mode host returns the exit status its hub link demands.
pub fn serve_with_options(
    config: Config,
    shared_stash: bool,
    realm_proof: Option<Arc<crate::realm_proof::RealmProofGate>>,
) -> io::Result<Option<LinkExit>> {
    serve_until_with_options(config, &StopHandle::default(), shared_stash, realm_proof)
}

pub fn serve_until_with_options(
    config: Config,
    stop: &StopHandle,
    shared_stash: bool,
    realm_proof: Option<Arc<crate::realm_proof::RealmProofGate>>,
) -> io::Result<Option<LinkExit>> {
    let dev_menu_accounts = Arc::new(
        DevMenuAccounts::from_canonical(&config.dev_menu_accounts).map_err(|error| invalid_input(&error))?,
    );
    if config.link_bundle.is_some() && !dev_menu_accounts.is_empty() {
        return Err(invalid_input("a linked node takes dev-menu authorization from signed join tickets, not an account list"));
    }
    if config.link_bundle.is_some() {
        #[cfg(feature = "quic")]
        link_mode::check_start(&config, realm_proof.is_some())?;
        #[cfg(not(feature = "quic"))]
        return Err(link_unavailable());
    }
    if matches!(config.transport, Transport::QuicOnly(_)) {
        if !cfg!(feature = "quic") {
            return Err(quic_unavailable());
        }
        if !config.live_world {
            return Err(invalid_input("--quic-only requires the live world"));
        }
        config.check_quic_store()?;
    }
    let runtime_profile = config.runtime_profile;
    let data_root = config.data_root.with_data_profile(runtime_profile.data_profile)?;
    if config.link_bundle.is_some() && !data_root.is_native_d2r() {
        return Err(invalid_input("link mode requires a native D2R realm proof profile"));
    }
    if shared_stash && (!data_root.is_native_d2r() || !config.live_world || !config.write_saves) {
        return Err(invalid_input("shared stash requires a writable native realm"));
    }
    if realm_proof.is_some() && !config.live_world {
        return Err(invalid_input("realm proof requires a live world"));
    }
    if config.soj_threshold.is_some() {
        soj::check_options(config.live_world, config.write_saves)?;
    }
    if config.gsid == 0 || matches!(config.game_id, 0 | u16::MAX) {
        return Err(invalid_input(
            "realm mode needs a nonzero GSID and game ID in 1..=65534",
        ));
    }
    let (mut id_pool, id_range) = GameIdPool::new(config.game_id, config.game_count)?;
    let catalogue = Catalogue::new(config.public_d2gs_games, id_range)?;
    if !(1..=MAX_REALM_SEATS).contains(&config.seats) {
        return Err(invalid_input("realm mode needs one to eight seats"));
    }
    let max_slots = if config.live_world {
        MAX_LIVE_GAME_SLOTS
    } else {
        MAX_GAME_SLOTS
    };
    if !(1..=max_slots).contains(&config.game_slots) {
        return Err(invalid_input(if config.live_world {
            "realm live worlds need 1 to 64 game slots"
        } else {
            "realm mode needs one or two live game slots"
        }));
    }
    let mut archives = data_root.open(true).map_err(io::Error::other)?;
    let data_build = archives.data_build().map_err(io::Error::other)?;
    let (tables, profile) = if data_root.is_native_d2r() {
        if !config.live_world {
            return Err(invalid_input("native realm requires a live world"));
        }
        let mut profile = crate::tcpip::native_profile_for(
            archives.data_build().map_err(io::Error::other)?,
            shared_stash,
            data_root.data_profile(),
        )?;
        if realm_proof.is_some() {
            profile = profile.with_realm_proof();
        }
        let rotw = Arc::new(NativeTables::read(&mut archives)?);
        let mut base_archives = data_root.for_native_edition(1).open(true).map_err(io::Error::other)?;
        let base = Arc::new(NativeTables::read(&mut base_archives)?);
        (Tables::Native { rotw, base }, Some(profile))
    } else {
        let tables = PreparedCharacterTables::read(&mut archives)?.with_carried_items(&mut archives)?;
        let profile = realm_proof
            .is_some()
            .then(d2_gs::d2r::Profile::extended_114d_proof);
        (Tables::Classic(tables), profile)
    };
    drop(archives);
    if config.link_bundle.is_some() && !profile.as_ref().is_some_and(|p| p.supports(d2_gs::d2r::CAP_REALM_PROOF)) {
        return Err(invalid_input("link mode requires a realm proof profile"));
    }

    if stop.is_requested() {
        return Ok(None);
    }

    let Bound { listener, heartbeat_addr, endpoint, quic } =
        Bound::bind(config.listen, &config.transport, config.link_bundle.is_some())?;
    let heartbeat = GsRecord {
        ip: heartbeat_addr.ip().octets(),
        game_port: heartbeat_addr.port(),
        maxgame: config.game_slots as u32,
        live: 0,
        full: 0,
        labels: config.labels.into_bytes(),
    };
    #[cfg(feature = "quic")]
    let link = match (&config.link_bundle, &quic.endpoint, &endpoint) {
        (Some(bundle), Some(game_endpoint), Some(record)) => Some(link_mode::LinkHost::start(
            config.gsid,
            &config.transport,
            config.game_slots * config.seats,
            bundle,
            Arc::clone(game_endpoint),
            record,
            link_mode::data_hash(data_build, runtime_profile),
            config.classic_seats,
        )?),
        (Some(_), ..) => return Err(invalid_input("link mode requires the QUIC game endpoint")),
        (None, ..) => None,
    };
    #[cfg(not(feature = "quic"))]
    let _ = data_build;
    #[cfg(feature = "quic")]
    let backend: Box<dyn RealmBackend> = match &link {
        Some(link) => Box::new(link.backend.clone()),
        None => resp_backend(config.store_addr, &data_root)?,
    };
    #[cfg(not(feature = "quic"))]
    let backend = resp_backend(config.store_addr, &data_root)?;
    let mut control = Control {
        endpoint,
        shared_stash,
        backend,
        periodic_save_frames: config.periodic_save_frames,
        dev_menu_accounts,
        #[cfg(feature = "quic")]
        link,
        gsid: config.gsid,
        heartbeat,
        event_sequence: 0,
        write_saves: config.write_saves,
        catalogue,
        exit_events: None,
        live_create: None,
        live_world: config.live_world.then(|| {
            (
                data_root.clone(),
                runtime_profile,
                config
                    .game_seed
                    .unwrap_or(crate::seed::streams::FORCED_SEED_SENTINEL),
            )
        }),
    };
    let stop_at = StopAt {
        at: config
            .exit_after
            .map(|duration| {
                Instant::now()
                    .checked_add(duration)
                    .ok_or_else(|| invalid_input("realm stop interval is too long"))
            })
            .transpose()?,
        input_end: config.exit_on_input_end.then(watch_input_end).transpose()?,
        stop: Some(stop),
    };

    // Even a single participating game needs the pool's relay for sales from other hosts.
    if config.live_world
        && (listener.is_quic()
            || profile.is_some()
            || realm_proof.is_some()
            || config.game_slots > 1
            || config.seats == 1
            || config.soj_threshold.is_some())
    {
        let served = live_pool::serve(
            listener,
            profile,
            realm_proof,
            config.compression,
            &mut control,
            &tables,
            config.seats,
            config.game_slots,
            stop_at,
            id_pool,
            config.soj_threshold,
            config.exit_on_drain,
        );
        // The hub link shares the game endpoint: it drains its final saves and says goodbye before the endpoint closes.
        #[cfg(feature = "quic")]
        {
            let (drained, exit) = link_mode::shutdown(control.link.as_mut(), || quic.close());
            return link_mode::settle(served, drained, exit);
        }
        #[cfg(not(feature = "quic"))]
        {
            quic.close();
            return served.map(|()| None);
        }
    }
    if config.game_slots == MAX_GAME_SLOTS {
        return pool::serve(
            listener,
            config.compression,
            &mut control,
            &tables,
            config.seats,
            stop_at,
            id_pool,
        )
        .map(|()| None);
    }

    let listener = listener
        .as_tcp()
        .ok_or_else(|| invalid_input("the QUIC realm host needs the live world"))?;
    let mut first_game = true;
    while let Some(game_id) = id_pool.allocate(|_| false) {
        let mut game = HostedGame::with_max_level(
            game_id,
            0,
            runtime_profile.data_profile.max_character_level(),
        );
        if !first_game {
            if stop_at.due(Instant::now()) {
                return control.finish(&mut game).map(|()| None);
            }
            // The previous game is closed and all of its workers have joined.
            control.heartbeat.live = 0;
            control.heartbeat.full = 0;
        }
        let continue_serving = serve_game(
            listener,
            config.compression,
            &mut control,
            &mut game,
            &tables,
            config.seats,
            stop_at,
            first_game,
            !id_pool.is_exhausted(),
        )?;
        first_game = false;
        if !continue_serving {
            break;
        }
    }
    Ok(None)
}

const fn expected_native_save_version(profile: d2_tables::DataProfile) -> u32 {
    if profile.is_extended() {
        d2_save::d2r::EXTENDED_VERSION
    } else {
        d2_save::d2r::DEFAULT_VERSION
    }
}

fn resp_backend(store_addr: Option<SocketAddr>, data_root: &DataRoot) -> io::Result<Box<dyn RealmBackend>> {
    let store = store_addr
        .ok_or_else(|| invalid_input("a realm host needs a --store address"))?;
    Ok(Box::new(if data_root.is_native_d2r() {
        RespRealmBackend::new_native(store, expected_native_save_version(data_root.data_profile()))
    } else {
        RespRealmBackend::new(store)
    }))
}

#[cfg(not(feature = "quic"))]
fn link_unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "--link-bundle needs a build with the quic feature",
    )
}

#[cfg(feature = "quic")]
use {
    d2_realm::control::{GS_ENDPOINT_MAX_CANDIDATES, GsEndpoint, encode_gs_endpoint},
    d2_transport::udp::{canonical_addr, validate_endpoint_ip},
    std::{
        io::Write,
        net::{Ipv4Addr, Ipv6Addr, SocketAddrV6},
        path::Path,
    },
};

/// The game listener and what the realm registers for it.
struct Bound {
    listener: PeerListener,
    /// The IPv4 endpoint of the realmd-compatible heartbeat.
    heartbeat_addr: SocketAddrV4,
    /// The encoded `GsEndpoint`; only a QUIC host has one.
    endpoint: Option<Vec<u8>>,
    quic: QuicHandle,
}

#[derive(Default)]
struct QuicHandle {
    #[cfg(feature = "quic")]
    endpoint: Option<Arc<d2_transport::quic::QuicEndpoint>>,
}

impl QuicHandle {
    /// Closes the connections of a QUIC host with a protocol close instead of a silent timeout.
    fn close(&self) {
        #[cfg(feature = "quic")]
        if let Some(endpoint) = &self.endpoint {
            endpoint.close();
        }
    }
}

impl Bound {
    fn bind(listen: SocketAddr, transport: &Transport, link_mode: bool) -> io::Result<Self> {
        match transport {
            Transport::Tcp { advertised } => Self::bind_tcp(listen, *advertised),
            Transport::QuicOnly(quic) => Self::bind_quic(listen, quic, link_mode),
        }
    }

    fn bind_tcp(listen: SocketAddr, advertised: Option<SocketAddrV4>) -> io::Result<Self> {
        d2_transport::udp::check_bind_addr(listen)?;
        let listener = TcpListener::bind(listen)?;
        let listen = listener.local_addr()?;
        let advertised = match (advertised, listen) {
            (Some(address), _) | (None, SocketAddr::V4(address)) => address,
            (None, SocketAddr::V6(_)) => {
                return Err(invalid_input("realm mode needs an IPv4 advertised address"));
            }
        };
        if advertised.ip().is_unspecified() || advertised.port() == 0 {
            return Err(invalid_input(
                "realm advertised address must identify an IPv4 endpoint",
            ));
        }
        Ok(Self {
            listener: listener.into(),
            heartbeat_addr: advertised,
            endpoint: None,
            quic: QuicHandle::default(),
        })
    }

    #[cfg(not(feature = "quic"))]
    fn bind_quic(_: SocketAddr, _: &QuicConfig, _: bool) -> io::Result<Self> {
        Err(quic_unavailable())
    }

    /// Binds the dual-stack UDP listener of `d2-gs/1` and `d2-ping/1` and prints its address and node fingerprint.
    #[cfg(feature = "quic")]
    fn bind_quic(listen: SocketAddr, quic: &QuicConfig, link_mode: bool) -> io::Result<Self> {
        use d2_transport::quic::QuicEndpoint;

        let identity = quic_identity(&quic.identity)?;
        let fingerprint = identity.fingerprint();
        let (endpoint, listener) = QuicEndpoint::server(quic_server_config(listen, identity, quic))?;
        let bound = listener.local_addr()?;
        let discovered_ipv6 =
            if link_mode && matches!(bound, SocketAddr::V6(v6) if v6.ip().is_unspecified()) {
                d2_transport::quic::discover_global_ipv6_addrs()
            } else {
                Vec::new()
            };
        let candidates = endpoint_candidates_with_ipv6(&quic.advertise, bound, &discovered_ipv6)?;
        let record = encode_gs_endpoint(&GsEndpoint {
            player_hosted: false,
            candidates: candidates.clone(),
            node_cert_sha256: fingerprint,
        })?;
        let mut stdout = io::stdout().lock();
        writeln!(
            stdout,
            "realm quic listening {bound} {}",
            d2_transport::format_fingerprint_hex(&fingerprint)
        )?;
        stdout.flush()?;
        Ok(Self {
            listener: listener.into(),
            heartbeat_addr: legacy_heartbeat_addr(&candidates, bound.port()),
            endpoint: Some(record),
            quic: QuicHandle { endpoint: Some(endpoint) },
        })
    }
}

fn quic_unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "--quic-only needs a build with the quic feature",
    )
}

#[cfg(feature = "quic")]
fn quic_identity(base: &Path) -> io::Result<d2_transport::quic::Identity> {
    use d2_transport::quic::Identity;

    let with_suffix = |suffix: &str| {
        let mut path = base.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    };
    Identity::load_or_create(&with_suffix(".crt"), &with_suffix(".key"))
}

#[cfg(feature = "quic")]
fn quic_server_config(
    listen: SocketAddr,
    identity: d2_transport::quic::Identity,
    quic: &QuicConfig,
) -> d2_transport::quic::ServerEndpointConfig {
    use d2_transport::quic::{ALPN_GS, ALPN_PING, ServerEndpointConfig};

    let mut config = ServerEndpointConfig::new(listen, identity, vec![ALPN_GS.to_vec(), ALPN_PING.to_vec()]);
    if let Some(threads) = quic.threads {
        config.worker_threads = threads.get();
    }
    config.congestion = quic.congestion;
    // The node keeps its address; a send error never moves the listener.
    config.watchdog_rebind = false;
    config
}

/// The canonical dial addresses a QUIC host publishes: its `--advertise` allow-list, else where it listens.
#[cfg(all(feature = "quic", test))]
fn endpoint_candidates(advertise: &[Advertise], bound: SocketAddr) -> io::Result<Vec<SocketAddr>> {
    endpoint_candidates_with_ipv6(advertise, bound, &[])
}

#[cfg(feature = "quic")]
fn endpoint_candidates_with_ipv6(
    advertise: &[Advertise],
    bound: SocketAddr,
    auto_ipv6: &[Ipv6Addr],
) -> io::Result<Vec<SocketAddr>> {
    let dual_stack_wildcard = matches!(bound, SocketAddr::V6(v6) if v6.ip().is_unspecified());
    let mut discovered: Vec<Ipv6Addr> = if dual_stack_wildcard {
        auto_ipv6
            .iter()
            .copied()
            .filter(|ip| {
                d2_transport::quic::is_global_unicast_ipv6(*ip)
                    && validate_endpoint_ip(IpAddr::V6(*ip)).is_ok()
            })
            .collect()
    } else {
        Vec::new()
    };
    discovered.sort_unstable();
    discovered.dedup();

    let mut candidates = Vec::with_capacity(advertise.len().max(1).min(GS_ENDPOINT_MAX_CANDIDATES));
    if advertise.is_empty() {
        if bound.port() == 0 {
            return Err(invalid_input("a QUIC realm address must name a host and a port"));
        }
        if bound.ip().is_unspecified() {
            if discovered.is_empty() {
                candidates.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), bound.port()));
            } else {
                for ip in discovered.into_iter().take(GS_ENDPOINT_MAX_CANDIDATES) {
                    candidates.push(SocketAddr::V6(SocketAddrV6::new(ip, bound.port(), 0, 0)));
                }
            }
        } else {
            let candidate = canonical_addr(bound);
            validate_endpoint_ip(candidate.ip())?;
            if candidate.ip().is_unspecified() || candidate.port() == 0 {
                return Err(invalid_input("a QUIC realm address must name a host and a port"));
            }
            candidates.push(candidate);
        }
        return Ok(candidates);
    }

    for advertised in advertise {
        candidates.push(match *advertised {
            Advertise::Endpoint(address) => address,
            Advertise::Host(ip) => SocketAddr::new(ip, bound.port()),
        });
    }
    for candidate in &mut candidates {
        *candidate = canonical_addr(*candidate);
        validate_endpoint_ip(candidate.ip())?;
        if candidate.ip().is_unspecified() || candidate.port() == 0 {
            return Err(invalid_input("a QUIC realm address must name a host and a port"));
        }
    }
    if candidates.len() > GS_ENDPOINT_MAX_CANDIDATES {
        return Err(invalid_input("a QUIC realm host advertises at most four addresses"));
    }
    for (index, candidate) in candidates.iter().enumerate() {
        if candidates[..index].contains(candidate) {
            return Err(invalid_input("a QUIC realm address is advertised twice"));
        }
    }
    if dual_stack_wildcard && bound.port() != 0 {
        for ip in discovered {
            if candidates.len() >= GS_ENDPOINT_MAX_CANDIDATES {
                break;
            }
            let addr = SocketAddr::V6(SocketAddrV6::new(ip, bound.port(), 0, 0));
            if !candidates.contains(&addr) {
                candidates.push(addr);
            }
        }
    }
    Ok(candidates)
}

/// The IPv4 slot of the realmd-compatible heartbeat: the first IPv4 candidate, else loopback on the bound port.
#[cfg(feature = "quic")]
fn legacy_heartbeat_addr(candidates: &[SocketAddr], bound_port: u16) -> SocketAddrV4 {
    candidates
        .iter()
        .find_map(|candidate| match candidate {
            SocketAddr::V4(address) => Some(*address),
            SocketAddr::V6(_) => None,
        })
        .unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::LOCALHOST, bound_port))
}

fn last_game_id(first: u16, count: NonZeroU16) -> io::Result<u16> {
    first
        .checked_add(count.get() - 1)
        .filter(|last| *last <= MAX_GAME_ID)
        .ok_or_else(|| invalid_input("realm game ID range must stay in 1..=65534"))
}

fn serve_game(
    listener: &TcpListener,
    compression: Compression,
    control: &mut Control,
    game: &mut HostedGame,
    tables: &Tables,
    capacity: usize,
    stop_at: StopAt<'_>,
    first_game: bool,
    more_games: bool,
) -> io::Result<bool> {
    let stop = StopHandle::default();
    let bank = SeatBank::new(capacity);
    let frame_window = Arc::clone(&bank.initial_frame_window);
    let bank = Mutex::new(bank);
    let promotion = PromotionGate::default();
    let (lifecycle, events) = sync_channel(lifecycle_capacity(capacity));
    let seats = ControlSeats {
        bank: &bank,
        lifecycle: &events,
        promotion: (capacity > 1).then_some(&promotion),
    };
    let catalogue = control.catalogue.clone();
    let game_id = game.game_id;
    let live_world = control.live_world.clone();
    let periodic_save_frames = control.periodic_save_frames;
    let dev_menu_accounts = Arc::clone(&control.dev_menu_accounts);
    // The live world's data tables and act generation load on the data worker, and its
    // world builds from them on the game's world builder; the control publishes the game
    // only after both: no join waits on the archives or the world build inside the frame
    // loop. The create request hands the builder the game's settings.
    let (live_loaded, live_ready) = sync_channel::<()>(1);
    let (live_create, live_created) = sync_channel::<LiveGameSettings>(1);
    let (live_built, live_building) = sync_channel::<io::Result<LiveWorld>>(1);
    control.live_create = live_world.is_some().then_some(live_create);

    thread::scope(|scope| {
        let stop = &stop;
        let bank = &bank;
        let promotion = &promotion;
        let frame_window = &frame_window;
        let worker = listener.try_clone().and_then(|data_listener| {
            thread::Builder::new()
                .name("d2r-realm-data".into())
                .spawn_scoped(scope, move || {
                    if let Some((data_root, runtime_profile, forced_seed)) = &live_world {
                        let data = crate::character::live_world::LiveData::load(
                            data_root,
                            PRELOADED_EXPANSION,
                            PRELOADED_DIFFICULTY,
                        )?;
                        spawn_live_world_builder(
                            scope,
                            data,
                            data_root.clone(),
                            *runtime_profile,
                            *forced_seed,
                            live_loaded,
                            live_created,
                            live_built,
                        )?;
                    } else {
                        drop(live_loaded);
                    }
                    if capacity == 1 && live_world.is_none() {
                        return run_single(
                            &data_listener,
                            compression,
                            stop,
                            bank,
                            &lifecycle,
                            frame_window,
                            catalogue.as_ref(),
                            game_id,
                        );
                    }
                    let mut application = RealmApplication {
                        bank,
                        promotion,
                        game_id,
                        game_edition: PRELOADED_EDITION,
                        catalogue,
                        account_caps: Arc::default(),
                        dev_menu_accounts,
                        attached: [const { None }; MAX_REALM_SEATS],
                        next_unit_id: Arc::new(AtomicU32::new(1)),
                        lifecycle,
                        stop,
                        window: frame_window,
                        frames: AnnouncedRealmFrames::every(periodic_save_frames),
                        live: live_world.map(|_| LiveRealm::new(live_building)),
                        soj: None,
                        #[cfg(feature = "quic")]
                        link: None,
                    };
                    multi_peer::run_realm_with_compression(
                        data_listener,
                        compression,
                        &SEAT_IDENTITIES[..capacity],
                        &mut application,
                        stop,
                    )
                })
        });
        let worker = match worker {
            Ok(worker) => worker,
            Err(error) => {
                if !first_game {
                    let _ = control.finish(game);
                }
                return Err(error);
            }
        };

        let control_result = (|| {
            // The worker or the world builder drops its sender once the live data loaded and
            // the preloaded world built (or either failed).
            let _ = live_ready.recv();
            if first_game {
                control.publish()?;
            }
            if first_game {
                crate::host::announce(listener)?;
            } else if worker.is_finished() || stop_at.due(Instant::now()) {
                return Ok(());
            } else {
                control.publish()?;
            }
            control.poll(game, tables, &seats, stop_at, || worker.is_finished())
        })();
        // A game that closes before its create request releases the waiting builder.
        control.live_create = None;
        if let Some(catalogue) = &control.catalogue {
            catalogue.withdraw(game_id);
        }
        frame_window.finish();
        stop.request_stop();
        let data_result = worker
            .join()
            .map_err(|_| io::Error::other("realm data worker panicked"))
            .and_then(|result| result);
        let membership_result = game.finish_membership(control, &seats);
        let reopen = control_result
            .and(data_result)
            .and(membership_result)
            .and_then(|()| {
                if !more_games
                    || game.game.is_none()
                    || stop_at.due(Instant::now())
                {
                    return Ok(false);
                }
                // A data worker can finish before the control loop sees its retirement.
                // Only the joined and drained bank can confirm the game closed.
                Ok(seats.current()?.closed)
            });
        if matches!(reopen, Ok(true)) {
            match game.close(control) {
                Ok(()) => return Ok(true),
                Err(error) => {
                    // The close may have reached the store even if its reply failed.
                    let _ = control.finish(game);
                    return Err(error);
                }
            }
        }
        // Registration can fail after writing an available heartbeat but before adding
        // the GSID to the fleet. The final full heartbeat covers that partial write.
        let cleanup = control.finish(game);
        reopen.and(cleanup.map(|()| false))
    })
}

fn run_single(
    listener: &TcpListener,
    compression: Compression,
    stop: &StopHandle,
    bank: &Mutex<SeatBank<Admission>>,
    lifecycle: &SyncSender<Lifecycle>,
    frame_window: &InitialFrameWindow,
    catalogue: Option<&Arc<Catalogue>>,
    game_id: u16,
) -> io::Result<()> {
    // The one-seat runner accepts only one vouch during its lifetime.
    let peer = Peer {
        identity: SEAT_IDENTITIES[0],
        connection: ConnectionId(1),
    };
    let mut attached = false;
    let mut claim_error = None;
    let reader = catalogue.map(Catalogue::reader);
    let result = run_realm_once_with_game_clock_and_catalogue(
        listener,
        compression,
        stop,
        |request, deadline| {
            let (claim, now) =
                match try_attach_single(bank, peer.connection, request, deadline, Instant::now) {
                    Ok(Some(claim)) => claim,
                    Ok(None) => return RealmSessionClaim::Rejected,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        return RealmSessionClaim::Deferred;
                    }
                    Err(error) => {
                        claim_error = Some(error);
                        stop.request_stop();
                        return RealmSessionClaim::Rejected;
                    }
                };
            attached = true;
            let (ticket, application, saves) = match claim.announce(lifecycle, peer, now, None) {
                Ok(announced) => announced,
                Err(error) => {
                    claim_error = Some(error);
                    stop.request_stop();
                    return RealmSessionClaim::Rejected;
                }
            };
            let application = SingleRealmApplication {
                application,
                lifecycle: lifecycle.clone(),
                saves,
            };
            if let Some(catalogue) = catalogue {
                catalogue.set_attached_count(game_id, 1);
            }
            RealmSessionClaim::Accepted(ticket, Box::new(application))
        },
        &mut SingleRealmFrameWindow {
            window: frame_window,
            last_dispatch: 0,
            vacancy: EmptyGameAge::default(),
        },
        reader.as_deref(),
    );
    let retired = if attached {
        if let Some(catalogue) = catalogue {
            catalogue.withdraw(game_id);
        }
        relay_lifecycle(lifecycle, Lifecycle::Retired(peer))
    } else {
        Ok(())
    };
    claim_error.map_or(result, Err).and(retired)
}

fn try_attach_single<A>(
    bank: &Mutex<SeatBank<A>>,
    connection: ConnectionId,
    request: &JoinGame,
    deadline: Instant,
    now: impl FnOnce() -> Instant,
) -> io::Result<Option<(ClaimedCharacter<A>, Instant)>> {
    let mut bank = bank.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
        TryLockError::Poisoned(_) => io::Error::other("realm seat lock poisoned"),
    })?;
    let now = now();
    if now >= deadline {
        return Ok(None);
    }
    Ok(bank
        .attach(0, connection, request, now)
        .map(|claim| (claim, now)))
}

fn relay_lifecycle(sender: &SyncSender<Lifecycle>, event: Lifecycle) -> io::Result<()> {
    sender.try_send(event).map_err(|error| match error {
        TrySendError::Full(_) => io::Error::other("realm peer lifecycle queue exhausted"),
        TrySendError::Disconnected(_) => {
            io::Error::other("realm peer lifecycle queue disconnected")
        }
    })
}

impl ClaimedCharacter<Admission> {
    fn announce(
        mut self,
        sender: &SyncSender<Lifecycle>,
        peer: Peer,
        at: Instant,
        verified_entitlements: Option<u32>,
    ) -> io::Result<(JoinTicket, Admission, Option<CaptureSaves>)> {
        let member = self.fence.identity.clone().member(peer, &self.application);
        let stash = if self.application.stash().is_some() {
            let (version, bytes) = self.application.stash_mut()?.baseline.take()
                .ok_or_else(|| io::Error::other("shared realm character has no account fence"))?;
            Some(backend::LoadedStash { version, bytes })
        } else {
            None
        };
        let committed = self.baseline.map(|bytes| CommittedSave {
            peer,
            stash,
            revision: self.fence.revision,
            fence: self.fence.clone(),
            checksum: match &self.application {
                Admission::Classic(_) => crate::character::RealmSaveImage::loaded_checksum(&bytes),
                Admission::Native(_) => 0,
            },
            stored: bytes.clone(),
            cached: bytes,
        });
        let saves = committed.as_ref().map(|_| CaptureSaves {
            peer,
            fence: self.fence,
            checkpoint_pending: Arc::new(AtomicBool::new(false)),
            death_pending: Arc::new(AtomicBool::new(false)),
        });
        relay_lifecycle(
            sender,
            Lifecycle::Attached {
                member,
                at,
                committed,
                verified_entitlements,
            },
        )?;
        Ok((self.ticket, self.application, saves))
    }
}

impl CaptureSaves {
    fn capture(&self, image: RealmSaveImage, checkpoint: Option<CheckpointPermit>) -> CapturedSave {
        CapturedSave {
            peer: self.peer,
            fence: self.fence.clone(),
            image,
            at: SystemTime::now(),
            checkpoint,
        }
    }

    fn relay(
        &self,
        sender: &SyncSender<Lifecycle>,
        image: Option<RealmSaveImage>,
        terminal: bool,
    ) -> io::Result<()> {
        let Some(image) = image else {
            return Ok(());
        };
        let checkpoint = if terminal {
            None
        } else {
            // Hold the permit until the controller finishes processing this image.
            if self.checkpoint_pending.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            Some(CheckpointPermit(Arc::clone(&self.checkpoint_pending)))
        };
        relay_lifecycle(sender, Lifecycle::Save(self.capture(image, checkpoint)))
    }

    /// Relay a death save on its own permit so an in-flight periodic checkpoint
    /// never drops it. If an earlier death save for the same peer is still in
    /// flight, return the image so the caller can flush it once the permit clears.
    fn relay_death(
        &self,
        sender: &SyncSender<Lifecycle>,
        image: RealmSaveImage,
    ) -> io::Result<Option<RealmSaveImage>> {
        if self.death_pending.swap(true, Ordering::AcqRel) {
            return Ok(Some(image));
        }
        let permit = CheckpointPermit(Arc::clone(&self.death_pending));
        relay_lifecycle(sender, Lifecycle::Death(self.capture(image, Some(permit))))?;
        Ok(None)
    }
}

impl Drop for CheckpointPermit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl CommittedSave {
    fn commit(
        &mut self,
        save: &CapturedSave,
        write: impl FnOnce(u64, &[u8], &[u8]) -> io::Result<SaveOutcome>,
    ) -> CommitResult {
        self.commit_image(save, false, write)
    }

    fn commit_sale(
        &mut self,
        save: &CapturedSave,
        mut write: impl FnMut(u64, &[u8], &[u8]) -> io::Result<SaveOutcome>,
    ) -> CommitResult {
        // Seal once so a lost reply retries the same transaction, including its timestamp.
        self.commit_image(save, true, |revision, original, snapshot| {
            soj::retry(|| write(revision, original, snapshot))
        })
    }

    fn commit_image(
        &mut self,
        save: &CapturedSave,
        force: bool,
        write: impl FnOnce(u64, &[u8], &[u8]) -> io::Result<SaveOutcome>,
    ) -> CommitResult {
        if self.peer != save.peer || self.fence != save.fence {
            return CommitResult::Skipped;
        }
        let updated = match save
            .image
            .seal_with_checksum(&self.cached, self.checksum, save.at)
        {
            Ok(Some((updated, checksum))) => {
                // Cache the normalized checksum before attempting the write.
                self.checksum = checksum;
                updated
            }
            // A sale at the gold cap or a stash-only change can leave the character
            // untouched. Fence the transaction with the exact image the writer matched,
            // which may differ from storage after a failed checkpoint.
            Ok(None) if force => self.cached.clone(),
            Ok(None) => return CommitResult::Skipped,
            Err(error) => return CommitResult::ImageError(error),
        };
        // Keep the old fence on a stale write or missing reply. If the store committed
        // the write but its reply was lost, the next changed save will be stale.
        let result = match write(self.revision, &self.stored, &updated) {
            Ok(SaveOutcome::Stored(revision)) => {
                self.revision = revision;
                self.stored = updated.clone();
                CommitResult::Stored(revision)
            }
            Ok(SaveOutcome::Stale) => CommitResult::Stale,
            Err(error) => CommitResult::StoreError(error),
        };
        // Suppress repeat submissions even if the store rejected this save.
        self.cached = updated;
        result
    }
}

impl Application for SingleRealmApplication {
    fn game_flags(&self) -> s2c::GameFlags {
        self.application.game_flags()
    }

    fn load(&mut self) -> io::Result<ApplicationLoad> {
        self.application.load()
    }

    fn queue_active_pongs(&self) -> bool {
        self.application.queue_active_pongs()
    }

    fn leave_precedes_pending_hotkeys(&self) -> bool {
        true
    }

    fn advance(
        &mut self,
        frame: u32,
        commands: &[ClientMessage],
    ) -> io::Result<Vec<ServerMessage>> {
        self.application.advance(frame, commands)
    }

    fn save(&mut self) -> io::Result<()> {
        let image = self.application.take_realm_save_image();
        if let Some(saves) = &self.saves {
            saves.relay(&self.lifecycle, image, true)?;
        }
        Ok(())
    }

    fn save_periodic(&mut self) -> io::Result<()> {
        if let Some(saves) = &self.saves {
            saves.relay(&self.lifecycle, self.application.realm_save_image(), false)?;
        }
        Ok(())
    }
}

fn save_for_offer(lookup: io::Result<Option<LoadedCharacter>>) -> Option<LoadedCharacter> {
    match lookup {
        Ok(save) => save,
        Err(error) => {
            eprintln!("realm save lookup failed ({:?})", error.kind());
            None
        }
    }
}

impl Control {
    /// Whether a hub link owns this host's games and saves.
    fn is_linked(&self) -> bool {
        #[cfg(feature = "quic")]
        return self.link.is_some();
        #[cfg(not(feature = "quic"))]
        false
    }

    fn poll(
        &mut self,
        game: &mut HostedGame,
        tables: &Tables,
        seats: &ControlSeats<'_>,
        stop_at: StopAt<'_>,
        data_finished: impl Fn() -> bool,
    ) -> io::Result<()> {
        let mut next_heartbeat = Instant::now() + HEARTBEAT_INTERVAL;
        let should_stop = |now: Instant| -> io::Result<bool> {
            if data_finished() || stop_at.due(now) {
                return Ok(true);
            }
            Ok(seats.current()?.expire_and_seal(now, seats.promotion))
        };
        loop {
            game.drain_lifecycle(self, seats)?;
            let now = Instant::now();
            if should_stop(now)? {
                return Ok(());
            }

            for event in game.membership.present(now) {
                self.publish_membership(game.game_id, event)?;
            }
            if now >= next_heartbeat {
                self.publish()?;
                next_heartbeat = Instant::now() + HEARTBEAT_INTERVAL;
            }
            for _ in 0..REQUESTS_PER_PASS {
                game.drain_lifecycle(self, seats)?;
                if should_stop(Instant::now())? {
                    return Ok(());
                }
                let Some(packet) = self.backend.pop_request(self.gsid)? else {
                    break;
                };
                self.handle(game, &packet, tables, seats)?;
            }
            thread::sleep(CONTROL_POLL);
        }
    }

    fn decode_request(&mut self, packet: &[u8]) -> io::Result<Option<Request>> {
        let decoded = if self.live_world.as_ref().is_some_and(|(root, _, _)| root.is_native_d2r()) {
            wire::decode_native_request(packet)
        } else {
            wire::decode_request(packet)
        };
        match decoded {
            Ok(DecodedRequest::Request(request)) => Ok(Some(request)),
            Ok(DecodedRequest::Refused { seqno, reply }) => {
                self.backend.put_reply(seqno, &reply).map(|()| None)
            }
            Ok(DecodedRequest::Ignored) => Ok(None),
            Err(error) => {
                eprintln!("invalid realm request: {error}");
                Ok(None)
            }
        }
    }

    fn handle(
        &mut self,
        game: &mut HostedGame,
        packet: &[u8],
        tables: &Tables,
        seats: &ControlSeats<'_>,
    ) -> io::Result<()> {
        let Some(request) = self.decode_request(packet)? else {
            return Ok(());
        };
        let (result, created) = match &request.kind {
            RequestKind::Create(_) if game.game.is_some() => (SERVER_FULL, None),
            RequestKind::Create(create) => {
                let mut bank = seats.current()?;
                game.create(create, &mut bank);
                // Pass the settings to the builder at creation, before any player joins.
                if let Some(builder) = self.live_create.take() {
                    let _ = builder.try_send(LiveGameSettings {
                        expansion: create.expansion,
                        difficulty: create.difficulty,
                        ladder: create.ladder,
                        edition: create.edition,
                    });
                }
                self.heartbeat.live = 1;
                self.heartbeat.full = 1;
                (SUCCESS, Some(create))
            }
            RequestKind::Join(join) => return game.offer(self, &request, join, tables, seats),
        };
        self.backend
            .put_reply(request.seqno, &request.reply(result, game.game_id))?;
        if let Some(create) = created {
            if let Some(catalogue) = &self.catalogue {
                catalogue.publish(0, game.game_id, &create.game_name, create.password.is_empty());
            }
            self.publish()?;
        }
        Ok(())
    }

    fn publish(&mut self) -> io::Result<()> {
        self.backend
            .publish_heartbeat(
                self.gsid,
                &wire::encode_heartbeat(&self.heartbeat)?,
                self.endpoint.as_deref(),
            )
    }

    fn next_event_sequence(&mut self) -> io::Result<u32> {
        self.event_sequence = self
            .event_sequence
            .checked_add(1)
            .ok_or_else(|| io::Error::other("realm event sequence exhausted"))?;
        Ok(self.event_sequence)
    }

    fn publish_membership(&mut self, game_id: u16, event: Event) -> io::Result<()> {
        let mut packets = Vec::with_capacity(2);
        let update = match event.population_update() {
            Some(players) => self.next_event_sequence().map(|sequence| {
                packets.push(wire::encode_population_update(sequence, game_id, players));
            }),
            None => Ok(()),
        };
        let member = self
            .next_event_sequence()
            .map(|sequence| packets.push(event.encode(sequence, game_id)));
        let pushed = self.push_events(packets);
        update.and(member).and(pushed)
    }

    /// Appends realm events, or holds them for [`Control::end_exit`] on the exit path.
    fn push_events(&mut self, packets: Vec<Vec<u8>>) -> io::Result<()> {
        if let Some(held) = &mut self.exit_events {
            held.extend(packets);
            return Ok(());
        }
        let packets: Vec<&[u8]> = packets.iter().map(Vec::as_slice).collect();
        let pushed = self.backend.push_events(&packets);
        self.tolerate_link_down(pushed)
    }

    /// A hub link that is down or fenced drops realm events: the hub reconciles the games from the snapshot on reconnect.
    fn tolerate_link_down(&self, result: io::Result<()>) -> io::Result<()> {
        #[cfg(feature = "quic")]
        if self.link.is_some() && result.as_ref().is_err_and(link_mode::is_link_down) {
            return Ok(());
        }
        result
    }

    /// Holds the events of the exit path until [`Control::end_exit`].
    fn begin_exit(&mut self) {
        self.exit_events.get_or_insert_with(Vec::new);
    }

    /// The final full heartbeat with the held events, in one round trip.
    fn end_exit(&mut self) -> io::Result<()> {
        self.heartbeat.live = 0;
        self.heartbeat.full = 1;
        let held = self.exit_events.take().unwrap_or_default();
        let packets: Vec<&[u8]> = held.iter().map(Vec::as_slice).collect();
        let heartbeat = wire::encode_heartbeat(&self.heartbeat)?;
        let pushed = self
            .backend
            .push_events_and_heartbeat(&packets, self.gsid, &heartbeat, self.endpoint.as_deref());
        self.tolerate_link_down(pushed)
    }

    fn finish(&mut self, game: &mut HostedGame) -> io::Result<()> {
        self.begin_exit();
        let close = game.close(self);
        let heartbeat = self.end_exit();
        close.and(heartbeat)
    }
}

impl HostedGame {
    #[cfg(test)]
    fn new(game_id: u16, identity_offset: usize) -> Self {
        Self::with_max_level(
            game_id,
            identity_offset,
            d2_tables::profile::VANILLA_MAX_CHARACTER_LEVEL,
        )
    }

    fn with_max_level(game_id: u16, identity_offset: usize, max_level: u8) -> Self {
        Self {
            game_id,
            game: None,
            membership: Ledger::with_limits(identity_offset, max_level),
            committed: [const { None }; MAX_REALM_SEATS],
        }
    }

    fn create(&mut self, create: &wire::Create, bank: &mut SeatBank<Admission>) {
        self.game = Some(Game {
            name: create.game_name.clone(),
            expansion: create.expansion,
            hardcore: create.hardcore,
            difficulty: create.difficulty,
            ladder: create.ladder,
            edition: create.edition,
        });
        bank.record_create();
    }

    fn offer(
        &mut self,
        control: &mut Control,
        request: &Request,
        join: &Join,
        tables: &Tables,
        seats: &ControlSeats<'_>,
    ) -> io::Result<()> {
        if let Some(offer) = self.prepare_offer(control, join, tables, seats)? {
            let version = offer.saved.revision;
            self.drain_lifecycle(control, seats)?;
            let mut bank = seats.current()?;
            let published =
                bank.acknowledge_offer(offer, join, Instant::now, seats.promotion, || {
                    control
                        .backend
                        .put_reply(request.seqno, &request.reply(SUCCESS, self.game_id))
                })?;
            let closed = bank.closed;
            drop(bank);
            if closed && let Some(catalogue) = &control.catalogue {
                catalogue.withdraw(self.game_id);
            }
            if published {
                println!(
                    "realm staged a read-only save with a valid envelope at version {version}"
                );
                return Ok(());
            }
        }
        control
            .backend
            .put_reply(request.seqno, &request.reply(REFUSED, self.game_id))
    }

    fn prepare_offer(
        &mut self,
        control: &mut Control,
        join: &Join,
        tables: &Tables,
        seats: &ControlSeats<'_>,
    ) -> io::Result<Option<PreparedOffer>> {
        let Some(game) = &self.game else {
            return Ok(None);
        };
        // realmd supplies the same backend ID in both JOINGAME fields. The public edge
        // token is minted later and is replaced with this ID before the backend sees it.
        if join.game_id != self.game_id
            || join.token != self.game_id
            || seats.promotion.is_some_and(PromotionGate::is_sealed)
        {
            return Ok(None);
        }
        let Some(slot) = seats.current()?.plan_offer(join, Instant::now()) else {
            return Ok(None);
        };
        let lookup = control
            .backend
            .load_character(join.account.as_bytes(), join.character.as_bytes());
        let Some(save) = save_for_offer(lookup) else {
            return Ok(None);
        };
        let saved = LoadedSave {
            revision: save.version,
            baseline: control.write_saves.then(|| save.bytes.clone()),
        };
        let (ticket, mut application) = match Admission::from_realm_mode_save(
            save.bytes,
            self.game_id,
            &join.character,
            game.expansion,
            game.hardcore,
            game.difficulty,
            game.ladder,
            game.edition,
            tables,
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                eprintln!("realm save refused: {error}");
                return Ok(None);
            }
        };
        if control.shared_stash {
            let Some(original) = saved.baseline.as_deref() else { return Ok(None) };
            let pair = control.backend.load_pair(join.account.as_bytes(), join.character.as_bytes(), saved.revision, original);
            let Ok(Some(stash)) = pair else {
                eprintln!("realm refused unavailable or changed account storage");
                return Ok(None);
            };
            if let Err(error) = application.attach_stash(stash.bytes, Some(stash.version)) {
                eprintln!("realm stash refused: {error}");
                return Ok(None);
            }
        }
        let ticket = ticket.with_game_name(game.name.as_bytes())?;
        Ok(Some(PreparedOffer {
            slot,
            ticket,
            application,
            saved,
        }))
    }

    fn drain_lifecycle(
        &mut self,
        control: &mut Control,
        seats: &ControlSeats<'_>,
    ) -> io::Result<()> {
        let mut result = Ok(());
        for event in seats.lifecycle.try_iter() {
            let next = self.apply_lifecycle(control, seats, event);
            result = result.and(next);
        }
        result
    }

    fn apply_lifecycle(
        &mut self,
        control: &mut Control,
        seats: &ControlSeats<'_>,
        event: Lifecycle,
    ) -> io::Result<()> {
        let membership = match event {
            Lifecycle::Attached {
                member,
                at,
                committed,
                verified_entitlements,
            } => {
                if let Some(entitlements) = verified_entitlements {
                    let _ = control
                        .backend
                        .put_account_entitlements(member.account.as_bytes(), entitlements);
                }
                let bank = seats.current()?;
                if !bank.owns_peer(member.peer)? {
                    return Err(io::Error::other("realm attached an unowned connection"));
                }
                self.committed[bank.index(member.peer.identity)?] = committed;
                self.membership.enter(member, at)
            }
            Lifecycle::Stash(save) => {
                return self.save_character(control, seats, save, SaveKind::Stash).map(|_| ());
            }
            Lifecycle::Save(save) => {
                let kind = if save.checkpoint.is_some() {
                    SaveKind::Periodic
                } else {
                    SaveKind::Terminal
                };
                return self.save_character(control, seats, save, kind).map(|_| ());
            }
            Lifecycle::Death(save) => {
                return self.save_character(control, seats, save, SaveKind::Death).map(|_| ());
            }
            Lifecycle::Cleanup(save, survivors) => {
                // Earlier queued saves determine the comparison baseline. The writer
                // reports delivery even when the store rejects or loses the write.
                if self.save_character(control, seats, save, SaveKind::Terminal)? {
                    for survivor in survivors {
                        self.save_character(control, seats, survivor, SaveKind::Cleanup)?;
                    }
                }
                return Ok(());
            }
            Lifecycle::Sale(save, contribution, receipt) => {
                return self.save_character(control, seats, save, SaveKind::Sale(contribution, receipt))
                    .map(|_| ());
            }
            Lifecycle::SojOccupied(entry) => {
                #[cfg(feature = "quic")]
                if let Some(host) = control.link.as_mut() {
                    return host.soj_enroll(self.game_id, entry);
                }
                return entry.resolve(|scope| soj::retry(|| control.backend.soj_enroll(scope)));
            }
            Lifecycle::Retired(peer) => {
                let mut bank = seats.current()?;
                bank.retire(peer)?;
                self.committed[bank.index(peer.identity)?] = None;
                self.membership.leave(peer)
            }
        };
        membership.map_or(Ok(()), |event| {
            control.publish_membership(self.game_id, event)
        })
    }

    fn save_character(
        &mut self,
        control: &mut Control,
        seats: &ControlSeats<'_>,
        save: CapturedSave,
        kind: SaveKind,
    ) -> io::Result<bool> {
        let pair = match &save.image {
            RealmSaveImage::Native { stash, .. } => stash.as_ref(),
            _ => None,
        };
        let fail_pair = || {
            if let Some(image) = pair {
                image.fail();
            }
        };
        if !control.write_saves {
            fail_pair();
            return Ok(false);
        }
        let action = matches!(&kind, SaveKind::Stash);
        let (terminal, phase, contribution) = match kind {
            SaveKind::Stash => (false, "stash", None),
            SaveKind::Terminal => (true, "terminal", None),
            SaveKind::Periodic => (false, "periodic", None),
            SaveKind::Death => (false, "death", None),
            SaveKind::Cleanup => (false, "cleanup", None),
            SaveKind::Sale(sale, receipt) => (false, "Stone sale", Some((sale, receipt))),
        };
        let index = {
            let mut bank = seats.current()?;
            if !bank.accept_save(save.peer, &save.fence, terminal) {
                fail_pair();
                eprintln!("realm skipped a {phase} save without a matching live seat");
                return Ok(false);
            }
            bank.index(save.peer.identity)?
        };
        let Some(committed) = &mut self.committed[index] else {
            fail_pair();
            eprintln!("realm skipped a {phase} save without a committed baseline");
            return Ok(false);
        };

        // A mismatched fence and a byte-identical save both skip the ordinary
        // writer. Only the latter may confirm a paired checkpoint.
        if control.shared_stash && (committed.peer != save.peer || committed.fence != save.fence) {
            fail_pair();
            return Ok(false);
        }

        // The lifecycle FIFO still holds this generation until Retired is processed.
        // No bank lock is held while sealing the image or contacting the store.
        let account = save.fence.identity.account.as_bytes();
        let character = save.fence.identity.character.as_bytes();
        let result = if control.shared_stash {
            if let Some(image) = pair && let Some(mut previous) = committed.stash.take() {
                let sale = contribution.as_ref().map(|(c, _)| (c.scope, c.sale));
                let force = action || sale.is_some() || previous.bytes.as_slice() != image.bytes.as_ref();
                let outcome = committed.commit_image(&save, force, |revision, baseline, bytes| {
                    let result = control.backend.save_pair(account, character, revision, baseline,
                        bytes, &previous, &image.bytes, sale)?;
                    Ok(match result {
                        backend::PairSaveOutcome::Stored { character, stash } => {
                            self.membership.record_save(save.peer, bytes);
                            previous.version = stash;
                            previous.bytes = image.bytes.to_vec();
                            SaveOutcome::Stored(character)
                        }
                        backend::PairSaveOutcome::Stale => SaveOutcome::Stale,
                    })
                });
                // A failed paired write retires both fences. A later cleanup must
                // not accidentally persist a stale account or an unconfirmed sale.
                if matches!(outcome, CommitResult::Stored(_) | CommitResult::Skipped) {
                    committed.stash = Some(previous);
                    image.confirm();
                } else {
                    image.fail();
                }
                outcome
            } else {
                if let Some(image) = pair { image.fail(); }
                CommitResult::ImageError(io::Error::other("missing shared save fence"))
            }
        } else if let Some((contribution, _)) = &contribution {
            committed.commit_sale(&save, |revision, baseline, bytes| {
                self.membership.record_save(save.peer, bytes);
                control.backend.save_character_with_soj(
                    account, character, revision, baseline, bytes,
                    contribution.scope, contribution.sale,
                )
            })
        } else {
            committed.commit(&save, |revision, baseline, bytes| {
                self.membership.record_save(save.peer, bytes);
                control.backend.save_character(account, character, revision, baseline, bytes)
            })
        };
        if contribution.is_some() && !matches!(&result, CommitResult::Stored(_)) {
            // Do not let a later periodic or terminal save persist the removal on its
            // own. The last confirmed database image remains authoritative on rejoin.
            self.committed[index] = None;
            eprintln!("realm could not confirm a Stone sale, retiring its seller");
        }
        let delivered = result.delivered();
        match result {
            CommitResult::Skipped => {}
            CommitResult::ImageError(error) => {
                eprintln!("realm could not prepare a {phase} character save: {error}");
            }
            CommitResult::Stored(revision) => {
                if let Some((_, receipt)) = contribution {
                    // The client may already have left during shutdown.
                    let _ = receipt.try_send(());
                }
                println!("realm committed a {phase} character save at revision {revision}");
            }
            CommitResult::Stale => {
                eprintln!("realm skipped a stale {phase} character save");
            }
            CommitResult::StoreError(error) => {
                eprintln!("realm {phase} character save failed: {error}");
            }
        }
        Ok(delivered)
    }

    fn finish_membership(
        &mut self,
        control: &mut Control,
        seats: &ControlSeats<'_>,
    ) -> io::Result<()> {
        let mut result = self.drain_lifecycle(control, seats);
        // The worker is joined, so any remaining owner has lost its socket even
        // if it could not relay retirement. Fence by full generation here too.
        let attached = match seats.current() {
            Ok(bank) => bank.attached_peers(),
            Err(error) => return result.and(Err(error)),
        };
        for peer in attached {
            let next = self.apply_lifecycle(control, seats, Lifecycle::Retired(peer));
            result = result.and(next);
        }
        result
    }

    fn close(&mut self, control: &mut Control) -> io::Result<()> {
        if self.game.take().is_some() {
            if let Some(catalogue) = &control.catalogue {
                catalogue.withdraw(self.game_id);
            }
            control.next_event_sequence().and_then(|sequence| {
                control.push_events(vec![wire::encode_close_game(sequence, self.game_id)])
            })
        } else {
            Ok(())
        }
    }
}

impl ControlSeats<'_> {
    fn current(&self) -> io::Result<MutexGuard<'_, SeatBank<Admission>>> {
        self.bank
            .lock()
            .map_err(|_| io::Error::other("realm seat lock poisoned"))
    }
}

impl InitialFrameWindow {
    #[cfg(test)]
    const DORMANT: u8 = 0;
    const ARMED: u8 = 1;
    const DUE: u8 = 2;
    // The finish bit leaves the publication state available to the data clock.
    const FINISHED: u8 = 4;

    fn arm(&self) {
        self.0.store(Self::ARMED, Ordering::Release);
    }

    fn finish(&self) {
        self.0.fetch_or(Self::FINISHED, Ordering::AcqRel);
    }

    fn is_published(&self) -> bool {
        self.0.load(Ordering::Acquire) & (Self::ARMED | Self::DUE) != 0
    }

    fn is_armed(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::ARMED
    }

    fn mark_due(&self) {
        // A successful vouch or host shutdown may finish this window concurrently.
        let _ =
            self.0
                .compare_exchange(Self::ARMED, Self::DUE, Ordering::AcqRel, Ordering::Acquire);
    }

    fn is_due(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::DUE
    }

    fn dispatch_vacancy(
        &self,
        age: u32,
        now: u32,
        last_dispatch: &mut u32,
        vacancy: &mut EmptyGameAge,
    ) {
        if self.is_armed() && now.wrapping_sub(*last_dispatch) >= FRAME_MILLIS {
            *last_dispatch = now;
            self.sample_vacancy(age, now, vacancy);
        }
    }

    fn sample_vacancy(&self, age: u32, now: u32, vacancy: &mut EmptyGameAge) {
        // An armed generation has never acknowledged a grant, so no client can be registered.
        if vacancy.expired(age, now) {
            self.mark_due();
        }
    }

    /// Returns true while the worker should keep sampling its clock.
    #[cfg(test)]
    fn poll(&self, clock: &mut InitialFrameClock, elapsed_millis: impl FnOnce() -> u32) -> bool {
        let armed = match self.0.load(Ordering::Acquire) {
            Self::DORMANT => false,
            Self::ARMED => true,
            _ => return false,
        };
        if !clock.tick(elapsed_millis(), armed) {
            return true;
        }
        self.mark_due();
        false
    }
}

#[cfg(test)]
impl InitialFrameClock {
    fn tick(&mut self, elapsed_millis: u32, armed: bool) -> bool {
        // The host gate advances even before CREATE. The game frame starts with CREATE.
        if !self.gate.poll(elapsed_millis) || !armed {
            return false;
        }
        self.frame = self.frame.wrapping_add(1);
        // Dispatch follows a game tick but has its own throttle based on
        // wrapping, unmasked millisecond samples.
        if elapsed_millis.wrapping_sub(self.last_dispatch) < FRAME_MILLIS {
            return false;
        }
        self.last_dispatch = elapsed_millis;
        self.vacancy.expired(self.frame, elapsed_millis)
    }
}

impl AnnouncedRealmFrames {
    fn every(period: NonZeroU32) -> Self {
        Self {
            age: None,
            checkpoint: false,
            last_vacancy_dispatch: 0,
            vacancy: EmptyGameAge::default(),
            period: period.get(),
        }
    }

    fn begin(&mut self, window: &InitialFrameWindow) {
        if window.is_published() {
            let age = self.age.unwrap_or_default().wrapping_add(1);
            self.age = Some(age);
            self.checkpoint = age.is_multiple_of(self.period);
        }
    }

    fn take_checkpoint(&mut self, watchdog_expired: bool) -> bool {
        std::mem::take(&mut self.checkpoint) || watchdog_expired
    }

    fn finish(&mut self, window: &InitialFrameWindow, now: u32) {
        // A frame without eligible survivors drops its periodic checkpoint.
        self.checkpoint = false;
        if let Some(age) = self.age {
            window.dispatch_vacancy(age, now, &mut self.last_vacancy_dispatch, &mut self.vacancy);
        }
    }
}

impl EmptyGameAge {
    fn expired(&mut self, frame: u32, now: u32) -> bool {
        // A sample of tick zero leaves the anchor unset until the next eligible scan.
        if self.since_tick == 0 {
            self.since_tick = now;
        }
        now.wrapping_sub(self.since_tick) > INITIAL_EMPTY_CREATE_MILLIS
            || (1500 < frame && frame < 7500)
    }
}

impl SeatBank<Admission> {
    fn acknowledge_offer(
        &mut self,
        offer: PreparedOffer,
        join: &Join,
        now: impl Fn() -> Instant,
        promotion: Option<&PromotionGate>,
        acknowledge: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<bool> {
        let PreparedOffer {
            slot,
            ticket,
            application,
            saved,
        } = offer;
        self.publish_offer(slot, now(), promotion, |seat| {
            seat.publish(join, ticket, application, saved, now, || {
                if !promotion.is_none_or(PromotionGate::begin_ack) {
                    return Ok(false);
                }
                acknowledge()?;
                Ok(true)
            })
        })
    }
}

impl<A> SeatBank<A> {
    fn new(capacity: usize) -> Self {
        Self::with_identity_offset(capacity, 0)
    }

    fn with_identity_offset(capacity: usize, identity_offset: usize) -> Self {
        Self {
            slots: [const { Seat::Unissued }; MAX_REALM_SEATS],
            capacity,
            identity_offset,
            closed: false,
            initial_frame_window: Arc::default(),
        }
    }

    fn identity(&self, index: usize) -> PeerIdentity {
        PeerIdentity((self.identity_offset + index + 1) as u16)
    }

    fn index(&self, identity: PeerIdentity) -> io::Result<usize> {
        usize::from(identity.0)
            .checked_sub(self.identity_offset + 1)
            .filter(|index| *index < self.capacity)
            .ok_or_else(|| io::Error::other("unknown realm seat identity"))
    }

    fn record_create(&mut self) {
        self.initial_frame_window.arm();
    }

    fn plan_offer(&self, join: &Join, now: Instant) -> Option<OfferSlot> {
        if self.closed {
            return None;
        }
        let slots = &self.slots[..self.capacity];
        // The raw logon has a character name but no account name. Reserve its folded
        // character name even if another account or save class would differ.
        if let Some((index, seat)) = slots.iter().enumerate().find(|(_, seat)| {
            seat.identity()
                .is_some_and(|identity| identity.character.eq_ignore_ascii_case(&join.character))
        }) {
            return seat.allows(join, now).then_some(OfferSlot {
                index,
                refresh: true,
            });
        }
        let index = slots
            .iter()
            .position(|seat| matches!(seat, Seat::Unissued))?;
        Some(OfferSlot {
            index,
            refresh: false,
        })
    }

    fn can_publish(&self, slot: OfferSlot) -> bool {
        !self.closed
            && matches!(
                (slot.refresh, &self.slots[slot.index]),
                (true, Seat::Pending(_)) | (false, Seat::Unissued)
            )
    }

    fn publish_offer(
        &mut self,
        slot: OfferSlot,
        now: Instant,
        promotion: Option<&PromotionGate>,
        publish: impl FnOnce(&mut Seat<A>) -> io::Result<bool>,
    ) -> io::Result<bool> {
        // Save preparation can outlive the empty-game or pending-grant deadline.
        if self.expire_and_seal(now, promotion) || !self.can_publish(slot) {
            return Ok(false);
        }
        let published = publish(&mut self.slots[slot.index])?;
        if published {
            // The final admission check precedes the bounded ACK. Its successful
            // publication completes the handoff even if the clock fired during the ACK.
            self.initial_frame_window.finish();
        }
        Ok(published)
    }

    fn attach(
        &mut self,
        index: usize,
        connection: ConnectionId,
        request: &JoinGame,
        now: Instant,
    ) -> Option<ClaimedCharacter<A>> {
        let vouch = self.slots[index].claim(request, now)?;
        let fence = SaveFence {
            identity: vouch.identity,
            revision: vouch.saved.revision,
        };
        self.slots[index] = Seat::Attached {
            fence: fence.clone(),
            connection,
            terminal_save_seen: false,
        };
        Some(ClaimedCharacter {
            ticket: vouch.ticket,
            application: vouch.application,
            fence,
            baseline: vouch.saved.baseline,
        })
    }

    fn expire(&mut self, now: Instant) -> bool {
        if self.initial_frame_window.is_due() {
            self.closed = true;
        }
        let slots = &mut self.slots[..self.capacity];
        let mut expired = false;
        for seat in slots.iter_mut() {
            if seat.expire(now) {
                expired = true;
                if self.capacity > 1 {
                    *seat = Seat::Unissued;
                }
            }
        }
        if expired
            && !slots
                .iter()
                .any(|seat| matches!(seat, Seat::Pending(_) | Seat::Attached { .. }))
        {
            self.closed = true;
        }
        self.closed
    }

    fn expire_and_seal(&mut self, now: Instant, promotion: Option<&PromotionGate>) -> bool {
        let closed = self.expire(now);
        // Publish terminal expiry under the bank lock before any control reply or CLOSE.
        if closed && let Some(promotion) = promotion {
            promotion.seal();
        }
        closed
    }

    fn owns_peer(&self, peer: Peer) -> io::Result<bool> {
        Ok(
            matches!(self.slots[self.index(peer.identity)?], Seat::Attached { connection, .. } if connection == peer.connection),
        )
    }

    fn accept_save(&mut self, peer: Peer, fence: &SaveFence, terminal: bool) -> bool {
        let Ok(index) = self.index(peer.identity) else {
            return false;
        };
        let Seat::Attached {
            fence: attached,
            connection,
            terminal_save_seen,
        } = &mut self.slots[index]
        else {
            return false;
        };
        if *connection != peer.connection || &*attached != fence || *terminal_save_seen {
            return false;
        }
        *terminal_save_seen = terminal;
        true
    }

    fn attached_peers(&self) -> Vec<Peer> {
        self.slots[..self.capacity]
            .iter()
            .enumerate()
            .filter_map(|(index, seat)| {
                let Seat::Attached { connection, .. } = seat else {
                    return None;
                };
                Some(Peer {
                    identity: self.identity(index),
                    connection: *connection,
                })
            })
            .collect()
    }

    fn retire(&mut self, peer: Peer) -> io::Result<()> {
        if !self.owns_peer(peer)? {
            return Err(io::Error::other("realm retired an unowned connection"));
        }
        let index = self.index(peer.identity)?;
        self.slots[index] = Seat::Unissued;
        self.closed |= !self.slots[..self.capacity]
            .iter()
            .any(|seat| matches!(seat, Seat::Attached { .. }));
        Ok(())
    }
}

impl<A> Seat<A> {
    fn identity(&self) -> Option<&RealmIdentity> {
        match self {
            Self::Pending(vouch) => Some(&vouch.identity),
            Self::Attached { fence, .. } => Some(&fence.identity),
            Self::Unissued | Self::Closed => None,
        }
    }

    fn allows(&self, join: &Join, now: Instant) -> bool {
        match self {
            Self::Unissued => true,
            Self::Pending(vouch) => {
                now < vouch.expires
                    && vouch.identity.account == join.account
                    && vouch.identity.character == join.character
            }
            Self::Attached { .. } | Self::Closed => false,
        }
    }

    fn publish(
        &mut self,
        join: &Join,
        ticket: JoinTicket,
        application: A,
        saved: LoadedSave,
        now: impl Fn() -> Instant,
        reply: impl FnOnce() -> io::Result<bool>,
    ) -> io::Result<bool> {
        // The data worker could have claimed the old grant during the store read.
        if !self.allows(join, now()) {
            return Ok(false);
        }
        // Hold the claim lock across the bounded ACK so a post-ACK logon sees the new grant.
        if !reply()? {
            return Ok(false);
        }
        *self = Self::Pending(Vouch {
            identity: RealmIdentity {
                account: join.account.clone(),
                character: join.character.clone(),
            },
            saved,
            ticket,
            application,
            expires: now() + VOUCH_LIFETIME,
        });
        Ok(true)
    }

    fn matches(&self, request: &JoinGame, now: Instant) -> bool {
        matches!(self, Self::Pending(vouch) if now < vouch.expires && vouch.ticket.matches_realm_logon(request))
    }

    fn claim(&mut self, request: &JoinGame, now: Instant) -> Option<Vouch<A>> {
        if !self.matches(request, now) {
            return None;
        }
        let Self::Pending(vouch) = std::mem::replace(self, Self::Closed) else {
            unreachable!("a matching logon requires a pending realm grant");
        };
        Some(vouch)
    }

    fn expire(&mut self, now: Instant) -> bool {
        if !matches!(self, Self::Pending(vouch) if now >= vouch.expires) {
            return false;
        }
        *self = Self::Closed;
        true
    }
}

impl MultiPeerApplication for RealmApplication<'_> {
    fn difficulty_scaling_request(&mut self, _peer: Peer, custom: Option<u8>) -> io::Result<()> {
        if let Some(world) = self.live.as_mut().and_then(LiveRealm::installed) {
            world.set_difficulty_scaling(custom, true);
        }
        Ok(())
    }

    fn mod_message_request(
        &mut self,
        peer: Peer,
        channel_id: u16,
        payload: Vec<u8>,
    ) -> io::Result<()> {
        let linked = self.linked(peer);
        let was_pending = self.stash_pending(peer);
        let Some(world) = self.live.as_mut().and_then(LiveRealm::installed) else { return Ok(()) };
        let hero = seat_index(peer.identity).ok().and_then(|index| self.attached[index].as_mut())
            .filter(|c| c.takes_stash_edits(peer, linked));
        match hero.and_then(|c| c.application.mod_stash()) {
            Some(mut account) => world.handle_mod_message_with_stash(peer, channel_id, &payload, Some(&mut account)),
            None => world.handle_mod_message(peer, channel_id, &payload),
        }
        // An error here would end the game for everybody; a failed image ends this session alone.
        if !was_pending && self.stash_pending(peer) && let Err(error) = self.capture_stash_edit(peer) {
            eprintln!("peer {:?}: a mod's stash edit could not be captured: {error}", peer.connection);
            self.character_mut(peer)?.application.stash_mut()?.image().fail();
        }
        Ok(())
    }

    fn take_mod_messages(&mut self, peer: Peer) -> Vec<Vec<u8>> {
        self.live
            .as_mut()
            .and_then(LiveRealm::installed)
            .map_or_else(Vec::new, |world| world.take_mod_messages(peer))
    }

    fn take_injected_packets(&mut self, peer: Peer) -> Vec<Vec<u8>> {
        self.live
            .as_mut()
            .and_then(LiveRealm::installed)
            .map_or_else(Vec::new, |world| world.take_injected_packets(peer))
    }

    fn peer_unit_id(&self, peer: Peer) -> u32 {
        self.live
            .as_ref()
            .and_then(LiveRealm::installed_ref)
            .map_or(u32::from(peer.identity.0), |world| world.peer_unit_id(peer))
    }

    fn stash_request(&mut self, peer: Peer, request: d2_gs::stash::Request) -> io::Result<()> {
        let linked = self.linked(peer);
        let hero = self.attached[seat_index(peer.identity)?].as_mut()
            .filter(|c| c.takes_stash_edits(peer, linked))
            .ok_or_else(|| io::Error::other("missing writable realm character"))?;
        let world = self.live.as_mut().and_then(LiveRealm::installed)
            .ok_or_else(|| io::Error::other("no live realm world"))?;
        if hero.application.apply_stash(world, peer, request)? {
            self.capture_stash_edit(peer)?;
        }
        Ok(())
    }

    fn stash_output(&mut self, peer: Peer, final_save: bool) -> io::Result<Vec<Vec<u8>>> {
        self.character_mut(peer)?.application.stash_mut()?.output(final_save, Vec::new())
    }

    fn input_batch(&self, peer: Peer) -> multi_peer::InputBatch {
        if self.character(peer).is_ok_and(|character| character.sale.is_some())
            || self.stash_pending(peer) {
            multi_peer::InputBatch::Deferred
        } else if self.soj.is_some() {
            multi_peer::InputBatch::ThroughSale
        } else {
            multi_peer::InputBatch::Normal
        }
    }

    fn realm_catalogue(&self) -> Option<Arc<RealmCatalogue>> {
        self.catalogue.as_ref().map(Catalogue::reader)
    }

    fn clock_announced_games(&self) -> bool {
        true
    }

    fn game_frame(&mut self, game_frame: u32) {
        if let Some(live) = &mut self.live {
            live.note_frame(game_frame);
        }
    }

    fn begin_announced_frame(&mut self) -> io::Result<()> {
        #[cfg(feature = "quic")]
        self.link_halted();
        self.frames.begin(self.window);
        if let Some(soj) = &mut self.soj {
            soj.deliver(self.live.as_mut().and_then(LiveRealm::installed));
        }
        Ok(())
    }

    fn finish_announced_frame(&mut self, now: u32) {
        self.frames.finish(self.window, now);
    }

    fn game_flags(&self, peer: Peer) -> s2c::GameFlags {
        self.character(peer)
            .expect("realm readiness requires an attached character")
            .application
            .game_flags()
    }

    fn load(&mut self, peer: Peer) -> io::Result<ApplicationLoad> {
        self.character_mut(peer)?.load()
    }

    fn queue_active_pongs(&self, peer: Peer) -> bool {
        self.character(peer)
            .is_ok_and(|character| character.application.queue_active_pongs())
    }

    fn leave_precedes_pending_hotkeys(&self) -> bool {
        true
    }

    fn advance(&mut self, _: u32, inputs: &[PeerInput]) -> io::Result<Vec<PeerReply>> {
        for input in inputs {
            self.character_mut(input.peer)?
                .application
                .apply_command(&input.message);
            #[cfg(feature = "quic")]
            let mut link_sale = None;
            if let Some(world) = self.live.as_mut().and_then(|live| live.world.as_mut()) {
                world.apply(input.peer, &input.frame);
                if let Some(soj) = &self.soj {
                    let sales = world.take_realm_soj_sales();
                    if !sales.is_empty() {
                        // One input sells one item. Capture before another command or
                        // departure can change the inventory. Only control contacts the store.
                        let snapshot = match sales.as_slice() {
                            [sequence] => soj.contribution(*sequence).and_then(|contribution| {
                                world.realm_sale_snapshot(input.peer).map(|save| (contribution, save))
                            }),
                            _ => Err(io::Error::other("ambiguous Stone sale")),
                        };
                        let lifecycle = self.lifecycle.clone();
                        #[cfg(feature = "quic")]
                        let linked = self.linked(input.peer);
                        let seller = self.character_mut(input.peer)?;
                        let (receipt, waiting) = sync_channel(1);
                        seller.sale = Some(waiting);
                        let result = snapshot.and_then(|(contribution, save)| {
                            seller.application.set_live_save(save);
                            #[cfg(feature = "quic")]
                            if linked {
                                link_sale = Some((contribution, receipt));
                                return Ok(());
                            }
                            seller.record_sale(&lifecycle, contribution, receipt)
                        });
                        if let Err(error) = result {
                            // Dropping the receipt retires only this seller. Never
                            // persist the inventory change in a separate terminal save.
                            seller.saves = None;
                            eprintln!("realm could not submit a Stone sale: {error}");
                            // A held seat's departure cannot capture the changed inventory.
                            #[cfg(feature = "quic")]
                            if linked {
                                self.link_refuse_sale(input.peer, error);
                            }
                        }
                    }
                }
            }
            // A linked sale rides the whole game's save group; it confirms when the hub commits it.
            #[cfg(feature = "quic")]
            if let Some((contribution, receipt)) = link_sale {
                let block = d2_link::streams::SaleBlock {
                    sale_id: contribution.sale.id.to_le_bytes(),
                    count: contribution.sale.weight,
                };
                self.link_sale_capture(input.peer, block, link_mode::SaleHandle::new(receipt, contribution))?;
            }
        }
        Ok(Vec::new())
    }

    fn save(&mut self, peer: Peer) -> io::Result<()> {
        self.finish_save(peer, Vec::new())
    }

    fn save_on_cleanup(&mut self, peer: Peer) -> io::Result<()> {
        let survivors = self.cleanup_candidates(peer);
        self.finish_save(peer, survivors)
    }

    fn egress_client(
        &mut self,
        peer: Peer,
    ) -> Option<(crate::egress::frame::Client, Option<usize>)> {
        self.live.as_ref()?;
        let character = self.character(peer).ok()?;
        let unit_id = character.unit_id?;
        let player = character
            .application
            .live_player(unit_id)
            .inspect_err(|error| eprintln!("live world: character unavailable: {error}"))
            .ok()?;
        let mut client = player.client;
        client.account = character.account.as_bytes().to_vec();
        client.verified_seat = Some(character.verified_seat());
        Some((client, character.application.load_priming_at()))
    }

    fn owns_egress_game(&self) -> bool {
        self.live.is_some()
    }

    fn join_act_pending(&mut self, peer: Peer) -> io::Result<bool> {
        let saved_act = self
            .character(peer)
            .map_or(0, |character| character.application.saved_act());
        let Some(live) = self.live.as_mut() else {
            return Ok(false);
        };
        if !live.ready()? {
            return Ok(true);
        }
        // Skip the act build for a character whose load will be refused.
        let needs_build = live
            .world_mut()
            .is_some_and(|world| !world.act_resident_or_building(saved_act));
        if needs_build
            && self
                .character(peer)
                .is_ok_and(|character| character.application.load_will_be_refused())
        {
            return Ok(false);
        }
        // Wait for the saved act to build in the background without installing the world.
        Ok(self
            .live
            .as_mut()
            .and_then(|live| live.world_mut())
            .is_some_and(|world| !world.join_act_ready(saved_act)))
    }

    fn live_admit(
        &mut self,
        peer: Peer,
        client: crate::egress::frame::Client,
        bootstrap: &[ServerMessage],
        priming_at: Option<usize>,
        queue_load: multi_peer::QueueLoad<'_>,
    ) -> Result<(), multi_peer::AdmitError> {
        let entered = self.enter(peer, client, bootstrap, priming_at, queue_load);
        if let Err(multi_peer::AdmitError::Rejected(_)) = &entered {
            // A linked seat departs in `link_retire` with the image the hub already has.
            self.character_mut(peer)?.saves = None;
            if let Some(world) = self.live.as_mut().and_then(LiveRealm::installed) {
                world.turn_away(peer);
            }
        }
        entered
    }

    fn live_eof_reason(&self, peer: Peer) -> Option<u8> {
        // The classic realm forces a timeout on EOF, so the event carries the account.
        match &self.character(peer).ok()?.application {
            Admission::Classic(_) => Some(multi_peer::DISCONNECT_TIMED_OUT),
            Admission::Native(_) => None,
        }
    }

    fn live_remove(&mut self, peer: Peer, departure: multi_peer::LiveDeparture) {
        #[cfg(feature = "quic")]
        if self.linked(peer) {
            // The survivors are sealed before the leaver's cleanup changes them; the leaver's
            // final capture follows its removal, and its terminal save has then been taken.
            self.link_check_leaver(peer);
            let survivors = self.link_survivors(peer);
            if let Some(world) = self.live.as_mut().and_then(|live| live.world.as_mut()) {
                world.depart(peer, departure);
            }
            let result = self.link_depart(peer, survivors);
            if let Ok(character) = self.character_mut(peer) {
                character.cleanup_result = Some(result);
            }
            return;
        }
        // A leave can remove the player before the terminal write is acknowledged.
        // Capture the others before trade, party and quest cleanup changes them.
        let survivors = self.cleanup_candidates(peer);
        if let Some(soj) = &mut self.soj {
            soj.departed(peer);
        }
        if let Some(world) = self.live.as_mut().and_then(|live| live.world.as_mut()) {
            world.depart(peer, departure);
        }
        if !survivors.is_empty() {
            let result = self.finish_save(peer, survivors);
            if let Ok(character) = self.character_mut(peer) {
                character.cleanup_result = Some(result);
            }
        }
    }

    fn take_quest_leave(&mut self) -> Option<Peer> {
        self.live.as_mut()?.world.as_mut()?.take_quest_leave(None)
    }

    fn take_disconnect_requests(&mut self) -> Vec<(Peer, u8)> {
        let mut world = self.live.as_mut().and_then(|live| live.world.as_mut());
        let mut requests = world.as_deref_mut().map(LiveWorld::take_disconnect_requests).unwrap_or_default();
        for seller in self.attached.iter_mut().flatten() {
            let Some(receipt) = &seller.sale else { continue };
            let confirmed = match receipt.try_recv() {
                Ok(()) => true,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => false,
            };
            seller.sale = None;
            if let Some(world) = world.as_deref_mut() {
                world.finish_realm_sale(seller.peer, confirmed);
            }
            if !confirmed {
                // A failed receipt can mean the reply was lost after commit. Reload
                // the authoritative character on a new connection in either case.
                seller.saves = None;
                requests.push((seller.peer, multi_peer::DISCONNECT_TIMED_OUT));
            }
        }
        #[cfg(feature = "quic")]
        requests.extend(self.link_lost_peers());
        requests
    }

    #[cfg(feature = "quic")]
    fn take_ended_joiners(&mut self) -> Vec<Peer> {
        self.link_ending_peers()
    }

    fn live_queue(&mut self, peer: Peer, messages: &[ServerMessage]) {
        if let Some(world) = self.live.as_mut().and_then(|live| live.world.as_mut()) {
            world.queue(peer, messages);
        }
    }

    fn live_pong_pending(&self, peer: Peer) -> bool {
        self.live.as_ref().is_some_and(|live| live.pong_pending(peer))
    }

    fn live_frame(
        &mut self,
        game_frame: u32,
        room_output: BTreeMap<Peer, Vec<ServerMessage>>,
    ) -> io::Result<Vec<Peer>> {
        let Some(world) = self.live.as_mut().and_then(|live| live.world.as_mut()) else {
            return Ok(Vec::new());
        };
        let entered = world.frame(game_frame, room_output)?;
        if let Some(soj) = &mut self.soj {
            soj.entered(&entered, &self.lifecycle)?;
        }
        // Save the character immediately after processing the player's death,
        // without coalescing into an in-flight periodic checkpoint.
        let deaths = world.take_death_saves();
        let (traded, moved) = world.take_link_capture_triggers();
        #[cfg(feature = "quic")]
        if self.link.is_some() {
            use d2_link::streams::SaveReason;
            let audit = world.take_audit_events();
            if traded || moved {
                self.link_exchanged();
            }
            if !audit.is_empty() {
                self.link_emit_world_audit(audit);
            }
            if !deaths.is_empty() {
                self.link_event_capture(SaveReason::Death)?;
            }
            if traded {
                self.link_event_capture(SaveReason::Trade)?;
            }
            if moved {
                self.link_event_capture(SaveReason::ItemMove)?;
            }
            return Ok(entered);
        }
        let _ = (traded, moved);
        let saves: Vec<_> = deaths
            .into_iter()
            .map(|peer| (peer, world.save_state(peer)))
            .collect();
        for (peer, save) in saves {
            let lifecycle = self.lifecycle.clone();
            let character = self.character_mut(peer)?;
            character.application.set_live_save(save);
            character.save_death(&lifecycle)?;
        }
        for character in self.attached.iter_mut().flatten() {
            character.flush_pending_death_save(&self.lifecycle)?;
        }
        Ok(entered)
    }

    fn live_flush(
        &mut self,
        peer: Peer,
        send_status_updates: bool,
        send: &mut dyn FnMut(&[u8]) -> usize,
    ) -> crate::egress::flush::FlushOutcome {
        // Keep load completion queued until the ledger has ordered this entry.
        // A terminal flush never waits for the controller.
        if send_status_updates && self.soj.as_ref().is_some_and(|soj| soj.awaiting_entry(peer)) {
            return Default::default();
        }
        self.live
            .as_mut()
            .and_then(|live| live.world.as_mut())
            .map(|world| world.flush_with(peer, send_status_updates, send))
            .unwrap_or_default()
    }

    fn save_frame_checkpoints(
        &mut self,
        frame: u32,
        survivors: &mut dyn Iterator<Item = Peer>,
        watchdog_expiries: &[Peer],
    ) -> io::Result<()> {
        let ordinary = self.frames.take_checkpoint(!watchdog_expiries.is_empty());
        #[cfg(feature = "quic")]
        if self.link.is_some() {
            if ordinary || frame.is_multiple_of(crate::shared_stash::INTERVAL) {
                for peer in survivors {
                    if self.character(peer)?.application.stash().is_some() {
                        self.character_mut(peer)?.application.stash_mut()?.checkpoint();
                    }
                }
            }
            return self.link_checkpoint(ordinary);
        }
        if ordinary || frame.is_multiple_of(crate::shared_stash::INTERVAL) {
            for peer in survivors {
                if self.character(peer)?.application.stash().is_some() {
                    self.character_mut(peer)?.application.stash_mut()?.checkpoint();
                } else if !ordinary {
                    continue;
                }
                if let Some(world) = self.live.as_mut().and_then(|live| live.world.as_mut()) {
                    let save = world.save_state(peer);
                    self.character_mut(peer)?.application.set_live_save(save);
                }
                self.character(peer)?.checkpoint(&self.lifecycle)?;
            }
        }
        Ok(())
    }

    fn retire(&mut self, peer: Peer) -> io::Result<()> {
        let slot = &mut self.attached[seat_index(peer.identity)?];
        if !slot
            .as_ref()
            .is_some_and(|character| character.peer == peer)
        {
            return Err(io::Error::other("realm retired an unknown character"));
        }
        *slot = None;
        #[cfg(feature = "quic")]
        self.link_retire(peer);
        let remaining = self.attached.iter().flatten().count();
        if remaining == 0 {
            // Order the last data owner's retirement against ACK start without the bank.
            // Control still needs the old seat to process its queued final save.
            self.promotion.seal();
        }
        if let Some(catalogue) = &self.catalogue {
            catalogue.set_attached_count(self.game_id, remaining);
        }
        let retired = relay_lifecycle(&self.lifecycle, Lifecycle::Retired(peer));
        if remaining == 0 {
            self.stop.request_stop();
        }
        retired
    }

    fn claim_realm(
        &mut self,
        connection: ConnectionId,
        request: &JoinGame,
        available: &[PeerIdentity],
    ) -> io::Result<RealmClaim> {
        self.claim_realm_at(connection, request, available, None, Instant::now)
    }

    fn claim_realm_verified(
        &mut self,
        connection: ConnectionId,
        request: &JoinGame,
        available: &[PeerIdentity],
        login: Option<&crate::realm_proof::VerifiedLogin>,
    ) -> io::Result<RealmClaim> {
        self.claim_realm_at(connection, request, available, login, Instant::now)
    }

    #[cfg(feature = "quic")]
    fn claim_realm_with_lease(
        &mut self,
        connection: ConnectionId,
        request: &JoinGame,
        available: &[PeerIdentity],
        login: Option<&crate::realm_proof::VerifiedLogin>,
        lease: &mut Option<multi_peer::TakenLease>,
    ) -> io::Result<RealmClaim> {
        // A host without a link never holds a ticket seat: leaving the lease aborts it.
        if self.link.is_some() {
            self.link_claim(connection, request, available, login, lease)
        } else {
            self.claim_realm_verified(connection, request, available, login)
        }
    }
}

impl RealmApplication<'_> {
    fn enter(
        &mut self,
        peer: Peer,
        client: crate::egress::frame::Client,
        bootstrap: &[ServerMessage],
        priming_at: Option<usize>,
        queue_load: multi_peer::QueueLoad<'_>,
    ) -> Result<(), multi_peer::AdmitError> {
        let character = self.character(peer)?;
        let unit_id = character
            .unit_id
            .ok_or_else(|| io::Error::other("live world admitted an unloaded character"))?;
        let player = character.application.live_player(unit_id).map_err(multi_peer::AdmitError::Rejected)?;
        let native = matches!(character.application, Admission::Native(_));
        let stash = character.application.stash().map(|s| s.value.clone());
        let live = self
            .live
            .as_mut()
            .ok_or_else(|| io::Error::other("realm game has no live world"))?;
        // The host parks JoinAct until the build finished (`join_act_pending`), so this
        // waits only for a caller that skipped that check.
        let (enabled, creator) = live.zones.choice();
        let world = live.install(&self.next_unit_id)?;
        if native {
            world.configure_terror_zones(enabled, creator);
        }
        if let Some(stash) = stash {
            world.validate_shared_stash(&player, &stash).map_err(multi_peer::AdmitError::Rejected)?;
        }
        world.stage_admit(peer, client, &player, bootstrap, priming_at, queue_load)?;
        if native {
            let original = world.save_state(peer);
            self.character_mut(peer)?
                .application
                .establish_baseline(original)
                .map_err(multi_peer::AdmitError::Rejected)?;
        }
        let world = self.live.as_mut().and_then(LiveRealm::installed).expect("installed above");
        world.commit_admit(peer)?;
        #[cfg(feature = "quic")]
        {
            if native {
                let (level, xp, gold) = world.save_state(peer).audit_vitals();
                let stash_gold = self
                    .character(peer)
                    .ok()
                    .and_then(|character| character.application.stash())
                    .map_or(0, |stash| link_mode::shared_stash_total_gold(&stash.value));
                self.link_seed_audit_baseline(peer, level, xp, gold, stash_gold);
            }
            self.link_seat_live(peer, true);
        }
        Ok(())
    }

    /// Whether an edit of this player's account stash still waits for its write.
    fn stash_pending(&self, peer: Peer) -> bool {
        self.character(peer).is_ok_and(|c| c.application.stash().is_some_and(|s| s.pending()))
    }

    /// Hands the character and the account stash of an accepted edit to the writer as one pair.
    fn capture_stash_edit(&mut self, peer: Peer) -> io::Result<()> {
        #[cfg(feature = "quic")]
        if self.linked(peer) {
            return self.link_event_capture(d2_link::streams::SaveReason::Stash);
        }
        // The controller must commit the exact accepted inventory, even if an
        // earlier periodic checkpoint is waiting. Defer this peer until then.
        let world = self.live.as_mut().and_then(LiveRealm::installed)
            .ok_or_else(|| io::Error::other("no live realm world"))?;
        let save = world.save_state(peer);
        let hero = self.character_mut(peer)?;
        hero.application.set_live_save(save);
        let image = hero.application.realm_save_image()
            .ok_or_else(|| io::Error::other("missing paired account save"))?;
        let capture = hero.saves.as_ref().ok_or_else(|| io::Error::other("missing realm save fence"))?;
        let event = Lifecycle::Stash(capture.capture(image, None));
        relay_lifecycle(&self.lifecycle, event)
    }

    /// Whether the hub link owns this seat's saves.
    fn linked(&self, peer: Peer) -> bool {
        #[cfg(feature = "quic")]
        return self.has_link_seat(peer);
        #[cfg(not(feature = "quic"))]
        {
            let _ = peer;
            false
        }
    }

    fn claim_realm_at(
        &mut self,
        connection: ConnectionId,
        request: &JoinGame,
        available: &[PeerIdentity],
        login: Option<&crate::realm_proof::VerifiedLogin>,
        now: impl FnOnce() -> Instant,
    ) -> io::Result<RealmClaim> {
        // The data thread also retires peers. Reject the generation before trying
        // the bank, which control may still be holding for a previously started ACK.
        if request.game_id != self.game_id || self.promotion.is_sealed() {
            return Ok(RealmClaim::Rejected);
        }
        if let Some(login) = login
            && !login.allows_native_edition(self.game_edition)
        {
            return Ok(RealmClaim::Rejected);
        }
        let mut bank = match self.bank.try_lock() {
            Ok(bank) => bank,
            Err(TryLockError::WouldBlock) => return Ok(RealmClaim::Deferred),
            Err(TryLockError::Poisoned(_)) => {
                return Err(io::Error::other("realm seat lock poisoned"));
            }
        };
        if bank.closed {
            return Ok(RealmClaim::Rejected);
        }
        let now = now();
        let Some(index) = SEAT_IDENTITIES[..bank.capacity]
            .iter()
            .enumerate()
            .find_map(|(index, identity)| {
                (available.contains(identity) && bank.slots[index].matches(request, now))
                    .then_some(index)
            })
        else {
            return Ok(RealmClaim::Rejected);
        };
        if self.attached[index].is_some() {
            return Err(io::Error::other(
                "realm attempted to replace an attached connection",
            ));
        }
        let unit_id = NonZeroU32::new(self.next_unit_id.load(Ordering::Relaxed))
            .ok_or_else(|| io::Error::other("realm unit IDs exhausted"))?;
        let Some(account) = bank.slots[index].identity().map(|id| id.account.as_str()) else {
            return Ok(RealmClaim::Rejected);
        };
        let Some(account_slot) = self.account_caps.try_acquire(account) else {
            return Ok(RealmClaim::Rejected);
        };
        let dev_menu = seat_dev_menu(self.link_ticket_guard(), &self.dev_menu_accounts, account);
        let claim = bank
            .attach(index, connection, request, now)
            .expect("realm seat matches under the claim lock");
        drop(bank);
        let verified_entitlements = login.map(|l| l.entitlements);
        self.install_claim(index, connection, claim, verified_entitlements, now, account_slot, unit_id, dev_menu)
    }

    /// `Some(false)` on a linked game, so a seat claimed through the realm path there can never consult the Phase-1 list.
    fn link_ticket_guard(&self) -> Option<bool> {
        #[cfg(feature = "quic")]
        return self.link.is_some().then_some(false);
        #[cfg(not(feature = "quic"))]
        None
    }

    /// Announces a seat the bank attached and installs its character.
    #[allow(clippy::too_many_arguments)]
    fn install_claim(
        &mut self,
        index: usize,
        connection: ConnectionId,
        claim: ClaimedCharacter<Admission>,
        verified_entitlements: Option<u32>,
        now: Instant,
        account_slot: crate::realm_proof::AccountSlot,
        unit_id: NonZeroU32,
        dev_menu: bool,
    ) -> io::Result<RealmClaim> {
        let identity = SEAT_IDENTITIES[index];
        let peer = Peer {
            identity,
            connection,
        };
        if let Some(live) = &mut self.live {
            live.zones.claim(&claim.fence.identity, connection);
        }
        let account = claim.fence.identity.account.clone();
        let (ticket, application, saves) =
            claim.announce(&self.lifecycle, peer, now, verified_entitlements)?;
        self.next_unit_id
            .store(unit_id.get().wrapping_add(1), Ordering::Relaxed);
        self.attached[index] = Some(AttachedCharacter {
            peer,
            pending_unit_id: Some(unit_id),
            unit_id: None,
            application,
            saves,
            sale: None,
            pending_death_save: None,
            cleanup_result: None,
            account,
            dev_menu,
            _account_slot: Some(account_slot),
        });
        if let Some(catalogue) = &self.catalogue {
            catalogue.set_attached_count(self.game_id, self.attached.iter().flatten().count());
        }
        Ok(RealmClaim::Accepted(AuthorizedPeer { identity, ticket }))
    }
}

impl AttachedCharacter {
    /// Whether `peer` may change the account stash now: a writable character with no open sale.
    fn takes_stash_edits(&self, peer: Peer, linked: bool) -> bool {
        self.peer == peer && (self.saves.is_some() || linked) && self.sale.is_none()
    }

    /// What the world may trust about this seat; only admission sets it.
    fn verified_seat(&self) -> crate::builtins::dev_menu::VerifiedSeat {
        crate::builtins::dev_menu::VerifiedSeat {
            account: self.account.trim().to_ascii_lowercase(),
            dev_menu: self.dev_menu,
        }
    }

    fn load(&mut self) -> io::Result<ApplicationLoad> {
        let unit_id = self
            .pending_unit_id
            .take()
            .ok_or_else(|| io::Error::other("realm character already attempted to load"))?;
        self.unit_id = Some(unit_id);
        self.application.load_for_peer(unit_id)
    }

    fn save(&mut self, lifecycle: &SyncSender<Lifecycle>, survivors: Vec<CapturedSave>) -> io::Result<()> {
        self.pending_death_save = None;
        let Some(image) = self.application.take_realm_save_image() else {
            return Ok(());
        };
        let Some(capture) = &self.saves else {
            return Ok(());
        };
        if survivors.is_empty() {
            capture.relay(lifecycle, Some(image), true)
        } else {
            relay_lifecycle(lifecycle, Lifecycle::Cleanup(capture.capture(image, None), survivors))
        }
    }

    fn record_sale(
        &self,
        lifecycle: &SyncSender<Lifecycle>,
        contribution: soj::Contribution,
        receipt: SyncSender<()>,
    ) -> io::Result<()> {
        let capture = self.saves.as_ref().ok_or_else(|| io::Error::other("missing seller fence"))?;
        let image = self.application.realm_save_image()
            .ok_or_else(|| io::Error::other("missing seller save"))?;
        // Never coalesce a sale with an in-flight periodic checkpoint.
        let save = capture.capture(image, None);
        relay_lifecycle(lifecycle, Lifecycle::Sale(save, contribution, receipt))
    }

    fn checkpoint(&self, lifecycle: &SyncSender<Lifecycle>) -> io::Result<()> {
        self.saves.as_ref().map_or(Ok(()), |saves| {
            saves.relay(lifecycle, self.application.realm_save_image(), false)
        })
    }

    fn save_death(&mut self, lifecycle: &SyncSender<Lifecycle>) -> io::Result<()> {
        let Some(image) = self.application.realm_save_image() else {
            return Ok(());
        };
        let Some(saves) = &self.saves else {
            return Ok(());
        };
        self.pending_death_save = saves.relay_death(lifecycle, image)?;
        Ok(())
    }

    fn flush_pending_death_save(&mut self, lifecycle: &SyncSender<Lifecycle>) -> io::Result<()> {
        let Some(image) = self.pending_death_save.take() else {
            return Ok(());
        };
        let Some(saves) = &self.saves else {
            return Ok(());
        };
        self.pending_death_save = saves.relay_death(lifecycle, image)?;
        Ok(())
    }
}

impl RealmApplication<'_> {
    fn cleanup_candidates(&mut self, peer: Peer) -> Vec<CapturedSave> {
        if self.stop.is_requested() || !self.character(peer).is_ok_and(|c| c.saves.is_some()) {
            return Vec::new();
        }
        // Admission probes have no live clients. Only this world's current
        // connections can participate, including when a seat has been reused.
        let Some(world) = self.live.as_mut().and_then(LiveRealm::installed) else {
            return Vec::new();
        };
        world.cleanup_peers(peer).into_iter().filter_map(|other| {
            let character = self.attached[seat_index(other.identity).ok()?].as_mut()?;
            if character.peer != other {
                return None;
            }
            let capture = character.saves.as_ref()?;
            character.application.set_live_save(world.save_state(other));
            let image = character.application.realm_save_image()?;
            // This conditional image travels in the terminal event. It neither
            // consumes a periodic permit nor supersedes a pending checkpoint.
            Some(capture.capture(image, None))
        }).collect()
    }

    fn finish_save(&mut self, peer: Peer, survivors: Vec<CapturedSave>) -> io::Result<()> {
        if let Some(result) = self.character_mut(peer)?.cleanup_result.take() {
            return result;
        }
        #[cfg(feature = "quic")]
        if self.linked(peer) {
            return self.link_depart(peer, None);
        }
        let lifecycle = self.lifecycle.clone();
        if let Some(world) = self.live.as_mut().and_then(LiveRealm::installed) {
            let save = world.save_state(peer);
            world.forget(peer);
            self.character_mut(peer)?.application.set_live_save(save);
        }
        self.character_mut(peer)?.save(&lifecycle, survivors)
    }

    fn character(&self, peer: Peer) -> io::Result<&AttachedCharacter> {
        self.attached[seat_index(peer.identity)?]
            .as_ref()
            .filter(|character| character.peer == peer)
            .ok_or_else(|| io::Error::other("realm character is not attached to this connection"))
    }

    fn character_mut(&mut self, peer: Peer) -> io::Result<&mut AttachedCharacter> {
        self.attached[seat_index(peer.identity)?]
            .as_mut()
            .filter(|character| character.peer == peer)
            .ok_or_else(|| io::Error::other("realm character is not attached to this connection"))
    }
}

fn seat_index(identity: PeerIdentity) -> io::Result<usize> {
    SEAT_IDENTITIES
        .iter()
        .position(|candidate| *candidate == identity)
        .ok_or_else(|| io::Error::other("unknown realm seat identity"))
}

/// A link seat's signed ticket alone decides; only a seat without a link uses the operator's Phase-1 list.
pub(crate) fn seat_dev_menu(link_ticket: Option<bool>, phase1: &DevMenuAccounts, account: &str) -> bool {
    match link_ticket {
        Some(bit) => bit,
        None => phase1.allows(account),
    }
}

fn invalid_input(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, time::UNIX_EPOCH};

    use super::{store::Store, *};
    use d2_save::save_header::{HEADER_LEN, MAGIC, VERSION, checksum};
    use d2_gs::{d2gs::GameLogon, d2gs_messages::ClientMessage};

    struct Probe;
    const TEST_REVISION: u64 = 17;

    #[test]
    fn sequential_game_ids_stay_below_the_reserved_token_without_wrapping() {
        let two = NonZeroU16::new(2).unwrap();
        let three = NonZeroU16::new(3).unwrap();
        assert_eq!(last_game_id(65_534, NonZeroU16::MIN).unwrap(), 65_534);
        assert_eq!(last_game_id(65_533, two).unwrap(), 65_534);
        for (start, count) in [(65_534, two), (65_534, three), (2, NonZeroU16::MAX)] {
            assert_eq!(
                last_game_id(start, count).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn game_count_parses_limited_and_unlimited_values() {
        assert_eq!("0".parse::<GameCount>().unwrap(), GameCount::Unlimited);
        assert_eq!("unlimited".parse::<GameCount>().unwrap(), GameCount::Unlimited);
        assert_eq!("UNLIMITED".parse::<GameCount>().unwrap(), GameCount::Unlimited);
        assert_eq!(GameCount::Unlimited.to_string(), "unlimited");

        let one = NonZeroU16::MIN;
        let max_valid = NonZeroU16::new(MAX_GAME_ID).unwrap();
        assert_eq!("1".parse::<GameCount>().unwrap(), GameCount::limited(one));
        assert_eq!("65534".parse::<GameCount>().unwrap(), GameCount::limited(max_valid));
        assert_eq!(GameCount::limited(max_valid).to_string(), "65534");

        for invalid in ["", "-1", "65535", "65536", "many"] {
            assert_eq!(
                invalid.parse::<GameCount>().unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn game_id_pool_limited_allocates_sequentially_and_exhausts() {
        let two = NonZeroU16::new(2).unwrap();
        let (mut pool, range) = GameIdPool::new(40_001, GameCount::Limited(two)).unwrap();
        assert_eq!(range, 40_001..=40_002);
        assert!(!pool.is_exhausted());
        assert!(pool.has_available(|_| false));
        assert_eq!(pool.allocate(|_| false), Some(40_001));
        assert!(!pool.is_exhausted());
        assert_eq!(pool.allocate(|_| false), Some(40_002));
        assert!(pool.is_exhausted());
        assert!(!pool.has_available(|_| false));
        assert_eq!(pool.allocate(|_| false), None);

        for (start, count) in [
            (0, GameCount::Unlimited),
            (u16::MAX, GameCount::Unlimited),
            (65_534, GameCount::Limited(two)),
        ] {
            assert_eq!(
                GameIdPool::new(start, count).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn game_id_pool_unlimited_wraps_skips_active_and_never_exhausts() {
        let (mut pool, range) = GameIdPool::new(65_533, GameCount::Unlimited).unwrap();
        assert_eq!(range, 65_533..=65_534);
        assert!(!pool.is_exhausted());

        assert_eq!(pool.allocate(|_| false), Some(65_533));
        assert_eq!(pool.allocate(|id| id == 65_533), Some(65_534));
        assert!(!pool.is_exhausted());
        assert!(!pool.has_available(|id| matches!(id, 65_533 | 65_534)));
        assert_eq!(pool.allocate(|id| matches!(id, 65_533 | 65_534)), None);

        assert!(pool.has_available(|id| id == 65_533));
        assert_eq!(pool.allocate(|id| id == 65_533), Some(65_534));
        assert_eq!(pool.allocate(|id| id == 65_534), Some(65_533));
        assert_eq!(pool.allocate(|_| false), Some(65_534));
        assert_eq!(pool.allocate(|_| false), Some(65_533));
        assert!(!pool.is_exhausted());

        let (mut single, single_range) = GameIdPool::new(65_534, GameCount::Unlimited).unwrap();
        assert_eq!(single_range, 65_534..=65_534);
        assert!(!single.is_exhausted());
        assert!(single.has_available(|_| false));
        assert_eq!(single.allocate(|_| false), Some(65_534));
        assert!(!single.is_exhausted());
        assert!(!single.has_available(|id| id == 65_534));
        assert_eq!(single.allocate(|id| id == 65_534), None);
        assert!(single.has_available(|_| false));
        assert_eq!(single.allocate(|_| false), Some(65_534));
    }

    #[test]
    fn public_catalogue_accepts_unlimited_range_through_65534() {
        let (_, range) = GameIdPool::new(40_001, GameCount::Unlimited).unwrap();
        let valid = BTreeMap::from([
            (40_001, String::from("Alpha")),
            (65_534, String::from("Omega")),
        ]);
        assert!(Catalogue::new(valid, range.clone()).unwrap().is_some());
        for bad_id in [40_000, u16::MAX] {
            let invalid = BTreeMap::from([(bad_id, String::from("Out"))]);
            assert_eq!(
                Catalogue::new(invalid, range.clone()).err().unwrap().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[derive(Default)]
    pub(super) struct PoolTestBackendState {
        pub(super) replies: BTreeMap<u32, Vec<u8>>,
        pub(super) events: Vec<Vec<u8>>,
        pub(super) heartbeats: Vec<Vec<u8>>,
    }

    struct PoolTestBackend(Arc<Mutex<PoolTestBackendState>>);

    impl RealmBackend for PoolTestBackend {
        fn publish_heartbeat(
            &mut self,
            _gsid: u32,
            heartbeat: &[u8],
            _endpoint: Option<&[u8]>,
        ) -> io::Result<()> {
            self.0.lock().unwrap().heartbeats.push(heartbeat.to_vec());
            Ok(())
        }

        fn pop_request(&mut self, _gsid: u32) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn put_reply(&mut self, seq: u32, packet: &[u8]) -> io::Result<()> {
            self.0.lock().unwrap().replies.insert(seq, packet.to_vec());
            Ok(())
        }

        fn push_events(&mut self, packets: &[&[u8]]) -> io::Result<()> {
            self.0
                .lock()
                .unwrap()
                .events
                .extend(packets.iter().map(|packet| packet.to_vec()));
            Ok(())
        }

        fn put_account_entitlements(&mut self, _account: &[u8], _entitlements: u32) -> io::Result<()> {
            Ok(())
        }

        fn load_character(
            &mut self,
            _account: &[u8],
            _character: &[u8],
        ) -> io::Result<Option<LoadedCharacter>> {
            Ok(None)
        }

        fn load_pair(
            &mut self,
            _account: &[u8],
            _character: &[u8],
            _revision: u64,
            _original: &[u8],
        ) -> io::Result<Option<backend::LoadedStash>> {
            Ok(None)
        }

        fn save_character(
            &mut self,
            _account: &[u8],
            _character: &[u8],
            _expected_revision: u64,
            _original: &[u8],
            _snapshot: &[u8],
        ) -> io::Result<SaveOutcome> {
            Ok(SaveOutcome::Stale)
        }

        fn save_character_with_soj(
            &mut self,
            _account: &[u8],
            _character: &[u8],
            _expected_revision: u64,
            _original: &[u8],
            _snapshot: &[u8],
            _scope: backend::SojScope,
            _sale: backend::SojSale,
        ) -> io::Result<SaveOutcome> {
            Ok(SaveOutcome::Stale)
        }

        fn save_pair(
            &mut self,
            _account: &[u8],
            _character: &[u8],
            _revision: u64,
            _original: &[u8],
            _snapshot: &[u8],
            _stash: &backend::LoadedStash,
            _updated: &[u8],
            _sale: Option<(backend::SojScope, backend::SojSale)>,
        ) -> io::Result<backend::PairSaveOutcome> {
            Ok(backend::PairSaveOutcome::Stale)
        }

        fn soj_enroll(&mut self, _scope: backend::SojScope) -> io::Result<backend::SojCursor> {
            Ok(backend::SojCursor { sold: 0, epoch: 0 })
        }

        fn soj_poll(
            &mut self,
            _scope: backend::SojScope,
            _after: backend::SojCursor,
        ) -> io::Result<Vec<backend::SojCursor>> {
            Ok(Vec::new())
        }
    }

    pub(super) fn pool_test_control(maxgame: u32) -> (Control, Arc<Mutex<PoolTestBackendState>>) {
        let state = Arc::new(Mutex::new(PoolTestBackendState::default()));
        let control = Control {
            endpoint: None,
            shared_stash: false,
            backend: Box::new(PoolTestBackend(Arc::clone(&state))),
            periodic_save_frames: Config::DEFAULT_PERIODIC_SAVE_FRAMES,
            dev_menu_accounts: Arc::default(),
            #[cfg(feature = "quic")]
            link: None,
            gsid: 7,
            heartbeat: GsRecord {
                ip: [127, 0, 0, 1],
                game_port: 4000,
                maxgame,
                live: 0,
                full: 0,
                labels: Vec::new(),
            },
            event_sequence: 0,
            write_saves: false,
            catalogue: None,
            exit_events: None,
            live_create: None,
            live_world: None,
        };
        (control, state)
    }

    pub(super) fn encode_create_request(seqno: u32, name: &str) -> Vec<u8> {
        use d2_realm::control::{ControlPacket, GsControl, Strings, encode_gs_control};

        encode_gs_control(&ControlPacket {
            packet_type: 0x20,
            seqno,
            body: GsControl::CreateGameReq {
                ladder: 0,
                expansion: 1,
                difficulty: 0,
                hardcore: 0,
                tail: Strings {
                    items: vec![name.as_bytes().to_vec(), Vec::new(), Vec::new()],
                    terminated: true,
                },
            },
        })
    }

    pub(super) fn decode_game_reply(packet: &[u8]) -> (u32, u32) {
        use d2_realm::control::{Dialect, GsControl, decode_gs_control};

        let decoded = decode_gs_control(packet, false, Dialect::Realmd).unwrap();
        let GsControl::GameReply { result, gameid } = decoded.body else {
            panic!("expected GameReply, got {:?}", decoded.body);
        };
        (result, gameid)
    }

    fn logon(hash: u32) -> JoinGame {
        let bytes = GameLogon {
            game_hash: hash,
            game_token: 41_001,
            character_class: 1,
            locale: 0,
            character_name: "RealmProbe",
        }
        .encode()
        .unwrap();
        let ClientMessage::JoinGame(request) = ClientMessage::decode(&bytes).unwrap() else {
            panic!("expected GAMELOGON");
        };
        request
    }

    fn fixture_join() -> Join {
        Join {
            game_id: 41_001,
            token: 41_001,
            character: "RealmProbe".into(),
            account: "ProbeAccount".into(),
            guild_tag: Vec::new(),
        }
    }

    fn ticket(join: &Join) -> JoinTicket {
        JoinTicket::for_character(0, 41_001, &join.character, 1).unwrap()
    }

    fn grant(seat: &mut Seat<Probe>, join: &Join, now: Instant) -> bool {
        seat.publish(
            join,
            ticket(join),
            Probe,
            loaded_save(),
            || now,
            || Ok(true),
        )
        .unwrap()
    }

    #[test]
    fn one_seat_claim_defers_during_ack_and_checks_the_original_deadline() {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(5);
        let mut seats = SeatBank::new(1);
        assert!(grant(&mut seats.slots[0], &fixture_join(), started));
        let bank = Mutex::new(seats);
        let request = logon(0);
        let ack = bank.lock().unwrap();
        let deferred = try_attach_single(&bank, ConnectionId(1), &request, deadline, || {
            panic!("busy claim must return before sampling time")
        });
        assert!(matches!(deferred, Err(error) if error.kind() == io::ErrorKind::WouldBlock));
        drop(ack);

        let expired = try_attach_single(&bank, ConnectionId(1), &request, deadline, || deadline);
        assert!(matches!(expired, Ok(None)));

        let later_deadline = deadline + Duration::from_secs(1);
        let fresh = try_attach_single(&bank, ConnectionId(2), &request, later_deadline, || {
            deadline
        });
        assert!(matches!(fresh, Ok(Some((_, at))) if at == deadline));
    }

    fn loaded_save() -> LoadedSave {
        LoadedSave {
            revision: TEST_REVISION,
            baseline: None,
        }
    }

    fn capture_fixture(index: usize, connection: u64) -> CaptureSaves {
        let join = fixture_join();
        CaptureSaves {
            peer: Peer {
                identity: SEAT_IDENTITIES[index],
                connection: ConnectionId(connection),
            },
            fence: SaveFence {
                identity: RealmIdentity {
                    account: join.account,
                    character: join.character,
                },
                revision: TEST_REVISION,
            },
            checkpoint_pending: Arc::new(AtomicBool::new(false)),
            death_pending: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn baseline_fixture() -> Vec<u8> {
        let mut bytes = vec![0_u8; HEADER_LEN];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&VERSION.to_le_bytes());
        bytes[8..12].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        let checksum = checksum(&bytes);
        bytes[12..16].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    #[test]
    fn save_lookup_results_select_whether_an_offer_can_be_prepared() {
        for kind in [
            io::ErrorKind::InvalidData,
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::TimedOut,
        ] {
            assert!(save_for_offer(Err(io::Error::from(kind))).is_none());
        }
        assert!(save_for_offer(Ok(None)).is_none());

        let bytes = baseline_fixture();
        let saved = save_for_offer(Ok(Some(LoadedCharacter {
            version: TEST_REVISION,
            bytes: bytes.clone(),
        })))
        .unwrap();
        assert_eq!(saved.version, TEST_REVISION);
        assert_eq!(saved.bytes, bytes);
    }

    pub(super) fn fixture_image(changed: bool) -> RealmSaveImage {
        let mut records = [0; 64];
        if changed {
            records[..4].copy_from_slice(&[0x24, 0x80, 0, 0]);
        }
        RealmSaveImage::from_fixture_records(records)
    }

    fn save_event(receiver: &Receiver<Lifecycle>) -> CapturedSave {
        let Lifecycle::Save(mut save) = receiver.try_recv().unwrap() else {
            panic!("expected a save event");
        };
        save.at = UNIX_EPOCH + Duration::from_secs(123);
        save
    }

    fn committed_fixture(capture: &CaptureSaves, bytes: Vec<u8>) -> CommittedSave {
        CommittedSave {
            stash: None,
            peer: capture.peer,
            fence: capture.fence.clone(),
            revision: capture.fence.revision,
            checksum: RealmSaveImage::loaded_checksum(&bytes),
            stored: bytes.clone(),
            cached: bytes,
        }
    }

    fn fresh_realm_fixture(version: u32, status: u8) -> (Tables, Join, Vec<u8>) {
        let install = std::env::var_os("D2_SERVER_TEST_DATA").expect("set D2_SERVER_TEST_DATA");
        let mut archives =
            crate::data_source::DataSource::open_legacy(std::path::Path::new(&install), true)
                .unwrap();
        let tables = Tables::Classic(PreparedCharacterTables::read(&mut archives).unwrap());
        let join = fixture_join();
        let mut fresh = baseline_fixture();
        fresh[4..8].copy_from_slice(&version.to_le_bytes());
        fresh[20..20 + join.character.len()].copy_from_slice(join.character.as_bytes());
        fresh[36] = status;
        fresh[43] = 1;
        let sum = checksum(&fresh);
        fresh[12..16].copy_from_slice(&sum.to_le_bytes());
        (tables, join, fresh)
    }

    #[test]
    #[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
    fn fresh_realm_save_uses_the_created_player_and_fences_the_original_header() {
        use d2_gs::d2gs_messages::c2s::BindHotkey;
        use d2_save::save_header::SaveHeader;

        let (tables, join, fresh) = fresh_realm_fixture(VERSION, 0x21);
        let admit = |bytes| {
            Admission::from_realm_mode_save(
                bytes, join.game_id, &join.character, true, false, 0, false, 3, &tables,
            )
            .unwrap()
            .1
        };

        for checkpoint_first in [false, true] {
            let capture = capture_fixture(0, 1);
            let mut committed = committed_fixture(&capture, fresh.clone());
            let (lifecycle, events) = sync_channel(lifecycle_capacity(1));
            let mut app = SingleRealmApplication {
                application: admit(fresh.clone()),
                lifecycle,
                saves: Some(capture),
            };
            assert!(app.application.realm_save_image().is_none());
            assert!(!matches!(app.load().unwrap(), ApplicationLoad::Refused(_)));
            if checkpoint_first {
                app.save_periodic().unwrap();
            }
            app.application
                .apply_command(&ClientMessage::BindHotkey(BindHotkey {
                    skill: 0,
                    left: true,
                    hotkey: 0,
                    item_id: u32::MAX,
                }));
            // Both images may be queued before the controller acknowledges the first.
            app.save().unwrap();
            assert!(app.application.realm_save_image().is_none());
            let first = save_event(&events);
            assert_eq!(first.checkpoint.is_some(), checkpoint_first);
            assert!(matches!(
                committed.commit(&first, |revision, expected, updated| {
                    assert_eq!(revision, TEST_REVISION);
                    assert_eq!(expected, fresh.as_slice());
                    assert!(updated.len() > HEADER_LEN);
                    let header = SaveHeader::parse(updated).unwrap();
                    assert_eq!(header.status, 0x20);
                    assert_eq!(header.level, 1);
                    assert_eq!(header.saved_acts, [0x80, 0, 0]);
                    Ok(SaveOutcome::Stored(revision + 1))
                }),
                CommitResult::Stored(_)
            ));
            if checkpoint_first {
                let checkpoint = committed.stored.clone();
                assert!(matches!(
                    committed.commit(&first, |_, _, _| panic!("unchanged checkpoint")),
                    CommitResult::Skipped
                ));
                let terminal = save_event(&events);
                assert!(terminal.checkpoint.is_none());
                assert!(matches!(
                    committed.commit(&terminal, |revision, expected, _| {
                        assert_eq!(revision, TEST_REVISION + 1);
                        assert_eq!(expected, checkpoint.as_slice());
                        Ok(SaveOutcome::Stored(revision + 1))
                    }),
                    CommitResult::Stored(_)
                ));
            }
            assert_eq!(&committed.stored[0x38..0x3c], &[0, 0x80, 0, 0]);
            let mut rejoined = admit(committed.stored);
            assert!(!matches!(
                rejoined.load().unwrap(),
                ApplicationLoad::Refused(_)
            ));
            let player = rejoined.live_player(NonZeroU32::MIN).unwrap();
            assert!(player.client.refresh_inventory);
        }
    }

    #[test]
    #[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
    fn failed_v92_upgrade_suppresses_repeats_and_keeps_the_original_fence() {
        use d2_gs::d2gs_messages::c2s::BindHotkey;
        use d2_save::save_header::SaveHeader;

        let (tables, join, original) = fresh_realm_fixture(92, 0x01);
        let (_, mut app) = Admission::from_realm_mode_save(
            original.clone(), join.game_id, &join.character, false, false, 0, false, 1, &tables,
        )
        .unwrap();
        assert!(!matches!(app.load().unwrap(), ApplicationLoad::Refused(_)));
        let capture = capture_fixture(0, 1);
        let mut first = capture.capture(app.realm_save_image().unwrap(), None);
        first.at = UNIX_EPOCH + Duration::from_secs(123);
        let mut repeat = capture.capture(app.realm_save_image().unwrap(), None);
        repeat.at = first.at + Duration::from_secs(1);
        app.apply_command(&ClientMessage::BindHotkey(BindHotkey {
            skill: 0,
            left: true,
            hotkey: 0,
            item_id: u32::MAX,
        }));
        let mut changed = capture.capture(app.realm_save_image().unwrap(), None);
        changed.at = repeat.at;

        for lost_reply in [false, true] {
            let mut committed = committed_fixture(&capture, original.clone());
            let result = committed.commit(&first, |revision, expected, updated| {
                assert_eq!(revision, TEST_REVISION);
                assert_eq!(expected, original.as_slice());
                assert!(updated.len() > HEADER_LEN);
                assert_eq!(&updated[4..8], &VERSION.to_le_bytes());
                assert_eq!(SaveHeader::parse(updated).unwrap().status & 1, 0);
                if lost_reply {
                    Err(io::Error::other("lost reply"))
                } else {
                    Ok(SaveOutcome::Stale)
                }
            });
            assert!(matches!(
                (lost_reply, result),
                (true, CommitResult::StoreError(_)) | (false, CommitResult::Stale)
            ));
            assert_eq!(committed.stored, original);
            assert_eq!(committed.revision, TEST_REVISION);
            assert_eq!(
                committed.checksum,
                RealmSaveImage::loaded_checksum(&committed.cached)
            );
            assert!(matches!(
                committed.commit(&repeat, |_, _, _| panic!("unchanged upgrade")),
                CommitResult::Skipped
            ));
            assert!(matches!(
                committed.commit(&changed, |revision, expected, updated| {
                    assert_eq!(revision, TEST_REVISION);
                    assert_eq!(expected, original.as_slice());
                    assert_eq!(&updated[4..8], &VERSION.to_le_bytes());
                    assert_eq!(&updated[0x38..0x3c], &[0, 0x80, 0, 0]);
                    Ok(SaveOutcome::Stored(revision + 1))
                }),
                CommitResult::Stored(_)
            ));
            assert_eq!(committed.revision, TEST_REVISION + 1);
            assert_eq!(committed.stored, committed.cached);
        }
    }

    #[test]
    fn commit_follows_the_realm_writer_hash_and_snapshot_order() {
        // A timestamp change alone skips the write. A durable change updates the
        // normalized hash before the write, but only a confirmed write advances the fence.
        let baseline = baseline_fixture();
        let capture = capture_fixture(0, 1);
        let (sender, receiver) = sync_channel(lifecycle_capacity(1));
        let mut committed = committed_fixture(&capture, baseline.clone());
        let seeded = committed.checksum;
        assert_eq!(seeded, RealmSaveImage::loaded_checksum(&baseline));

        capture
            .relay(&sender, Some(fixture_image(false)), true)
            .unwrap();
        assert!(matches!(
            committed.commit(&save_event(&receiver), |_, _, _| panic!("time-only save")),
            CommitResult::Skipped
        ));
        assert_eq!(committed.checksum, seeded);

        capture
            .relay(&sender, Some(fixture_image(true)), true)
            .unwrap();
        let changed = save_event(&receiver);
        let mut attempted = None;
        assert!(matches!(
            committed.commit(&changed, |_, _, updated| {
                attempted = Some(updated.to_vec());
                Err(io::Error::other("lost reply"))
            }),
            CommitResult::StoreError(_)
        ));
        let attempted = attempted.unwrap();
        assert_eq!(
            committed.checksum,
            RealmSaveImage::loaded_checksum(&attempted)
        );
        assert_ne!(committed.checksum, seeded);
        assert_eq!(committed.stored, baseline);
        assert_eq!(committed.cached, attempted);

        let mut stored = committed_fixture(&capture, baseline.clone());
        assert!(matches!(
            stored.commit(&changed, |revision, _, _| Ok(SaveOutcome::Stored(
                revision + 1
            ))),
            CommitResult::Stored(_)
        ));
        assert_eq!(stored.stored, attempted);
        assert_eq!(stored.checksum, RealmSaveImage::loaded_checksum(&attempted));
        capture
            .relay(&sender, Some(fixture_image(true)), true)
            .unwrap();
        assert!(matches!(
            stored.commit(&save_event(&receiver), |_, _, _| panic!(
                "unchanged after store"
            )),
            CommitResult::Skipped
        ));
    }

    #[test]
    fn unchanged_stone_sale_fences_retries_and_late_checkpoints() {
        let baseline = baseline_fixture();
        let capture = capture_fixture(0, 1);
        let mut committed = committed_fixture(&capture, baseline.clone());
        let (sender, receiver) = sync_channel(lifecycle_capacity(1));
        capture.relay(&sender, Some(fixture_image(false)), true).unwrap();
        let sale = save_event(&receiver);
        // The seller can leave before control sees the sale acknowledgement.
        for terminal in [false, true] {
            capture.relay(&sender, Some(fixture_image(false)), terminal).unwrap();
        }
        let mut attempts = 0;
        let result = committed.commit_sale(&sale, |revision, original, snapshot| {
            assert_eq!(revision, TEST_REVISION);
            assert_eq!(original, &baseline);
            assert_eq!(snapshot, original);
            attempts += 1;
            if attempts == 1 {
                Err(io::Error::other("lost sale reply"))
            } else {
                Ok(SaveOutcome::Stored(revision + 1))
            }
        });
        assert!(matches!(result, CommitResult::Stored(18)));
        assert_eq!(attempts, 2);
        for terminal in [false, true] {
            let mut late = save_event(&receiver);
            assert_eq!(late.checkpoint.is_none(), terminal);
            late.at += Duration::from_secs(10);
            assert!(matches!(
                committed.commit(&late, |_, _, _| panic!("duplicate checkpoint")),
                CommitResult::Skipped
            ));
        }
        assert_eq!(committed.revision, TEST_REVISION + 1);
        assert_eq!(committed.stored, baseline);
        assert_eq!(committed.cached, baseline);
    }

    #[test]
    fn unchanged_stone_sale_requires_a_valid_image_and_matching_fence() {
        let capture = capture_fixture(0, 1);
        let mut committed = committed_fixture(&capture, baseline_fixture());
        let (sender, receiver) = sync_channel(1);
        capture.relay(&sender, Some(fixture_image(false)), true).unwrap();
        let mut sale = save_event(&receiver);
        let reject = |_: u64, _: &[u8], _: &[u8]| -> io::Result<SaveOutcome> {
            panic!("invalid sale reached the store")
        };
        sale.peer.connection = ConnectionId(2);
        assert!(matches!(committed.commit_sale(&sale, reject), CommitResult::Skipped));
        sale.peer = capture.peer;
        sale.fence.revision += 1;
        assert!(matches!(committed.commit_sale(&sale, reject), CommitResult::Skipped));
        sale.fence = capture.fence.clone();
        sale.at = UNIX_EPOCH - Duration::from_secs(1);
        assert!(matches!(committed.commit_sale(&sale, reject), CommitResult::ImageError(_)));
        assert_eq!(committed.revision, TEST_REVISION);
    }

    #[test]
    fn unchanged_stone_sale_after_failed_checkpoint_writes_the_matched_cache() {
        let baseline = baseline_fixture();
        let capture = capture_fixture(0, 1);
        let (sender, receiver) = sync_channel(1);
        capture.relay(&sender, Some(fixture_image(true)), false).unwrap();
        let checkpoint = save_event(&receiver);
        capture.relay(&sender, Some(fixture_image(true)), true).unwrap();
        let sale = save_event(&receiver);
        for stale in [false, true] {
            let mut committed = committed_fixture(&capture, baseline.clone());
            assert!(matches!(
                committed.commit(&checkpoint, |_, _, _| Err(io::Error::other("no reply"))),
                CommitResult::StoreError(_)
            ));
            let cached = committed.cached.clone();
            assert_ne!(cached, baseline);
            let result = committed.commit_sale(&sale, |revision, original, snapshot| {
                assert_eq!(revision, TEST_REVISION);
                assert_eq!(original, &baseline);
                assert_eq!(snapshot, &cached);
                if stale {
                    Ok(SaveOutcome::Stale)
                } else {
                    Err(io::Error::other("seller save failed"))
                }
            });
            assert!(matches!(
                (stale, result),
                (true, CommitResult::Stale) | (false, CommitResult::StoreError(_))
            ));
            assert_eq!(committed.revision, TEST_REVISION);
            assert_eq!(committed.stored, baseline);
        }
    }

    #[test]
    fn queued_checkpoints_and_terminal_reverts_fit_the_two_seat_fifo_before_ack() {
        let baseline = baseline_fixture();
        let (sender, receiver) = sync_channel(lifecycle_capacity(2));
        let captures = [capture_fixture(0, 1), capture_fixture(1, 2)];
        for capture in &captures {
            relay_lifecycle(
                &sender,
                Lifecycle::Attached {
                    member: Member {
                        peer: capture.peer,
                        account: capture.fence.identity.account.clone(),
                        character: capture.fence.identity.character.clone(),
                        class: 1,
                        level: 1,
                    },
                    at: Instant::now(),
                    committed: Some(committed_fixture(capture, baseline.clone())),
                    verified_entitlements: None,
                },
            )
            .unwrap();
            capture
                .relay(&sender, Some(fixture_image(true)), false)
                .unwrap();
        }
        for capture in &captures {
            for _ in 0..16 {
                capture
                    .relay(&sender, Some(fixture_image(false)), false)
                    .unwrap();
            }
            // The live rows have reverted before the controller sees either image.
            capture
                .relay(&sender, Some(fixture_image(false)), true)
                .unwrap();
            relay_lifecycle(&sender, Lifecycle::Retired(capture.peer)).unwrap();
        }

        let mut committed = captures.each_ref().map(|capture| {
            let Lifecycle::Attached {
                member,
                committed: Some(mut committed),
                ..
            } = receiver.try_recv().unwrap()
            else {
                panic!("expected attachment before checkpoint");
            };
            assert_eq!(member.peer, capture.peer);
            let checkpoint = save_event(&receiver);
            assert!(checkpoint.checkpoint.is_some());
            assert!(matches!(
                committed.commit(&checkpoint, |revision, expected, updated| {
                    assert_eq!(revision, TEST_REVISION);
                    assert_eq!(expected, &baseline);
                    assert_eq!(&updated[0x38..0x3c], &[0x24, 0x80, 0, 0]);
                    Ok(SaveOutcome::Stored(revision + 1))
                }),
                CommitResult::Stored(18)
            ));
            committed
        });

        for (capture, state) in captures.iter().zip(&mut committed) {
            let terminal = save_event(&receiver);
            assert!(terminal.checkpoint.is_none());
            let acknowledged = state.stored.clone();
            assert!(matches!(
                state.commit(&terminal, |revision, expected, updated| {
                    assert_eq!(revision, TEST_REVISION + 1);
                    assert_eq!(expected, &acknowledged);
                    assert_eq!(&updated[0x38..0x78], &baseline[0x38..0x78]);
                    Ok(SaveOutcome::Stored(revision + 1))
                }),
                CommitResult::Stored(19)
            ));
            assert!(
                matches!(receiver.try_recv().unwrap(), Lifecycle::Retired(peer) if peer == capture.peer)
            );
        }
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn checkpoint_permit_covers_processing_and_releases_on_mailbox_errors() {
        let capture = capture_fixture(0, 1);
        let (sender, receiver) = sync_channel(1);
        capture
            .relay(&sender, Some(fixture_image(true)), false)
            .unwrap();
        let checkpoint = save_event(&receiver);
        capture
            .relay(&sender, Some(fixture_image(true)), false)
            .unwrap();
        assert!(receiver.try_recv().is_err());
        drop(checkpoint);

        relay_lifecycle(&sender, Lifecycle::Retired(capture.peer)).unwrap();
        let full = capture
            .relay(&sender, Some(fixture_image(true)), false)
            .unwrap_err();
        assert_eq!(full.to_string(), "realm peer lifecycle queue exhausted");
        receiver.try_recv().unwrap();
        capture
            .relay(&sender, Some(fixture_image(true)), false)
            .unwrap();
        drop(save_event(&receiver));
        drop(receiver);
        let disconnected = capture
            .relay(&sender, Some(fixture_image(true)), false)
            .unwrap_err();
        assert_eq!(
            disconnected.to_string(),
            "realm peer lifecycle queue disconnected"
        );
        assert!(!capture.checkpoint_pending.load(Ordering::Acquire));
    }

    #[test]
    fn death_save_persists_during_inflight_periodic_checkpoint() {
        let test_store = store::test_store::TestStore::start();
        let baseline = baseline_fixture();
        let capture = capture_fixture(0, 1);
        let account = capture.fence.identity.account.as_bytes();
        let character = capture.fence.identity.character.as_bytes();
        let save_key = format!("realmd:char:{}:{}", capture.fence.identity.account, capture.fence.identity.character);
        let version_key = format!("realmd:charver:{}/{}", capture.fence.identity.account, capture.fence.identity.character);
        let initial_rev = TEST_REVISION.to_string();

        let mut control = Control {
            backend: Box::new(RespRealmBackend::new(test_store.address())),
            ..offline_control()
        };
        let mut seed = Store::new(test_store.address());
        seed
            .command(&[b"SET", save_key.as_bytes(), &baseline], |reader| {
                let mut line = String::new();
                reader.read_line(&mut line)?;
                assert_eq!(line, "+OK\r\n");
                Ok(())
            })
            .unwrap();
        seed
            .command(&[b"SET", version_key.as_bytes(), initial_rev.as_bytes()], |reader| {
                let mut line = String::new();
                reader.read_line(&mut line)?;
                assert_eq!(line, "+OK\r\n");
                Ok(())
            })
            .unwrap();

        let mut bank = SeatBank::new(1);
        bank.slots[0] = Seat::Attached {
            fence: capture.fence.clone(),
            connection: capture.peer.connection,
            terminal_save_seen: false,
        };
        let bank = Mutex::new(bank);
        let (sender, lifecycle) = sync_channel(lifecycle_capacity(1));
        let seats = ControlSeats {
            bank: &bank,
            lifecycle: &lifecycle,
            promotion: None,
        };
        let mut game = HostedGame::new(41001, 0);
        game.committed[0] = Some(committed_fixture(&capture, baseline.clone()));

        // Start a periodic checkpoint so `checkpoint_pending` is held in flight.
        capture
            .relay(&sender, Some(fixture_image(true)), false)
            .unwrap();
        assert!(capture.checkpoint_pending.load(Ordering::Acquire));

        // A second periodic checkpoint is dropped while the first is in flight.
        let mut dropped_periodic = [0u8; 64];
        dropped_periodic[..4].copy_from_slice(&[0x11, 0x22, 0, 0]);
        capture
            .relay(&sender, Some(RealmSaveImage::from_fixture_records(dropped_periodic)), false)
            .unwrap();

        // A Hardcore death save arriving while `checkpoint_pending == true` must
        // bypass the periodic drop gate and queue immediately on its own permit.
        let mut death_records = [0u8; 64];
        death_records[..4].copy_from_slice(&[0xde, 0xad, 0, 0]);
        assert!(
            capture
                .relay_death(&sender, RealmSaveImage::from_fixture_records(death_records))
                .unwrap()
                .is_none()
        );
        assert!(capture.checkpoint_pending.load(Ordering::Acquire));
        assert!(capture.death_pending.load(Ordering::Acquire));

        // A second death save while the first death save is still queued is
        // deferred back to the caller rather than dropped or overflowing the channel.
        let mut follow_up_death = [0u8; 64];
        follow_up_death[..4].copy_from_slice(&[0xde, 0xaf, 0, 0]);
        let deferred = capture
            .relay_death(&sender, RealmSaveImage::from_fixture_records(follow_up_death))
            .unwrap()
            .expect("second in-flight death save should be deferred, not dropped");

        // Draining processes the periodic checkpoint (rev 17 -> 18) and then the
        // death save (rev 18 -> 19) in strict order against the store fence.
        game.drain_lifecycle(&mut control, &seats).unwrap();
        assert!(!capture.checkpoint_pending.load(Ordering::Acquire));
        assert!(!capture.death_pending.load(Ordering::Acquire));

        let loaded = control
            .backend
            .load_character(account, character)
            .unwrap()
            .expect("saved character in test store");
        assert_eq!(loaded.version, TEST_REVISION + 2);
        assert_eq!(&loaded.bytes[0x38..0x3c], &[0xde, 0xad, 0, 0]);

        // Once the first death save completes, the deferred death save flushes cleanly
        // (rev 19 -> 20), and the seat still accepts a subsequent terminal save.
        assert!(capture.relay_death(&sender, deferred).unwrap().is_none());
        game.drain_lifecycle(&mut control, &seats).unwrap();
        let loaded = control
            .backend
            .load_character(account, character)
            .unwrap()
            .expect("updated character in test store");
        assert_eq!(loaded.version, TEST_REVISION + 3);
        assert_eq!(&loaded.bytes[0x38..0x3c], &[0xde, 0xaf, 0, 0]);
        assert!(seats.current().unwrap().accept_save(capture.peer, &capture.fence, true));
    }

    #[test]
    fn failed_deliveries_cache_the_save_and_keep_the_old_fence() {
        // Cache the checksum before the write and the image afterward, even on
        // a stale reply or a missing response. The next changed save still uses
        // the last confirmed revision.
        for stale in [true, false] {
            let baseline = baseline_fixture();
            let capture = capture_fixture(0, 1);
            let replacement = capture_fixture(0, 2);
            let (sender, receiver) = sync_channel(lifecycle_capacity(2));
            let mut committed = committed_fixture(&capture, baseline.clone());
            let mut current = committed_fixture(&replacement, baseline.clone());

            capture
                .relay(&sender, Some(fixture_image(false)), false)
                .unwrap();
            assert!(matches!(
                committed.commit(&save_event(&receiver), |_, _, _| panic!(
                    "clean image tried CAS"
                )),
                CommitResult::Skipped
            ));
            capture
                .relay(&sender, Some(fixture_image(true)), false)
                .unwrap();
            capture
                .relay(&sender, Some(fixture_image(true)), true)
                .unwrap();
            let checkpoint = save_event(&receiver);
            assert!(matches!(
                current.commit(&checkpoint, |_, _, _| panic!("old generation tried CAS")),
                CommitResult::Skipped
            ));
            let mut delivered = None;
            let failure = committed.commit(&checkpoint, |revision, expected, updated| {
                assert_eq!(revision, TEST_REVISION);
                assert_eq!(expected, &baseline);
                delivered = Some(updated.to_vec());
                if stale {
                    Ok(SaveOutcome::Stale)
                } else {
                    Err(io::Error::other("store did not answer"))
                }
            });
            assert!(if stale {
                matches!(failure, CommitResult::Stale)
            } else {
                matches!(failure, CommitResult::StoreError(_))
            });
            let delivered = delivered.unwrap();
            assert_eq!(committed.revision, TEST_REVISION);
            assert_eq!(committed.stored, baseline);
            assert_eq!(committed.cached, delivered);

            // The same save is unchanged against the cached copy: no second delivery.
            let terminal = save_event(&receiver);
            assert!(matches!(
                committed.commit(&terminal, |_, _, _| panic!("cached save tried CAS")),
                CommitResult::Skipped
            ));
            // A changed save goes to the realm again at the old fence.
            let mut records = [0; 64];
            records[..4].copy_from_slice(&[0x28, 0, 0, 0]);
            let mut changed = checkpoint;
            changed.image = RealmSaveImage::from_fixture_records(records);
            assert!(matches!(
                committed.commit(&changed, |revision, expected, updated| {
                    assert_eq!(revision, TEST_REVISION);
                    assert_eq!(expected, &baseline);
                    assert_eq!(&updated[0x38..0x3c], &[0x28, 0, 0, 0]);
                    Ok(SaveOutcome::Stored(revision + 1))
                }),
                CommitResult::Stored(18)
            ));
            assert_eq!(committed.stored, committed.cached);

            replacement
                .relay(&sender, Some(fixture_image(true)), true)
                .unwrap();
            assert!(matches!(
                current.commit(&save_event(&receiver), |revision, expected, _| {
                    assert_eq!(expected, &baseline);
                    Ok(SaveOutcome::Stored(revision + 1))
                }),
                CommitResult::Stored(18)
            ));
        }
    }

    fn offline_control() -> Control {
        Control {
            shared_stash: false,
            backend: Box::new(RespRealmBackend::new(SocketAddr::from(([127, 0, 0, 1], 0)))),
            gsid: 1,
            heartbeat: GsRecord {
                ip: [127, 0, 0, 1],
                game_port: 4000,
                maxgame: 1,
                live: 0,
                full: 0,
                labels: Vec::new(),
            },
            endpoint: None,
            event_sequence: 0,
            write_saves: true,
            catalogue: None,
            exit_events: None,
            live_world: None,
            live_create: None,
            periodic_save_frames: Config::DEFAULT_PERIODIC_SAVE_FRAMES,
            dev_menu_accounts: Arc::default(),
            #[cfg(feature = "quic")]
            link: None,
        }
    }

    #[cfg(feature = "quic")]
    #[test]
    fn a_down_hub_link_drops_membership_events_and_the_hosted_game_survives_the_reconnect() {
        use super::link_backend::live_tests::{HubConn, hub_for, start_node, wait_unfenced};
        use d2_link::control::{ControlFrame, GameOpen};

        let identity = d2_transport::quic::Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
        let hub = hub_for(&identity);
        let node = start_node(&hub, &identity);
        let (mut conn, hello) = HubConn::accept(&hub);
        conn.welcome(&hello, 1);
        assert!(matches!(conn.next_raw(), ControlFrame::GamesSnapshot { games } if games.is_empty()));
        conn.ack_first_heartbeat();
        wait_unfenced(&node);
        node.open_game(
            GameOpen {
                game_uid: 77,
                local_id: 1,
                mgen: 0,
                name: "g".into(),
                difficulty: 0,
                game_flags: 1,
                creator_level: 1,
                level_difference: 0,
                max_players: 8,
            },
            [0; 32],
        )
        .unwrap();
        assert!(matches!(conn.next(), ControlFrame::GameOpen(g) if g.game_uid == 77));
        let mut control = offline_control();
        control.backend = Box::new(node.clone());
        control.link = Some(link_mode::LinkHost::new(node.clone(), Default::default()));
        let event = || membership::Event {
            kind: wire::Membership::Enter,
            players: 1,
            member: membership::Member {
                peer: Peer { identity: SEAT_IDENTITIES[0], connection: ConnectionId(1) },
                account: "Acct".into(),
                character: "Hero".into(),
                level: 1,
                class: 0,
            },
        };
        control.publish_membership(1, event()).unwrap();
        assert!(matches!(conn.next(), ControlFrame::Events { .. }));

        // The hub drops the link: the membership event is dropped, no error reaches `maintain`.
        conn.conn.close(u32::from_be_bytes(*b"LBYE"), b"bye");
        let mut lost = false;
        for _ in 0..50 {
            lost = node.wait_signals(Duration::from_millis(200)).iter().any(|s| matches!(s, link_backend::LinkSignal::LinkLost));
            if lost {
                break;
            }
        }
        assert!(lost, "the link never went down");
        control.publish_membership(1, event()).unwrap();
        control.begin_exit();
        control.push_events(vec![vec![1, 2, 3]]).unwrap();
        control.end_exit().unwrap();
        // Only a real fault still fails: an event larger than a control frame is not a link problem.
        assert!(control.push_events(vec![vec![0; 64 * 1024]]).is_err());
        assert!(node.game_view(77).is_some(), "the hosted game outlives the transient disconnect");

        let (mut again, hello) = HubConn::accept(&hub);
        again.welcome(&hello, 2);
        let ControlFrame::GamesSnapshot { games } = again.next_raw() else { panic!("no snapshot") };
        assert_eq!(games.iter().map(|game| game.game_uid).collect::<Vec<_>>(), [77]);
    }

    #[test]
    fn unchanged_or_replaced_departure_skips_the_dirty_survivor_after_a_pending_save() {
        let departing = capture_fixture(0, 1);
        let survivor = capture_fixture(1, 2);
        let mut bank = SeatBank::new(2);
        let mut game = HostedGame::new(41001, 0);
        for (index, capture) in [&departing, &survivor].into_iter().enumerate() {
            bank.slots[index] = Seat::Attached {
                fence: capture.fence.clone(),
                connection: capture.peer.connection,
                terminal_save_seen: false,
            };
            game.committed[index] = Some(committed_fixture(capture, baseline_fixture()));
        }
        let bank = Mutex::new(bank);
        let (sender, lifecycle) = sync_channel(lifecycle_capacity(2));
        let seats = ControlSeats { bank: &bank, lifecycle: &lifecycle, promotion: None };
        let mut control = offline_control();
        departing.relay(&sender, Some(fixture_image(true)), false).unwrap();
        let cleanup = |capture: &CaptureSaves, changed| {
            Lifecycle::Cleanup(
                capture.capture(fixture_image(changed), None),
                vec![survivor.capture(fixture_image(true), None)],
            )
        };
        relay_lifecycle(&sender, cleanup(&capture_fixture(0, 3), false)).unwrap();
        relay_lifecycle(&sender, cleanup(&departing, true)).unwrap();

        // The earlier checkpoint reached the callback but its reply was lost.
        // The terminal image now matches that cache, even at the original fence.
        let checkpoint = save_event(&lifecycle);
        let result = game.committed[0].as_mut().unwrap().commit(&checkpoint, |_, _, _| {
            Err(io::Error::other("lost reply"))
        });
        assert!(result.delivered());
        drop(checkpoint);
        game.drain_lifecycle(&mut control, &seats).unwrap();
        let mut bank = seats.current().unwrap();
        assert!(!bank.accept_save(departing.peer, &departing.fence, true));
        assert!(bank.accept_save(survivor.peer, &survivor.fence, true));
        assert_eq!(game.committed[1].as_ref().unwrap().cached, baseline_fixture());
    }

    #[test]
    fn final_drain_retires_unannounced_seat_after_lifecycle_delivery_failure() {
        let capture = capture_fixture(0, 1);
        let mut bank = SeatBank::new(2);
        bank.slots[0] = Seat::Attached {
            fence: capture.fence.clone(),
            connection: capture.peer.connection,
            terminal_save_seen: false,
        };
        let bank = Mutex::new(bank);
        let (sender, lifecycle) = sync_channel(lifecycle_capacity(2));
        drop(sender);
        let seats = ControlSeats {
            bank: &bank,
            lifecycle: &lifecycle,
            promotion: None,
        };
        let mut game = HostedGame::new(41001, 0);
        let mut control = offline_control();
        game.finish_membership(&mut control, &seats).unwrap();
        assert!(seats.current().unwrap().attached_peers().is_empty());
        assert!(seats.current().unwrap().closed);
    }

    #[test]
    fn unvouched_frame_window_counts_from_create_and_closes_after_1500_frames() {
        let now = Instant::now();
        for capacity in [1, 2] {
            let mut bank = SeatBank::<Probe>::new(capacity);
            let window = Arc::clone(&bank.initial_frame_window);
            let mut clock = InitialFrameClock::default();
            let before_create = 1 + 10 * FRAME_MILLIS;
            for step in 0..=10 {
                assert!(window.poll(&mut clock, || 1 + step * FRAME_MILLIS));
            }
            assert_eq!(clock.frame, 0);
            bank.record_create();
            assert!(!bank.expire(now));
            for frame in 1..=1500 {
                assert!(window.poll(&mut clock, || before_create + frame * FRAME_MILLIS));
            }
            assert_eq!(clock.frame, 1500);
            assert!(!bank.expire(now));
            assert!(!window.poll(&mut clock, || before_create + 1501 * FRAME_MILLIS));
            assert_eq!(clock.frame, 1501);
            assert!(bank.expire(now));
        }
    }

    #[test]
    fn unvouched_frame_window_excludes_frame_7500() {
        for (frame, due) in [(7499, true), (7500, false)] {
            let mut clock = InitialFrameClock {
                frame: frame - 1,
                ..InitialFrameClock::default()
            };
            assert!(!clock.tick(1, true));
            assert_eq!(clock.tick(41, true), due);
            assert_eq!(clock.frame, frame);
        }
    }

    #[test]
    fn retained_frames_respect_the_independent_wrapping_dispatch_interval() {
        let mut clock = InitialFrameClock {
            frame: 1499,
            ..InitialFrameClock::default()
        };
        assert!(!clock.tick(100, true));
        assert!(!clock.tick(1000, true));
        assert_eq!(clock.frame, 1500);
        assert!(!clock.tick(1000, true));
        assert_eq!(clock.frame, 1501);
        assert!(!clock.tick(1039, true));
        assert!(clock.tick(1040, true));
        assert_eq!(clock.frame, 1502);

        let mut after_wrap = InitialFrameClock {
            frame: 1500,
            last_dispatch: u32::MAX - 19,
            ..InitialFrameClock::default()
        };
        assert!(!after_wrap.tick(1, true));
        assert!(after_wrap.tick(41, true));
    }

    #[test]
    fn the_frame_clock_stays_gated_when_the_masked_sample_rolls_over() {
        let mut clock = InitialFrameClock {
            frame: 1500,
            ..InitialFrameClock::default()
        };
        let rollover = 0x8000_0000;
        assert!(!clock.tick(rollover - 101, true));
        assert!(!clock.tick(rollover, true));
        assert!(!clock.tick(rollover + FRAME_MILLIS, true));
        assert_eq!(clock.frame, 1500);
    }

    #[test]
    fn a_frame_edge_does_not_need_the_seat_lock_and_refuses_a_prepared_offer() {
        let now = Instant::now();
        let join = fixture_join();
        for capacity in [1, 2] {
            let bank = Mutex::new(SeatBank::<Probe>::new(capacity));
            let mut bank = bank.lock().unwrap();
            let window = Arc::clone(&bank.initial_frame_window);
            bank.record_create();
            assert!(!bank.expire(now));
            let slot = bank.plan_offer(&join, now).unwrap();
            let mut clock = InitialFrameClock {
                frame: 1500,
                ..InitialFrameClock::default()
            };
            assert!(window.poll(&mut clock, || 1));
            assert!(!window.poll(&mut clock, || 41));
            assert!(window.is_due());
            assert!(
                !bank
                    .publish_offer(slot, now, None, |_| panic!(
                        "frame-expired offer must not ACK"
                    ))
                    .unwrap()
            );
            assert!(bank.closed);
            assert!(bank.plan_offer(&join, now).is_none());
        }
    }

    #[test]
    fn the_periodic_checkpoint_follows_the_configured_cadence() {
        for (period, expected) in [(Config::DEFAULT_PERIODIC_SAVE_FRAMES, 8_192), (LINK_PERIODIC_SAVE_FRAMES, 1_500)] {
            assert_eq!(period.get(), expected);
            let window = InitialFrameWindow::default();
            window.arm();
            let mut frames = AnnouncedRealmFrames::every(period);
            for frame in 1..=expected {
                frames.begin(&window);
                assert_eq!(frames.take_checkpoint(false), frame == expected, "frame {frame} of {expected}");
            }
        }
        assert_eq!(AnnouncedRealmFrames::default().period, 8_192);
    }

    #[test]
    fn shared_announced_frames_use_create_age_and_discard_empty_checkpoints() {
        let abandoned = InitialFrameWindow::default();
        abandoned.finish();
        let mut frames = AnnouncedRealmFrames::default();
        frames.begin(&abandoned);
        frames.finish(&abandoned, 40);
        assert!(!abandoned.is_published());
        assert_eq!(frames.age, None);

        let mut bank = SeatBank::new(2);
        let window = Arc::clone(&bank.initial_frame_window);
        let mut gate = TickGate::default();
        let mut now = 1;
        assert!(!gate.poll(now));
        now += FRAME_MILLIS;
        assert!(gate.poll(now));
        frames.begin(&window);
        // A CREATE after frame start cannot consume the current frame or its dispatch.
        bank.record_create();
        frames.finish(&window, now);
        assert_eq!(frames.age, None);
        assert_eq!(frames.last_vacancy_dispatch, 0);

        let cadence = multi_peer::PERIODIC_SAVE_FRAMES;
        let cold_frames = 80;
        for age in 1..=3 * cadence + 1 {
            now += FRAME_MILLIS;
            assert!(gate.poll(now));
            frames.begin(&window);
            assert_eq!(frames.age, Some(age));
            assert_eq!(frames.checkpoint, age.is_multiple_of(cadence));
            if age == cold_frames {
                let join = fixture_join();
                let at = Instant::now();
                let slot = bank.plan_offer(&join, at).unwrap();
                assert!(
                    bank.publish_offer(slot, at, None, |seat| {
                        seat.publish(
                            &join,
                            ticket(&join),
                            Probe,
                            loaded_save(),
                            || at,
                            || Ok(true),
                        )
                    })
                    .unwrap()
                );
                assert!(window.is_published());
                assert!(!window.is_armed());
            }
            if age == cadence {
                assert_eq!(age - cold_frames, 8112);
                assert!(frames.take_checkpoint(false));
                assert!(!frames.take_checkpoint(false));
            }
            if age == 3 * cadence {
                assert!(frames.take_checkpoint(true));
                assert!(!frames.take_checkpoint(false));
            }
            frames.finish(&window, now);
            assert!(!frames.take_checkpoint(false));
        }
    }

    #[test]
    fn shared_announced_vacancy_uses_accepted_age_and_wrapping_dispatch_time() {
        for (age, elapsed, due) in [
            (1500, 40, false),
            (1501, 39, false),
            (1501, 40, true),
            (7499, 40, true),
            (7500, 40, false),
        ] {
            let window = InitialFrameWindow::default();
            window.arm();
            let stamp = u32::MAX - 19;
            let mut frames = AnnouncedRealmFrames {
                age: Some(age - 1),
                last_vacancy_dispatch: stamp,
                ..AnnouncedRealmFrames::default()
            };
            frames.begin(&window);
            let now = stamp.wrapping_add(elapsed);
            frames.finish(&window, now);
            assert_eq!(window.is_due(), due, "age {age}, elapsed {elapsed}");
            assert_eq!(
                frames.last_vacancy_dispatch,
                if elapsed == 40 { now } else { stamp }
            );
        }
    }

    #[test]
    fn scalar_realm_frame_clock_preserves_vacancy_dispatch_cutoff() {
        let window = InitialFrameWindow::default();
        let stamp = u32::MAX - 19;
        let mut scalar = SingleRealmFrameWindow {
            window: &window,
            last_dispatch: stamp,
            vacancy: EmptyGameAge::default(),
        };
        assert!(!scalar.is_published());

        window.arm();
        assert!(scalar.is_published());
        scalar.finish_vacancy_frame(1501, stamp.wrapping_add(39));
        assert_eq!(scalar.last_dispatch, stamp);
        assert!(!window.is_due());

        let dispatched = stamp.wrapping_add(40);
        scalar.finish_vacancy_frame(1501, dispatched);
        assert_eq!(scalar.last_dispatch, dispatched);
        assert!(window.is_due());

        window.finish();
        assert!(scalar.is_published());
        scalar.finish_vacancy_frame(1502, dispatched + 40);
        assert_eq!(scalar.last_dispatch, dispatched);
        assert!(!window.is_due());
    }

    #[test]
    fn frame_edge_during_ack_allows_the_handoff_only_if_ack_succeeds() {
        let now = Instant::now();
        let join = fixture_join();
        for capacity in [1, 2] {
            for acknowledged in [false, true] {
                let mut bank = SeatBank::new(capacity);
                let window = Arc::clone(&bank.initial_frame_window);
                bank.record_create();
                let slot = bank.plan_offer(&join, now).unwrap();
                let mut scalar = SingleRealmFrameWindow {
                    window: &window,
                    last_dispatch: 0,
                    vacancy: EmptyGameAge::default(),
                };
                let mut announced = AnnouncedRealmFrames {
                    age: Some(1500),
                    ..AnnouncedRealmFrames::default()
                };
                let result = bank.publish_offer(slot, now, None, |seat| {
                    seat.publish(
                        &join,
                        ticket(&join),
                        Probe,
                        loaded_save(),
                        || now,
                        || {
                            if capacity == 1 {
                                scalar.finish_vacancy_frame(1501, 41);
                            } else {
                                announced.begin(&window);
                                announced.finish(&window, 41);
                            }
                            assert!(window.is_due());
                            if acknowledged {
                                Ok(true)
                            } else {
                                Err(io::Error::other("test ACK failed"))
                            }
                        },
                    )
                });
                if acknowledged {
                    assert!(result.unwrap());
                    assert!(!window.is_due());
                    assert!(window.is_published());
                    assert!(!bank.expire(now));
                    assert!(
                        bank.attach(slot.index, ConnectionId(1), &logon(0), now)
                            .is_some()
                    );
                    assert!(!bank.expire(now + Duration::from_secs(301)));
                } else {
                    assert_eq!(result.unwrap_err().to_string(), "test ACK failed");
                    assert!(bank.expire(now));
                }
            }
        }
    }

    #[test]
    fn finished_frame_clock_cannot_publish_a_late_edge() {
        let window = InitialFrameWindow::default();
        let mut clock = InitialFrameClock {
            frame: 1500,
            ..InitialFrameClock::default()
        };
        window.arm();
        assert!(window.poll(&mut clock, || 1));
        assert!(!window.poll(&mut clock, || {
            window.finish();
            41
        }));
        assert!(!window.is_due());
        assert!(!window.poll(&mut clock, || panic!("finished clock must not sample")));
    }

    #[test]
    fn unvouched_create_expires_after_the_first_empty_scan_and_strict_millisecond_edge() {
        let started = Instant::now();
        let late = started + Duration::from_secs(600);
        let first_scan = u32::MAX - 99;
        for capacity in [1, 2] {
            // Each edge gets its own generation so both samples satisfy the scan gate.
            for (elapsed, due) in [(300_000, false), (300_001, true)] {
                let mut bank = SeatBank::<Probe>::new(capacity);
                let window = Arc::clone(&bank.initial_frame_window);
                let mut scalar = SingleRealmFrameWindow {
                    window: &window,
                    last_dispatch: 0,
                    vacancy: EmptyGameAge::default(),
                };
                let mut shared = AnnouncedRealmFrames {
                    age: Some(7499),
                    ..AnnouncedRealmFrames::default()
                };
                let mut scan = |now| {
                    if capacity == 1 {
                        scalar.finish_vacancy_frame(7500, now);
                    } else {
                        shared.begin(&window);
                        shared.finish(&window, now);
                    }
                };
                assert!(!bank.expire(started));
                bank.record_create();
                assert!(!bank.expire(late));
                scan(first_scan);
                assert!(!bank.expire(late));
                scan(first_scan.wrapping_add(elapsed));
                assert_eq!(bank.expire(late), due);
                assert_eq!(bank.plan_offer(&fixture_join(), late).is_none(), due);
            }
        }
    }

    #[test]
    fn a_wrapped_zero_scan_leaves_the_vacancy_anchor_unset() {
        let window = InitialFrameWindow::default();
        window.arm();
        let mut last_dispatch = u32::MAX - 39;
        let mut vacancy = EmptyGameAge::default();
        window.dispatch_vacancy(7500, 0, &mut last_dispatch, &mut vacancy);
        assert_eq!(last_dispatch, 0);
        assert_eq!(vacancy.since_tick, 0);
        window.dispatch_vacancy(7501, 39, &mut last_dispatch, &mut vacancy);
        assert_eq!(vacancy.since_tick, 0);
        window.dispatch_vacancy(7501, 40, &mut last_dispatch, &mut vacancy);
        assert_eq!(vacancy.since_tick, 40);
        window.dispatch_vacancy(7502, 300_001, &mut last_dispatch, &mut vacancy);
        assert!(!window.is_due());
        window.dispatch_vacancy(7503, 300_041, &mut last_dispatch, &mut vacancy);
        assert!(window.is_due());
    }

    #[test]
    fn failed_offer_does_not_disarm_create_expiry_or_let_a_prepared_offer_revive_it() {
        let first_scan = Instant::now();
        let edge = first_scan + Duration::from_secs(300);
        let join = fixture_join();
        for capacity in [1, 2] {
            let mut bank = SeatBank::new(capacity);
            let window = Arc::clone(&bank.initial_frame_window);
            bank.record_create();
            let mut last_dispatch = 0;
            let mut vacancy = EmptyGameAge::default();
            window.dispatch_vacancy(7500, 40, &mut last_dispatch, &mut vacancy);
            assert!(!bank.expire(first_scan));
            let slot = bank.plan_offer(&join, first_scan).unwrap();
            let no_offer = first_scan + Duration::from_secs(150);
            assert!(
                !bank
                    .publish_offer(slot, no_offer, None, |_| Ok(false))
                    .unwrap()
            );
            let error = bank
                .publish_offer(slot, edge, None, |seat| {
                    seat.publish(
                        &join,
                        ticket(&join),
                        Probe,
                        loaded_save(),
                        || edge,
                        || Err(io::Error::other("test ACK failed")),
                    )
                })
                .unwrap_err();
            assert_eq!(error.to_string(), "test ACK failed");
            assert!(matches!(bank.slots[slot.index], Seat::Unissued));

            let late = edge + Duration::from_millis(1);
            window.dispatch_vacancy(7501, 300_041, &mut last_dispatch, &mut vacancy);
            assert!(
                !bank
                    .publish_offer(slot, late, None, |_| panic!(
                        "expired offer must not acknowledge"
                    ))
                    .unwrap()
            );
            assert!(bank.closed);
            assert!(bank.plan_offer(&join, late).is_none());
        }
    }

    #[test]
    fn acknowledged_first_offer_hands_off_to_the_grant_and_attachment_deadlines() {
        let first_scan = Instant::now();
        let edge = first_scan + Duration::from_secs(300);
        let acknowledged = edge + Duration::from_millis(10);
        let grant_expiry = acknowledged + Duration::from_secs(60);
        let join = fixture_join();
        for capacity in [1, 2] {
            for attach in [false, true] {
                let mut bank = SeatBank::new(capacity);
                bank.record_create();
                assert!(!bank.expire(first_scan));
                let slot = bank.plan_offer(&join, edge).unwrap();
                let clock = Cell::new(edge);
                assert!(
                    bank.publish_offer(slot, edge, None, |seat| {
                        seat.publish(
                            &join,
                            ticket(&join),
                            Probe,
                            loaded_save(),
                            || clock.get(),
                            || {
                                clock.set(acknowledged);
                                Ok(true)
                            },
                        )
                    })
                    .unwrap()
                );
                assert!(!bank.expire(acknowledged));
                let before_grant_expiry = grant_expiry - Duration::from_millis(1);
                assert!(!bank.expire(before_grant_expiry));
                if attach {
                    assert!(
                        bank.attach(slot.index, ConnectionId(1), &logon(0), before_grant_expiry)
                            .is_some()
                    );
                }
                assert_eq!(bank.expire(grant_expiry), !attach);
            }
        }
    }

    #[test]
    fn rejects_unvouched_logon_and_claims_valid_vouch_once_before_expiry() {
        let now = Instant::now();
        let mut seat = Seat::Unissued;
        let request = logon(0);
        assert!(seat.claim(&request, now).is_none());

        let deadline = now + VOUCH_LIFETIME;
        assert!(grant(&mut seat, &fixture_join(), now));
        assert!(seat.claim(&logon(1), now).is_none());
        assert!(
            seat.claim(&request, deadline - Duration::from_millis(1))
                .is_some()
        );
        assert!(seat.claim(&request, now).is_none());
        assert!(!seat.expire(deadline));

        seat = Seat::Unissued;
        assert!(grant(&mut seat, &fixture_join(), now));
        assert!(!seat.expire(deadline - Duration::from_millis(1)));
        assert!(seat.claim(&request, deadline).is_none());
        assert!(!grant(&mut seat, &fixture_join(), deadline));
        assert!(seat.expire(deadline));
        assert!(!seat.expire(deadline));
    }

    #[test]
    fn only_an_acknowledged_repeat_for_the_same_pending_identity_refreshes_expiry() {
        let now = Instant::now();
        let mut seat = Seat::Unissued;
        let join = fixture_join();
        assert!(grant(&mut seat, &join, now));

        let refresh_at = now + Duration::from_secs(30);
        for other in [
            Join {
                account: "probeaccount".into(),
                ..fixture_join()
            },
            Join {
                character: "realmprobe".into(),
                ..fixture_join()
            },
        ] {
            assert!(!seat.allows(&other, refresh_at));
        }

        let error = seat
            .publish(
                &join,
                ticket(&join),
                Probe,
                loaded_save(),
                || refresh_at,
                || Err(io::Error::other("test ACK failed")),
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "test ACK failed");
        let initial_expiry = now + VOUCH_LIFETIME;
        assert!(seat.allows(&join, initial_expiry - Duration::from_millis(1)));
        assert!(!seat.allows(&join, initial_expiry));

        let clock = Cell::new(refresh_at);
        let ack_at = refresh_at + Duration::from_millis(1);
        assert!(
            seat.publish(
                &join,
                ticket(&join),
                Probe,
                loaded_save(),
                || clock.get(),
                || {
                    clock.set(ack_at);
                    Ok(true)
                },
            )
            .unwrap()
        );
        let refreshed_expiry = ack_at + VOUCH_LIFETIME;
        assert!(seat.allows(&join, refreshed_expiry - Duration::from_millis(1)));
        assert!(!seat.allows(&join, refreshed_expiry));
    }

    #[test]
    fn a_logon_during_save_preparation_prevents_a_second_ack() {
        let now = Instant::now();
        let mut seat = Seat::Unissued;
        let join = fixture_join();
        assert!(grant(&mut seat, &join, now));
        assert!(seat.allows(&join, now));
        assert!(seat.claim(&logon(0), now).is_some());
        let refreshed = seat
            .publish(
                &join,
                ticket(&join),
                Probe,
                loaded_save(),
                || now,
                || panic!("a consumed seat cannot send a successful ACK"),
            )
            .unwrap();
        assert!(!refreshed);
    }

    #[test]
    fn retirement_before_ack_does_not_install_a_pending_grant() {
        let promotion = PromotionGate::default();
        promotion.seal();
        let mut seat = Seat::Unissued;
        let join = fixture_join();
        let now = Instant::now();
        assert!(
            !seat
                .publish(
                    &join,
                    ticket(&join),
                    Probe,
                    loaded_save(),
                    || now,
                    || Ok(promotion.begin_ack()),
                )
                .unwrap()
        );
        assert!(matches!(seat, Seat::Unissued));
    }

    struct SerialAdmissionFixture {
        game_id: u16,
        bank: Mutex<SeatBank<Admission>>,
        promotion: PromotionGate,
        window: Arc<InitialFrameWindow>,
        lifecycle: SyncSender<Lifecycle>,
        events: Receiver<Lifecycle>,
        stop: StopHandle,
    }

    impl SerialAdmissionFixture {
        fn new(game_id: u16) -> Self {
            let mut bank = SeatBank::new(2);
            bank.record_create();
            let window = Arc::clone(&bank.initial_frame_window);
            let (lifecycle, events) = sync_channel(lifecycle_capacity(2));
            Self {
                game_id,
                bank: Mutex::new(bank),
                promotion: PromotionGate::default(),
                window,
                lifecycle,
                events,
                stop: StopHandle::default(),
            }
        }

        fn application(&self) -> RealmApplication<'_> {
            self.application_with_caps(Arc::default())
        }

        fn application_with_dev_menu(&self, accounts: &[&str]) -> RealmApplication<'_> {
            RealmApplication {
                dev_menu_accounts: Arc::new(DevMenuAccounts::from_canonical(accounts).unwrap()),
                ..self.application()
            }
        }

        fn admit_account(
            &self,
            app: &mut RealmApplication<'_>,
            character: &str,
            account: &str,
            connection: ConnectionId,
            at: Instant,
            tables: &Tables,
        ) -> Peer {
            let (join, offer, logon) = self.candidate_for_account(character, account, at, tables);
            assert!(
                self.bank
                    .lock()
                    .unwrap()
                    .acknowledge_offer(offer, &join, || at, Some(&self.promotion), || Ok(()))
                    .unwrap()
            );
            let RealmClaim::Accepted(authorized) = app
                .claim_realm_at(connection, &logon, &SEAT_IDENTITIES[..2], None, || at)
                .unwrap()
            else {
                panic!("expected an admission");
            };
            Peer { identity: authorized.identity, connection }
        }

        fn application_with_caps(
            &self,
            account_caps: Arc<crate::realm_proof::AccountCaps>,
        ) -> RealmApplication<'_> {
            RealmApplication {
                bank: &self.bank,
                promotion: &self.promotion,
                game_id: self.game_id,
                game_edition: PRELOADED_EDITION,
                catalogue: None,
                account_caps,
                dev_menu_accounts: Arc::default(),
                attached: [const { None }; MAX_REALM_SEATS],
                next_unit_id: Arc::new(AtomicU32::new(1)),
                lifecycle: self.lifecycle.clone(),
                stop: &self.stop,
                window: &self.window,
                frames: AnnouncedRealmFrames::default(),
                live: None,
                soj: None,
                #[cfg(feature = "quic")]
                link: None,
            }
        }

        fn candidate(
            &self,
            character: &str,
            at: Instant,
            tables: &Tables,
        ) -> (Join, PreparedOffer, JoinGame) {
            self.candidate_for_account(character, &format!("{character}Account"), at, tables)
        }

        fn candidate_for_account(
            &self,
            character: &str,
            account: &str,
            at: Instant,
            tables: &Tables,
        ) -> (Join, PreparedOffer, JoinGame) {
            let join = Join {
                game_id: self.game_id,
                token: self.game_id,
                account: account.into(),
                character: character.into(),
                guild_tag: Vec::new(),
            };
            let mut bytes = baseline_fixture();
            bytes[20..20 + character.len()].copy_from_slice(character.as_bytes());
            bytes[36] = 0x20;
            bytes[43] = 1;
            let checksum = checksum(&bytes);
            bytes[12..16].copy_from_slice(&checksum.to_le_bytes());
            let (ticket, application) = Admission::from_realm_mode_save(
                bytes.clone(),
                self.game_id,
                character,
                true,
                false,
                0,
                false,
                3,
                tables,
            )
            .unwrap();
            let offer = PreparedOffer {
                slot: self.bank.lock().unwrap().plan_offer(&join, at).unwrap(),
                ticket,
                application,
                saved: LoadedSave {
                    revision: TEST_REVISION,
                    baseline: Some(bytes),
                },
            };
            let ClientMessage::JoinGame(logon) = ClientMessage::decode(
                &GameLogon {
                    game_hash: 0,
                    game_token: self.game_id,
                    character_class: 0,
                    locale: 0,
                    character_name: character,
                }
                .encode()
                .unwrap(),
            )
            .unwrap() else {
                panic!("expected an authored character logon");
            };
            (join, offer, logon)
        }

        fn admit(
            &self,
            app: &mut RealmApplication<'_>,
            character: &str,
            connection: ConnectionId,
            at: Instant,
            tables: &Tables,
        ) -> (Member, CommittedSave) {
            let (join, offer, logon) = self.candidate(character, at, tables);
            assert!(
                self.bank
                    .lock()
                    .unwrap()
                    .acknowledge_offer(offer, &join, || at, Some(&self.promotion), || Ok(()))
                    .unwrap()
            );
            let RealmClaim::Accepted(authorized) = app
                .claim_realm_at(connection, &logon, &SEAT_IDENTITIES[..2], None, || at)
                .unwrap()
            else {
                panic!("expected an authored admission");
            };
            let Lifecycle::Attached {
                member,
                at: attached_at,
                committed: Some(committed),
                ..
            } = self.events.try_recv().unwrap()
            else {
                panic!("expected one attachment with its saved revision");
            };
            assert_eq!(member.peer.connection, connection);
            assert_eq!(member.peer.identity, authorized.identity);
            assert_eq!(attached_at, at);
            (member, committed)
        }
    }

    pub(super) fn serial_admission_tables() -> Tables {
        let directory = crate::preset_resources::fixtures::authored_character_archives();
        let mut archives = crate::data_source::DataSource::open_legacy(directory.path(), true).unwrap();
        Tables::Classic(PreparedCharacterTables::read(&mut archives).unwrap())
    }

    #[test]
    fn classic_realm_eof_forces_timeout_only_for_the_attached_connection() {
        let tables = serial_admission_tables();
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application();
        let (member, _) = fixture.admit(&mut app, "Seller", ConnectionId(1), Instant::now(), &tables);
        assert_eq!(app.live_eof_reason(member.peer), Some(0));
        let stale = Peer { connection: ConnectionId(2), ..member.peer };
        assert_eq!(app.live_eof_reason(stale), None);
    }

    #[test]
    fn pending_sale_receipts_only_gate_and_retire_their_own_connection() {
        let tables = serial_admission_tables();
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application();
        let now = Instant::now();
        let (seller, _) = fixture.admit(&mut app, "Seller", ConnectionId(1), now, &tables);
        let (other, _) = fixture.admit(&mut app, "Other", ConnectionId(2), now, &tables);
        let (receipt, waiting) = sync_channel(1);
        app.character_mut(seller.peer).unwrap().sale = Some(waiting);
        assert!(app.take_disconnect_requests().is_empty());
        assert_eq!(app.input_batch(seller.peer), multi_peer::InputBatch::Deferred);
        assert_eq!(app.input_batch(other.peer), multi_peer::InputBatch::Normal);
        receipt.try_send(()).unwrap();
        drop(receipt);
        assert!(app.take_disconnect_requests().is_empty());
        assert!(app.character(seller.peer).unwrap().saves.is_some());
        assert_eq!(app.input_batch(seller.peer), multi_peer::InputBatch::Normal);

        // A submission error or an ambiguous write closes the receipt channel.
        let (receipt, waiting) = sync_channel(1);
        app.character_mut(seller.peer).unwrap().sale = Some(waiting);
        drop(receipt);
        assert_eq!(app.take_disconnect_requests(), [(seller.peer, multi_peer::DISCONNECT_TIMED_OUT)]);
        assert!(app.take_disconnect_requests().is_empty());
        assert!(app.character(seller.peer).unwrap().saves.is_none());
        assert!(app.character(other.peer).unwrap().saves.is_some());
        assert!(!fixture.stop.is_requested());
    }

    #[test]
    fn serial_admission_seal_refuses_ack_and_allows_only_the_next_generation() {
        let tables = serial_admission_tables();
        let started = Instant::now();
        let at = started + Duration::from_millis(40);
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application();
        let (first, mut committed) =
            fixture.admit(&mut app, "FirstProbe", ConnectionId(1), started, &tables);
        let mut membership = Ledger::default();
        assert_eq!(membership.enter(first.clone(), started).unwrap().players, 1);
        let (join, offer, logon) = fixture.candidate("NextProbe", at, &tables);
        let bank = &fixture.bank;
        let promotion = &fixture.promotion;

        thread::scope(|scope| {
            let (checked_bank, bank_checked) = sync_channel(0);
            let (resume, resumed) = sync_channel(0);
            let worker = scope.spawn(move || {
                let sampled_bank = Cell::new(false);
                bank.lock().unwrap().acknowledge_offer(
                    offer,
                    &join,
                    || {
                        // The second sample is the seat check after bank expiry/ownership.
                        if sampled_bank.replace(true) {
                            checked_bank.send(()).unwrap();
                            resumed.recv_timeout(Duration::from_secs(5)).unwrap();
                        }
                        at
                    },
                    Some(promotion),
                    || panic!("a sealed generation must refuse ACK"),
                )
            });

            bank_checked.recv_timeout(Duration::from_secs(5)).unwrap();
            app.character(first.peer)
                .unwrap()
                .saves
                .as_ref()
                .unwrap()
                .relay(&fixture.lifecycle, Some(fixture_image(true)), true)
                .unwrap();
            app.retire(first.peer).unwrap();
            assert!(promotion.is_sealed());
            assert!(matches!(
                app.claim_realm_at(ConnectionId(2), &logon, &SEAT_IDENTITIES[..2], None, || at)
                    .unwrap(),
                RealmClaim::Rejected
            ));
            resume.send(()).unwrap();
            assert!(!worker.join().unwrap().unwrap());
        });

        {
            let mut bank = bank.lock().unwrap();
            assert!(!bank.closed);
            assert!(matches!(bank.slots[1], Seat::Unissued));
            let save = save_event(&fixture.events);
            assert_eq!(save.peer, first.peer);
            assert!(bank.accept_save(save.peer, &save.fence, true));
            assert!(!bank.accept_save(save.peer, &save.fence, true));
            assert!(matches!(
                committed.commit(&save, |revision, before, after| {
                    assert_eq!(revision, TEST_REVISION);
                    assert_ne!(before, after);
                    Ok(SaveOutcome::Stored(revision + 1))
                }),
                CommitResult::Stored(18)
            ));

            let Lifecycle::Retired(peer) = fixture.events.try_recv().unwrap() else {
                panic!("terminal save must precede retirement");
            };
            assert_eq!(peer, first.peer);
            bank.retire(peer).unwrap();
            let leave = membership.leave(peer).unwrap();
            assert!(matches!(leave.kind, wire::Membership::Leave));
            assert_eq!(leave.member.character, "FirstProbe");
            assert_eq!(leave.population_update(), Some(0));
            assert!(bank.closed);
        }
        assert!(fixture.events.try_recv().is_err());

        let replacement = SerialAdmissionFixture::new(fixture.game_id + 1);
        let mut successor = replacement.application();
        let (join, offer, next_logon) = replacement.candidate("NextProbe", at, &tables);
        assert!(
            replacement
                .bank
                .lock()
                .unwrap()
                .acknowledge_offer(offer, &join, || at, Some(&replacement.promotion), || Ok(()))
                .unwrap()
        );
        assert!(matches!(
            successor
                .claim_realm_at(ConnectionId(1), &logon, &SEAT_IDENTITIES[..2], None, || at)
                .unwrap(),
            RealmClaim::Rejected
        ));
        assert!(matches!(
            successor
                .claim_realm_at(ConnectionId(2), &next_logon, &SEAT_IDENTITIES[..2], None, || at)
                .unwrap(),
            RealmClaim::Accepted(_)
        ));
        assert!(fixture.promotion.is_sealed());
    }

    #[test]
    fn serial_admission_ack_can_finish_after_the_seal_but_claim_cannot() {
        let tables = serial_admission_tables();
        let started = Instant::now();
        let at = started + Duration::from_millis(40);
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application();
        let (first, _) = fixture.admit(&mut app, "FirstProbe", ConnectionId(1), started, &tables);
        let (join, offer, logon) = fixture.candidate("NextProbe", at, &tables);
        let bank = &fixture.bank;
        let promotion = &fixture.promotion;

        thread::scope(|scope| {
            let (began, ack_started) = sync_channel(0);
            let (resume, resumed) = sync_channel(0);
            let worker = scope.spawn(move || {
                bank.lock().unwrap().acknowledge_offer(
                    offer,
                    &join,
                    || at,
                    Some(promotion),
                    || {
                        began.send(()).unwrap();
                        resumed.recv_timeout(Duration::from_secs(5)).unwrap();
                        Ok(())
                    },
                )
            });

            ack_started.recv_timeout(Duration::from_secs(5)).unwrap();
            app.retire(first.peer).unwrap();
            assert!(promotion.is_sealed());
            resume.send(()).unwrap();
            assert!(worker.join().unwrap().unwrap());
        });

        assert!(!bank.lock().unwrap().closed);
        assert!(matches!(bank.lock().unwrap().slots[1], Seat::Pending(_)));
        assert!(matches!(
            app.claim_realm_at(ConnectionId(2), &logon, &SEAT_IDENTITIES[..2], None, || at)
                .unwrap(),
            RealmClaim::Rejected
        ));
        assert!(matches!(
            fixture.events.try_recv().unwrap(),
            Lifecycle::Retired(peer) if peer == first.peer
        ));
        assert!(fixture.events.try_recv().is_err());
    }

    #[test]
    fn serial_admission_previously_admitted_peer_keeps_the_generation_open() {
        let tables = serial_admission_tables();
        let started = Instant::now();
        let at = started + Duration::from_millis(40);
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application();
        let (first, _) = fixture.admit(&mut app, "FirstProbe", ConnectionId(1), started, &tables);
        let (second, _) = fixture.admit(&mut app, "NextProbe", ConnectionId(2), started, &tables);

        app.retire(first.peer).unwrap();
        assert!(!fixture.promotion.is_sealed());
        let Lifecycle::Retired(peer) = fixture.events.try_recv().unwrap() else {
            panic!("expected the first peer's retirement");
        };
        assert_eq!(peer, first.peer);
        {
            let mut bank = fixture.bank.lock().unwrap();
            bank.retire(peer).unwrap();
            assert!(!bank.closed);
            assert_eq!(bank.attached_peers(), [second.peer]);
        }
        let (readmitted, _) = fixture.admit(&mut app, "FirstProbe", ConnectionId(3), at, &tables);
        assert_eq!(readmitted.peer.identity, first.peer.identity);
        assert!(app.retire(first.peer).is_err());
        assert!(!fixture.promotion.is_sealed());
        assert!(app.character(second.peer).is_ok());
        assert!(app.character(readmitted.peer).is_ok());
    }

    #[test]
    fn terminal_save_requires_the_current_peer_identity_and_loaded_revision_once() {
        let now = Instant::now();
        let mut bank = SeatBank::new(2);
        let join = fixture_join();
        assert!(grant(&mut bank.slots[0], &join, now));
        let peer = Peer {
            identity: SEAT_IDENTITIES[0],
            connection: ConnectionId(3),
        };
        let fence = bank
            .attach(0, peer.connection, &logon(0), now)
            .unwrap()
            .fence;
        assert_eq!(fence.revision, TEST_REVISION);
        let mut different = fence.clone();
        different.revision += 1;
        assert!(!bank.accept_save(peer, &different, true));
        different = fence.clone();
        different.identity.account = "DifferentAccount".into();
        assert!(!bank.accept_save(peer, &different, true));
        different = fence.clone();
        different.identity.character = "realmprobe".into();
        assert!(!bank.accept_save(peer, &different, false));
        assert!(!bank.accept_save(
            Peer {
                connection: ConnectionId(2),
                ..peer
            },
            &fence,
            false,
        ));
        assert!(bank.accept_save(peer, &fence, false));
        assert!(bank.accept_save(peer, &fence, false));
        assert!(bank.accept_save(peer, &fence, true));
        assert!(!bank.accept_save(peer, &fence, true));
        assert!(!bank.accept_save(peer, &fence, false));
        bank.retire(peer).unwrap();
        assert!(!bank.accept_save(peer, &fence, false));
    }

    #[test]
    fn active_identity_blocks_collisions_and_pending_expiry_does_not_close_a_survivor() {
        let now = Instant::now();
        let mut bank = SeatBank::new(2);
        let first = fixture_join();
        let collision = Join {
            account: "OtherAccount".into(),
            character: "realmprobe".into(),
            ..fixture_join()
        };
        let later = Join {
            character: "LaterProbe".into(),
            ..fixture_join()
        };
        let first_slot = bank.plan_offer(&first, now).unwrap();
        assert!(grant(&mut bank.slots[first_slot.index], &first, now));
        assert!(bank.plan_offer(&collision, now).is_none());
        let refresh = bank.plan_offer(&first, now).unwrap();

        let peer = Peer {
            identity: SEAT_IDENTITIES[first_slot.index],
            connection: ConnectionId(3),
        };
        assert!(
            bank.attach(first_slot.index, peer.connection, &logon(0), now)
                .is_some()
        );
        assert!(!bank.can_publish(refresh));
        assert!(bank.plan_offer(&collision, now).is_none());
        assert!(
            bank.retire(Peer {
                connection: ConnectionId(2),
                ..peer
            })
            .is_err()
        );

        let later_slot = bank.plan_offer(&later, now).unwrap();
        assert!(grant(&mut bank.slots[later_slot.index], &later, now));
        let refresh_later = bank.plan_offer(&later, now).unwrap();
        let expiry = now + VOUCH_LIFETIME;
        let promotion = PromotionGate::default();
        assert!(
            !bank
                .publish_offer(refresh_later, expiry, Some(&promotion), |_| {
                    panic!("expired refresh must not acknowledge")
                })
                .unwrap()
        );
        assert!(promotion.begin_ack());
        assert!(bank.plan_offer(&later, expiry).is_some());
        assert!(grant(&mut bank.slots[later_slot.index], &later, expiry));

        bank.retire(peer).unwrap();
        assert!(bank.expire(expiry));
        assert!(bank.plan_offer(&later, expiry).is_none());
    }

    #[test]
    fn offer_preparation_cannot_extend_a_never_attached_game_after_its_last_grant_expires() {
        let now = Instant::now();
        let bank = Mutex::new(SeatBank::new(2));
        let promotion = PromotionGate::default();
        let mut bank = bank.lock().unwrap();
        bank.record_create();
        let first = fixture_join();
        let first_slot = bank.plan_offer(&first, now).unwrap();
        assert!(
            bank.publish_offer(first_slot, now, Some(&promotion), |seat| {
                Ok(grant(seat, &first, now))
            })
            .unwrap()
        );
        assert!(promotion.begin_ack());
        assert!(bank.initial_frame_window.is_published());
        assert!(!bank.initial_frame_window.is_armed());
        let later = Join {
            character: "LaterProbe".into(),
            ..fixture_join()
        };
        let prepared_slot = bank.plan_offer(&later, now).unwrap();
        assert!(bank.can_publish(prepared_slot));

        // Save preparation finished at the old grant's deadline, before maintenance.
        let cutoff = now + VOUCH_LIFETIME;
        assert!(
            !bank
                .publish_offer(prepared_slot, cutoff, Some(&promotion), |_| {
                    panic!("closed game's offer must not acknowledge")
                })
                .unwrap()
        );
        // The atomic close is visible while the bank is still held and before REFUSED.
        assert!(!promotion.begin_ack());
        assert!(!bank.can_publish(prepared_slot));
    }

    fn live_world_error(message: &str) -> io::Result<LiveWorld> {
        Err(io::Error::other(message.to_owned()))
    }

    /// JoinAct waits for a running build and reports a failed build.
    /// A builder that exits without returning a result fails the host.
    #[test]
    fn live_realm_parks_join_act_until_the_build_finished_and_reports_failures() {
        let guids = Arc::new(AtomicU32::new(1));
        let (built, building) = sync_channel(1);
        let mut live = LiveRealm::new(building);
        assert!(!live.ready().unwrap());
        assert!(!live.ready().unwrap());
        built.send(live_world_error("act generation failed")).unwrap();
        assert!(live.ready().unwrap());
        assert!(live.ready().unwrap());
        let error = live.install(&guids).map(|_| ()).unwrap_err();
        assert_eq!(error.to_string(), "act generation failed");

        let (built, building) = sync_channel::<io::Result<LiveWorld>>(1);
        let mut live = LiveRealm::new(building);
        drop(built);
        assert_eq!(
            live.ready().unwrap_err().to_string(),
            builder_ended().to_string()
        );
        let (built, building) = sync_channel::<io::Result<LiveWorld>>(1);
        let mut live = LiveRealm::new(building);
        drop(built);
        assert_eq!(
            live.install(&guids).map(|_| ()).unwrap_err().to_string(),
            builder_ended().to_string()
        );
    }

    #[test]
    #[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
    fn live_cache_identity_checks_prepared_world_source() {
        let root = DataRoot::legacy(std::env::var_os("D2_SERVER_TEST_DATA").unwrap());
        // Legacy ignores the build policy, so both roots are usable with a single install.
        let other = root.clone().with_unverified_build(true);
        let settings = LiveGameSettings { expansion: true, difficulty: 0, ladder: false, edition: 3 };
        let data = crate::character::live_world::LiveData::load(&root, true, 0).unwrap();
        let prepared = LiveWorld::create_game(None, &other, true, 0, false, 1).unwrap();
        let (published, _publish) = sync_channel(1);
        let (create, created) = sync_channel(1);
        let (built, building) = sync_channel(1);
        create.send(settings).unwrap();
        build_world_for(data, None, &root, RuntimeProfile::from_data_profile(root.data_profile()), 1, settings, Some(prepared), false, d2_mod::SessionPolicy::ServerManaged, published, created, built);
        let world = building.recv().unwrap().unwrap();
        assert!(world.built_for(&root, true, 0));
        assert!(!world.built_for(&other, true, 0));
    }

    /// Publication waits for the preloaded world. Matching expansion mode and
    /// difficulty reuse it with the requested ladder flag. Other settings trigger
    /// a rebuild. Closing before creation returns no world.
    #[test]
    #[ignore = "requires a local Legacy Diablo II install via D2_SERVER_TEST_DATA"]
    fn live_world_builder_follows_the_create_request_settings() {
        let install = std::env::var_os("D2_SERVER_TEST_DATA").expect("set D2_SERVER_TEST_DATA");
        let data_root = DataRoot::legacy(install);
        let seed = 0x1234_5678;
        let cases = [
            (Some(LiveGameSettings { expansion: true, difficulty: 0, ladder: true, edition: 3 }), Some((true, 0, true))),
            (Some(LiveGameSettings { expansion: true, difficulty: 1, ladder: false, edition: 3 }), Some((true, 1, false))),
            (None, None),
        ];
        for (settings, expected) in cases {
            let data = crate::character::live_world::LiveData::load(
                &data_root,
                PRELOADED_EXPANSION,
                PRELOADED_DIFFICULTY,
            )
            .unwrap();
            let (published, publish) = sync_channel::<()>(1);
            let (create, created) = sync_channel(1);
            let (built, building) = sync_channel(1);
            thread::scope(|scope| {
                spawn_live_world_builder(scope, data, data_root.clone(), RuntimeProfile::from_data_profile(data_root.data_profile()), seed, published, created, built)
                    .unwrap();
                // The sender drops after the preloaded build; nothing is ever sent on it.
                assert!(publish.recv().is_err());
                let mut live = LiveRealm::new(building);
                assert!(!live.ready().unwrap());
                match settings {
                    Some(settings) => create.send(settings).unwrap(),
                    None => drop(create),
                }
                let guids = Arc::new(AtomicU32::new(1));
                match expected {
                    Some(expected) => {
                        let world = live.install(&guids).unwrap();
                        assert_eq!(world.settings(), expected);
                    }
                    None => assert_eq!(
                        live.install(&guids).map(|_| ()).unwrap_err().to_string(),
                        builder_ended().to_string()
                    ),
                }
            });
        }
    }

    #[test]
    fn proof_disabled_realm_claim_enforces_per_account_cap_and_releases_on_exit() {
        let tables = serial_admission_tables();
        let at = Instant::now();
        let caps = Arc::new(crate::realm_proof::AccountCaps::default());
        let first = SerialAdmissionFixture::new(41_001);
        let second = SerialAdmissionFixture::new(41_002);
        let mut first_app = first.application_with_caps(Arc::clone(&caps));
        let mut second_app = second.application_with_caps(Arc::clone(&caps));

        let (join_a, offer_a, logon_a) = first.candidate_for_account("Alpha", "SharedAcct", at, &tables);
        assert!(
            first
                .bank
                .lock()
                .unwrap()
                .acknowledge_offer(offer_a, &join_a, || at, Some(&first.promotion), || Ok(()))
                .unwrap()
        );
        let RealmClaim::Accepted(auth_a) = first_app
            .claim_realm_at(ConnectionId(1), &logon_a, &SEAT_IDENTITIES[..2], None, || at)
            .unwrap()
        else {
            panic!("first claim for account must succeed");
        };
        assert_eq!(caps.count("SharedAcct"), 1);

        let (join_b, offer_b, logon_b) = second.candidate_for_account("Beta", "sharedacct", at, &tables);
        assert!(
            second
                .bank
                .lock()
                .unwrap()
                .acknowledge_offer(offer_b, &join_b, || at, Some(&second.promotion), || Ok(()))
                .unwrap()
        );
        assert!(matches!(
            second_app
                .claim_realm_at(ConnectionId(2), &logon_b, &SEAT_IDENTITIES[..2], None, || at)
                .unwrap(),
            RealmClaim::Rejected
        ));
        assert!(second.events.try_recv().is_err(), "rejected claim must not announce attachment");
        assert_eq!(caps.total(), 1);

        first_app
            .retire(Peer { identity: auth_a.identity, connection: ConnectionId(1) })
            .unwrap();
        assert_eq!(caps.total(), 0, "retiring releases the per-account concurrency slot");

        assert!(matches!(
            second_app
                .claim_realm_at(ConnectionId(2), &logon_b, &SEAT_IDENTITIES[..2], None, || at)
                .unwrap(),
            RealmClaim::Accepted(_)
        ));
        assert_eq!(caps.count("sharedacct"), 1);
        drop(second_app);
        assert_eq!(caps.total(), 0, "dropping the game releases remaining account slots");
    }

    #[test]
    fn seat_dev_menu_lets_a_link_ticket_alone_decide() {
        let phase1 = DevMenuAccounts::from_canonical(["devone"]).unwrap();
        let empty = DevMenuAccounts::default();
        assert!(seat_dev_menu(Some(true), &empty, "devone"));
        assert!(seat_dev_menu(Some(true), &phase1, "other"));
        assert!(!seat_dev_menu(Some(false), &phase1, "devone"), "the operator list cannot widen a link seat");
        assert!(!seat_dev_menu(Some(false), &empty, "devone"));
        assert!(seat_dev_menu(None, &phase1, "devone"));
        assert!(seat_dev_menu(None, &phase1, " DevOne "));
        assert!(!seat_dev_menu(None, &phase1, "other"));
        assert!(!seat_dev_menu(None, &phase1, ""));
        assert!(!seat_dev_menu(None, &empty, "devone"), "an empty list fails closed");
    }

    #[test]
    fn phase_one_seats_take_dev_menu_only_from_the_vouched_account_list() {
        let tables = serial_admission_tables();
        let at = Instant::now();
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application_with_dev_menu(&["devone"]);
        let listed = fixture.admit_account(&mut app, "Alpha", "DevOne", ConnectionId(1), at, &tables);
        let unlisted = fixture.admit_account(&mut app, "Beta", "acct-one", ConnectionId(2), at, &tables);
        let listed_seat = app.character(listed).unwrap();
        assert!(listed_seat.dev_menu);
        assert_eq!(
            listed_seat.verified_seat(),
            crate::builtins::dev_menu::VerifiedSeat { account: "devone".into(), dev_menu: true }
        );
        let unlisted_seat = app.character(unlisted).unwrap();
        assert!(!unlisted_seat.dev_menu);
        assert_eq!(
            unlisted_seat.verified_seat(),
            crate::builtins::dev_menu::VerifiedSeat { account: "acct-one".into(), dev_menu: false }
        );
    }

    #[test]
    fn phase_one_seats_fail_closed_without_an_allowlist() {
        let tables = serial_admission_tables();
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application();
        let peer = fixture.admit_account(&mut app, "Alpha", "devone", ConnectionId(1), Instant::now(), &tables);
        assert!(!app.character(peer).unwrap().dev_menu);
    }

    #[cfg(feature = "quic")]
    #[test]
    fn a_linked_game_never_consults_the_phase_one_list() {
        use super::link_backend::live_tests::{GAME, hub_for, start_node};

        let tables = serial_admission_tables();
        let identity = d2_transport::quic::Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
        let hub = hub_for(&identity);
        let node = start_node(&hub, &identity);
        let settings = Game { name: "g".into(), expansion: true, hardcore: false, difficulty: 0, ladder: false, edition: 3 };
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application_with_dev_menu(&["devone"]);
        assert_eq!(app.link_ticket_guard(), None, "a host without a link uses the operator list");
        app.link = Some(link_mode::LinkGame::new(
            node,
            GAME,
            &tables,
            settings,
            false,
            Arc::new(link_mode::LinkGameShared::default()),
        ));
        assert_eq!(app.link_ticket_guard(), Some(false));
        assert!(!seat_dev_menu(app.link_ticket_guard(), &app.dev_menu_accounts, "devone"));
        let peer = fixture.admit_account(&mut app, "Alpha", "devone", ConnectionId(1), Instant::now(), &tables);
        assert!(!app.character(peer).unwrap().dev_menu, "a listed account gains nothing on a linked game");
    }

    #[test]
    fn retiring_a_seat_clears_its_dev_menu_for_the_next_player() {
        let tables = serial_admission_tables();
        let at = Instant::now();
        let fixture = SerialAdmissionFixture::new(41_001);
        let mut app = fixture.application_with_dev_menu(&["devone"]);
        let privileged = fixture.admit_account(&mut app, "Alpha", "devone", ConnectionId(1), at, &tables);
        let _other = fixture.admit_account(&mut app, "Beta", "acct-one", ConnectionId(2), at, &tables);
        let index = seat_index(privileged.identity).unwrap();
        assert!(app.attached[index].as_ref().unwrap().dev_menu);
        app.retire(privileged).unwrap();
        assert!(app.attached[index].is_none(), "the retired seat keeps no account or privilege");
        assert!(app.character(privileged).is_err());
        let successor = Peer { connection: ConnectionId(3), ..privileged };
        assert!(app.character(successor).is_err(), "a later connection on the same seat inherits nothing");
    }
}

#[cfg(all(test, feature = "quic"))]
mod quic_binding_tests {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::time::Duration;

    use d2_realm::control::{decode_gs_endpoint, gs_endpoint_key};
    use d2_transport::quic::{ALPN_GS, ALPN_PING, CongestionControl, QuicEndpoint, ServerEndpointConfig};

    use super::*;

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn quic_config(advertise: Vec<Advertise>) -> QuicConfig {
        QuicConfig {
            identity: PathBuf::from("node"),
            threads: None,
            congestion: CongestionControl::Cubic,
            advertise,
        }
    }

    #[test]
    fn a_host_without_an_allow_list_publishes_where_it_listens() {
        assert_eq!(
            endpoint_candidates(&[], address("127.0.0.1:4000")).unwrap(),
            [address("127.0.0.1:4000")]
        );
        assert_eq!(
            endpoint_candidates(&[], address("[::1]:4000")).unwrap(),
            [address("[::1]:4000")]
        );
        // A wildcard listener has no dialable address of its own: only loopback is known.
        for wildcard in [Ipv6Addr::UNSPECIFIED.into(), IpAddr::from(Ipv4Addr::UNSPECIFIED)] {
            assert_eq!(
                endpoint_candidates(&[], SocketAddr::new(wildcard, 4000)).unwrap(),
                [address("127.0.0.1:4000")]
            );
        }
    }

    #[test]
    fn advertised_addresses_are_canonical_and_hosts_take_the_bound_port() {
        let advertise = [
            Advertise::Endpoint(address("[2001:db8::7]:4100")),
            Advertise::Host(address("[::ffff:127.0.0.1]:1").ip()),
            Advertise::Host(address("[2001:db8::8]:1").ip()),
        ];
        assert_eq!(
            endpoint_candidates(&advertise, address("[::]:4000")).unwrap(),
            [address("[2001:db8::7]:4100"), address("127.0.0.1:4000"), address("[2001:db8::8]:4000")]
        );
    }

    #[test]
    fn unusable_or_ambiguous_candidates_are_refused() {
        let bound = address("[::]:4000");
        let multicast_v4 = IpAddr::V4(Ipv4Addr::from([224, 0, 0, 1]));
        let broadcast_v4 = IpAddr::V4(Ipv4Addr::BROADCAST);
        let multicast_v6 = IpAddr::V6(Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1));
        for bad in [
            vec![Advertise::Host(multicast_v4)],
            vec![Advertise::Host(broadcast_v4)],
            vec![Advertise::Host(multicast_v6)],
            vec![Advertise::Host(Ipv6Addr::UNSPECIFIED.into())],
            vec![Advertise::Endpoint(address("127.0.0.1:0"))],
            vec![Advertise::Endpoint(address("[::ffff:127.0.0.1]:4000")), Advertise::Host(Ipv4Addr::LOCALHOST.into())],
            (1..=5).map(|index| Advertise::Host(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, index).into())).collect(),
        ] {
            let error = endpoint_candidates(&bad, bound).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        let four: Vec<_> = (1..=4)
            .map(|index| Advertise::Host(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, index).into()))
            .collect();
        assert_eq!(endpoint_candidates(&four, bound).unwrap().len(), 4);
    }

    #[test]
    fn the_legacy_heartbeat_slot_stays_realmd_compatible() {
        let v6_only = [address("[2001:db8::7]:4000")];
        assert_eq!(legacy_heartbeat_addr(&v6_only, 4000), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4000));
        let mixed = [address("[2001:db8::7]:4000"), address("127.0.0.1:4100")];
        assert_eq!(legacy_heartbeat_addr(&mixed, 4000), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4100));
        let record = wire::encode_heartbeat(&GsRecord {
            ip: Ipv4Addr::LOCALHOST.octets(),
            game_port: 4000,
            maxgame: 64,
            live: 0,
            full: 0,
            labels: include_str!("realm/registration-labels.txt").into(),
        })
        .unwrap();
        assert!((15..=111).contains(&record.len()), "{} bytes", record.len());
    }

    #[test]
    fn the_server_uses_the_specified_limits_and_both_alpns() {
        let identity = d2_transport::quic::Identity::generate_self_signed(&["node.test".to_owned()]).unwrap();
        let mut quic = quic_config(Vec::new());
        let config = quic_server_config(address("[::]:4000"), identity.clone(), &quic);
        assert_eq!(config.alpns, [ALPN_GS.to_vec(), ALPN_PING.to_vec()]);
        assert!(!config.watchdog_rebind);
        assert_eq!(config.congestion, CongestionControl::Cubic);
        assert_eq!(config.max_incoming, 1024);
        assert_eq!(config.max_concurrent_handshakes, 64);
        assert_eq!(config.handshake_timeout, Duration::from_secs(10));
        assert_eq!(config.retry_per_sec, 20_000);
        assert_eq!(
            (
                config.max_handshakes_per_v4,
                config.max_handshakes_per_v6_64,
                config.max_handshakes_per_v6_56,
                config.max_handshakes_per_v6_48
            ),
            (
                ServerEndpointConfig::DEFAULT_MAX_HANDSHAKES_PER_V4,
                ServerEndpointConfig::DEFAULT_MAX_HANDSHAKES_PER_V6_64,
                ServerEndpointConfig::DEFAULT_MAX_HANDSHAKES_PER_V6_56,
                ServerEndpointConfig::DEFAULT_MAX_HANDSHAKES_PER_V6_48,
            )
        );
        quic.congestion = CongestionControl::Bbr;
        quic.threads = NonZeroUsize::new(3);
        let tuned = quic_server_config(address("[::]:4000"), identity, &quic);
        assert_eq!((tuned.congestion, tuned.worker_threads), (CongestionControl::Bbr, 3));
    }

    #[test]
    fn the_node_identity_persists_in_its_own_files() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().join("node");
        let created = quic_identity(&base).unwrap();
        let loaded = quic_identity(&base).unwrap();
        assert_eq!(created.fingerprint(), loaded.fingerprint());
        let private = directory.path().join(["node", ".k", "ey"].concat());
        assert!(directory.path().join("node.crt").is_file() && private.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(private).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    fn quic_only_config(store_addr: SocketAddr) -> Config {
        Config {
            data_root: DataRoot::legacy("a data directory that does not exist"),
            runtime_profile: RuntimeProfile::legacy_114d(),
            store_addr: Some(store_addr),
            listen: address("127.0.0.1:0"),
            transport: Transport::QuicOnly(quic_config(Vec::new())),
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
            write_saves: false,
            public_d2gs_games: BTreeMap::new(),
            live_world: true,
            game_seed: None,
            soj_threshold: None,
            periodic_save_frames: Config::DEFAULT_PERIODIC_SAVE_FRAMES,
            link_bundle: None,
            dev_menu_accounts: Vec::new(),
        }
    }

    #[test]
    fn a_quic_only_host_takes_only_a_loopback_store() {
        let outside = [
            SocketAddr::from((Ipv4Addr::from(0x0808_0808), 1)),
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 1)),
            SocketAddr::from((Ipv6Addr::from(0x2001_0db8_0000_0000_0000_0000_0000_0001), 1)),
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 1)),
            SocketAddr::from((Ipv4Addr::from(0x0808_0808).to_ipv6_mapped(), 1)),
        ];
        for store in outside {
            let config = quic_only_config(store);
            let error = config.check_quic_store().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{store}");
            assert_eq!(error.to_string(), "--quic-only requires a loopback --store address");
            // The refusal comes before any data is loaded and before any socket is bound.
            let error = serve_with_options(config, false, None).unwrap_err();
            assert_eq!(error.to_string(), "--quic-only requires a loopback --store address", "{store}");
        }
        for store in ["127.0.0.1:1", "[::1]:1", "[::ffff:127.0.0.1]:1"] {
            quic_only_config(address(store)).check_quic_store().unwrap();
        }
        let mut tcp = quic_only_config(outside[0]);
        tcp.transport = Transport::Tcp { advertised: None };
        tcp.check_quic_store().unwrap();
    }

    #[test]
    fn a_link_host_has_no_store_and_never_starts_without_a_realm_proof() {
        let mut link = quic_only_config(address("127.0.0.1:1"));
        link.store_addr = None;
        link.write_saves = true;
        link.link_bundle = Some(PathBuf::from("hub.bundle"));
        link.check_quic_store().unwrap();
        // R3(a): programmatic callers get the same refusal as the command line, before anything loads or binds.
        let error = serve_with_options(link, false, None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "link mode requires a realm proof profile");

        let mut with_store = quic_only_config(address("127.0.0.1:1"));
        with_store.link_bundle = Some(PathBuf::from("hub.bundle"));
        assert_eq!(
            with_store.check_quic_store().unwrap_err().to_string(),
            "--link-bundle cannot be combined with --store"
        );
        let mut neither = quic_only_config(address("127.0.0.1:1"));
        neither.store_addr = None;
        assert_eq!(neither.check_quic_store().unwrap_err().to_string(), "a realm host needs a --store address");
    }

    #[test]
    fn serve_with_options_rejects_bad_or_conflicting_dev_menu_accounts_before_startup() {
        let mut conflicting = quic_only_config(address("127.0.0.1:1"));
        conflicting.store_addr = None;
        conflicting.write_saves = true;
        conflicting.link_bundle = Some(PathBuf::from("hub.bundle"));
        conflicting.dev_menu_accounts = vec!["devone".to_owned()];
        let error = serve_with_options(conflicting, false, None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            error.to_string(),
            "a linked node takes dev-menu authorization from signed join tickets, not an account list"
        );

        let mut invalid = quic_only_config(address("127.0.0.1:1"));
        invalid.dev_menu_accounts = vec!["bad account".to_owned()];
        let error = serve_with_options(invalid, false, None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_quic_only_host_binds_no_tcp_and_registers_its_endpoint() {
        let directory = tempfile::tempdir().unwrap();
        let mut quic = quic_config(Vec::new());
        quic.identity = directory.path().join("node");
        let transport = Transport::QuicOnly(quic);
        let bound = Bound::bind(address("127.0.0.1:0"), &transport, false).unwrap();
        assert!(bound.listener.is_quic() && bound.listener.as_tcp().is_none());
        let port = bound.listener.local_addr().unwrap().port();
        assert_ne!(port, 0);
        assert_eq!(bound.heartbeat_addr, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        let record = decode_gs_endpoint(bound.endpoint.as_deref().unwrap()).unwrap();
        assert!(!record.player_hosted);
        assert_eq!(record.candidates, [SocketAddr::from((Ipv4Addr::LOCALHOST, port))]);
        assert_eq!(gs_endpoint_key(7), "gs-endpoint:7");

        // The announced fingerprint is the one a pinned client verifies.
        let client = QuicEndpoint::client_default().unwrap();
        let trust = d2_transport::ServerTrust::Pinned { fingerprint: record.node_cert_sha256 };
        client.ping(record.candidates[0], &trust, Duration::from_secs(5)).unwrap();
        let wrong = d2_transport::ServerTrust::Pinned { fingerprint: [0; 32] };
        assert!(client.ping(record.candidates[0], &wrong, Duration::from_secs(5)).is_err());
        bound.quic.close();
    }

    #[test]
    fn endpoint_candidates_with_ipv6_handles_wildcard_bound_and_explicit_advertise() {
        let v6_a: Ipv6Addr = "2606:4700::1".parse().unwrap();
        let v6_b: Ipv6Addr = "2606:4700::2".parse().unwrap();
        let v6_c: Ipv6Addr = "2606:4700::3".parse().unwrap();
        let v6_d: Ipv6Addr = "2606:4700::4".parse().unwrap();
        let v6_e: Ipv6Addr = "2606:4700::5".parse().unwrap();
        let link_local: Ipv6Addr = "fe80::1".parse().unwrap();
        let v4_mapped: Ipv6Addr = "::ffff:203.0.113.9".parse().unwrap();
        let multicast: Ipv6Addr = "ff02::1".parse().unwrap();

        let ula: Ipv6Addr = "fd00::1".parse().unwrap();
        let doc_v6: Ipv6Addr = "2001:db8::1".parse().unwrap();
        let wildcard_v6 = endpoint_candidates_with_ipv6(
            &[],
            address("[::]:4000"),
            &[v6_b, v6_a, v6_b, Ipv6Addr::LOCALHOST, Ipv6Addr::UNSPECIFIED, link_local, v4_mapped, multicast, ula, doc_v6],
        )
        .unwrap();
        assert_eq!(wildcard_v6, [address("[2606:4700::1]:4000"), address("[2606:4700::2]:4000")]);
        encode_gs_endpoint(&GsEndpoint { player_hosted: false, candidates: wildcard_v6, node_cert_sha256: [1; 32] })
            .unwrap();

        let wildcard_cap = endpoint_candidates_with_ipv6(
            &[],
            address("[::]:4000"),
            &[v6_e, v6_d, v6_c, v6_b, v6_a],
        )
        .unwrap();
        assert_eq!(
            wildcard_cap,
            [
                address("[2606:4700::1]:4000"),
                address("[2606:4700::2]:4000"),
                address("[2606:4700::3]:4000"),
                address("[2606:4700::4]:4000"),
            ]
        );

        // IPv4-only wildcard bind must NOT advertise unreachable IPv6 addresses.
        assert_eq!(
            endpoint_candidates_with_ipv6(&[], address("0.0.0.0:4000"), &[v6_a, v6_b]).unwrap(),
            [address("127.0.0.1:4000")]
        );

        assert_eq!(
            endpoint_candidates_with_ipv6(&[], address("[::]:4000"), &[link_local, Ipv6Addr::LOCALHOST, ula, doc_v6]).unwrap(),
            [address("127.0.0.1:4000")]
        );

        // Specific IPv4 or IPv6 binds must NOT append other host IPv6 addresses the socket does not listen on.
        assert_eq!(
            endpoint_candidates_with_ipv6(&[], address("203.0.113.5:4000"), &[v6_b, v6_a]).unwrap(),
            [address("203.0.113.5:4000")]
        );
        assert_eq!(
            endpoint_candidates_with_ipv6(&[], address("[2606:4700::1]:4000"), &[v6_b, v6_c]).unwrap(),
            [address("[2606:4700::1]:4000")]
        );
        assert_eq!(
            endpoint_candidates_with_ipv6(
                &[Advertise::Endpoint(address("203.0.113.10:4100"))],
                address("0.0.0.0:4000"),
                &[v6_a, v6_b],
            )
            .unwrap(),
            [address("203.0.113.10:4100")]
        );

        let advertise = [
            Advertise::Endpoint(address("203.0.113.10:4100")),
            Advertise::Host(IpAddr::V6(v6_b)),
        ];
        let merged = endpoint_candidates_with_ipv6(&advertise, address("[::]:4000"), &[v6_c, v6_b, v6_a, v6_d]).unwrap();
        assert_eq!(
            merged,
            [
                address("203.0.113.10:4100"),
                address("[2606:4700::2]:4000"),
                address("[2606:4700::1]:4000"),
                address("[2606:4700::3]:4000"),
            ]
        );
        for addr in &merged {
            if let SocketAddr::V6(v6) = addr {
                assert_eq!((v6.flowinfo(), v6.scope_id()), (0, 0));
                assert!(v6.ip().to_ipv4_mapped().is_none());
            }
        }
        encode_gs_endpoint(&GsEndpoint { player_hosted: false, candidates: merged, node_cert_sha256: [2; 32] }).unwrap();

        let dup_explicit = [Advertise::Host(IpAddr::V6(v6_a)), Advertise::Endpoint(address("[2606:4700::1]:4000"))];
        assert_eq!(
            endpoint_candidates_with_ipv6(&dup_explicit, address("[::]:4000"), &[v6_b]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn bound_bind_skips_ipv6_autodiscovery_on_loopback_even_in_link_mode() {
        let directory = tempfile::tempdir().unwrap();
        let mut quic = quic_config(Vec::new());
        quic.identity = directory.path().join("node");
        let transport = Transport::QuicOnly(quic);
        let bound = Bound::bind(address("127.0.0.1:0"), &transport, true).unwrap();
        let port = bound.listener.local_addr().unwrap().port();
        let record = decode_gs_endpoint(bound.endpoint.as_deref().unwrap()).unwrap();
        assert_eq!(record.candidates, [SocketAddr::from((Ipv4Addr::LOCALHOST, port))]);
        bound.quic.close();
    }
}

#[cfg(test)]
mod bound_listener_tests {
    use super::*;

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[cfg(feature = "rig-proof")]
    #[test]
    fn a_test_build_opens_no_public_game_listener() {
        let fault = Bound::bind(address("0.0.0.0:0"), &Transport::Tcp { advertised: None }, false).err().unwrap();
        assert_eq!(fault.kind(), io::ErrorKind::PermissionDenied);
        Bound::bind(address("127.0.0.1:0"), &Transport::Tcp { advertised: None }, false).unwrap();
    }

    #[test]
    fn a_tcp_host_registers_no_endpoint() {
        let bound = Bound::bind(address("127.0.0.1:0"), &Transport::Tcp { advertised: None }, false).unwrap();
        assert!(!bound.listener.is_quic() && bound.listener.as_tcp().is_some());
        assert!(bound.endpoint.is_none());
        assert_eq!(bound.heartbeat_addr.port(), bound.listener.local_addr().unwrap().port());
    }

    #[test]
    fn resp_backend_wires_expected_save_version_from_data_profile() {
        use d2_save::d2r::{DEFAULT_VERSION, EXTENDED_VERSION, game_version};
        use d2_tables::DataProfile;

        fn native_image(version: u32, edition: u8, tag: u8) -> Vec<u8> {
            let mut bytes = vec![0; 403];
            bytes[4..8].copy_from_slice(&version.to_le_bytes());
            bytes[0x14] = 0x20;
            bytes[0xF8] = edition;
            bytes[40] = tag;
            bytes
        }

        let service = store::test_store::TestStore::start();
        let addr = service.address();
        let mut seeder = store::Store::new(addr);
        let v105_before = native_image(DEFAULT_VERSION, game_version::WARLOCK, 1);
        let v105_after = native_image(DEFAULT_VERSION, game_version::WARLOCK, 2);
        let ext_before = native_image(EXTENDED_VERSION, game_version::EXPANSION, 3);
        let ext_after = native_image(EXTENDED_VERSION, game_version::EXPANSION, 4);

        seeder
            .command(
                &[
                    b"MSET",
                    b"realmd:char:Acct:VanillaHero",
                    &v105_before,
                    b"realmd:charver:Acct/VanillaHero",
                    b"5",
                    b"realmd:char:Acct:ExtHero",
                    &ext_before,
                    b"realmd:charver:Acct/ExtHero",
                    b"7",
                ],
                |reader| reader.skip_until(b'\n').map(drop),
            )
            .unwrap();

        let vanilla_root = DataRoot::native_d2r("base")
            .with_data_profile(DataProfile::D2r34Vanilla)
            .unwrap();
        let mut vanilla = resp_backend(Some(addr), &vanilla_root).unwrap();
        let stash = vanilla
            .load_pair(b"Acct", b"VanillaHero", 5, &v105_before)
            .unwrap()
            .unwrap();
        assert_eq!(stash, backend::LoadedStash { version: 0, bytes: Vec::new() });
        assert_eq!(
            vanilla
                .save_pair(b"Acct", b"VanillaHero", 5, &v105_before, &v105_after, &stash, b"vs", None)
                .unwrap(),
            backend::PairSaveOutcome::Stored { character: 6, stash: 1 }
        );
        assert_eq!(
            vanilla
                .load_pair(b"Acct", b"ExtHero", 7, &ext_before)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        let extended_root = DataRoot::native_d2r("base")
            .with_data_profile(DataProfile::D2r34Extended)
            .unwrap();
        let mut extended = resp_backend(Some(addr), &extended_root).unwrap();
        let stash = extended
            .load_pair(b"Acct", b"ExtHero", 7, &ext_before)
            .unwrap()
            .unwrap();
        assert_eq!(stash, backend::LoadedStash { version: 0, bytes: Vec::new() });
        assert_eq!(
            extended
                .save_pair(b"Acct", b"ExtHero", 7, &ext_before, &ext_after, &stash, b"es", None)
                .unwrap(),
            backend::PairSaveOutcome::Stored { character: 8, stash: 1 }
        );
        assert_eq!(
            extended
                .load_pair(b"Acct", b"VanillaHero", 6, &v105_after)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        let mut legacy = resp_backend(Some(addr), &DataRoot::legacy("base")).unwrap();
        for (name, rev, image) in [
            (b"VanillaHero".as_slice(), 6, v105_after.as_slice()),
            (b"ExtHero".as_slice(), 8, ext_after.as_slice()),
        ] {
            assert_eq!(
                legacy.load_pair(b"Acct", name, rev, image).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn stop_at_checks_deadline_input_end_and_stop_handle() {
        static INPUT_ENDED: AtomicBool = AtomicBool::new(false);
        INPUT_ENDED.store(false, Ordering::Release);
        let now = Instant::now();
        let stop = StopHandle::default();
        let stop_at = StopAt {
            at: Some(now + Duration::from_secs(60)),
            input_end: Some(&INPUT_ENDED),
            stop: Some(&stop),
        };
        assert!(!stop_at.due(now));
        assert!(stop_at.due(now + Duration::from_secs(60)));
        stop.request_stop();
        assert!(stop_at.due(now));

        let input_only = StopAt { at: None, input_end: Some(&INPUT_ENDED), stop: None };
        assert!(!input_only.due(now));
        INPUT_ENDED.store(true, Ordering::Release);
        assert!(input_only.due(now));
    }
}
