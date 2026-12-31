//! Admission of QUIC realm connections: accept, per-prefix slot, GS preface and the native realm proof.

use std::{io, net::SocketAddr, sync::Arc, time::Instant};

use d2_gs::d2r::Profile;
#[cfg(feature = "quic")]
use d2_gs::{d2gs_messages::c2s::JoinGame, d2r::CAP_SHARED_STASH};
#[cfg(feature = "quic")]
use d2_tickets::{SEAT_CAP_EDITION3_WITHOUT_DLC, SeatGrant};
use d2_transport::{PeerListener, PeerStream};

#[cfg(feature = "quic")]
use crate::realm_proof::{QuicAdmission, RealmProofGate};
use crate::{
    host::StopHandle,
    realm_proof::{ActiveSessionGuard, ConnectionCaps, ConnectionSlot, VerifiedLogin},
};

use super::Catalogue;

/// Closes a connection whose GS preface was invalid, oversize, malformed or late (`"PREF"`).
pub const PREFACE_REJECTED_CODE: u32 = 0x5052_4546;
/// Closes a connection whose admission ended without a session (`"ADMT"`).
pub const ADMISSION_REJECTED_CODE: u32 = 0x4144_4D54;
/// Closes a connection from a source prefix that already holds its cap (`"CAPS"`).
pub const CONNECTION_CAP_CODE: u32 = 0x4341_5053;
/// Closes a connection whose join ticket or seat was refused at stage A, stage B or the take (`"TICK"`).
pub const TICKET_REJECTED_CODE: u32 = 0x5449_434B;

#[cfg(feature = "quic")]
pub(super) use d2_transport::quic::QuicConn as QuicHandle;

/// Uninhabited without the `quic` feature: no accepted peer carries a QUIC connection.
#[cfg(not(feature = "quic"))]
pub(super) enum QuicHandle {}

#[cfg(not(feature = "quic"))]
impl QuicHandle {
    pub(super) fn close(&self, _code: u32, _reason: &[u8]) {
        match *self {}
    }
}

/// Transport handed off from the non-blocking accept loop to an admission worker thread.
pub(super) enum AcceptedTransport {
    Tcp(PeerStream),
    #[cfg(feature = "quic")]
    Quic(QuicHandle),
}

/// An accepted peer before blocking stream-0 wait so the main tick loop never stalls on QUIC.
pub(super) struct Accepted {
    pub transport: AcceptedTransport,
    pub remote: SocketAddr,
}

impl Accepted {
    pub(super) fn is_quic(&self) -> bool {
        #[cfg(feature = "quic")]
        {
            matches!(self.transport, AcceptedTransport::Quic(_))
        }
        #[cfg(not(feature = "quic"))]
        {
            false
        }
    }

    pub(super) fn quic(&self) -> Option<&QuicHandle> {
        #[cfg(feature = "quic")]
        if let AcceptedTransport::Quic(ref conn) = self.transport {
            return Some(conn);
        }
        None
    }
}

/// Accepts the next peer without blocking on QUIC stream 0 (which runs on the admission worker).
pub(super) fn accept(listener: &PeerListener) -> io::Result<Accepted> {
    #[cfg(feature = "quic")]
    if let PeerListener::Quic(quic) = listener {
        let conn = quic.accept_conn()?;
        let remote = conn.remote_address();
        return Ok(Accepted {
            transport: AcceptedTransport::Quic(conn),
            remote,
        });
    }
    let (stream, remote) = listener.accept()?;
    Ok(Accepted {
        transport: AcceptedTransport::Tcp(stream),
        remote,
    })
}

/// Opens the primary admission stream inside the admission worker thread.
pub(super) fn open_stream(accepted: Accepted) -> Option<(PeerStream, Option<QuicHandle>)> {
    match accepted.transport {
        AcceptedTransport::Tcp(stream) => Some((stream, None)),
        #[cfg(feature = "quic")]
        AcceptedTransport::Quic(conn) => match conn.accept_bi() {
            Ok(stream) => Some((PeerStream::Quic(stream), Some(conn))),
            Err(_) => {
                conn.close(ADMISSION_REJECTED_CODE, b"no admission stream");
                None
            }
        },
    }
}

