//! Live-world realm games hosted side by side.
//!
//! Each game advances one 40 ms frame per pass on its own thread. Games share
//! immutable data tables and keep separate seeds, unit counters, timers and parties.
//!
//! The shared listener routes logons by game token. The control thread handles
//! realm requests, relays membership changes and saves, and closes each game
//! when its last player leaves or its first join times out.

use std::{
    collections::BTreeMap,
    sync::mpsc::{Sender, channel},
    thread::{Scope, ScopedJoinHandle},
};

use crate::memory::{TrimClock, trim_in_background};
use crate::multi_peer::RealmLogon;
#[cfg(feature = "quic")]
use super::link_mode::SignalEffect;
use d2_transport::PeerListener;

use super::*;

/// The most games one realm game server hosts at once.
pub const MAX_LIVE_GAME_SLOTS: usize = 64;

/// The game listener's logon routes, by game ID.
type LogonRoutes = Mutex<BTreeMap<u16, Sender<RealmLogon>>>;

/// What the control and a game's frame thread share for one game.
struct LiveGameShared {
    game_id: u16,
    bank: Mutex<SeatBank<Admission>>,
    window: Arc<InitialFrameWindow>,
    promotion: PromotionGate,
    stop: StopHandle,
}

struct LiveGame<'scope> {
    hosted: HostedGame,
    shared: Arc<LiveGameShared>,
    events: Receiver<Lifecycle>,
    worker: ScopedJoinHandle<'scope, io::Result<()>>,
    subscription: Option<soj::Subscription>,
    /// The hub link's view of this game, in link mode.
    #[cfg(feature = "quic")]
    link: Option<link_mode::GameLink>,
    /// Stone of Jordan notices the game's full mailbox has not taken yet.
    #[cfg(feature = "quic")]
    soj_backlog: Vec<super::backend::SojCursor>,
}

struct LivePool<'scope, 'env> {
    scope: &'scope Scope<'scope, 'env>,
    tables: &'env Tables,
    games: Vec<Option<LiveGame<'scope>>>,
    routes: &'env LogonRoutes,
    account_caps: Arc<crate::realm_proof::AccountCaps>,
    ids: GameIdPool,
    capacity: usize,
    compression: Compression,
    data_root: crate::data_source::DataRoot,
    runtime_profile: RuntimeProfile,
    forced_seed: u32,
    soj: Option<soj::Relay>,
    /// The next game's world, built ahead for the preloaded settings.
    spare: Option<Receiver<io::Result<LiveWorld>>>,
    exit_on_drain: bool,
}

impl LiveGameShared {
    fn seats<'a>(&'a self, events: &'a Receiver<Lifecycle>) -> ControlSeats<'a> {
        ControlSeats {
            bank: &self.bank,
            lifecycle: events,
            promotion: Some(&self.promotion),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn serve(
    listener: PeerListener,
    profile: Option<d2_gs::d2r::Profile>,
    realm_proof: Option<Arc<crate::realm_proof::RealmProofGate>>,
    compression: Compression,
    control: &mut Control,
    tables: &Tables,
    capacity: usize,
    slots: usize,
    stop_at: StopAt<'_>,
    ids: GameIdPool,
    soj_threshold: Option<NonZeroU32>,
    exit_on_drain: bool,
) -> io::Result<()> {
    let (data_root, runtime_profile, forced_seed) = control
        .live_world
        .clone()
        .ok_or_else(|| io::Error::other("the live game pool needs the installed data"))?;
    let router_listener = listener.try_clone()?;
    let routes = LogonRoutes::default();
    let routes = &routes;
    let router_stop = StopHandle::default();
    let router_stop = &router_stop;
    let catalogue = control.catalogue.as_ref().map(Catalogue::reader);
    #[cfg(feature = "quic")]
    let ticket_gate: Option<Arc<dyn multi_peer::TicketAdmissionGate>> =
        control.link.as_ref().map(|link| link.gate() as Arc<dyn multi_peer::TicketAdmissionGate>);
    thread::scope(|scope| {
        let mut pool = LivePool {
            scope,
            tables,
            games: (0..slots).map(|_| None).collect(),
            routes,
            account_caps: Arc::default(),
            ids,
            capacity,
            compression,
            data_root,
            runtime_profile,
            forced_seed,
            soj: soj_threshold.map(soj::Relay::new),
            spare: None,
            exit_on_drain,
        };
        let router = thread::Builder::new()
            .name("d2r-realm-router".into())
            .spawn_scoped(scope, move || {
                // Each game's own admission limit, for every game at once.
                let limit = multi_peer::realm_pending_limit(slots * capacity);
                let mut route = |logon| route_logon(routes, logon);
                #[cfg(feature = "quic")]
                if let Some(ticket_gate) = ticket_gate {
                    let (Some(profile), Some(realm_proof)) = (profile, realm_proof) else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "link mode requires a realm proof profile",
                        ));
                    };
                    return multi_peer::route_realm_logons_with_ticket_gate(
                        router_listener,
                        compression,
                        catalogue,
                        limit,
                        router_stop,
                        profile,
                        realm_proof,
                        ticket_gate,
                        &mut route,
                    );
                }
                if profile.is_some() || realm_proof.is_some() {
                    multi_peer::route_realm_logons_with_proof(
                        router_listener,
                        compression,
                        catalogue,
                        limit,
                        router_stop,
                        profile,
                        realm_proof,
                        &mut route,
                    )
                } else {
                    multi_peer::route_realm_logons(
                        router_listener, compression, catalogue, limit, router_stop, &mut route,
                    )
                }
            })?;
        // The first world builds before the realm learns of the server, so no first join
        // waits on the archives or the world build.
        let control_result = pool
            .start_spare()
            .and_then(|()| pool.await_spare())
            .and_then(|()| {
                if stop_at.due(Instant::now()) {
                    return Ok(());
                }
                control
                    .publish()
                    .and_then(|()| crate::host::announce(&listener))
                    .and_then(|()| pool.poll(control, tables, stop_at, || router.is_finished()))
            });
        router_stop.request_stop();
        let cleanup = pool.finish(control);
        let router_result = router
            .join()
            .map_err(|_| io::Error::other("realm logon router panicked"))
            .and_then(|result| result);
        control_result.and(cleanup).and(router_result)
    })
}

