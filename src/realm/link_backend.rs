//! The node side of the `d2-node/1` multi-node realm link: a sans-IO core (`fsm`, `groups`, `tickets`) plus its QUIC driver.

#![allow(dead_code)] // wired into `realm.rs` and `main.rs` by the next lane

mod fsm;
mod groups;
mod tickets;
mod transport;

#[cfg(test)]
pub(in crate::realm) mod live_tests;
#[cfg(test)]
mod tests;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use d2_link::control::{
    ControlFrame, CreateGameRequest, GameOpen, LinkEvent, REQUEST_KIND_CREATE_GAME, RpcBody,
};
use d2_link::streams::SaveReason;
use d2_transport::format_fingerprint_hex;
use d2_transport::quic::Identity;

#[allow(unused_imports)] // the public surface for the next lane
pub(crate) use fsm::{
    EXIT_CODE_VERSION_REFUSED, ExitReason, GameAbortReason, IdSource, LinkConfig, LinkSignal,
    LinkState, RandomIds, SeatLostReason, SeatOutcome,
};
#[allow(unused_imports)]
pub(crate) use groups::{GameError, GameView, SeatImage, SeatView};
#[allow(unused_imports)]
pub(crate) use tickets::{
    ClaimGrant, ClaimHandle, ClaimStatus, SeatError, StageBError, TakeStatus, TargetGame,
    TicketReject, abort_reason,
};
pub(crate) use transport::LinkTarget;

use super::backend::{
    LoadedCharacter, LoadedStash, PairSaveOutcome, RealmBackend, SaveOutcome, SojCursor, SojSale,
    SojScope,
};
use transport::{LinkRuntime, Shared};

/// `LinkEvent.kind` of an opaque realm event packet.
pub(crate) const EVENT_KIND_REALM_PACKET: u16 = 0;
/// `RpcBody.kind` of an opaque realm request or reply packet; its `request_id` is the packet's sequence number.
pub(crate) const RPC_KIND_REALM_PACKET: u16 = 0;

const MAX_EVENTS_FRAME_BYTES: usize = 48 * 1024;
const MAX_REPLY_BYTES: usize = 60_000;

/// Why admission of a presented ticket failed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AdmissionError {
    Rejected(TicketReject),
    /// The hub (or a link loss, fence or timeout) ended the admission.
    Lost(Option<SeatOutcome>),
    Seat(SeatError),
    TimedOut,
}

/// The hub's answer to a Stone of Jordan enroll or poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SojAnswer {
    pub game_uid: u64,
    pub seq: u64,
    pub sold_total: u64,
    pub spawned: bool,
}

/// A handle on the running node link; clones share it.
#[derive(Clone)]
pub(crate) struct LinkBackend {
    runtime: Arc<LinkRuntime>,
}

impl LinkBackend {
    /// Starts the link: it dials the hub at once and keeps redialing until it exits with one of the process exit codes.
    pub(crate) fn start(cfg: LinkConfig, target: LinkTarget) -> io::Result<Self> {
        Self::start_with_ids(cfg, target, Box::new(RandomIds))
    }

    pub(crate) fn start_with_ids(
        cfg: LinkConfig,
        target: LinkTarget,
        ids: Box<dyn IdSource>,
    ) -> io::Result<Self> {
        Ok(Self {
            runtime: Arc::new(LinkRuntime::start(cfg, target, ids)?),
        })
    }

    fn shared(&self) -> &Shared {
        &self.runtime.shared
    }

    // ---- link state ----

    /// Checked before every world tick, admission step and hub-mutating send.
    pub(crate) fn fence_guard(&self) -> bool {
        self.shared().lock().fence_guard()
    }

    pub(crate) fn state(&self) -> LinkState {
        self.shared().lock().state()
    }

    /// `Some(code)` once the process must exit: 75 superseded, 76 fresh hello expired, 78 version refused.
    pub(crate) fn exit_reason(&self) -> Option<ExitReason> {
        self.shared().lock().exit_reason().cloned()
    }