/// Claims the source prefix's slot for a QUIC peer, or closes the connection and returns `None`.
pub(super) fn claim_slot(
    caps: &Arc<ConnectionCaps>,
    quic: Option<&QuicHandle>,
    remote: SocketAddr,
) -> Option<ConnectionSlot> {
    let slot = caps.try_acquire(remote.ip());
    if slot.is_none() && let Some(quic) = quic {
        quic.close(CONNECTION_CAP_CODE, b"too many connections from this network");
    }
    slot
}

/// What a QUIC peer carries out of admission.
pub(super) struct Established {
    pub login: Option<VerifiedLogin>,
    pub guard: Option<ActiveSessionGuard>,
    pub slot: Option<ConnectionSlot>,
    pub wide_states: bool,
    pub missile_outcomes: bool,
    /// The mod channels a 1.14d seat may use; `None` for a D2R client, which may use every one.
    pub mod_channels: Option<Vec<u16>>,
    /// Whether the peer may send and receive shared stash frames.
    pub stash_frames: bool,
    #[cfg(feature = "quic")]
    pub ticket: Option<TicketSeat>,
}

/// Admits one QUIC peer up to its greeting; a refusal closes the connection before the stream drops with code 0.
pub(super) fn admit_quic(
    mut socket: PeerStream,
    quic: Option<&QuicHandle>,
    slot: Option<ConnectionSlot>,
    profile: Option<Profile>,
    stop: &StopHandle,
    deadline: Instant,
    catalogue: &Catalogue<'_>,
) -> Option<(PeerStream, Established)> {
    let conn = quic?;
    match establish(&mut socket, conn, slot, profile, stop, deadline, catalogue) {
        Some(established) => Some((socket, established)),
        None => {
            conn.close(ADMISSION_REJECTED_CODE, b"admission closed");
            None
        }
    }
}

/// The GS preface once, then stage A, the native proof and stage B of a ticket, or the Phase 1 paths.
#[cfg(feature = "quic")]
fn establish(
    socket: &mut PeerStream,
    conn: &QuicHandle,
    slot: Option<ConnectionSlot>,
    profile: Option<Profile>,
    stop: &StopHandle,
    deadline: Instant,
    catalogue: &Catalogue<'_>,
) -> Option<Established> {
    let preface = read_preface(socket, conn, deadline.saturating_duration_since(Instant::now())).ok()?;
    if let Some(ticket_gate) = &catalogue.ticket_gate {
        let (gate, profile) = (catalogue.realm_proof.as_deref()?, profile?);
        let Ok(seat) = ticket_gate.stage_a_claim(&preface.ticket) else {
            conn.close(TICKET_REJECTED_CODE, b"ticket refused");
            return None;
        };
        let mut claim = ClaimGuard::new(ticket_gate, seat);
        let mut mod_channels = None;
        let mut stash_frames = profile.shared_stash();
        let negotiated = if let Some(grant) = claim.seat().grant {
            let profile = classic_profile(profile, grant.capabilities);
            stash_frames = profile.shared_stash();
            let Ok(offer) = super::negotiation::classic_manifest(profile, grant.capabilities) else {
                claim.fail(SEAT_ABORT_STAGE_B);
                conn.close(TICKET_REJECTED_CODE, b"ticket refused");
                return None;
            };
            mod_channels = Some(offer.mods.iter().map(|entry| entry.channel_id).collect());
            let identity_ref = claim.seat().identity_ref;
            let proof = (preface.ticket.as_slice(), grant.session_key(), identity_ref);
            gate.authenticate_classic_seat(socket, conn, profile, &offer, proof, stop, deadline).map(|admission| QuicAdmission {
                session_guard: admission.session_guard.holding(slot),
                manifest_digest: crate::realm_proof::canonical_mod_manifest_digest(&crate::mods::active_mod_manifest()),
                ..admission
            })
        } else {
            negotiate_after_preface(socket, conn, gate, profile, slot, stop, deadline)
        };
        let Ok(admission) = negotiated else {
            claim.fail(SEAT_ABORT_PROOF);
            return None;
        };
        if ticket_gate.stage_b_verify(claim.seat(), &admission).is_err() {
            claim.fail(SEAT_ABORT_STAGE_B);
            conn.close(TICKET_REJECTED_CODE, b"ticket refused");
            return None;
        }
        let wide_states = admission.mod_handshake.accepts_wide_states();
        let missile_outcomes = admission.mod_handshake.accepts_missile_outcomes();
        let QuicAdmission { login, session_guard, manifest_digest, .. } = admission;
        return Some(Established {
            login,
            guard: Some(session_guard),
            slot: None,
            wide_states,
            missile_outcomes,
            mod_channels,
            stash_frames,
            ticket: Some(TicketSeat { claim, manifest_digest }),
        });
    }
    if !preface.ticket.is_empty() {
        conn.close(PREFACE_REJECTED_CODE, b"GS preface rejected");
        return None;
    }
    if let Some(gate) = catalogue.realm_proof.as_deref() {
        let admission = negotiate_after_preface(socket, conn, gate, profile?, slot, stop, deadline).ok()?;
        return Some(Established {
            wide_states: admission.mod_handshake.accepts_wide_states(),
            login: admission.login,
            guard: Some(admission.session_guard),
            slot: None,
            missile_outcomes: admission.mod_handshake.accepts_missile_outcomes(),
            mod_channels: None,
            stash_frames: profile.is_some_and(Profile::shared_stash),
            ticket: None,
        });
    }
    let mut wide_states = false;
    let mut missile_outcomes = false;
    if let Some(profile) = profile {
        match super::negotiation::negotiate(socket, profile, stop, deadline) {
            Ok(handshake) => {
                wide_states = handshake.accepts_wide_states();
                missile_outcomes = handshake.accepts_missile_outcomes();
            }
            Err(error) => {
                crate::realm_proof::drain_rejection(socket, &error, deadline);
                return None;
            }
        }
    }
    let stash_frames = profile.is_some_and(Profile::shared_stash);
    Some(Established { login: None, guard: None, slot, wide_states, missile_outcomes, mod_channels: None, stash_frames, ticket: None })
}

