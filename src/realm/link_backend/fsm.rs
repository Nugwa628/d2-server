//! The sans-IO `d2-node/1` link state machine: every timer, frame and decision, driven by a `FenceClock`.

use std::collections::{BTreeMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use d2_link::control::GameVerdictKind;
use d2_link::control::{
    ControlFrame, Heartbeat, HeartbeatAck, HeartbeatSeat, HeartbeatVerdictKind, HeldLease, Hello,
    LocalSeatState, PunchHint, Refused, RpcBody, Welcome, WelcomeVerdictKind,
};
use d2_link::{
    AUDIT_PAYLOAD_VERSION, AuditChainBuilder, AuditEvent, EXIT_CODE_FRESH_HELLO_EXPIRED,
    EXIT_CODE_SUPERSEDED, FRESH_HELLO_LIFETIME_MS, FenceClock, FenceTracker, HEARTBEAT_INTERVAL_MS,
    HubOffsetEwma, LINK_PROTOCOL_VERSION, LOCAL_DEGRADED_AFTER_MS, LOCAL_RECEIPT_TIMEOUT_MS,
    MAX_AUDIT_CHARACTER_LEN, MAX_AUDIT_DETAIL_LEN, REMOTE_DEGRADED_AFTER_MS,
    REMOTE_RECEIPT_TIMEOUT_MS, SeatRecord,
};
use d2_realm::{GS_ENDPOINT_MAX_CANDIDATES, GsEndpoint};

use super::groups::Games;
use super::tickets::TicketState;

pub(super) const CODE_LSUP: u32 = u32::from_be_bytes(*b"LSUP");
pub(super) const CODE_LREV: u32 = u32::from_be_bytes(*b"LREV");
pub(super) const CODE_LPRO: u32 = u32::from_be_bytes(*b"LPRO");
pub(super) const CODE_LBYE: u32 = u32::from_be_bytes(*b"LBYE");

/// `EX_CONFIG`: the hub refused this node's protocol version.
pub(crate) const EXIT_CODE_VERSION_REFUSED: i32 = 78;

const DIAL_WAIT_MS: u64 = 15_000;
const WELCOME_WAIT_MS: u64 = 10_000;
const BACKOFF_BASE_MS: u64 = 100;
const BACKOFF_CAP_MS: u64 = 4_000;
const MAX_INFLIGHT_HEARTBEATS: usize = 32;
const MAX_QUEUED_REQUESTS: usize = 256;
const MAX_OUTCOMES: usize = 128;
pub(super) const MAX_JOURNAL_QUEUE: usize = 4096;
const MAX_PUNCH_DELAY_MS: u64 = 2_000;
const LOG_RATE_LIMIT_MS: u64 = 30_000;
const MAX_REFUSAL_REASON_LOG_LEN: usize = 200;
const MAX_RETIRED_OBSERVED_ADDRS: usize = 16;

pub(super) fn is_public_reflexive_addr(addr: SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr {
        SocketAddr::V4(v4) => {
            let [a, b, c, _] = v4.ip().octets();
            !(a == 0
                || a == 10
                || a == 127
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 168)
                || (a == 198 && (b == 18 || b == 19))
                || a >= 224)
        }
        SocketAddr::V6(v6) => {
            let ip = *v6.ip();
            ip.to_ipv4_mapped().is_none() && d2_transport::quic::is_global_unicast_ipv6(ip)
        }
    }
}

fn canonical_socket_addr(addr: SocketAddr) -> SocketAddr {
    match d2_transport::udp::canonical_addr(addr) {
        SocketAddr::V4(v4) => SocketAddr::V4(v4),
        SocketAddr::V6(v6) => SocketAddr::new(IpAddr::V6(*v6.ip()), v6.port()),
    }
}