    /// The link's round-trip time (`ALPN_PING` is not served on the node port).
    pub(crate) fn rtt(&self) -> Option<Duration> {
        self.shared().rtt()
    }

    /// Everything the worlds must act on, in order: aborted games, fences, released and lost seats, exits.
    pub(crate) fn poll_signals(&self) -> Vec<LinkSignal> {
        self.shared().take_signals()
    }

    /// Blocks until a signal is available or `timeout` passes.
    pub(crate) fn wait_signals(&self, timeout: Duration) -> Vec<LinkSignal> {
        self.shared().wait_signals(timeout)
    }

    pub(crate) fn set_endpoint(&self, endpoint: d2_realm::GsEndpoint) {
        self.shared().with_core(|core| core.set_endpoint(endpoint));
    }

    /// Asks the hub for a clean goodbye before shutdown.
    pub(crate) fn goodbye(&self, reason: u8) {
        self.shared().with_core(|core| core.begin_goodbye(reason));
    }

    // ---- games and the save-group barrier ----

    pub(crate) fn open_game(
        &self,
        open: GameOpen,
        password_digest: [u8; 32],
    ) -> Result<(), GameError> {
        self.shared()
            .with_core(|core| core.open_game(open, password_digest))
    }

    pub(crate) fn close_game(&self, game_uid: u64) -> Result<(), GameError> {
        self.shared().with_core(|core| core.close_game(game_uid))
    }

    pub(crate) fn attach_seat(
        &self,
        game_uid: u64,
        lease_id: u64,
        lease_epoch: u64,
    ) -> Result<u64, GameError> {
        self.shared()
            .with_core(|core| core.attach_seat(game_uid, lease_id, lease_epoch))
    }

    pub(crate) fn capture(
        &self,
        game_uid: u64,
        reason: SaveReason,
        images: Vec<SeatImage>,
    ) -> Result<[u8; 16], GameError> {
        self.shared()
            .with_core(|core| core.capture(game_uid, reason, images))
    }

    pub(crate) fn depart_seat(
        &self,
        game_uid: u64,
        lease_id: u64,
        reason: SaveReason,
        images: Vec<SeatImage>,
    ) -> Result<[u8; 16], GameError> {
        self.shared()
            .with_core(|core| core.depart_seat(game_uid, lease_id, reason, images))
    }

    pub(crate) fn capture_failed(&self, game_uid: u64) {
        self.shared()
            .with_core(|core| core.capture_failed(game_uid));
    }

    pub(crate) fn game_view(&self, game_uid: u64) -> Option<GameView> {
        self.shared().lock().game_view(game_uid)
    }

    /// Waits until every queued save group resolved; false when `timeout` passed first.
    pub(crate) fn wait_saves_drained(&self, timeout: Duration) -> bool {
        self.shared()
            .wait_for(timeout, |core| (!core.has_unresolved_saves()).then_some(()))
            .is_some()
    }

    /// Whether any save group is still unsent or waiting for its hub receipt.
    pub(crate) fn has_unresolved_saves(&self) -> bool {
        self.shared().lock().has_unresolved_saves()
    }

    /// The world gives `game_uid` up (a failed departure capture or rollback): the hub is told and queued saves are discarded.
    pub(crate) fn abort_game(&self, game_uid: u64, reason: &str) -> bool {
        self.shared()
            .with_core(|core| core.abort_game_local(game_uid, reason.to_owned()))
    }

    // ---- tickets, claims, takes ----