/// The node's profile for a 1.14d seat, with the shared stash only if its grant allows `stash-tabs`.
#[cfg(feature = "quic")]
fn classic_profile(profile: Profile, limits: d2_tickets::SeatCapabilities) -> Profile {
    if limits.allows_channel(crate::builtins::stash_tabs::STASH_TABS_NAME) {
        return profile;
    }
    Profile { capabilities: profile.capabilities & !CAP_SHARED_STASH, ..profile }
}

/// Without the `quic` feature no peer is a QUIC peer.
#[cfg(not(feature = "quic"))]
fn establish(
    _socket: &mut PeerStream,
    _conn: &QuicHandle,
    _slot: Option<ConnectionSlot>,
    _profile: Option<Profile>,
    _stop: &StopHandle,
    _deadline: Instant,
    _catalogue: &Catalogue<'_>,
) -> Option<Established> {
    None
}

/// Runs the native realm proof and mod negotiation on a QUIC stream whose preface was already read; the session guard also holds the prefix slot.
#[cfg(feature = "quic")]
pub(super) fn negotiate_after_preface(
    stream: &mut PeerStream,
    conn: &QuicHandle,
    gate: &RealmProofGate,
    profile: Profile,
    slot: Option<ConnectionSlot>,
    stop: &StopHandle,
    deadline: Instant,
) -> io::Result<QuicAdmission> {
    let manifest = super::negotiation::offered_manifest(profile);
    let admission = gate.authenticate_quic(stream, conn, profile, &manifest, stop, deadline)?;
    Ok(QuicAdmission { session_guard: admission.session_guard.holding(slot), ..admission })
}

/// Reads the client's GS preface once, within the lesser of `budget` and the preface deadline; any failure closes the connection.
#[cfg(feature = "quic")]
pub(super) fn read_preface(
    stream: &mut PeerStream,
    conn: &QuicHandle,
    budget: std::time::Duration,
) -> io::Result<d2_transport::preface::GsPreface> {
    use d2_transport::preface::{GsPreface, PREFACE_DEADLINE};

    // The caller decides what the ticket may be, and no preface bytes are ever logged.
    GsPreface::read_from_stream(stream, budget.min(PREFACE_DEADLINE)).inspect_err(|error| {
        let reason: &[u8] = if error.kind() == io::ErrorKind::TimedOut { b"GS preface timed out" } else { b"GS preface rejected" };
        conn.close(PREFACE_REJECTED_CODE, reason);
    })
}