#[cfg(feature = "quic")]
impl<'scope, 'env> LivePool<'scope, 'env> {
    /// Applies the link's signals and creates the games the hub reserved. True once the process must exit.
    fn poll_link(&mut self, control: &mut Control, stop_at: StopAt<'_>) -> io::Result<bool> {
        let Some(host) = control.link.as_mut() else {
            return Ok(false);
        };
        let backend = host.backend.clone();
        for signal in backend.poll_signals() {
            match host.apply(signal) {
                SignalEffect::None => {}
                SignalEffect::HaltGame(game_uid) => self.halt_link_games(Some(game_uid)),
                SignalEffect::HaltAll => self.halt_link_games(None),
                SignalEffect::LoseSeat(lease_id) => {
                    for link in self.games.iter().flatten().filter_map(|game| game.link.as_ref()) {
                        link.shared.lose(lease_id);
                    }
                }
                SignalEffect::Exit => {
                    self.halt_link_games(None);
                    return Ok(true);
                }
            }
        }
        while let Some((request_id, parsed)) = backend.pop_create_game() {
            if stop_at.due(Instant::now()) {
                if let Some(host) = control.link.as_mut() {
                    host.begin_shutdown();
                    host.refuse_create(request_id, link_mode::CreateRefusal::ServerFull);
                }
                return Ok(true);
            }
            self.create_link_game(control, request_id, parsed)?;
        }
        if self.drain_complete(control) {
            return Ok(true);
        }
        Ok(false)
    }

    /// Hands each linked game the sales the hub counted since its last poll and sends the next poll; never waits.
    fn poll_link_soj(&mut self, control: &mut Control) {
        const BACKLOG_LIMIT: usize = 256;
        let (Some(host), true) = (control.link.as_mut(), self.soj.is_some()) else {
            return;
        };
        let now = Instant::now();
        for game in self.games.iter_mut().flatten() {
            let (Some(link), Some(subscription)) = (&game.link, game.subscription.as_mut()) else {
                continue;
            };
            if link.shared.soj_seat().is_none() {
                continue;
            }
            game.soj_backlog.extend(host.take_soj_notices(link.game_uid));
            let excess = game.soj_backlog.len().saturating_sub(BACKLOG_LIMIT);
            game.soj_backlog.drain(..excess);
            if !game.soj_backlog.is_empty() {
                if !subscription.offer(game.soj_backlog.clone()) {
                    continue;
                }
                game.soj_backlog.clear();
            }
            host.soj_step(link.game_uid, now);
        }
    }

    /// Stops the frame thread of one link game, or of every one, without a save.
    fn halt_link_games(&self, game_uid: Option<u64>) {
        for game in self.games.iter().flatten() {
            if let Some(link) = &game.link
                && game_uid.is_none_or(|uid| uid == link.game_uid)
            {
                link.shared.abort();
                game.shared.stop.request_stop();
            }
        }
    }

    /// Creates the game for a gateway-reserved `game_uid` and tells the hub it is open.
    fn create_link_game(
        &mut self,
        control: &mut Control,
        request_id: u64,
        parsed: io::Result<d2_link::control::CreateGameRequest>,
    ) -> io::Result<()> {
        let Some(host) = control.link.as_ref() else {
            return Ok(());
        };
        let slot = self.games.iter().position(Option::is_none);
        let request = match parsed {
            Ok(request) => request,
            Err(_) => {
                host.refuse_create(request_id, link_mode::CreateRefusal::Refused);
                return Ok(());
            }
        };
        let (Some(slot), false) = (slot, host.draining || !host.backend.fence_guard()) else {
            host.refuse_create(request_id, link_mode::CreateRefusal::ServerFull);
            return Ok(());
        };
        let taken = self.games.iter().flatten().any(|game| {
            game.hosted.game.as_ref().is_some_and(|hosted| hosted.name.eq_ignore_ascii_case(&request.name))
        });
        if taken {
            host.refuse_create(request_id, link_mode::CreateRefusal::NameTaken);
            return Ok(());
        }
        let Some(game_id) = self.allocate_game_id(control) else {
            host.refuse_create(request_id, link_mode::CreateRefusal::ServerFull);
            return Ok(());
        };
        let create = link_mode::create_from_request(&request);
        let meta = link_mode::HostedGameMeta {
            local_game_id: game_id,
            edition: create.edition,
            hardcore: create.hardcore,
            ladder: create.ladder,
            password_present: request.password_present,
        };
        let terror = link_mode::unpack_game_flags(request.game_flags).terror && create.expansion;
        let game = self.create(game_id, &create, control, Some(request.game_uid), terror)?;
        // Record the game before telling the hub: cleanup still closes it.
        self.games[slot] = Some(game);
        let Some(host) = control.link.as_ref() else {
            return Ok(());
        };
        host.register(request.game_uid, meta);
        if let Err(error) = host.open_game(request.game_uid, game_id, &request) {
            eprintln!("realm link game open refused: {error}");
            host.unregister(request.game_uid);
            host.refuse_create(request_id, link_mode::CreateRefusal::Refused);
            self.halt_link_games(Some(request.game_uid));
        } else {
            host.accept_create(request_id, game_id);
            if let Some(shared) = self.games[slot].as_ref().and_then(|game| game.link.as_ref()).map(|link| Arc::clone(&link.shared))
                && let Some(host) = control.link.as_mut()
            {
                host.track(request.game_uid, shared);
            }
        }
        self.update_heartbeat(control);
        control.publish()
    }
}

