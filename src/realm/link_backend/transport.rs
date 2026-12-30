//! The live QUIC driver of the link: dials the hub's `d2-node/1` port, pumps frames and uni streams through the core.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use d2_link::control::ControlFrame;
use d2_link::{
    FenceClock, MAX_SEAT_RECORD_LEN, SaveGroup, SeatRecord, read_control_frame, write_control_frame,
};
use d2_transport::ServerTrust;
use d2_transport::quic::{
    Identity, PunchConfig, PunchDirection, QuicConn, QuicEndpoint, QuicStream,
};
use d2_transport::udp::canonical_addr;

use super::fsm::{
    CODE_LBYE, CODE_LPRO, Effect, GameAbortReason, IdSource, LinkConfig, LinkCore, LinkSignal,
    LinkState, WallClock,
};

#[cfg(any(all(target_os = "linux", target_pointer_width = "64"), windows))]
pub(crate) type NodeClock = d2_link::SystemFenceClock;
#[cfg(not(any(all(target_os = "linux", target_pointer_width = "64"), windows)))]
pub(crate) type NodeClock = d2_link::MonotonicFenceClock;

fn node_clock() -> NodeClock {
    #[cfg(any(all(target_os = "linux", target_pointer_width = "64"), windows))]
    {
        d2_link::SystemFenceClock::new()
    }
    #[cfg(not(any(all(target_os = "linux", target_pointer_width = "64"), windows)))]
    {
        d2_link::MonotonicFenceClock::new()
    }
}

const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_UNI_TIMEOUT: Duration = Duration::from_secs(10);
const GROUP_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
const RECORD_READ_DEADLINE: Duration = Duration::from_secs(30);
const MAX_IDLE_WAIT_MS: u64 = 200;
pub(super) const MAX_CONCURRENT_PUNCHES: usize = 16;
const PUNCH_DROP_WARN_INTERVAL: Duration = Duration::from_secs(30);
const ALT_ECHO_PROBE_INTERVAL: Duration = Duration::from_secs(60);
const ALT_ECHO_PROBE_TIMEOUT: Duration = Duration::from_millis(1_200);

struct AltProbeGuard(Arc<AtomicBool>);

impl Drop for AltProbeGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) struct PunchLimiter {
    active: Arc<AtomicUsize>,
    max: usize,
    last_warn: Mutex<Option<Instant>>,
}

pub(super) struct PunchSlot {
    active: Arc<AtomicUsize>,
}

impl Drop for PunchSlot {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl PunchLimiter {
    pub(super) fn new(max: usize) -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            max,
            last_warn: Mutex::new(None),
        }
    }

    pub(super) fn try_acquire(&self) -> Option<PunchSlot> {
        let mut cur = self.active.load(Ordering::Acquire);
        loop {
            if cur >= self.max {
                return None;
            }
            match self.active.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(PunchSlot {
                        active: Arc::clone(&self.active),
                    });
                }
                Err(observed) => cur = observed,
            }
        }
    }

    pub(super) fn active_count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    fn warn_dropped(&self) {
        let now = Instant::now();
        let mut last = self.last_warn.lock().unwrap_or_else(PoisonError::into_inner);
        let should_warn = last.is_none_or(|prev| now.saturating_duration_since(prev) >= PUNCH_DROP_WARN_INTERVAL);
        if should_warn {
            *last = Some(now);
            eprintln!(
                "realm link punch concurrency cap ({}) reached; dropping excess punch hint",
                self.max
            );
        }
    }
}

/// Where and as whom the node dials.
#[derive(Clone)]
pub(crate) struct LinkTarget {
    /// The hub's `d2-node/1` addresses (`udp/6114`), dialed round-robin per attempt.
    pub hub_addrs: Vec<SocketAddr>,
    pub trust: ServerTrust,
    /// The node's one identity: its `d2-gs/1` server certificate and its `d2-node/1` client certificate.
    pub identity: Identity,
    /// The node's `:4000` game endpoint, or a client endpoint when running standalone.
    pub endpoint: Arc<QuicEndpoint>,
}