/// Why a ticket, its seat or its take was refused.
#[cfg(feature = "quic")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketReject {
    /// Malformed, badly signed, expired or replayed.
    Invalid,
    /// The ticket names another node, game, incarnation, edition or mode.
    WrongGame,
    /// The negotiated mods are not the ticket's manifest.
    ManifestMismatch,
    /// The proven identity is not the ticket's.
    IdentityMismatch,
    /// The Reign of the Warlock entitlement is missing.
    EntitlementMissing,
    /// The 1.14d client cannot play this character.
    ClassicUnsupported,
    /// The `JoinGame` names another character or game than the ticket's offer.
    WrongCharacter,
    /// The gate is at capacity or its link is down.
    Busy,
    /// The take was not acknowledged within its deadline.
    Timeout,
    /// The seat is lost, revoked or fenced.
    Lost,
}

/// `abort_seat` reason: the native proof or mod negotiation failed after stage A.
#[cfg(feature = "quic")]
pub const SEAT_ABORT_PROOF: u8 = 1;
/// `abort_seat` reason: stage B refused the negotiated manifest, entitlement or identity.
#[cfg(feature = "quic")]
pub const SEAT_ABORT_STAGE_B: u8 = 2;
/// `abort_seat` reason: the `JoinGame` named another character or game than the offer.
#[cfg(feature = "quic")]
pub const SEAT_ABORT_CHARACTER: u8 = 3;
/// `abort_seat` reason: `take_seat` failed or missed its deadline.
#[cfg(feature = "quic")]
pub const SEAT_ABORT_TAKE: u8 = 4;
/// `abort_seat` reason: the connection ended, timed out or the host stopped before the take.
#[cfg(feature = "quic")]
pub const SEAT_ABORT_DISCONNECT: u8 = 5;
/// `abort_seat` reason: a taken seat was dropped before the world attached it.
#[cfg(feature = "quic")]
pub const SEAT_ABORT_UNATTACHED: u8 = 6;

/// A seat the gateway offered and stage A claimed.
#[cfg(feature = "quic")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedSeat {
    pub lease_id: u64,
    pub lease_epoch: u64,
    pub game_uid: u64,
    pub local_game_id: u16,
    pub attempt_id: [u8; 16],
    pub character: String,
    pub account: String,
    pub edition: u8,
    pub hardcore: bool,
    pub ladder: bool,
    pub mod_manifest_sha256: [u8; 32],
    pub identity_ref: [u8; 16],
    /// The signed ticket's developer-menu claim.
    pub dev_menu: bool,
    /// The signed limits of a 1.14d seat; `None` for a D2R client.
    pub grant: Option<SeatGrant>,
}

/// Whether a seat may enter a game of `edition`. The entitlements come from the realm proof alone; a
/// grant has none, but can let a 1.14d player into an edition 3 game without them.
#[cfg(feature = "quic")]
pub fn seat_allows_edition(grant: Option<&SeatGrant>, login: Option<&VerifiedLogin>, edition: u8) -> bool {
    let without_dlc = grant.is_some_and(|grant| grant.capabilities.flags & SEAT_CAP_EDITION3_WITHOUT_DLC != 0);
    let entitlements = login.map_or(0, |login| login.entitlements);
    without_dlc || VerifiedLogin { entitlements, user_hash: [0; 32] }.allows_native_edition(edition)
}

/// A seat whose take the hub acknowledged.
#[cfg(feature = "quic")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseRef {
    pub lease_id: u64,
    pub lease_epoch: u64,
    pub game_uid: u64,
    pub local_game_id: u16,
    pub attempt_id: [u8; 16],
    pub character: String,
    pub account: String,
    pub negotiated_manifest: [u8; 32],
    /// The signed ticket's developer-menu claim, carried from the claimed seat.
    pub dev_menu: bool,
    /// The signed limits of a 1.14d seat, carried from the claimed seat.
    pub grant: Option<SeatGrant>,
}

/// The multi-node ticket seam; every method may block briefly, but `abort_seat` only queues its compensation.
#[cfg(feature = "quic")]
pub trait TicketAdmissionGate: Send + Sync {
    /// Stage A, before `0xED`: verifies and claims the ticket, including its edition and mode against the game.
    fn stage_a_claim(&self, raw_ticket: &[u8]) -> Result<ClaimedSeat, TicketReject>;

    /// Stage B, after `0xED` and before the greeting: the negotiated manifest, entitlement and identity.
    fn stage_b_verify(&self, claim: &ClaimedSeat, admission: &QuicAdmission) -> Result<(), TicketReject>;