/// A new game's world on the tables all games of the host share.
fn build_shared_world(
    data_root: &crate::data_source::DataRoot,
    profile: RuntimeProfile,
    settings: LiveGameSettings,
    seed: u32,
) -> io::Result<LiveWorld> {
    let LiveGameSettings { expansion, difficulty, ladder, .. } = settings;
    let data = LiveData::shared(data_root, profile, expansion, difficulty)?;
    LiveWorld::create_game_with_profile(Some(data), data_root, profile, expansion, difficulty, ladder, seed)
}

fn route_logon(routes: &LogonRoutes, logon: RealmLogon) -> Result<(), RealmLogon> {
    let Ok(routes) = routes.lock() else {
        return Err(logon);
    };
    match routes.get(&logon.game_id()) {
        // A game whose frame thread already ended drops the logon with its receiver.
        Some(route) => route.send(logon).map_err(|error| error.0),
        None => Err(logon),
    }
}

fn routes_error() -> io::Error {
    io::Error::other("realm logon routes lock poisoned")
}

impl<'scope, 'env> LivePool<'scope, 'env> {
    fn poll(
        &mut self,
        control: &mut Control,
        tables: &Tables,
        stop_at: StopAt<'_>,
        router_finished: impl Fn() -> bool,
    ) -> io::Result<()> {
        let should_stop = || router_finished() || stop_at.due(Instant::now());
        let mut next_heartbeat = Instant::now() + HEARTBEAT_INTERVAL;
        let mut trims = TrimClock::start(Instant::now());
        loop {
            if should_stop() || self.maintain(control)? {
                return Ok(());
            }
            #[cfg(feature = "quic")]
            if self.poll_link(control, stop_at)? {
                return Ok(());
            }
            if Instant::now() >= next_heartbeat {
                control.publish()?;
                next_heartbeat = Instant::now() + HEARTBEAT_INTERVAL;
            }
            #[cfg(feature = "quic")]
            if control.is_linked() {
                self.poll_link_soj(control);
            }
            if let Some(relay) = self.soj.as_mut().filter(|_| !control.is_linked()) {
                let games = self
                    .games
                    .iter_mut()
                    .flatten()
                    .filter_map(|game| game.subscription.as_mut());
                relay.poll(control.backend.as_mut(), games)?;
            }
            for _ in 0..REQUESTS_PER_PASS {
                if should_stop() || self.maintain(control)? {
                    return Ok(());
                }
                let Some(packet) = control.backend.pop_request(control.gsid)? else {
                    break;
                };
                self.handle(control, &packet, tables)?;
            }
            if trims.is_due(self.games.iter().flatten().count(), Instant::now()) {
                trim_in_background();
            }
            thread::sleep(CONTROL_POLL);
        }
    }

    fn handle(
        &mut self,
        control: &mut Control,
        packet: &[u8],
        tables: &Tables,
    ) -> io::Result<()> {
        let Some(request) = control.decode_request(packet)? else {
            return Ok(());
        };
        match &request.kind {
            // A link host creates games only for the hub's gateway-reserved `game_uid`.
            RequestKind::Create(_) if control.is_linked() => control
                .backend
                .put_reply(request.seqno, &request.reply(SERVER_FULL, 0)),
            RequestKind::Create(create) => {
                // A second game of the same name lost the realm's create race; the realm
                // turns the refusal into a join of the first.
                let name_taken = self.games.iter().flatten().any(|game| {
                    game.hosted
                        .game
                        .as_ref()
                        .is_some_and(|hosted| hosted.name.eq_ignore_ascii_case(&create.game_name))
                });
                let slot = self.games.iter().position(Option::is_none);
                let (Some(slot), false) = (slot, name_taken) else {
                    return control
                        .backend
                        .put_reply(request.seqno, &request.reply(SERVER_FULL, 0));
                };
                let Some(game_id) = self.allocate_game_id(control) else {
                    return control
                        .backend
                        .put_reply(request.seqno, &request.reply(SERVER_FULL, 0));
                };
                let game = self.create(game_id, create, control, None, false)?;
                // Record the game before a reply whose result might be lost: cleanup still
                // closes it.
                self.games[slot] = Some(game);
                control
                    .backend
                    .put_reply(request.seqno, &request.reply(SUCCESS, game_id))?;
                if let Some(catalogue) = &control.catalogue {
                    catalogue.publish_free(game_id, &create.game_name, create.password.is_empty());
                }
                self.update_heartbeat(control);
                control.publish()
            }
            RequestKind::Join(join) => {
                let Some(game) = self.games.iter_mut().flatten().find(|game| {
                    game.shared.game_id == join.game_id && game.shared.game_id == join.token
                }) else {
                    return control
                        .backend
                        .put_reply(request.seqno, &request.reply(REFUSED, 0));
                };
                let seats = game.shared.seats(&game.events);
                game.hosted.offer(control, &request, join, tables, &seats)
            }
        }
    }