impl LinkTarget {
    /// A target that dials from a fresh client endpoint.
    pub(crate) fn standalone(
        hub_addrs: Vec<SocketAddr>,
        trust: ServerTrust,
        identity: Identity,
    ) -> io::Result<Self> {
        Ok(Self {
            hub_addrs,
            trust,
            identity,
            endpoint: QuicEndpoint::client_default()?,
        })
    }
}

enum Inbound {
    Wake,
    Dialed(u64, io::Result<(QuicConn, QuicStream)>),
    Frame(u64, ControlFrame),
    Record(u64, SeatRecord),
    Closed(u64, Option<u32>),
    Unsendable(u64),
    JournalSent { conn_id: u64, seq: u64, ok: bool },
    AltEchoObserved { conn_id: u64, observed: Option<SocketAddr> },
}

struct JournalJob {
    conn_id: u64,
    conn: QuicConn,
    seq: u64,
    bytes: Arc<[u8]>,
}

struct ConnIo {
    conn: QuicConn,
    control: QuicStream,
}

/// The core and everything threads wait on; the one lock covers tickets, games and the link state.
pub(super) struct Shared {
    core: Mutex<LinkCore<NodeClock>>,
    changed: Condvar,
    signals: Mutex<std::collections::VecDeque<LinkSignal>>,
    rtt_us: AtomicU64,
    stop: AtomicBool,
    tx: Mutex<Sender<Inbound>>,
}

impl Shared {
    pub(super) fn lock(&self) -> MutexGuard<'_, LinkCore<NodeClock>> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self) {
        let tx = self.tx.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = tx.send(Inbound::Wake);
    }

    /// Moves queued `Effect::Signal`s into `self.signals` while `core` is still held,
    /// preserving the `core -> signals` lock order so waiters never observe state transitions
    /// before their accompanying signals are visible.
    fn flush_signals(&self, core: &mut LinkCore<NodeClock>) {
        let pending = core.take_signal_effects();
        if !pending.is_empty() {
            self.signals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(pending);
        }
    }

    /// Runs `f` on the core, then wakes the driver to flush what it queued.
    pub(super) fn with_core<R>(&self, f: impl FnOnce(&mut LinkCore<NodeClock>) -> R) -> R {
        let result = {
            let mut core = self.lock();
            let result = f(&mut core);
            self.flush_signals(&mut core);
            result
        };
        self.wake();
        result
    }

    /// Waits on the core's state: `check` runs under the lock after every driver step until it yields or `timeout` ends.
    pub(super) fn wait_for<R>(
        &self,
        timeout: Duration,
        mut check: impl FnMut(&mut LinkCore<NodeClock>) -> Option<R>,
    ) -> Option<R> {
        let deadline = std::time::Instant::now() + timeout;
        let mut core = self.lock();
        loop {
            core.enforce_deadlines();
            self.flush_signals(&mut core);
            let answer = check(&mut core);
            let left = deadline.checked_duration_since(std::time::Instant::now());
            if answer.is_some() || left.is_none() {
                let queued = core.has_effects();
                drop(core);
                if queued {
                    self.wake();
                }
                return answer;
            }
            core = self
                .changed
                .wait_timeout(core, left.unwrap_or_default())
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Blocks until a signal is queued or `timeout` passes, then drains the queue.
    pub(super) fn wait_signals(&self, timeout: Duration) -> Vec<LinkSignal> {
        let _ = self.wait_for(timeout, |_| {
            (!self
                .signals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty())
            .then_some(())
        });
        self.take_signals()
    }

    pub(super) fn take_signals(&self) -> Vec<LinkSignal> {
        self.signals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    pub(super) fn rtt(&self) -> Option<Duration> {
        match self.rtt_us.load(Ordering::Relaxed) {
            0 => None,
            us => Some(Duration::from_micros(us)),
        }
    }
}

/// The running link: a driver thread owning every socket.
pub(super) struct LinkRuntime {
    pub(super) shared: Arc<Shared>,
    driver: Option<JoinHandle<()>>,
    journal_worker: Option<JoinHandle<()>>,
}

impl LinkRuntime {
    pub(super) fn start(
        cfg: LinkConfig,
        target: LinkTarget,
        ids: Box<dyn IdSource>,
    ) -> io::Result<Self> {
        if target.hub_addrs.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "no hub address",
            ));
        }
        let (tx, rx) = mpsc::channel();
        let (journal_tx, journal_rx) = mpsc::channel::<JournalJob>();
        let wall: WallClock = Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        });
        let core = LinkCore::new(node_clock(), wall, ids, cfg)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        let shared = Arc::new(Shared {
            core: Mutex::new(core),
            changed: Condvar::new(),
            signals: Mutex::new(Default::default()),
            rtt_us: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            tx: Mutex::new(tx.clone()),
        });
        let journal_worker = {
            let tx = tx.clone();
            thread::Builder::new()
                .name("d2-link-journal".into())
                .spawn(move || run_journal_worker(journal_rx, tx))?
        };
        let driver = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("d2-link".into())
                .spawn(move || {
                    Driver {
                        shared,
                        target,
                        tx,
                        journal_tx,
                        punch_limiter: PunchLimiter::new(MAX_CONCURRENT_PUNCHES),
                        conns: HashMap::new(),
                        alt_probe_in_flight: Arc::new(AtomicBool::new(false)),
                        alt_probe_conn: None,
                        next_alt_probe_at: None,
                    }
                    .run(rx)
                })?
        };
        Ok(Self {
            shared,
            driver: Some(driver),
            journal_worker: Some(journal_worker),
        })
    }
}