fn sanitize_bounded_text(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

pub(super) fn format_refusal_code(code: u32) -> String {
    let bytes = code.to_be_bytes();
    if bytes.iter().all(|b| (0x20..=0x7E).contains(b)) {
        let tag = std::str::from_utf8(&bytes).unwrap_or("????");
        format!("{tag} (0x{code:08x})")
    } else {
        format!("0x{code:08x}")
    }
}

/// Milliseconds since the Unix epoch of the local wall clock; used only for hub-offset estimation.
pub(crate) type WallClock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Random identifiers, injectable so tests are deterministic.
pub(crate) trait IdSource: Send {
    fn hello_nonce(&mut self) -> [u8; 16];
    fn group_id(&mut self) -> [u8; 16];
    fn attempt_id(&mut self) -> [u8; 16];
}

/// The OS random source; it panics only when the OS has no randomness, as std's hasher seeding does.
pub(crate) struct RandomIds;

impl IdSource for RandomIds {
    fn hello_nonce(&mut self) -> [u8; 16] {
        d2_link::random_hello_nonce().expect("OS randomness")
    }
    fn group_id(&mut self) -> [u8; 16] {
        d2_link::random_group_id().expect("OS randomness")
    }
    fn attempt_id(&mut self) -> [u8; 16] {
        d2_link::random_attempt_id().expect("OS randomness")
    }
}

/// What this node tells the hub about itself, and the facts its tickets are bound to.
#[derive(Clone, Debug)]
pub(crate) struct LinkConfig {
    pub node_id: String,
    pub build: String,
    pub protocol: u32,
    pub data_hash: [u8; 32],
    pub manifest: [u8; 32],
    pub edition_mask: u16,
    pub max_seats: u16,
    pub endpoint: GsEndpoint,
    pub boot_id: [u8; 16],
    pub gsid: u32,
    /// Selects the 4 s / 10 s timers of a same-host hub instead of the 10 s / 20 s remote ones.
    pub local_hub: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkState {
    Connecting,
    AwaitWelcome,
    Linked,
    Degraded,
    Fenced,
    Superseded,
    FreshHelloExpired,
    VersionRefused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExitReason {
    Superseded,
    FreshHelloExpired,
    VersionRefused(String),
}

impl ExitReason {
    pub(crate) fn code(&self) -> i32 {
        match self {
            Self::Superseded => EXIT_CODE_SUPERSEDED,
            Self::FreshHelloExpired => EXIT_CODE_FRESH_HELLO_EXPIRED,
            Self::VersionRefused(_) => EXIT_CODE_VERSION_REFUSED,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GameAbortReason {
    HubVerdict,
    HubRejected(d2_link::control::SaveOutcome),
    DirtyExhaustion,
    CaptureFailed,
    LeaseLost(u64),
    Fenced,
    /// The world gave the game up (a failed departure capture or a failed post-attach rollback).
    Local(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeatLostReason {
    Revoked,
    HubVerdict,
    Fenced,
    Timeout,
    LinkLost,
}

/// A decision the core hands to its I/O driver or to the game worlds.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // frames dominate the effect stream
pub(crate) enum Effect {
    Dial {
        conn_id: u64,
        attempt_no: u32,
    },
    Send {
        conn_id: u64,
        frame: ControlFrame,
    },
    SendGroup {
        conn_id: u64,
        group: Arc<d2_link::SaveGroup>,
    },
    SendJournal {
        conn_id: u64,
        seq: u64,
        bytes: Arc<[u8]>,
    },
    Punch {
        peer: SocketAddr,
        ticket_nonce_hash: [u8; 32],
        initial_delay: Duration,
    },
    Close {
        conn_id: u64,
        code: u32,
        reason: &'static str,
    },
    Signal(LinkSignal),
}

#[derive(Clone, Debug)]
pub(crate) enum LinkSignal {
    Linked {
        gen_: u64,
        incarnation: [u8; 16],
    },
    LinkLost,
    /// Drop every world, offer, admission and unsent capture.
    Fenced,
    GameOpened {
        game_uid: u64,
        local_id: u16,
    },
    /// Disconnect the game's players and drop its world.
    GameAborted {
        game_uid: u64,
        local_id: u16,
        reason: GameAbortReason,
        leases: Vec<(u64, u64)>,
    },
    GameClosed {
        game_uid: u64,
    },
    /// The hub committed this save group (also reported for every predecessor it implies).
    SaveCommitted {
        game_uid: u64,
        group_id: [u8; 16],
    },
    /// This queued save group will never commit: its game aborted, was fenced or the hub rejected it.
    SaveDiscarded {
        game_uid: u64,
        group_id: [u8; 16],
    },
    /// The seat's final save group committed.
    SeatReleased {
        lease_id: u64,
        lease_epoch: u64,
        game_uid: u64,
    },
    SeatLost {
        lease_id: u64,
        lease_epoch: u64,
        reason: SeatLostReason,
    },
    /// The hub wants this one player to leave with a final save. It repeats this until the lease ended.
    SeatEnd {
        game_uid: u64,
        lease_id: u64,
    },
    /// The hub accepted the take; attach the seat at the next world-tick barrier.
    SeatTakeActive {
        lease_id: u64,
        lease_epoch: u64,
    },
    Drain {
        reason: u32,
        message: String,
    },
    /// The hub's answer to a Stone of Jordan enroll or poll of this game.
    SojAnswer {
        game_uid: u64,
        seq: u64,
        sold_total: u64,
        spawned: bool,
    },
    Exit(ExitReason),
}

/// How a seat's admission ended, for the thread waiting on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeatOutcome {
    ClaimLost,
    TakeLost,
    IdentityMismatch,
    TimedOut,
    LinkLost,
    Revoked,
    Fenced,
    Aborted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Dialing,
    AwaitWelcome,
    Welcomed,
}

pub(super) struct Conn {
    pub(super) id: u64,
    pub(super) attempt_no: u32,
    pub(super) nonce: [u8; 16],
    phase: Phase,
    since_ms: u64,
    hello_wall_ms: u64,
    presented: Vec<HeldLease>,
}

impl Conn {
    pub(super) fn welcomed(&self) -> bool {
        self.phase == Phase::Welcomed
    }
}

struct SentHeartbeat {
    fence_ms: u64,
    wall_ms: u64,
    presented: Vec<HeartbeatSeat>,
}

struct Backoff {
    step: u32,
    rng: u64,
}

impl Backoff {
    fn new(seed: &[u8; 16]) -> Self {
        let mut rng = u64::from_le_bytes(seed[..8].try_into().expect("8 bytes"))
            ^ u64::from_le_bytes(seed[8..].try_into().expect("8 bytes"));
        if rng == 0 {
            rng = 0x9E37_79B9_7F4A_7C15;
        }
        Self { step: 0, rng }
    }

    fn next_delay(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        let base = (BACKOFF_BASE_MS << self.step.min(8)).min(BACKOFF_CAP_MS);
        self.step = self.step.saturating_add(1);
        base * (750 + self.rng % 501) / 1000
    }

    fn reset(&mut self) {
        self.step = 0;
    }
}

/// The deterministic node side of the link; all I/O happens in whoever drains [`Effect`]s.
pub(crate) struct LinkCore<C: FenceClock> {
    pub(super) clock: C,
    pub(super) wall: WallClock,
    pub(super) ids: Box<dyn IdSource>,
    pub(super) cfg: LinkConfig,
    base_endpoint: GsEndpoint,
    observed_v4: Option<SocketAddr>,
    observed_v6: Option<SocketAddr>,
    primary_observed_is_v6: Option<bool>,
    retired_observed_v4: VecDeque<SocketAddr>,
    retired_observed_v6: VecDeque<SocketAddr>,
    pub(super) started_ms: u64,
    pub(super) conn: Option<Conn>,
    next_conn_id: u64,
    attempt_no: u32,
    dial_due_ms: Option<u64>,
    backoff: Backoff,
    nonce: Option<[u8; 16]>,
    pub(super) ever_welcomed: bool,
    pub(super) gen_: u64,
    pub(super) incarnation: [u8; 16],
    pub(super) heartbeat_ms: u32,
    pub(super) ttl_ms: u32,
    pub(super) margin_ms: u32,
    pub(super) exit: Option<ExitReason>,
    pub(super) fenced: bool,
    pub(super) tracker: FenceTracker,
    pub(super) offset: HubOffsetEwma,
    last_ack_ms: u64,
    degraded: bool,
    hb_seq: u64,
    next_heartbeat_ms: u64,
    hb_inflight: BTreeMap<u64, SentHeartbeat>,
    pub(super) games: Games,
    pub(super) tickets: TicketState,
    pub(super) requests: std::collections::VecDeque<RpcBody>,
    pub(super) outcomes: BTreeMap<(u64, u64), SeatOutcome>,
    pub(super) effects: Vec<Effect>,
    goodbye_sent: bool,
    audit_chain: AuditChainBuilder,
    journal_queue: VecDeque<(u64, Arc<[u8]>)>,
    journal_inflight: Option<(u64, u64)>,
    journal_retry_at_ms: Option<u64>,
    last_journal_drop_log_ms: Option<u64>,
    last_refusal_log: Option<(u32, String, u64)>,
    #[cfg(test)]
    pub(super) refusal_logs: Vec<String>,
}

impl<C: FenceClock> LinkCore<C> {
    pub(crate) fn new(
        clock: C,
        wall: WallClock,
        ids: Box<dyn IdSource>,
        cfg: LinkConfig,
    ) -> Result<Self, d2_tickets::TicketError> {
        let started_ms = clock.now_ms();
        let tickets = TicketState::new(&cfg)?;
        let base_endpoint = cfg.endpoint.clone();
        Ok(Self {
            backoff: Backoff::new(&cfg.boot_id),
            clock,
            wall,
            ids,
            base_endpoint,
            observed_v4: None,
            observed_v6: None,
            primary_observed_is_v6: None,
            retired_observed_v4: VecDeque::new(),
            retired_observed_v6: VecDeque::new(),
            started_ms,
            conn: None,
            next_conn_id: 1,
            attempt_no: 0,
            dial_due_ms: Some(started_ms),
            nonce: None,
            ever_welcomed: false,
            gen_: 0,
            incarnation: d2_link::ZERO_INCARNATION,
            heartbeat_ms: HEARTBEAT_INTERVAL_MS,
            ttl_ms: 0,
            margin_ms: 0,
            exit: None,
            fenced: false,
            tracker: FenceTracker::new(),
            offset: HubOffsetEwma::new(),
            last_ack_ms: 0,
            degraded: false,
            hb_seq: 0,
            next_heartbeat_ms: 0,
            hb_inflight: BTreeMap::new(),
            games: Games::default(),
            tickets,
            requests: Default::default(),
            outcomes: BTreeMap::new(),
            effects: Vec::new(),
            goodbye_sent: false,
            audit_chain: AuditChainBuilder::new(),
            journal_queue: VecDeque::new(),
            journal_inflight: None,
            journal_retry_at_ms: None,
            last_journal_drop_log_ms: None,
            last_refusal_log: None,
            #[cfg(test)]
            refusal_logs: Vec::new(),
            cfg,
        })
    }

    pub(crate) fn state(&self) -> LinkState {
        match (&self.exit, &self.conn) {
            (Some(ExitReason::Superseded), _) => LinkState::Superseded,
            (Some(ExitReason::FreshHelloExpired), _) => LinkState::FreshHelloExpired,
            (Some(ExitReason::VersionRefused(_)), _) => LinkState::VersionRefused,
            _ if self.fenced => LinkState::Fenced,
            (None, Some(conn)) if conn.phase == Phase::Welcomed => {
                if self.degraded {
                    LinkState::Degraded
                } else {
                    LinkState::Linked
                }
            }
            (None, Some(conn)) if conn.phase == Phase::AwaitWelcome => LinkState::AwaitWelcome,
            _ => LinkState::Connecting,
        }
    }

    pub(crate) fn exit_reason(&self) -> Option<&ExitReason> {
        self.exit.as_ref()
    }

    pub(crate) fn gen_(&self) -> u64 {
        self.gen_
    }

    pub(crate) fn incarnation(&self) -> [u8; 16] {
        self.incarnation
    }

    pub(crate) fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    pub(crate) fn current_conn_id(&self) -> Option<u64> {
        self.conn.as_ref().map(|conn| conn.id)
    }

    /// Whether worlds, admissions and hub-mutating sends may proceed (false while fenced, before the first ack, after exit).
    pub(crate) fn fence_guard(&self) -> bool {
        self.exit.is_none() && !self.fenced && !self.tracker.is_fenced(self.clock.now_ms())
    }

    pub(crate) fn set_endpoint(&mut self, endpoint: GsEndpoint) {
        self.cfg.endpoint = endpoint;
    }

    pub(crate) fn update_base_endpoint(&mut self, endpoint: GsEndpoint) {
        if self.base_endpoint != endpoint {
            self.base_endpoint = endpoint;
            self.refresh_endpoint();
        }
    }

    pub(super) fn is_retired_observed(&self, addr: SocketAddr) -> bool {
        if addr.is_ipv6() {
            self.retired_observed_v6.contains(&addr)
        } else {
            self.retired_observed_v4.contains(&addr)
        }
    }

    fn retire_observed_addr(&mut self, addr: SocketAddr) {
        let retired = if addr.is_ipv6() {
            &mut self.retired_observed_v6
        } else {
            &mut self.retired_observed_v4
        };
        if retired.contains(&addr) {
            return;
        }
        if retired.len() >= MAX_RETIRED_OBSERVED_ADDRS {
            retired.pop_front();
        }
        retired.push_back(addr);
    }

    fn unretire_observed_addr(&mut self, addr: SocketAddr) {
        let retired = if addr.is_ipv6() {
            &mut self.retired_observed_v6
        } else {
            &mut self.retired_observed_v4
        };
        retired.retain(|&entry| entry != addr);
    }

    fn update_observed_slot(&mut self, observed: Option<SocketAddr>, set_primary: bool) -> bool {
        let Some(canonical) = observed
            .map(canonical_socket_addr)
            .filter(|&addr| is_public_reflexive_addr(addr))
        else {
            return false;
        };
        let is_v6 = canonical.is_ipv6();
        if !set_primary && self.primary_observed_is_v6 == Some(is_v6) {
            return false;
        }
        let prev = if is_v6 {
            self.observed_v6.replace(canonical)
        } else {
            self.observed_v4.replace(canonical)
        };
        if let Some(prev) = prev
            && prev != canonical
        {
            self.retire_observed_addr(prev);
        }
        self.unretire_observed_addr(canonical);
        if set_primary {
            // Clear the other family's cached slot on primary-link family failover until D2RC re-verifies it.
            if self.primary_observed_is_v6 == Some(!is_v6) {
                if is_v6 {
                    self.observed_v4 = None;
                } else {
                    self.observed_v6 = None;
                }
            }
            self.primary_observed_is_v6 = Some(is_v6);
        }
        self.refresh_endpoint()
    }

    fn apply_observed_addr(&mut self, observed: Option<SocketAddr>) {
        self.update_observed_slot(observed, true);
    }

    pub(crate) fn apply_alt_observed_addr(&mut self, observed: Option<SocketAddr>) -> bool {
        self.update_observed_slot(observed, false)
    }

    pub(crate) fn on_alt_observed_addr(&mut self, addr: SocketAddr) -> bool {
        if !self.enforce_deadlines() || !self.apply_alt_observed_addr(Some(addr)) {
            return false;
        }
        if self.state() == LinkState::Linked && !self.goodbye_sent {
            let now = self.clock.now_ms();
            self.send_heartbeat(now);
        }
        true
    }

    fn refresh_endpoint(&mut self) -> bool {
        let rebuilt = self.rebuild_endpoint();
        if rebuilt != self.cfg.endpoint {
            self.set_endpoint(rebuilt);
            true
        } else {
            false
        }
    }

    fn rebuild_endpoint(&self) -> GsEndpoint {
        let (primary, secondary) = match self.primary_observed_is_v6 {
            Some(true) => (self.observed_v6, self.observed_v4),
            Some(false) => (self.observed_v4, self.observed_v6),
            None => match (self.observed_v6, self.observed_v4) {
                (Some(v6), v4) => (Some(v6), v4),
                (None, v4) => (v4, None),
            },
        };
        let mut observed = Vec::with_capacity(2);
        if let Some(addr) = primary {
            observed.push(addr);
        }
        if let Some(addr) = secondary {
            observed.push(addr);
        }
        if observed.is_empty() {
            return self.base_endpoint.clone();
        }
        let mut remaining = Vec::with_capacity(self.base_endpoint.candidates.len());
        for &cand in &self.base_endpoint.candidates {
            let cand = canonical_socket_addr(cand);
            if cand.ip().is_loopback()
                || observed.contains(&cand)
                || self.is_retired_observed(cand)
                || remaining.contains(&cand)
            {
                continue;
            }
            remaining.push(cand);
        }

        let extra_budget = GS_ENDPOINT_MAX_CANDIDATES.saturating_sub(observed.len());
        let mut kept = if remaining.len() <= extra_budget {
            remaining
        } else {
            let mut ordered: Vec<SocketAddr> = remaining
                .iter()
                .copied()
                .filter(|c| is_public_reflexive_addr(*c))
                .collect();
            ordered.extend(
                remaining
                    .iter()
                    .copied()
                    .filter(|c| !is_public_reflexive_addr(*c)),
            );

            let mut kept = ordered[..extra_budget].to_vec();
            let overflow = &ordered[extra_budget..];
            let has_v4 = observed.iter().chain(&kept).any(|c| c.is_ipv4());
            let has_v6 = observed.iter().chain(&kept).any(|c| c.is_ipv6());
            // Preserve dual-stack diversity within the 4-slot budget if any other-family candidate overflowed.
            if (!has_v4 || !has_v6)
                && let Some(&other) = overflow
                    .iter()
                    .find(|c| {
                        (c.is_ipv4() && !has_v4 || c.is_ipv6() && !has_v6)
                            && is_public_reflexive_addr(**c)
                    })
                    .or_else(|| {
                        overflow
                            .iter()
                            .find(|c| c.is_ipv4() && !has_v4 || c.is_ipv6() && !has_v6)
                    })
                && let Some(last) = kept.last_mut()
            {
                *last = other;
            }
            kept
        };

        let mut candidates = Vec::with_capacity(observed.len() + kept.len());
        candidates.extend(observed);
        candidates.append(&mut kept);
        GsEndpoint {
            player_hosted: self.base_endpoint.player_hosted,
            candidates,
            node_cert_sha256: self.base_endpoint.node_cert_sha256,
        }
    }

    pub(super) fn has_effects(&self) -> bool {
        !self.effects.is_empty()
    }

    pub(crate) fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub(crate) fn take_signal_effects(&mut self) -> Vec<LinkSignal> {
        let mut signals = Vec::new();
        let mut remaining = Vec::with_capacity(self.effects.len());
        for effect in std::mem::take(&mut self.effects) {
            match effect {
                Effect::Signal(signal) => signals.push(signal),
                other => remaining.push(other),
            }
        }
        self.effects = remaining;
        signals
    }

    /// The earliest clock time at which `tick` has something to do, for the driver's sleep.
    pub(crate) fn next_wake_ms(&self) -> Option<u64> {
        if self.exit.is_some() {
            return None;
        }
        let mut wake = Vec::new();
        wake.extend(self.dial_due_ms);
        if let Some(conn) = &self.conn {
            wake.push(
                conn.since_ms
                    + if conn.phase == Phase::Dialing {
                        DIAL_WAIT_MS
                    } else {
                        WELCOME_WAIT_MS
                    },
            );
            if conn.phase == Phase::Welcomed {
                wake.push(self.next_heartbeat_ms);
                wake.push(self.last_ack_ms + u64::from(self.degraded_after_ms()));
            }
        }
        if !self.ever_welcomed {
            wake.push(self.started_ms + u64::from(FRESH_HELLO_LIFETIME_MS));
        }
        if let Some(deadline) = self.tracker.fence_deadline_ms()
            && !self.fenced
        {
            wake.push(deadline);
        }
        wake.extend(self.games.next_wake_ms(self.receipt_timeout_ms()));
        wake.extend(self.tickets.next_wake_ms());
        if self.welcomed_conn().is_some()
            && self.journal_inflight.is_none()
            && !self.journal_queue.is_empty()
        {
            wake.extend(self.journal_retry_at_ms);
        }
        wake.into_iter().min()
    }

    fn degraded_after_ms(&self) -> u32 {
        if self.cfg.local_hub {
            LOCAL_DEGRADED_AFTER_MS
        } else {
            REMOTE_DEGRADED_AFTER_MS
        }
    }

    pub(super) fn receipt_timeout_ms(&self) -> u64 {
        u64::from(if self.cfg.local_hub {
            LOCAL_RECEIPT_TIMEOUT_MS
        } else {
            REMOTE_RECEIPT_TIMEOUT_MS
        })
    }

    pub(super) fn emit(&mut self, signal: LinkSignal) {
        match &signal {
            LinkSignal::SeatReleased { lease_id, .. } => {
                self.tickets.forget_attached_account_ref(*lease_id);
            }
            LinkSignal::GameAborted { leases, .. } => {
                for &(lease_id, _) in leases {
                    self.tickets.forget_attached_account_ref(lease_id);
                }
            }
            _ => {}
        }
        self.effects.push(Effect::Signal(signal));
    }

    /// The control stream of the welcomed connection, if there is one.
    pub(super) fn welcomed_conn(&self) -> Option<u64> {
        self.conn
            .as_ref()
            .filter(|conn| conn.welcomed())
            .map(|conn| conn.id)
    }

    pub(super) fn send(&mut self, frame: ControlFrame) -> bool {
        match self.welcomed_conn() {
            Some(conn_id) => {
                self.effects.push(Effect::Send { conn_id, frame });
                true
            }
            None => false,
        }
    }

    pub(super) fn wall_now(&self) -> u64 {
        (self.wall)()
    }

    /// The hub's clock now, once an offset is known.
    pub(super) fn hub_now_ms(&self) -> Option<u64> {
        self.offset.to_hub_ms(self.wall_now())
    }

    pub(super) fn record_outcome(&mut self, lease_id: u64, lease_epoch: u64, outcome: SeatOutcome) {
        if self.outcomes.len() >= MAX_OUTCOMES {
            self.outcomes.pop_first();
        }
        self.outcomes.insert((lease_id, lease_epoch), outcome);
    }

    pub(crate) fn seat_outcome(&self, lease_id: u64, lease_epoch: u64) -> Option<SeatOutcome> {
        self.outcomes.get(&(lease_id, lease_epoch)).copied()
    }

    // ---- clock-driven work ----

    /// Applies every deadline that already passed (fresh-Hello lifetime, fence, seat claim/admit/take) and
    /// returns false once the link exited; runs before any inbound frame or state-changing call so a late
    /// frame can never outlive a deadline the driver has not yet observed.
    pub(crate) fn enforce_deadlines(&mut self) -> bool {
        if self.exit.is_some() {
            return false;
        }
        let now = self.clock.now_ms();
        if !self.ever_welcomed
            && now.saturating_sub(self.started_ms) >= u64::from(FRESH_HELLO_LIFETIME_MS)
        {
            self.exit_with(ExitReason::FreshHelloExpired);
            return false;
        }
        if !self.fenced && self.tracker.fence_deadline_ms().is_some() && self.tracker.is_fenced(now)
        {
            self.fence_now();
        }
        self.tick_tickets(now);
        true
    }

    pub(crate) fn tick(&mut self) {
        if !self.enforce_deadlines() {
            return;
        }
        let now = self.clock.now_ms();
        if let Some(conn) = &self.conn {
            let limit = match conn.phase {
                Phase::Dialing => Some(DIAL_WAIT_MS),
                Phase::AwaitWelcome => Some(WELCOME_WAIT_MS),
                Phase::Welcomed => None,
            };
            if limit.is_some_and(|limit| now.saturating_sub(conn.since_ms) >= limit) {
                self.drop_connection("no welcome", CODE_LBYE);
            }
        }
        if self.conn.is_none() && self.dial_due_ms.is_some_and(|due| now >= due) {
            self.start_dial(now);
        }
        if self.welcomed_conn().is_some() {
            if now >= self.next_heartbeat_ms {
                self.send_heartbeat(now);
            }
            if now.saturating_sub(self.last_ack_ms) >= u64::from(self.degraded_after_ms()) {
                self.degraded = true;
            }
            self.pump_journal();
        }
        self.tick_games(now);
    }

    fn start_dial(&mut self, now: u64) {
        self.dial_due_ms = None;
        let nonce = *self.nonce.get_or_insert_with(|| self.ids.hello_nonce());
        self.attempt_no = self.attempt_no.saturating_add(1);
        let conn_id = self.next_conn_id;
        self.next_conn_id += 1;
        self.conn = Some(Conn {
            id: conn_id,
            attempt_no: self.attempt_no,
            nonce,
            phase: Phase::Dialing,
            since_ms: now,
            hello_wall_ms: 0,
            presented: Vec::new(),
        });
        self.effects.push(Effect::Dial {
            conn_id,
            attempt_no: self.attempt_no,
        });
    }

    /// The dialed connection `conn_id` is up: send `Hello`.
    pub(crate) fn on_connected(&mut self, conn_id: u64) {
        let now = self.clock.now_ms();
        let Some(conn) = self
            .conn
            .as_ref()
            .filter(|c| c.id == conn_id && c.phase == Phase::Dialing)
        else {
            return;
        };
        let (attempt_no, nonce) = (conn.attempt_no, conn.nonce);
        // §R5.4: a zero resume generation is only ever sent within the fresh-Hello lifetime of the process.
        if self.gen_ == 0
            && now.saturating_sub(self.started_ms) >= u64::from(FRESH_HELLO_LIFETIME_MS)
        {
            self.exit_with(ExitReason::FreshHelloExpired);
            return;
        }
        let mut held = self.tickets.held_leases();
        held.extend(self.games.held_leases());
        held.sort_by_key(|lease| lease.lease_id);
        let hello = Hello {
            version: LINK_PROTOCOL_VERSION,
            node_id: self.cfg.node_id.clone(),
            build: self.cfg.build.clone(),
            protocol: self.cfg.protocol,
            data_hash: self.cfg.data_hash,
            manifest: self.cfg.manifest,
            edition_mask: self.cfg.edition_mask,
            boot_id: self.cfg.boot_id,
            hello_nonce: nonce,
            attempt_no,
            incarnation: self.incarnation,
            resume_gen: self.gen_,
            max_seats: self.cfg.max_seats,
            endpoint: self.cfg.endpoint.clone(),
            held: held.clone(),
        };
        let wall = self.wall_now();
        if let Some(conn) = self.conn.as_mut() {
            conn.phase = Phase::AwaitWelcome;
            conn.since_ms = now;
            conn.hello_wall_ms = wall;
            conn.presented = held;
        }
        self.effects.push(Effect::Send {
            conn_id,
            frame: ControlFrame::Hello(hello),
        });
    }

    /// The dial of `conn_id` failed.
    pub(crate) fn on_dial_failed(&mut self, conn_id: u64) {
        if self
            .conn
            .as_ref()
            .is_some_and(|c| c.id == conn_id && c.phase == Phase::Dialing)
        {
            self.link_lost();
        }
    }

    /// The connection ended; `code` is the peer's application close code, if it sent one.
    pub(crate) fn on_conn_closed(&mut self, conn_id: u64, code: Option<u32>) {
        if self.journal_inflight.is_some_and(|(id, _)| id == conn_id) {
            self.journal_inflight = None;
        }
        let Some(conn) = self.conn.as_ref().filter(|c| c.id == conn_id) else {
            return;
        };
        // Only the current connection after its Welcome can supersede the node (§R4.3).
        if conn.welcomed() && matches!(code, Some(CODE_LSUP | CODE_LREV)) {
            self.exit_with(ExitReason::Superseded);
            return;
        }
        self.link_lost();
    }

    fn drop_connection(&mut self, reason: &'static str, code: u32) {
        if let Some(conn) = &self.conn {
            self.effects.push(Effect::Close {
                conn_id: conn.id,
                code,
                reason,
            });
        }
        self.link_lost();
    }

    /// Closes the current connection and schedules the reconnect.
    pub(super) fn close_current(&mut self, reason: &'static str) {
        self.drop_connection(reason, CODE_LBYE);
    }

    fn link_lost(&mut self) {
        let now = self.clock.now_ms();
        let was_welcomed = self.welcomed_conn().is_some();
        self.conn = None;
        self.journal_inflight = None;
        self.journal_retry_at_ms = None;
        self.hb_inflight.clear();
        self.degraded = false;
        self.games.mark_unsent();
        self.link_lost_tickets();
        self.dial_due_ms = Some(now + self.backoff.next_delay());
        if was_welcomed {
            self.emit(LinkSignal::LinkLost);
        }
    }

    pub(super) fn exit_with(&mut self, reason: ExitReason) {
        if self.exit.is_some() {
            return;
        }
        self.fence_now();
        if let Some(conn) = self.conn.take() {
            self.effects.push(Effect::Close {
                conn_id: conn.id,
                code: CODE_LBYE,
                reason: "exit",
            });
        }
        self.dial_due_ms = None;
        self.exit = Some(reason.clone());
        self.emit(LinkSignal::Exit(reason));
    }

    /// Drops worlds, offers, admissions and unsent captures; the leases die on the hub by expiry.
    pub(super) fn fence_now(&mut self) {
        self.fenced = true;
        self.abort_all_games(GameAbortReason::Fenced);
        self.drop_all_seats(SeatLostReason::Fenced);
        self.emit(LinkSignal::Fenced);
    }

    // ---- frames from the hub ----

    pub(crate) fn on_seat_record(&mut self, conn_id: u64, record: SeatRecord) {
        if self.enforce_deadlines() && self.welcomed_conn() == Some(conn_id) {
            self.on_seat_record_current(record);
        }
    }

    pub(crate) fn on_frame(&mut self, conn_id: u64, frame: ControlFrame) {
        if !self.enforce_deadlines() {
            return;
        }
        let Some(conn) = self.conn.as_ref().filter(|c| c.id == conn_id) else {
            return;
        };
        let phase = conn.phase;
        match (phase, frame) {
            (Phase::AwaitWelcome, ControlFrame::Welcome(welcome)) => self.on_welcome(welcome),
            (Phase::AwaitWelcome, ControlFrame::Refused(refused)) => self.on_refused(refused),
            (Phase::Welcomed, frame) => self.on_welcomed_frame(frame),
            _ => {}
        }
    }

    fn record_refusal_diagnostic(&mut self, code: u32, reason: &str, now: u64) -> Option<String> {
        let sanitized = sanitize_bounded_text(reason, MAX_REFUSAL_REASON_LOG_LEN);
        let should_log = match &self.last_refusal_log {
            Some((prev_code, prev_reason, prev_ms))
                if *prev_code == code && *prev_reason == sanitized =>
            {
                now.saturating_sub(*prev_ms) >= LOG_RATE_LIMIT_MS
            }
            _ => true,
        };
        if !should_log {
            return None;
        }
        let line = format!(
            "realm link hello refused (node={}): code={} reason=\"{}\"",
            self.cfg.node_id,
            format_refusal_code(code),
            sanitized,
        );
        self.last_refusal_log = Some((code, sanitized, now));
        #[cfg(test)]
        self.refusal_logs.push(line.clone());
        Some(line)
    }

    fn on_refused(&mut self, refused: Refused) {
        let Some(conn) = &self.conn else { return };
        if (refused.hello_nonce, refused.attempt_no) != (conn.nonce, conn.attempt_no) {
            return;
        }
        let now = self.clock.now_ms();
        if let Some(line) = self.record_refusal_diagnostic(refused.code, &refused.reason, now) {
            eprintln!("{line}");
        }
        match refused.code {
            CODE_LSUP | CODE_LREV => self.exit_with(ExitReason::Superseded),
            CODE_LPRO => self.exit_with(ExitReason::VersionRefused(refused.reason)),
            _ => self.drop_connection("refused", CODE_LBYE),
        }
    }

    fn on_welcome(&mut self, welcome: Welcome) {
        let Some(conn) = &self.conn else { return };
        if (welcome.hello_nonce, welcome.attempt_no) != (conn.nonce, conn.attempt_no) {
            return;
        }
        if welcome.gen_ == 0 || welcome.heartbeat_ms == 0 || welcome.ttl_ms <= welcome.margin_ms {
            self.drop_connection("malformed welcome", CODE_LPRO);
            return;
        }
        let now = self.clock.now_ms();
        let hello_wall = conn.hello_wall_ms;
        let presented = conn.presented.clone();
        if !self.tickets.apply_keys(&welcome.keys) {
            self.drop_connection("malformed keys", CODE_LPRO);
            return;
        }
        self.gen_ = welcome.gen_;
        self.incarnation = welcome.incarnation;
        self.heartbeat_ms = welcome.heartbeat_ms;
        self.ttl_ms = welcome.ttl_ms;
        self.margin_ms = welcome.margin_ms;
        self.ever_welcomed = true;
        self.nonce = None;
        self.backoff.reset();
        self.offset
            .observe(hello_wall, self.wall_now(), welcome.hub_unix_ms);
        if let Some(conn) = self.conn.as_mut() {
            conn.phase = Phase::Welcomed;
            conn.since_ms = now;
        }
        self.last_ack_ms = now;
        self.degraded = false;
        self.next_heartbeat_ms = now;
        self.emit(LinkSignal::Linked {
            gen_: welcome.gen_,
            incarnation: welcome.incarnation,
        });
        if let Some(active_key_id) = self.tickets.active_key() {
            self.send(ControlFrame::KeysAck { active_key_id });
        }
        self.apply_observed_addr(welcome.observed_addr);
        self.apply_welcome_verdicts(&presented, &welcome);
        self.send_games_snapshot();
        self.flush_pending_game_messages();
        self.send_heartbeat(now);
        self.pump_all_games();
        self.journal_retry_at_ms = None;
        self.pump_journal();
    }

    fn apply_welcome_verdicts(&mut self, presented: &[HeldLease], welcome: &Welcome) {
        for held in presented {
            let verdict = welcome
                .verdicts
                .iter()
                .find(|v| v.lease_id == held.lease_id)
                .map_or(WelcomeVerdictKind::Lost, |v| v.verdict);
            if held.local == LocalSeatState::Aborting {
                self.tickets
                    .finish_aborting(held.lease_id, held.lease_epoch);
                continue;
            }
            match verdict {
                WelcomeVerdictKind::Kept => {}
                WelcomeVerdictKind::ReleasedByFinal => {
                    self.release_by_final(held.lease_id, held.lease_epoch);
                }
                WelcomeVerdictKind::Lost => {
                    self.lose_seat(held.lease_id, held.lease_epoch, SeatLostReason::HubVerdict)
                }
            }
        }
    }

    fn on_welcomed_frame(&mut self, frame: ControlFrame) {
        match frame {
            ControlFrame::HeartbeatAck(ack) => self.on_heartbeat_ack(ack),
            ControlFrame::SaveReceipt(receipt) => self.on_save_receipt(receipt),
            ControlFrame::KeysUpdate { keys } => {
                if self.tickets.apply_keys(&keys) {
                    let active_key_id = self.tickets.active_key_id();
                    self.send(ControlFrame::KeysAck { active_key_id });
                } else {
                    self.drop_connection("malformed keys", CODE_LPRO);
                }
            }
            ControlFrame::GamesVerdict { entries } => {
                for entry in entries {
                    if entry.verdict == GameVerdictKind::Abort {
                        self.abort_game(entry.game_uid, GameAbortReason::HubVerdict, false);
                    }
                }
            }
            ControlFrame::GameOpened { local_id, game_uid } => {
                self.emit(LinkSignal::GameOpened { game_uid, local_id })
            }
            ControlFrame::LeaseRevoked {
                lease_id,
                lease_epoch,
                ..
            } => {
                self.lose_seat(lease_id, lease_epoch, SeatLostReason::Revoked);
            }
            ControlFrame::SeatOffer(offer) => self.on_seat_offer(offer, None),
            ControlFrame::ClassicSeatOffer(classic) if self.tickets.takes_classic_seats() => {
                self.on_seat_offer(classic.offer, Some(classic.grant));
            }
            ControlFrame::SeatEnd(end) if self.tickets.takes_classic_seats() => {
                self.on_seat_end(end.lease_id, end.lease_epoch);
            }
            ControlFrame::SeatClaimAck {
                lease_id,
                lease_epoch,
                attempt_id,
                verdict,
            } => {
                self.on_claim_ack(lease_id, lease_epoch, attempt_id, verdict);
            }
            ControlFrame::SeatTakeAck {
                lease_id,
                lease_epoch,
                attempt_id,
                verdict,
            } => {
                self.on_take_ack(lease_id, lease_epoch, attempt_id, verdict);
            }
            ControlFrame::SojAnswer {
                game_uid,
                seq,
                sold_total,
                spawned,
            } => self.emit(LinkSignal::SojAnswer {
                game_uid,
                seq,
                sold_total,
                spawned,
            }),
            ControlFrame::SeatAbortAck { .. } | ControlFrame::GoodbyeAck => {
                self.on_misc_ack(frame);
            }
            ControlFrame::Request(body) => {
                if self.requests.len() < MAX_QUEUED_REQUESTS {
                    self.requests.push_back(body);
                }
            }
            ControlFrame::Drain { reason, message } => {
                self.emit(LinkSignal::Drain { reason, message })
            }
            ControlFrame::PunchHint(hint) => self.on_punch_hint(hint),
            _ => self.drop_connection("unexpected frame", CODE_LPRO),
        }
    }

    fn on_punch_hint(&mut self, hint: PunchHint) {
        let peer = canonical_socket_addr(hint.punch_peer);
        let ip = peer.ip();
        if peer.port() == 0
            || ip.is_unspecified()
            || ip.is_multicast()
            || matches!(ip, IpAddr::V4(v4) if v4.is_broadcast())
        {
            return;
        }
        let has_seat = self
            .tickets
            .has_active_seat(hint.lease_id, hint.lease_epoch, hint.game_uid)
            || self
                .games
                .has_attached_seat(hint.game_uid, hint.lease_id, hint.lease_epoch);
        if !has_seat {
            return;
        }
        let wait_ms = self.hub_now_ms().map_or(0, |hub_now| {
            hint.punch_start_hub_ms
                .saturating_sub(hub_now)
                .min(MAX_PUNCH_DELAY_MS)
        });
        self.effects.push(Effect::Punch {
            peer,
            ticket_nonce_hash: hint.ticket_nonce_hash,
            initial_delay: Duration::from_millis(wait_ms),
        });
    }

    // ---- D10 audit journal ----

    pub(crate) fn emit_audit(&mut self, mut event: AuditEvent) -> bool {
        if self.journal_queue.len() >= MAX_JOURNAL_QUEUE {
            let now = self.clock.now_ms();
            let should_warn = self
                .last_journal_drop_log_ms
                .is_none_or(|prev| now.saturating_sub(prev) >= LOG_RATE_LIMIT_MS);
            if should_warn {
                self.last_journal_drop_log_ms = Some(now);
                eprintln!(
                    "realm link audit queue full ({MAX_JOURNAL_QUEUE}); dropping audit event"
                );
            }
            return false;
        }
        if event.version == 0 {
            event.version = AUDIT_PAYLOAD_VERSION;
        }
        if event.hub_unix_ms == 0 {
            event.hub_unix_ms = self.hub_now_ms().unwrap_or_else(|| self.wall_now());
        }
        event.character = sanitize_bounded_text(&event.character, MAX_AUDIT_CHARACTER_LEN);
        if event.detail.len() > MAX_AUDIT_DETAIL_LEN {
            event.detail.truncate(MAX_AUDIT_DETAIL_LEN);
        }
        let Ok((record, wire_bytes, _digest)) = self.audit_chain.push(&event) else {
            return false;
        };
        self.journal_queue.push_back((record.seq, Arc::from(wire_bytes)));
        self.pump_journal();
        true
    }

    pub(super) fn pump_journal(&mut self) {
        if self.journal_inflight.is_some() {
            return;
        }
        let Some(conn_id) = self.welcomed_conn() else {
            return;
        };
        let Some((seq, bytes)) = self.journal_queue.front() else {
            self.journal_retry_at_ms = None;
            return;
        };
        if self
            .journal_retry_at_ms
            .is_some_and(|at| self.clock.now_ms() < at)
        {
            return;
        }
        self.journal_retry_at_ms = None;
        self.journal_inflight = Some((conn_id, *seq));
        self.effects.push(Effect::SendJournal {
            conn_id,
            seq: *seq,
            bytes: Arc::clone(bytes),
        });
    }

    pub(crate) fn on_journal_sent(&mut self, conn_id: u64, seq: u64, ok: bool) {
        if self.journal_inflight != Some((conn_id, seq)) {
            return;
        }
        self.journal_inflight = None;
        if ok {
            self.journal_retry_at_ms = None;
            if self
                .journal_queue
                .front()
                .is_some_and(|(front_seq, _)| *front_seq == seq)
            {
                self.journal_queue.pop_front();
            }
            self.pump_journal();
        } else if !self.journal_queue.is_empty() {
            self.journal_retry_at_ms = Some(self.clock.now_ms().saturating_add(500));
        }
    }

    pub(crate) fn has_pending_journal(&self) -> bool {
        !self.journal_queue.is_empty()
    }

    // ---- heartbeat ----

    fn send_heartbeat(&mut self, now: u64) {
        let seats = self.heartbeat_seats();
        let games = self.games.heartbeat_games();
        self.hb_seq += 1;
        let hb_seq = self.hb_seq;
        let frame = ControlFrame::Heartbeat(Heartbeat {
            hb_seq,
            flags: 0,
            games,
            seats: seats.clone(),
            endpoint: self.cfg.endpoint.clone(),
        });
        if !self.send(frame) {
            return;
        }
        let wall_ms = self.wall_now();
        self.hb_inflight.insert(
            hb_seq,
            SentHeartbeat {
                fence_ms: now,
                wall_ms,
                presented: seats,
            },
        );
        while self.hb_inflight.len() > MAX_INFLIGHT_HEARTBEATS {
            self.hb_inflight.pop_first();
        }
        self.next_heartbeat_ms = now + u64::from(self.heartbeat_ms);
    }

    fn heartbeat_seats(&self) -> Vec<HeartbeatSeat> {
        let mut seats = self.games.heartbeat_seats();
        seats.extend(self.tickets.heartbeat_seats());
        seats.sort_by_key(|seat| seat.lease_id);
        seats
    }

    fn on_heartbeat_ack(&mut self, ack: HeartbeatAck) {
        let Some(sent) = self.hb_inflight.remove(&ack.hb_seq) else {
            return;
        };
        let now = self.clock.now_ms();
        self.offset
            .observe(sent.wall_ms, self.wall_now(), ack.hub_unix_ms);
        self.tracker
            .record_heartbeat_ack(sent.fence_ms, ack.granted_ttl_ms, self.margin_ms);
        self.last_ack_ms = now;
        self.degraded = false;
        self.apply_observed_addr(ack.observed_addr);
        if self.fenced && !self.tracker.is_fenced(now) {
            self.fenced = false;
        }
        for seat in &sent.presented {
            let verdict = ack
                .verdicts
                .iter()
                .find(|v| v.lease_id == seat.lease_id)
                .map(|v| v.verdict);
            match Self::judge(seat.local, verdict) {
                Judgement::Fine => {}
                Judgement::ReleasedByFinal => {
                    self.release_by_final(seat.lease_id, seat.lease_epoch)
                }
                Judgement::Lost => {
                    self.lose_seat(seat.lease_id, seat.lease_epoch, SeatLostReason::Revoked)
                }
            }
        }
    }

    /// Every presented lease needs a good verdict; a missing one counts as revoked.
    fn judge(local: LocalSeatState, verdict: Option<HeartbeatVerdictKind>) -> Judgement {
        use HeartbeatVerdictKind::{Admitting, ReleasedByFinal, Renewed};
        match (local, verdict) {
            (_, Some(Renewed)) => Judgement::Fine,
            (LocalSeatState::Taking, Some(Admitting)) => Judgement::Fine,
            (LocalSeatState::PendingFinal, Some(ReleasedByFinal)) => Judgement::ReleasedByFinal,
            _ => Judgement::Lost,
        }
    }

    // ---- whole-link helpers shared with the game and ticket modules ----

    pub(super) fn send_games_snapshot(&mut self) {
        let games = self.snapshot_games();
        self.send(ControlFrame::GamesSnapshot { games });
    }

    /// Resends messages that were owed to the hub while the link was down.
    fn flush_pending_game_messages(&mut self) {
        for game_uid in std::mem::take(&mut self.games.pending_aborts) {
            self.send(ControlFrame::GameAbort { game_uid });
        }
        for game_uid in std::mem::take(&mut self.games.pending_closed) {
            self.send(ControlFrame::GameClosed { game_uid });
        }
    }

    /// Sends a `Goodbye` once; the hub's `GoodbyeAck` closes the connection.
    pub(crate) fn begin_goodbye(&mut self, reason: u8) {
        if !self.goodbye_sent && self.send(ControlFrame::Goodbye { reason }) {
            self.goodbye_sent = true;
        }
    }

    fn on_misc_ack(&mut self, frame: ControlFrame) {
        if matches!(frame, ControlFrame::GoodbyeAck)
            && let Some(conn) = &self.conn
        {
            self.effects.push(Effect::Close {
                conn_id: conn.id,
                code: CODE_LBYE,
                reason: "goodbye",
            });
        }
        // `SeatAbortAck` needs no action.
    }
}

enum Judgement {
    Fine,
    ReleasedByFinal,
    Lost,
}