    /// Allocate seats, start the world build and frame thread, and register the
    /// logon route when the realm creates a game.
    fn create(
        &mut self,
        game_id: u16,
        create: &wire::Create,
        control: &mut Control,
        #[cfg(feature = "quic")] link_uid: Option<u64>,
        #[cfg(not(feature = "quic"))] _link_uid: Option<u64>,
        #[cfg(feature = "quic")] link_terror: bool,
        #[cfg(not(feature = "quic"))] _link_terror: bool,
    ) -> io::Result<LiveGame<'scope>> {
        // Establish the game's starting count before publishing it, even for a spare world.
        #[cfg(feature = "quic")]
        let linked = link_uid.is_some();
        #[cfg(not(feature = "quic"))]
        let linked = false;
        let (subscription, participant) = self
            .soj
            .as_ref()
            .map(|relay| {
                #[cfg(feature = "quic")]
                if linked {
                    return relay.open(create);
                }
                let _ = linked;
                relay.enroll(control.backend.as_mut(), create)
            })
            .transpose()?
            .unzip();
        let catalogue = control.catalogue.clone();
        let periodic_save_frames = control.periodic_save_frames;
        let dev_menu_accounts = Arc::clone(&control.dev_menu_accounts);
        #[cfg(feature = "quic")]
        let link_game = link_uid.zip(control.link.as_ref()).map(|(game_uid, host)| {
            let shared = Arc::new(link_mode::LinkGameShared::default());
            (host.backend.clone(), game_uid, shared, control.shared_stash)
        });
        let mut bank = SeatBank::new(self.capacity);
        let window = Arc::clone(&bank.initial_frame_window);
        let mut hosted = HostedGame::with_max_level(
            game_id,
            0,
            self.runtime_profile.data_profile.max_character_level(),
        );
        hosted.create(create, &mut bank);
        let shared = Arc::new(LiveGameShared {
            game_id,
            bank: Mutex::new(bank),
            window,
            promotion: PromotionGate::default(),
            stop: StopHandle::default(),
        });
        let settings = LiveGameSettings {
            expansion: create.expansion,
            difficulty: create.difficulty,
            ladder: create.ladder,
            edition: create.edition,
        };
        let mut live = LiveRealm::new(self.build_world(settings, linked)?);
        if let Some(founder) = &create.zone_creator {
            live.zones = RealmZones::Pending(founder.clone());
        }
        #[cfg(feature = "quic")]
        if link_terror {
            live.zones = RealmZones::FirstSeat;
        }
        // Each seat can also begin one occupied period before control retires it.
        let sales = if participant.is_some() { soj::SALE_CAPACITY + self.capacity } else { 0 };
        let (lifecycle, events) = sync_channel(lifecycle_capacity(self.capacity) + sales);
        let (route, logons) = channel();
        let worker = {
            let shared = Arc::clone(&shared);
            let account_caps = Arc::clone(&self.account_caps);
            let capacity = self.capacity;
            let compression = self.compression;
            let game_edition = create.edition;
            let tables = self.tables;
            #[cfg(feature = "quic")]
            let link_state = link_game.clone();
            let settings = Game {
                name: create.game_name.clone(),
                expansion: create.expansion,
                hardcore: create.hardcore,
                difficulty: create.difficulty,
                ladder: create.ladder,
                edition: create.edition,
            };
            thread::Builder::new()
                .name("d2r-realm-game".into())
                .spawn_scoped(self.scope, move || {
                    let mut application = RealmApplication {
                        bank: &shared.bank,
                        promotion: &shared.promotion,
                        game_id,
                        game_edition,
                        catalogue,
                        account_caps,
                        dev_menu_accounts,
                        attached: [const { None }; MAX_REALM_SEATS],
                        next_unit_id: Arc::new(AtomicU32::new(1)),
                        lifecycle,
                        stop: &shared.stop,
                        window: &shared.window,
                        frames: AnnouncedRealmFrames::every(periodic_save_frames),
                        live: Some(live),
                        soj: participant,
                        #[cfg(feature = "quic")]
                        link: link_state.map(|(backend, game_uid, shared, shared_stash)| {
                            link_mode::LinkGame::new(backend, game_uid, tables, settings, shared_stash, shared)
                        }),
                    };
                    #[cfg(not(feature = "quic"))]
                    let _ = (tables, settings);
                    let served = multi_peer::run_realm_routed(
                        logons,
                        compression,
                        &SEAT_IDENTITIES[..capacity],
                        &mut application,
                        &shared.stop,
                    );
                    served
                })?
        };
        self.routes
            .lock()
            .map_err(|_| routes_error())?
            .insert(game_id, route);
        Ok(LiveGame {
            hosted,
            shared,
            events,
            worker,
            subscription,
            #[cfg(feature = "quic")]
            link: link_game.map(|(_, game_uid, shared, _)| link_mode::GameLink { game_uid, shared }),
            #[cfg(feature = "quic")]
            soj_backlog: Vec::new(),
        })
    }

    /// The game's world: the spare one when the request names its settings (with the
    /// request's ladder flag), otherwise one built from the installed data for the request.
    fn build_world(
        &mut self,
        settings: LiveGameSettings,
        linked: bool,
    ) -> io::Result<Receiver<io::Result<LiveWorld>>> {
        let spare = ((settings.expansion, settings.difficulty, settings.edition)
            == (PRELOADED_EXPANSION, PRELOADED_DIFFICULTY, PRELOADED_EDITION))
            .then(|| self.spare.take())
            .flatten();
        let took_spare = spare.is_some();
        let (built, building) = sync_channel(1);
        let data_root = self.data_root.for_native_edition(settings.edition);
        let runtime_profile = self.runtime_profile;
        let forced_seed = self.forced_seed;
        let participating = self.soj.is_some();
        thread::Builder::new()
            .name("d2r-realm-world".into())
            .spawn_scoped(self.scope, move || {
                let world = match spare {
                    Some(spare) => spare
                        .recv()
                        .map_err(|_| builder_ended())
                        .and_then(|world| world)
                        .map(|mut world| {
                            world.set_ladder(settings.ladder);
                            world
                        }),
                    None => build_shared_world(&data_root, runtime_profile, settings, forced_seed),
                };
                // Neither realm mode may trigger a walk from a local sale alone.
                let world = world.map(|mut world| {
                    if participating {
                        world.enable_confirmed_realm_sales();
                    } else {
                        world.set_diablo_clone_trigger(false);
                    }
                    if linked {
                        world.enable_audit_events();
                    }
                    world
                });
                // The game may have closed first; then the world is dropped here.
                let _ = built.send(world);
            })?;
        if took_spare {
            self.start_spare()?;
        }
        Ok(building)
    }

    /// Build the next game's world for the preloaded settings, off the control loop.
    fn start_spare(&mut self) -> io::Result<()> {
        let (built, building) = sync_channel(1);
        let data_root = self.data_root.clone();
        let runtime_profile = self.runtime_profile;
        let forced_seed = self.forced_seed;
        thread::Builder::new()
            .name("d2r-realm-world".into())
            .spawn_scoped(self.scope, move || {
                let settings = LiveGameSettings {
                    expansion: PRELOADED_EXPANSION,
                    difficulty: PRELOADED_DIFFICULTY,
                    ladder: false,
                    edition: PRELOADED_EDITION,
                };
                let _ = built.send(build_shared_world(&data_root, runtime_profile, settings, forced_seed));
            })?;
        self.spare = Some(building);
        Ok(())
    }

    /// Wait for the spare world. A failed build stays the spare: the game that takes it
    /// reports the failure at its first JoinAct.
    fn await_spare(&mut self) -> io::Result<()> {
        let Some(building) = self.spare.take() else {
            return Ok(());
        };
        let world = building.recv().map_err(|_| builder_ended())?;
        let (built, ready) = sync_channel(1);
        let _ = built.send(world);
        self.spare = Some(ready);
        Ok(())
    }

    /// Drain each game's retirements and saves, then close every game that was reaped or
    /// whose frame thread ended. Returns true once no game can be created or is live.
    fn maintain(&mut self, control: &mut Control) -> io::Result<bool> {
        let now = Instant::now();
        let mut changed = false;
        for entry in &mut self.games {
            let Some(game) = entry else {
                continue;
            };
            let closed = {
                let seats = game.shared.seats(&game.events);
                game.hosted.drain_lifecycle(control, &seats)?;
                seats.current()?.expire_and_seal(now, seats.promotion)
                    || game.worker.is_finished()
            };
            if closed {
                let game = entry.take().expect("checked above");
                close_game(control, self.routes, game)?;
                changed = true;
                continue;
            }
            for event in game.hosted.membership.present(now) {
                control.publish_membership(game.shared.game_id, event)?;
            }
        }
        let was_full = control.heartbeat.full;
        self.update_heartbeat(control);
        let finished =
            (self.ids.is_exhausted() && control.heartbeat.live == 0) || self.drain_complete(control);
        if (changed || control.heartbeat.full != was_full) && !finished {
            control.publish()?;
        }
        Ok(finished)
    }

    fn drain_complete(&self, control: &Control) -> bool {
        #[cfg(feature = "quic")]
        {
            self.exit_on_drain
                && control.link.as_ref().is_some_and(|host| host.draining)
                && self.games.iter().all(Option::is_none)
        }
        #[cfg(not(feature = "quic"))]
        {
            let _ = (self.exit_on_drain, control);
            false
        }
    }

    fn allocate_game_id(&mut self, control: &Control) -> Option<u16> {
        let games = &self.games;
        self.ids
            .allocate(|id| is_game_id_active(games, control, id))
    }

    fn update_heartbeat(&self, control: &mut Control) {
        let live = self.games.iter().flatten().count();
        let has_available = self
            .ids
            .has_available(|id| is_game_id_active(&self.games, control, id));
        control.heartbeat.live = live as u32;
        control.heartbeat.full = u8::from(live == self.games.len() || !has_available);
    }

    /// Stop every game, then close each after its frame thread drained: the saves commit one
    /// by one, the membership events, closes and the final heartbeat go in one write.
    fn finish(&mut self, control: &mut Control) -> io::Result<()> {
        #[cfg(feature = "quic")]
        if let Some(host) = control.link.as_mut() {
            host.begin_shutdown();
        }
        if let Some(catalogue) = &control.catalogue {
            catalogue.clear();
        }
        for game in self.games.iter().flatten() {
            game.shared.window.finish();
            game.shared.stop.request_stop();
        }
        control.begin_exit();
        let mut result = Ok(());
        for game in self.games.iter_mut().filter_map(Option::take) {
            result = result.and(close_game(control, self.routes, game));
        }
        result.and(control.end_exit())
    }
}