    /// Runs once `JoinGame` names the offered character and game: `SeatTake` within its 6 s deadline. `login` is `None`
    /// only for a 1.14d seat.
    fn take_seat(
        &self,
        claim: &ClaimedSeat,
        request: &JoinGame,
        login: Option<&VerifiedLogin>,
        manifest_digest: [u8; 32],
    ) -> Result<LeaseRef, TicketReject>;

    /// Idempotent `SeatAbort` compensation for a claim or take that never reached the world.
    fn abort_seat(&self, lease_id: u64, lease_epoch: u64, attempt_id: [u8; 16], reason: u8);
}

/// Aborts its claimed seat when dropped unless the take succeeded.
#[cfg(feature = "quic")]
pub(super) struct ClaimGuard {
    gate: Arc<dyn TicketAdmissionGate>,
    claim: ClaimedSeat,
    reason: u8,
    armed: bool,
}

#[cfg(feature = "quic")]
impl ClaimGuard {
    fn new(gate: &Arc<dyn TicketAdmissionGate>, claim: ClaimedSeat) -> Self {
        Self { gate: Arc::clone(gate), claim, reason: SEAT_ABORT_DISCONNECT, armed: true }
    }

    fn seat(&self) -> &ClaimedSeat {
        &self.claim
    }

    fn fail(&mut self, reason: u8) {
        self.reason = reason;
    }

    fn into_taken(mut self, lease: LeaseRef) -> TakenLease {
        self.armed = false;
        TakenLease { gate: Arc::clone(&self.gate), lease, armed: true }
    }
}

#[cfg(feature = "quic")]
impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if self.armed {
            self.gate.abort_seat(self.claim.lease_id, self.claim.lease_epoch, self.claim.attempt_id, self.reason);
        }
    }
}

/// A seat that passed stage A and B and waits for its `JoinGame`; dropping it aborts the seat.
#[cfg(feature = "quic")]
pub(super) struct TicketSeat {
    claim: ClaimGuard,
    manifest_digest: [u8; 32],
}

#[cfg(feature = "quic")]
impl TicketSeat {
    /// Checks the `JoinGame` against the offer and takes the seat; any refusal drops the claim, which aborts it.
    pub(super) fn take(
        self,
        request: &JoinGame,
        login: Option<&VerifiedLogin>,
    ) -> Result<TakenLease, TicketReject> {
        let Self { mut claim, manifest_digest } = self;
        let seat = claim.seat();
        if request.game_id != seat.local_game_id || !joins_character(&request.client_name, &seat.character) {
            claim.fail(SEAT_ABORT_CHARACTER);
            return Err(TicketReject::WrongCharacter);
        }
        if login.is_some() == seat.grant.is_some() {
            claim.fail(SEAT_ABORT_STAGE_B);
            return Err(TicketReject::IdentityMismatch);
        }
        match claim.gate.take_seat(seat, request, login, manifest_digest) {
            Ok(lease) => Ok(claim.into_taken(lease)),
            Err(reject) => {
                claim.fail(SEAT_ABORT_TAKE);
                Err(reject)
            }
        }
    }
}

/// The zero-padded `JoinGame` name against the offered character, ASCII case-insensitively.
#[cfg(feature = "quic")]
fn joins_character(client_name: &[u8], character: &str) -> bool {
    let end = client_name.iter().position(|&byte| byte == 0).unwrap_or(client_name.len());
    !character.is_empty() && client_name[..end].eq_ignore_ascii_case(character.as_bytes())
}

/// A taken seat that still aborts if dropped before the world attaches it.
#[cfg(feature = "quic")]
pub struct TakenLease {
    gate: Arc<dyn TicketAdmissionGate>,
    lease: LeaseRef,
    armed: bool,
}

#[cfg(feature = "quic")]
impl TakenLease {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(gate: Arc<dyn TicketAdmissionGate>, lease: LeaseRef) -> Self {
        Self { gate, lease, armed: true }
    }

    pub fn lease(&self) -> &LeaseRef {
        &self.lease
    }

    /// The world attached the seat: disarms the abort and yields the lease for its session.
    pub fn into_attached(mut self) -> LeaseRef {
        self.armed = false;
        self.lease.clone()
    }
}

#[cfg(feature = "quic")]
impl Drop for TakenLease {
    fn drop(&mut self) {
        if self.armed {
            let lease = &self.lease;
            self.gate.abort_seat(lease.lease_id, lease.lease_epoch, lease.attempt_id, SEAT_ABORT_UNATTACHED);
        }
    }
}