    /// Stage A and `SeatClaim`, then waits up to `timeout` for the hub's `SeatClaimAck`.
    pub(crate) fn claim_ticket(
        &self,
        raw_ticket: &[u8],
        target: TargetGame,
        timeout: Duration,
    ) -> Result<ClaimGrant, AdmissionError> {
        let handle = self
            .shared()
            .with_core(|core| core.claim_ticket(raw_ticket, target))
            .map_err(AdmissionError::Rejected)?;
        let answer = self
            .shared()
            .wait_for(timeout, |core| match core.claim_status(&handle) {
                ClaimStatus::Pending => None,
                ClaimStatus::Admitting(grant) => Some(Ok(grant)),
                ClaimStatus::Failed(outcome) => Some(Err(AdmissionError::Lost(outcome))),
            });
        match answer {
            Some(answer) => answer,
            None => {
                let _ = self.abort_seat(
                    handle.lease_id,
                    handle.lease_epoch,
                    handle.attempt_id,
                    abort_reason::TIMEOUT,
                );
                Err(AdmissionError::TimedOut)
            }
        }
    }

    pub(crate) fn verify_stage_b(
        &self,
        lease_id: u64,
        lease_epoch: u64,
        manifest_digest: [u8; 32],
        user_hash: [u8; 32],
        entitlements: u32,
        required_entitlements: u32,
    ) -> Result<(), StageBError> {
        self.shared().with_core(|core| {
            core.verify_stage_b(
                lease_id,
                lease_epoch,
                manifest_digest,
                user_hash,
                entitlements,
                required_entitlements,
            )
        })
    }

    /// Sends `SeatTake` and waits for the hub's ack within the 6 s take-ack deadline; a miss aborts the seat.
    pub(crate) fn take_seat(
        &self,
        lease_id: u64,
        lease_epoch: u64,
        user_hash: [u8; 32],
        entitlements: u32,
        negotiated_manifest: [u8; 32],
    ) -> Result<(), AdmissionError> {
        self.shared()
            .with_core(|core| {
                core.take_seat(
                    lease_id,
                    lease_epoch,
                    user_hash,
                    entitlements,
                    negotiated_manifest,
                )
            })
            .map_err(AdmissionError::Seat)?;
        let wait = Duration::from_millis(u64::from(d2_link::TAKE_ACK_DEADLINE_MS));
        let answer =
            self.shared()
                .wait_for(wait, |core| match core.take_status(lease_id, lease_epoch) {
                    TakeStatus::Pending => None,
                    TakeStatus::Active => Some(Ok(())),
                    TakeStatus::Failed(Some(SeatOutcome::TimedOut)) => {
                        Some(Err(AdmissionError::TimedOut))
                    }
                    TakeStatus::Failed(outcome) => Some(Err(AdmissionError::Lost(outcome))),
                });
        answer.unwrap_or(Err(AdmissionError::TimedOut))
    }

    pub(crate) fn abort_seat(
        &self,
        lease_id: u64,
        lease_epoch: u64,
        attempt_id: [u8; 16],
        reason: u8,
    ) -> Result<(), SeatError> {
        self.shared()
            .with_core(|core| core.abort_seat(lease_id, lease_epoch, attempt_id, reason))
    }

    /// A copy of the hub's seat record for the admission in progress, from which the world builds the seat.
    pub(crate) fn admission_seat(&self, account: &str, character: &str) -> Option<d2_link::SeatRecord> {
        self.shared().lock().admission_record(account, character).cloned()
    }

    // ---- requests, Stone of Jordan ----

    /// The next queued hub request of any kind.
    pub(crate) fn pop_link_request(&self) -> Option<RpcBody> {
        self.shared().lock().requests.pop_front()
    }

