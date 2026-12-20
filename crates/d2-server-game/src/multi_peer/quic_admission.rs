//! Admission of QUIC realm connections: accept, per-prefix slot, GS preface and the native realm proof.

use std::{io, net::SocketAddr, sync::Arc, time::Instant};

use d2_gs::d2r::Profile;
use d2_transport::{PeerListener, PeerStream};

use crate::{
    host::StopHandle,
    realm_proof::{ActiveSessionGuard, ConnectionCaps, ConnectionSlot, RealmProofGate, VerifiedLogin},
};

/// Closes a connection whose GS preface was invalid, oversize, malformed or late (`"PREF"`).
pub const PREFACE_REJECTED_CODE: u32 = 0x5052_4546;
/// Closes a connection whose admission ended without a session (`"ADMT"`).
pub const ADMISSION_REJECTED_CODE: u32 = 0x4144_4D54;
/// Closes a connection from a source prefix that already holds its cap (`"CAPS"`).
pub const CONNECTION_CAP_CODE: u32 = 0x4341_5053;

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

/// Authenticates one QUIC peer: the GS preface under its own deadline, then the native realm proof.
pub(super) fn negotiate(
    stream: &mut PeerStream,
    quic: Option<&QuicHandle>,
    gate: &RealmProofGate,
    profile: Profile,
    slot: Option<ConnectionSlot>,
    stop: &StopHandle,
    deadline: Instant,
) -> io::Result<(VerifiedLogin, ActiveSessionGuard)> {
    #[cfg(feature = "quic")]
    if let Some(conn) = quic {
        read_preface(stream, conn, deadline.saturating_duration_since(Instant::now()))?;
        let manifest = crate::mods::active_mod_manifest();
        let (login, guard) = gate.authenticate_quic(stream, conn, profile, &manifest, stop, deadline)?;
        return Ok((login, guard.holding(slot)));
    }
    let _ = (stream, quic, gate, profile, slot, stop, deadline);
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "QUIC admission needs a QUIC connection"))
}

/// Reads the client's GS preface within the lesser of `budget` and the preface deadline; any failure closes the connection.
#[cfg(feature = "quic")]
pub(super) fn read_preface(stream: &mut PeerStream, conn: &QuicHandle, budget: std::time::Duration) -> io::Result<()> {
    use d2_transport::preface::{GsPreface, PREFACE_DEADLINE};

    // Phase 1 requires an empty ticket and never logs preface bytes.
    let result = GsPreface::read_from_stream(stream, budget.min(PREFACE_DEADLINE)).and_then(|preface| {
        if !preface.ticket.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Phase 1 GS preface requires an empty ticket",
            ));
        }
        Ok(())
    });
    result.inspect_err(|error| {
        let reason: &[u8] = if error.kind() == io::ErrorKind::TimedOut { b"GS preface timed out" } else { b"GS preface rejected" };
        conn.close(PREFACE_REJECTED_CODE, reason);
    })
}

/// No-op stub without the `quic` feature.
#[cfg(not(feature = "quic"))]
pub(super) fn read_preface(_stream: &mut PeerStream, _conn: &QuicHandle, _budget: std::time::Duration) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "QUIC feature disabled"))
}