impl Drop for LinkRuntime {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake();
        if let Some(driver) = self.driver.take() {
            let _ = driver.join();
        }
        if let Some(journal_worker) = self.journal_worker.take() {
            let _ = journal_worker.join();
        }
    }
}

struct Driver {
    shared: Arc<Shared>,
    target: LinkTarget,
    tx: Sender<Inbound>,
    journal_tx: Sender<JournalJob>,
    punch_limiter: PunchLimiter,
    conns: HashMap<u64, ConnIo>,
    alt_probe_in_flight: Arc<AtomicBool>,
    alt_probe_conn: Option<u64>,
    next_alt_probe_at: Option<Instant>,
}

impl Driver {
    fn run(mut self, rx: Receiver<Inbound>) {
        while !self.shared.stop.load(Ordering::Acquire) {
            let (effects, wait_ms) = {
                let mut core = self.shared.lock();
                core.tick();
                self.shared.flush_signals(&mut core);
                let now = core.now_ms();
                let wait = core.next_wake_ms().map_or(MAX_IDLE_WAIT_MS, |at| {
                    at.saturating_sub(now).clamp(1, MAX_IDLE_WAIT_MS)
                });
                (core.take_effects(), wait)
            };
            self.shared.changed.notify_all();
            for effect in effects {
                self.execute(effect);
            }
            self.publish_rtt();
            self.maybe_spawn_alt_echo_probe();
            match rx.recv_timeout(Duration::from_millis(wait_ms)) {
                Ok(first) => {
                    self.handle(first);
                    while let Ok(next) = rx.try_recv() {
                        self.handle(next);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.shared.changed.notify_all();
        }
        for (_, io) in self.conns.drain() {
            io.conn.close(CODE_LBYE, b"shutdown");
        }
    }

    fn publish_rtt(&self) {
        let current = self.shared.lock().current_conn_id();
        let rtt = current.and_then(|id| self.conns.get(&id)).map_or(0, |io| {
            u64::try_from(io.conn.rtt().as_micros()).unwrap_or(0)
        });
        self.shared.rtt_us.store(rtt, Ordering::Relaxed);
    }

    fn maybe_spawn_alt_echo_probe(&mut self) {
        let welcomed = {
            let core = self.shared.lock();
            (core.state() == LinkState::Linked)
                .then(|| core.welcomed_conn())
                .flatten()
        };
        let Some(conn_id) = welcomed else {
            self.alt_probe_conn = None;
            self.next_alt_probe_at = None;
            return;
        };
        let now = Instant::now();
        let due = self.alt_probe_conn != Some(conn_id)
            || self.next_alt_probe_at.is_none_or(|at| now >= at);
        if !due {
            return;
        }
        let Some(io) = self.conns.get(&conn_id) else {
            return;
        };
        let current_is_ipv6 = canonical_addr(io.conn.remote_address()).is_ipv6();
        let local_is_v4 = self
            .target
            .endpoint
            .local_addr()
            .is_ok_and(|addr| addr.is_ipv4());
        let has_alt_peer = self.target.hub_addrs.iter().any(|&peer| {
            let peer = canonical_addr(peer);
            peer.port() != 0
                && peer.is_ipv6() != current_is_ipv6
                && !(local_is_v4 && peer.is_ipv6())
        });
        if !has_alt_peer {
            self.alt_probe_conn = Some(conn_id);
            self.next_alt_probe_at = Some(now + ALT_ECHO_PROBE_INTERVAL);
            return;
        }
        if self
            .alt_probe_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.alt_probe_conn = Some(conn_id);
        self.next_alt_probe_at = Some(now + ALT_ECHO_PROBE_INTERVAL);
        let endpoint = Arc::clone(&self.target.endpoint);
        let hub_addrs = self.target.hub_addrs.clone();
        let tx = self.tx.clone();
        let in_flight = Arc::clone(&self.alt_probe_in_flight);
        if thread::Builder::new()
            .name("d2-link-alt-echo".into())
            .spawn(move || {
                let guard = AltProbeGuard(in_flight);
                let observed = endpoint
                    .probe_alt_family_echo(&hub_addrs, current_is_ipv6, ALT_ECHO_PROBE_TIMEOUT)
                    .map(|att| att.observed_addr);
                // Release the in-flight guard before waking the driver so a reconnect probe can start immediately.
                drop(guard);
                let _ = tx.send(Inbound::AltEchoObserved { conn_id, observed });
            })
            .is_err()
        {
            self.alt_probe_in_flight.store(false, Ordering::Release);
        }
    }

    fn handle(&mut self, inbound: Inbound) {
        match inbound {
            Inbound::Wake => {}
            Inbound::Dialed(conn_id, Ok((conn, control))) => self.on_dialed(conn_id, conn, control),
            Inbound::Dialed(conn_id, Err(_)) => {
                let mut core = self.shared.lock();
                core.on_dial_failed(conn_id);
                self.shared.flush_signals(&mut core);
            }
            Inbound::Frame(conn_id, frame) => {
                let mut core = self.shared.lock();
                core.on_frame(conn_id, frame);
                self.shared.flush_signals(&mut core);
            }
            Inbound::Record(conn_id, record) => {
                let mut core = self.shared.lock();
                core.on_seat_record(conn_id, record);
                self.shared.flush_signals(&mut core);
            }
            Inbound::Closed(conn_id, code) => {
                if let Some(io) = self.conns.remove(&conn_id) {
                    io.conn.close(CODE_LBYE, b"closed");
                }
                let mut core = self.shared.lock();
                core.on_conn_closed(conn_id, code);
                self.shared.flush_signals(&mut core);
            }
            Inbound::Unsendable(game_uid) => {
                let mut core = self.shared.lock();
                core.abort_game_unsendable(game_uid);
                self.shared.flush_signals(&mut core);
            }
            Inbound::JournalSent { conn_id, seq, ok } => {
                let mut core = self.shared.lock();
                core.on_journal_sent(conn_id, seq, ok);
                self.shared.flush_signals(&mut core);
            }
            Inbound::AltEchoObserved { conn_id, observed } => {
                if let Some(addr) = observed {
                    let mut core = self.shared.lock();
                    if core.welcomed_conn() == Some(conn_id) {
                        core.on_alt_observed_addr(addr);
                        self.shared.flush_signals(&mut core);
                    }
                }
            }
        }
    }

    fn on_dialed(&mut self, conn_id: u64, conn: QuicConn, control: QuicStream) {
        let mut core = self.shared.lock();
        if core.current_conn_id() != Some(conn_id) {
            conn.close(CODE_LBYE, b"obsolete dial");
            return;
        }
        let reader = match control.try_clone() {
            Ok(reader) => reader,
            Err(_) => {
                conn.close(CODE_LBYE, b"stream clone");
                core.on_dial_failed(conn_id);
                self.shared.flush_signals(&mut core);
                return;
            }
        };
        let _ = control.set_write_timeout(Some(WRITE_TIMEOUT));
        spawn_control_reader(conn_id, conn.clone(), reader, self.tx.clone());
        spawn_uni_acceptor(conn_id, conn.clone(), self.tx.clone());
        self.conns.insert(conn_id, ConnIo { conn, control });
        core.on_connected(conn_id);
        self.shared.flush_signals(&mut core);
    }

    fn execute(&mut self, effect: Effect) {
        match effect {
            Effect::Dial {
                conn_id,
                attempt_no,
            } => self.dial(conn_id, attempt_no),
            Effect::Send { conn_id, frame } => {
                if mutates_hub(&frame) && !self.shared.lock().fence_guard() {
                    return;
                }
                self.send(conn_id, &frame)
            }
            Effect::SendGroup { conn_id, group } => {
                if let Some(io) = self.conns.get(&conn_id) {
                    spawn_group_sender(
                        conn_id,
                        io.conn.clone(),
                        group,
                        Arc::clone(&self.shared),
                        self.tx.clone(),
                    );
                }
            }
            Effect::SendJournal {
                conn_id,
                seq,
                bytes,
            } => {
                if let Some(io) = self.conns.get(&conn_id) {
                    if self
                        .journal_tx
                        .send(JournalJob {
                            conn_id,
                            conn: io.conn.clone(),
                            seq,
                            bytes,
                        })
                        .is_err()
                    {
                        let _ = self.tx.send(Inbound::JournalSent {
                            conn_id,
                            seq,
                            ok: false,
                        });
                    }
                } else {
                    let _ = self.tx.send(Inbound::JournalSent {
                        conn_id,
                        seq,
                        ok: false,
                    });
                }
            }
            Effect::Punch {
                peer,
                ticket_nonce_hash,
                initial_delay,
            } => {
                let Some(slot) = self.punch_limiter.try_acquire() else {
                    self.punch_limiter.warn_dropped();
                    return;
                };
                let endpoint = Arc::clone(&self.target.endpoint);
                let _ = thread::Builder::new()
                    .name("d2-link-punch".into())
                    .spawn(move || {
                        let _slot = slot;
                        let config = PunchConfig {
                            initial_delay,
                            ..PunchConfig::default()
                        };
                        let _ = endpoint.punch_and_wait(
                            peer,
                            &ticket_nonce_hash,
                            PunchDirection::NodeToClient,
                            config,
                        );
                    });
            }
            Effect::Close {
                conn_id,
                code,
                reason,
            } => {
                if let Some(io) = self.conns.remove(&conn_id) {
                    io.conn.close(code, reason.as_bytes());
                }
            }
            Effect::Signal(signal) => {
                self.shared
                    .signals
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push_back(signal);
            }
        }
    }

    fn dial(&self, conn_id: u64, attempt_no: u32) {
        let target = self.target.clone();
        let tx = self.tx.clone();
        let addr =
            target.hub_addrs[(attempt_no as usize).saturating_sub(1) % target.hub_addrs.len()];
        thread::spawn(move || {
            let dialed = target
                .endpoint
                .connect_node(addr, &target.trust, &target.identity)
                .and_then(|conn| conn.open_bi().map(|stream| (conn, stream)));
            let _ = tx.send(Inbound::Dialed(conn_id, dialed));
        });
    }

    fn send(&mut self, conn_id: u64, frame: &ControlFrame) {
        let Some(io) = self.conns.get_mut(&conn_id) else {
            return;
        };
        if let Err(error) = write_control_frame(&mut io.control, frame) {
            let code = if error.close_code().is_some() {
                CODE_LPRO
            } else {
                CODE_LBYE
            };
            io.conn.close(code, b"control write");
            self.conns.remove(&conn_id);
            self.shared.lock().on_conn_closed(conn_id, None);
        }
    }
}

fn spawn_control_reader(conn_id: u64, conn: QuicConn, mut stream: QuicStream, tx: Sender<Inbound>) {
    thread::spawn(move || {
        loop {
            match read_control_frame(&mut stream) {
                Ok(frame) => {
                    if tx.send(Inbound::Frame(conn_id, frame)).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    if error.close_code().is_some() {
                        conn.close(CODE_LPRO, b"protocol");
                    }
                    let _ = tx.send(Inbound::Closed(conn_id, conn.close_code()));
                    return;
                }
            }
        }
    });
}

/// Accepts the hub's `D2SR` seat records; a malformed or reset stream is dropped with no further effect.
fn spawn_uni_acceptor(conn_id: u64, conn: QuicConn, tx: Sender<Inbound>) {
    thread::spawn(move || {
        loop {
            let mut recv = match conn.accept_uni() {
                Ok(recv) => recv,
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                Err(_) => return,
            };
            let Ok(bytes) = recv.read_to_end(MAX_SEAT_RECORD_LEN, RECORD_READ_DEADLINE) else {
                continue;
            };
            if let Ok(record) = SeatRecord::decode(&bytes)
                && tx.send(Inbound::Record(conn_id, record)).is_err()
            {
                return;
            }
        }
    });
}

/// Sends one `D2SG`; an I/O failure is left to the receipt timeout, an unencodable group aborts its game.
fn spawn_group_sender(
    conn_id: u64,
    conn: QuicConn,
    group: Arc<SaveGroup>,
    shared: Arc<Shared>,
    tx: Sender<Inbound>,
) {
    thread::spawn(move || {
        let Ok(bytes) = group.encode() else {
            let _ = tx.send(Inbound::Unsendable(group.game_uid));
            return;
        };
        // A fence that fell between queueing and opening the stream drops the group unsent.
        if !shared.lock().fence_guard() {
            return;
        }
        let sent = conn.open_uni(OPEN_UNI_TIMEOUT).and_then(|mut stream| {
            stream.set_write_timeout(Some(WRITE_TIMEOUT));
            stream.write_all(&bytes)?;
            stream.finish_and_drain(GROUP_DRAIN_TIMEOUT)
        });
        let _ = (conn_id, sent);
    });
}

fn run_journal_worker(rx: Receiver<JournalJob>, tx: Sender<Inbound>) {
    while let Ok(job) = rx.recv() {
        let ok = job
            .conn
            .open_uni(OPEN_UNI_TIMEOUT)
            .and_then(|mut stream| {
                stream.set_write_timeout(Some(WRITE_TIMEOUT));
                stream.write_all(&job.bytes)?;
                stream.finish_and_drain(GROUP_DRAIN_TIMEOUT)
            })
            .is_ok();
        if tx
            .send(Inbound::JournalSent {
                conn_id: job.conn_id,
                seq: job.seq,
                ok,
            })
            .is_err()
        {
            return;
        }
    }
}

/// Frames that change hub state; they are never put on the wire once the fence has fallen.
fn mutates_hub(frame: &ControlFrame) -> bool {
    matches!(
        frame,
        ControlFrame::GameOpen(_)
            | ControlFrame::SeatClaim { .. }
            | ControlFrame::SeatTake { .. }
            | ControlFrame::SeatTakeDevice(_)
            | ControlFrame::Events { .. }
            | ControlFrame::Reply(_)
            | ControlFrame::Entitlements { .. }
            | ControlFrame::SojEnroll { .. }
            | ControlFrame::SojPoll { .. }
    )
}

impl<C: FenceClock> LinkCore<C> {
    /// A group that cannot be encoded can never be sent: the whole game fails.
    pub(super) fn abort_game_unsendable(&mut self, game_uid: u64) {
        self.abort_game(game_uid, GameAbortReason::CaptureFailed, true);
    }
}