    /// The next queued `CreateGame` request and its payload.
    pub(crate) fn pop_create_game(&self) -> Option<(u64, io::Result<CreateGameRequest>)> {
        let mut core = self.shared().lock();
        let at = core
            .requests
            .iter()
            .position(|r| r.kind == REQUEST_KIND_CREATE_GAME)?;
        let body = core.requests.remove(at)?;
        let parsed = CreateGameRequest::decode_payload(&body.payload)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()));
        Some((body.request_id, parsed))
    }

    pub(crate) fn put_link_reply(
        &self,
        request_id: u64,
        kind: u16,
        payload: Vec<u8>,
    ) -> io::Result<()> {
        if payload.len() > MAX_REPLY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reply exceeds a control frame",
            ));
        }
        self.send_frame(ControlFrame::Reply(RpcBody {
            request_id,
            kind,
            payload,
        }))
    }

    pub(crate) fn soj_enroll_game(
        &self,
        lease_id: u64,
        lease_epoch: u64,
        game_uid: u64,
        count: u32,
        timeout: Duration,
    ) -> io::Result<SojAnswer> {
        self.send_frame(ControlFrame::SojEnroll {
            lease_id,
            lease_epoch,
            game_uid,
            count,
        })?;
        self.wait_soj(game_uid, timeout)
    }

    pub(crate) fn soj_poll_game(
        &self,
        game_uid: u64,
        since_seq: u64,
        timeout: Duration,
    ) -> io::Result<SojAnswer> {
        self.send_frame(ControlFrame::SojPoll {
            game_uid,
            since_seq,
        })?;
        self.wait_soj(game_uid, timeout)
    }

    fn wait_soj(&self, game_uid: u64, timeout: Duration) -> io::Result<SojAnswer> {
        let answer = self.shared().wait_for(timeout, |core| {
            let at = core.soj_answers.iter().position(
                |f| matches!(f, ControlFrame::SojAnswer { game_uid: g, .. } if *g == game_uid),
            )?;
            core.soj_answers.remove(at)
        });
        match answer {
            Some(ControlFrame::SojAnswer {
                game_uid,
                seq,
                sold_total,
                spawned,
            }) => Ok(SojAnswer {
                game_uid,
                seq,
                sold_total,
                spawned,
            }),
            _ => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "no Stone of Jordan answer from the hub",
            )),
        }
    }

    /// Sends `frame` on the welcomed control stream; refused while fenced or unlinked.
    fn send_frame(&self, frame: ControlFrame) -> io::Result<()> {
        self.shared().with_core(|core| {
            if !core.fence_guard() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the link is fenced",
                ));
            }
            if core.send(frame) {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "the hub link is down",
                ))
            }
        })
    }
}

fn unsupported(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{what} is not available over the node link; saves go through whole-game groups"),
    )
}