fn is_game_id_active(games: &[Option<LiveGame<'_>>], control: &Control, game_id: u16) -> bool {
    if games
        .iter()
        .flatten()
        .any(|game| game.shared.game_id == game_id)
    {
        return true;
    }
    #[cfg(feature = "quic")]
    {
        control
            .link
            .as_ref()
            .is_some_and(|link| link.has_open_local_id(game_id))
    }
    #[cfg(not(feature = "quic"))]
    {
        let _ = control;
        false
    }
}

/// Stop a game's frame thread and wait for it, retire its remaining members and send the
/// game's close.
fn close_game(control: &mut Control, routes: &LogonRoutes, game: LiveGame<'_>) -> io::Result<()> {
    let LiveGame {
        mut hosted,
        shared,
        events,
        worker,
        subscription: _,
        #[cfg(feature = "quic")]
        link,
        #[cfg(feature = "quic")]
            soj_backlog: _,
    } = game;
    if let Some(catalogue) = &control.catalogue {
        catalogue.withdraw(shared.game_id);
    }
    shared.window.finish();
    shared.stop.request_stop();
    let unrouted = routes
        .lock()
        .map_err(|_| routes_error())
        .map(|mut routes| drop(routes.remove(&shared.game_id)));
    let data_result = worker
        .join()
        .map_err(|_| io::Error::other("realm game frame thread panicked"))
        .and_then(|result| result);
    let membership = hosted.finish_membership(control, &shared.seats(&events));
    #[cfg(feature = "quic")]
    if let (Some(host), Some(link)) = (control.link.as_mut(), &link) {
        // Every seat departed with its final capture; the receipts stay until the hub closed the game.
        host.close_admissions(link.game_uid);
    }
    let close = hosted.close(control);
    unrouted.and(data_result).and(membership).and(close)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realm::tests::{
        decode_game_reply, encode_create_request, pool_test_control, serial_admission_tables,
    };

    fn create_and_reply(
        pool: &mut LivePool<'_, '_>,
        control: &mut Control,
        state: &Arc<Mutex<crate::realm::tests::PoolTestBackendState>>,
        tables: &Tables,
        seqno: u32,
        name: &str,
    ) -> (u32, u32) {
        let packet = encode_create_request(seqno, name);
        pool.handle(control, &packet, tables).unwrap();
        let reply = state.lock().unwrap().replies.remove(&seqno).unwrap();
        decode_game_reply(&reply)
    }

    fn expire_game_by_id(pool: &LivePool<'_, '_>, game_id: u16) {
        let game = pool
            .games
            .iter()
            .flatten()
            .find(|game| game.shared.game_id == game_id)
            .expect("live game");
        game.shared.window.mark_due();
    }

    #[test]
    fn unlimited_live_pool_stays_alive_after_empty_expiry_and_recycles_ids() {
        let tables = serial_admission_tables();
        let routes = LogonRoutes::default();
        let (mut control, state) = pool_test_control(2);
        let (ids, _) = GameIdPool::new(65_533, GameCount::Unlimited).unwrap();
        thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 1, "First"), (SUCCESS, 65_533));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 0));

            expire_game_by_id(&pool, 65_533);
            assert!(!pool.maintain(&mut control).unwrap(), "unlimited pool must stay alive when empty");
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (0, 0));
            assert!(!routes.lock().unwrap().contains_key(&65_533));

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 2, "Second"), (SUCCESS, 65_534));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 0));

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 3, "Third"), (SUCCESS, 65_533));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (2, 1));

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 4, "Overflow"), (SERVER_FULL, 0));

            expire_game_by_id(&pool, 65_534);
            assert!(!pool.maintain(&mut control).unwrap());
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 0));

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 5, "Fifth"), (SUCCESS, 65_534));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (2, 1));

            expire_game_by_id(&pool, 65_533);
            expire_game_by_id(&pool, 65_534);
            assert!(!pool.maintain(&mut control).unwrap());
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (0, 0));

            pool.finish(&mut control).unwrap();
        });
    }

    #[test]
    fn unlimited_single_id_range_marks_full_while_active_and_limited_exits_when_exhausted() {
        let tables = serial_admission_tables();
        let routes = LogonRoutes::default();
        let (mut control, state) = pool_test_control(2);
        let (ids, _) = GameIdPool::new(65_534, GameCount::Unlimited).unwrap();
        thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 1, "OnlyId"), (SUCCESS, 65_534));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 1));
            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 2, "Blocked"), (SERVER_FULL, 0));

            expire_game_by_id(&pool, 65_534);
            assert!(!pool.maintain(&mut control).unwrap());
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (0, 0));

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 3, "Reused"), (SUCCESS, 65_534));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 1));

            pool.finish(&mut control).unwrap();
        });

        let routes = LogonRoutes::default();
        let (mut control, state) = pool_test_control(2);
        let (ids, _) = GameIdPool::new(40_001, GameCount::Limited(NonZeroU16::MIN)).unwrap();
        thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 1, "Single"), (SUCCESS, 40_001));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 1));

            expire_game_by_id(&pool, 40_001);
            assert!(pool.maintain(&mut control).unwrap(), "limited pool exits once exhausted and empty");
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (0, 1));

            pool.finish(&mut control).unwrap();
        });
    }

    #[cfg(feature = "quic")]
    #[test]
    fn draining_link_game_id_is_skipped_and_marks_full_until_closed() {
        use d2_bnet::mcp_client::char_flags;
        use d2_link::control::CreateGameRequest;

        let make_request = |game_uid: u64, name: &str| CreateGameRequest {
            game_uid,
            name: name.into(),
            difficulty: 0,
            game_flags: u32::from(char_flags::EXPANSION) | 2u32 << 16,
            creator_level: 1,
            level_difference: 99,
            max_players: 8,
            password_present: false,
        };

        let tables = serial_admission_tables();
        let routes = LogonRoutes::default();
        let (mut control, _) = pool_test_control(2);
        let (mut fixture, host) = link_mode::tests::DrainingLinkFixture::start(65_533);
        assert!(host.has_open_local_id(65_533));
        control.link = Some(host);
        let (ids, _) = GameIdPool::new(65_533, GameCount::Unlimited).unwrap();
        thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };

            pool.create_link_game(&mut control, 11, Ok(make_request(101, "Second")))
                .unwrap();
            let (open, req_id, result, gameid) = fixture.next_open_and_reply();
            assert_eq!((open.game_uid, open.local_id), (101, 65_534));
            assert_eq!((req_id, result, gameid), (11, SUCCESS, 65_534));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 1));

            pool.create_link_game(&mut control, 12, Ok(make_request(102, "Blocked")))
                .unwrap();
            assert_eq!(fixture.next_reply(), (12, SERVER_FULL, 0));

            fixture.finish_drain(control.link.as_mut().unwrap());
            assert!(!control.link.as_ref().unwrap().has_open_local_id(65_533));
            assert!(!pool.maintain(&mut control).unwrap());
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 0));

            pool.create_link_game(&mut control, 13, Ok(make_request(103, "Recycled")))
                .unwrap();
            let (open, req_id, result, gameid) = fixture.next_open_and_reply();
            assert_eq!((open.game_uid, open.local_id), (103, 65_533));
            assert_eq!((req_id, result, gameid), (13, SUCCESS, 65_533));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (2, 1));

            pool.finish(&mut control).unwrap();
        });

        let routes = LogonRoutes::default();
        let (mut control, _) = pool_test_control(2);
        let (mut fixture, host) = link_mode::tests::DrainingLinkFixture::start(65_534);
        assert!(host.has_open_local_id(65_534));
        control.link = Some(host);
        let (ids, _) = GameIdPool::new(65_534, GameCount::Unlimited).unwrap();
        thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };

            assert!(!pool.maintain(&mut control).unwrap());
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (0, 1));

            pool.create_link_game(&mut control, 21, Ok(make_request(201, "Blocked")))
                .unwrap();
            assert_eq!(fixture.next_reply(), (21, SERVER_FULL, 0));

            fixture.finish_drain(control.link.as_mut().unwrap());
            assert!(!pool.maintain(&mut control).unwrap());
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (0, 0));

            pool.create_link_game(&mut control, 22, Ok(make_request(202, "Reused")))
                .unwrap();
            let (open, req_id, result, gameid) = fixture.next_open_and_reply();
            assert_eq!((open.game_uid, open.local_id), (202, 65_534));
            assert_eq!((req_id, result, gameid), (22, SUCCESS, 65_534));
            assert_eq!((control.heartbeat.live, control.heartbeat.full), (1, 1));

            pool.finish(&mut control).unwrap();
        });
    }

    #[test]
    fn live_pool_poll_stops_and_finishes_when_stop_handle_is_requested() {
        let tables = serial_admission_tables();
        let routes = LogonRoutes::default();
        let (mut control, state) = pool_test_control(2);
        let (ids, _) = GameIdPool::new(40_001, GameCount::Unlimited).unwrap();
        let stop = StopHandle::default();
        let stop_at = StopAt { at: None, input_end: None, stop: Some(&stop) };
        thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };

            assert_eq!(create_and_reply(&mut pool, &mut control, &state, &tables, 1, "Active"), (SUCCESS, 40_001));
            let trigger = stop.clone();
            let requester = scope.spawn(move || {
                thread::sleep(Duration::from_millis(25));
                trigger.request_stop();
            });
            pool.poll(&mut control, &tables, stop_at, || false).unwrap();
            requester.join().unwrap();
            pool.finish(&mut control).unwrap();
            assert!(pool.games.iter().all(Option::is_none));
            assert!(routes.lock().unwrap().is_empty());
        });
    }

    #[cfg(feature = "quic")]
    #[test]
    fn stop_handle_drains_linked_live_pool_and_sends_goodbye_while_preserving_supersede_exit() {
        use d2_bnet::mcp_client::char_flags;
        use d2_link::control::CreateGameRequest;

        let make_request = |game_uid: u64, name: &str| CreateGameRequest {
            game_uid,
            name: name.into(),
            difficulty: 0,
            game_flags: u32::from(char_flags::EXPANSION) | 2u32 << 16,
            creator_level: 1,
            level_difference: 99,
            max_players: 8,
            password_present: false,
        };

        let tables = serial_admission_tables();
        let routes = LogonRoutes::default();
        let (mut control, _) = pool_test_control(2);
        let (mut fixture, host) = link_mode::tests::DrainingLinkFixture::start(65_533);
        control.link = Some(host);
        let (ids, _) = GameIdPool::new(65_533, GameCount::Unlimited).unwrap();
        let stop = StopHandle::default();
        let stop_at = StopAt { at: None, input_end: None, stop: Some(&stop) };
        let served = thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };

            pool.create_link_game(&mut control, 31, Ok(make_request(301, "Live"))).unwrap();
            let (open, req_id, result, gameid) = fixture.next_open_and_reply();
            assert_eq!((open.game_uid, open.local_id, req_id, result, gameid), (301, 65_534, 31, SUCCESS, 65_534));

            let trigger = stop.clone();
            let requester = scope.spawn(move || {
                thread::sleep(Duration::from_millis(25));
                trigger.request_stop();
            });
            let polled = pool.poll(&mut control, &tables, stop_at, || false);
            requester.join().unwrap();
            let finished = pool.finish(&mut control);
            assert!(control.link.as_ref().unwrap().draining);
            polled.and(finished)
        });
        assert!(served.is_ok());

        let late_request = make_request(302, "AfterStop");
        fixture.send_create_request(32, &late_request);
        let mut host = control.link.take().unwrap();
        let shutting_down = thread::spawn(move || link_mode::shutdown(Some(&mut host), || {}));
        assert_eq!(fixture.expect_reply_ignoring_closes(), (32, SERVER_FULL, 0));
        fixture.commit_pending_save();
        fixture.expect_goodbye_and_ack();
        let (drained, exit) = shutting_down.join().unwrap();
        assert_eq!(link_mode::settle(served, drained, exit).unwrap(), None);

        // Link supersede (exit 75) still wins even if the local stop handle is also requested.
        let (superseded_fixture, superseded_host) = link_mode::tests::DrainingLinkFixture::start(65_533);
        let (mut superseded_control, _) = pool_test_control(2);
        superseded_fixture.supersede();
        let superseded_stop = StopHandle::default();
        superseded_stop.request_stop();
        let superseded_stop_at = StopAt { at: None, input_end: None, stop: Some(&superseded_stop) };
        let (ids, _) = GameIdPool::new(65_533, GameCount::Unlimited).unwrap();
        let routes = LogonRoutes::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while superseded_host.backend.exit_reason().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        superseded_control.link = Some(superseded_host);
        let served = thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };
            let polled = pool.poll(&mut superseded_control, &tables, superseded_stop_at, || false);
            let finished = pool.finish(&mut superseded_control);
            polled.and(finished)
        });
        let (drained, exit) = link_mode::shutdown(superseded_control.link.as_mut(), || {});
        assert_eq!(link_mode::settle(served, drained, exit).unwrap().map(|e| e.code), Some(75));
    }

    #[cfg(feature = "quic")]
    #[test]
    fn exit_on_drain_exits_immediately_when_idle_and_waits_for_active_game() {
        use d2_bnet::mcp_client::char_flags;
        use d2_link::control::CreateGameRequest;

        let make_request = |game_uid: u64, name: &str| CreateGameRequest {
            game_uid,
            name: name.into(),
            difficulty: 0,
            game_flags: u32::from(char_flags::EXPANSION) | 2u32 << 16,
            creator_level: 1,
            level_difference: 99,
            max_players: 8,
            password_present: false,
        };

        let tables = serial_admission_tables();

        // Case 1: 0 active games -> Drain triggers immediate clean exit.
        let (mut fixture, host) = link_mode::tests::DrainingLinkFixture::start_idle();
        let (mut control, _) = pool_test_control(2);
        control.link = Some(host);
        let (ids, _) = GameIdPool::new(40_001, GameCount::Unlimited).unwrap();
        let routes = LogonRoutes::default();
        let stop_at = StopAt { at: None, input_end: None, stop: None };
        let served = thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: true,
            };
            fixture.send_drain();
            let polled = pool.poll(&mut control, &tables, stop_at, || false);
            let finished = pool.finish(&mut control);
            polled.and(finished)
        });
        let mut host = control.link.take().unwrap();
        let shutting_down = thread::spawn(move || link_mode::shutdown(Some(&mut host), || {}));
        fixture.expect_goodbye_and_ack();
        let (drained, exit) = shutting_down.join().unwrap();
        assert_eq!(link_mode::settle(served, drained, exit).unwrap(), None);

        // Case 2: active game keeps running after Drain, refuses new creates, then exits cleanly once game ends.
        let (mut fixture, host) = link_mode::tests::DrainingLinkFixture::start_idle();
        let (mut control, _) = pool_test_control(2);
        control.link = Some(host);
        let (ids, _) = GameIdPool::new(40_001, GameCount::Unlimited).unwrap();
        let routes = LogonRoutes::default();
        let served = thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: true,
            };
            pool.create_link_game(&mut control, 1, Ok(make_request(501, "Active")))
                .unwrap();
            let (open, req_id, result, gameid) = fixture.next_open_and_reply();
            assert_eq!((open.game_uid, req_id, result, gameid), (501, 1, SUCCESS, 40_001));

            fixture.send_drain();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !control.link.as_ref().unwrap().draining && Instant::now() < deadline {
                assert!(!pool.poll_link(&mut control, stop_at).unwrap());
                thread::sleep(Duration::from_millis(5));
            }
            assert!(control.link.as_ref().unwrap().draining);
            assert!(!pool.maintain(&mut control).unwrap(), "active game prevents drain exit");

            pool.create_link_game(&mut control, 2, Ok(make_request(502, "Refused")))
                .unwrap();
            assert_eq!(fixture.next_reply(), (2, SERVER_FULL, 0));

            expire_game_by_id(&pool, 40_001);
            assert!(pool.maintain(&mut control).unwrap(), "draining pool exits once last game closes");
            pool.finish(&mut control)
        });
        let mut host = control.link.take().unwrap();
        let shutting_down = thread::spawn(move || link_mode::shutdown(Some(&mut host), || {}));
        fixture.expect_goodbye_and_ack();
        let (drained, exit) = shutting_down.join().unwrap();
        assert_eq!(link_mode::settle(served, drained, exit).unwrap(), None);
    }

    #[cfg(feature = "quic")]
    #[test]
    fn exit_on_drain_preserves_supersede_exit_75_and_disabled_mode_stays_running() {
        use d2_bnet::mcp_client::char_flags;
        use d2_link::control::CreateGameRequest;

        let make_request = |game_uid: u64, name: &str| CreateGameRequest {
            game_uid,
            name: name.into(),
            difficulty: 0,
            game_flags: u32::from(char_flags::EXPANSION) | 2u32 << 16,
            creator_level: 1,
            level_difference: 99,
            max_players: 8,
            password_present: false,
        };
        let tables = serial_admission_tables();

        // Exit 75 precedence over clean drain exit.
        let (mut fixture, host) = link_mode::tests::DrainingLinkFixture::start_idle();
        let (mut control, _) = pool_test_control(2);
        fixture.send_drain();
        fixture.supersede();
        let deadline = Instant::now() + Duration::from_secs(5);
        while host.backend.exit_reason().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        control.link = Some(host);
        let (ids, _) = GameIdPool::new(40_001, GameCount::Unlimited).unwrap();
        let routes = LogonRoutes::default();
        let stop_at = StopAt { at: None, input_end: None, stop: None };
        let served = thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: true,
            };
            let polled = pool.poll(&mut control, &tables, stop_at, || false);
            let finished = pool.finish(&mut control);
            polled.and(finished)
        });
        let (drained, exit) = link_mode::shutdown(control.link.as_mut(), || {});
        assert_eq!(link_mode::settle(served, drained, exit).unwrap().map(|e| e.code), Some(75));

        // exit_on_drain = false stays running on Drain while refusing new creates.
        let (mut fixture, host) = link_mode::tests::DrainingLinkFixture::start_idle();
        let (mut control, _) = pool_test_control(2);
        control.link = Some(host);
        let (ids, _) = GameIdPool::new(40_001, GameCount::Unlimited).unwrap();
        let routes = LogonRoutes::default();
        thread::scope(|scope| {
            let mut pool = LivePool {
                scope,
                tables: &tables,
                games: (0..2).map(|_| None).collect(),
                routes: &routes,
                account_caps: Arc::default(),
                ids,
                capacity: 2,
                compression: Compression::Raw,
                data_root: crate::data_source::DataRoot::legacy("unused fixture directory"),
                runtime_profile: RuntimeProfile::legacy_114d(),
                forced_seed: 1,
                soj: None,
                spare: None,
                exit_on_drain: false,
            };
            fixture.send_drain();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !control.link.as_ref().unwrap().draining && Instant::now() < deadline {
                assert!(!pool.poll_link(&mut control, stop_at).unwrap());
                thread::sleep(Duration::from_millis(5));
            }
            assert!(control.link.as_ref().unwrap().draining);
            assert!(!pool.maintain(&mut control).unwrap());
            assert!(!pool.poll_link(&mut control, stop_at).unwrap());
            pool.create_link_game(&mut control, 9, Ok(make_request(509, "Refused")))
                .unwrap();
            assert_eq!(fixture.next_reply(), (9, SERVER_FULL, 0));
            pool.finish(&mut control).unwrap();
        });
    }
}