impl RealmBackend for LinkBackend {
    /// The link heartbeat carries games and seats itself; this only keeps the published endpoint current.
    fn publish_heartbeat(
        &mut self,
        gsid: u32,
        _heartbeat: &[u8],
        endpoint: Option<&[u8]>,
    ) -> io::Result<()> {
        if gsid != self.shared().lock().cfg.gsid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "heartbeat for another game server id",
            ));
        }
        if let Some(bytes) = endpoint {
            let endpoint = d2_realm::decode_gs_endpoint(bytes)?;
            self.set_endpoint(endpoint);
        }
        Ok(())
    }

    /// The next hub request that is not a `CreateGame`; its `request_id` is the realm sequence number.
    fn pop_request(&mut self, _gsid: u32) -> io::Result<Option<Vec<u8>>> {
        let mut core = self.shared().lock();
        let Some(at) = core
            .requests
            .iter()
            .position(|r| r.kind != REQUEST_KIND_CREATE_GAME)
        else {
            return Ok(None);
        };
        Ok(core.requests.remove(at).map(|body| body.payload))
    }

    fn put_reply(&mut self, seq: u32, packet: &[u8]) -> io::Result<()> {
        self.put_link_reply(u64::from(seq), RPC_KIND_REALM_PACKET, packet.to_vec())
    }

    fn push_events(&mut self, packets: &[&[u8]]) -> io::Result<()> {
        let mut batch: Vec<LinkEvent> = Vec::new();
        let mut bytes = 0usize;
        for packet in packets {
            if packet.len() > MAX_EVENTS_FRAME_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "event packet exceeds a control frame",
                ));
            }
            if bytes + packet.len() > MAX_EVENTS_FRAME_BYTES {
                self.send_frame(ControlFrame::Events {
                    events: std::mem::take(&mut batch),
                })?;
                bytes = 0;
            }
            bytes += packet.len() + 8;
            batch.push(LinkEvent {
                kind: EVENT_KIND_REALM_PACKET,
                payload: packet.to_vec(),
            });
        }
        if batch.is_empty() {
            Ok(())
        } else {
            self.send_frame(ControlFrame::Events { events: batch })
        }
    }

    fn put_account_entitlements(&mut self, account: &[u8], entitlements: u32) -> io::Result<()> {
        let account = std::str::from_utf8(account)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "account is not text"))?;
        let (lease_id, lease_epoch) =
            self.shared()
                .lock()
                .lease_of_account(account)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "no admitted seat for the account")
                })?;
        self.send_frame(ControlFrame::Entitlements {
            lease_id,
            lease_epoch,
            bits: entitlements,
        })
    }

    /// The image the hub offered for the admission in progress, not a store read.
    fn load_character(
        &mut self,
        account: &[u8],
        character: &[u8],
    ) -> io::Result<Option<LoadedCharacter>> {
        let (Ok(account), Ok(character)) =
            (std::str::from_utf8(account), std::str::from_utf8(character))
        else {
            return Ok(None);
        };
        let core = self.shared().lock();
        Ok(core
            .admission_record(account, character)
            .map(|record| LoadedCharacter {
                version: record.char_rev,
                bytes: record.char_image.clone(),
            }))
    }

    fn load_pair(
        &mut self,
        account: &[u8],
        character: &[u8],
        revision: u64,
        original: &[u8],
    ) -> io::Result<Option<LoadedStash>> {
        let (Ok(account), Ok(character)) =
            (std::str::from_utf8(account), std::str::from_utf8(character))
        else {
            return Ok(None);
        };
        let core = self.shared().lock();
        let Some(record) = core.admission_record(account, character) else {
            return Ok(None);
        };
        if record.char_rev != revision || record.char_image != original {
            return Ok(None);
        }
        Ok(Some(match &record.stash {
            Some((version, _, bytes)) => LoadedStash {
                version: *version,
                bytes: bytes.clone(),
            },
            None => LoadedStash {
                version: 0,
                bytes: Vec::new(),
            },
        }))
    }

    fn save_character(
        &mut self,
        _: &[u8],
        _: &[u8],
        _: u64,
        _: &[u8],
        _: &[u8],
    ) -> io::Result<SaveOutcome> {
        Err(unsupported("a per-seat character save"))
    }

    fn save_character_with_soj(
        &mut self,
        _: &[u8],
        _: &[u8],
        _: u64,
        _: &[u8],
        _: &[u8],
        _: SojScope,
        _: SojSale,
    ) -> io::Result<SaveOutcome> {
        Err(unsupported("a per-seat character save with a sale"))
    }

    fn save_pair(
        &mut self,
        _: &[u8],
        _: &[u8],
        _: u64,
        _: &[u8],
        _: &[u8],
        _: &LoadedStash,
        _: &[u8],
        _: Option<(SojScope, SojSale)>,
    ) -> io::Result<PairSaveOutcome> {
        Err(unsupported("a per-seat pair save"))
    }

    /// The hub keys the ledger by game; use [`LinkBackend::soj_enroll_game`].
    fn soj_enroll(&mut self, _: SojScope) -> io::Result<SojCursor> {
        Err(unsupported("a scope-keyed Stone of Jordan enroll"))
    }

    fn soj_poll(&mut self, _: SojScope, _: SojCursor) -> io::Result<Vec<SojCursor>> {
        Err(unsupported("a scope-keyed Stone of Jordan poll"))
    }
}

/// The hex SHA-256 of the node's certificate, for `d2-server node-identity --print-fp`; creates the identity if absent.
pub(crate) fn node_identity_fingerprint(identity_base: &Path) -> io::Result<String> {
    let with_suffix = |suffix: &str| {
        let mut path = identity_base.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    };
    let identity = Identity::load_or_create(&with_suffix(".crt"), &with_suffix(".key"))?;
    Ok(format_fingerprint_hex(&identity.fingerprint()))
}
