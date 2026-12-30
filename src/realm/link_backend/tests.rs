//! Deterministic tests of the link core on a virtual fence clock against a scripted hub.

use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::Arc;
use std::time::Duration;

use d2_link::control::{
    ClassicSeatOffer, ControlFrame, EDITION_MASK_CLASSIC_SEATS, GameOpen, Heartbeat, HeartbeatAck, HeartbeatSeat, HeartbeatVerdict,
    HeartbeatVerdictKind, Hello, LocalSeatState, PunchHint, Refused, SaveOutcome, SaveReceipt,
    SaveRejectReason, SeatClaimVerdict, SeatEnd, SeatEndReason, SeatOffer, SeatTakeVerdict, Welcome, WelcomeVerdict,
    WelcomeVerdictKind,
};
use d2_link::streams::SaveReason;
use d2_link::{
    AUDIT_GENESIS_HASH, AuditChainVerifier, AuditEvent, AuditEventKind, JournalRecord,
    MAX_AUDIT_CHARACTER_LEN, MAX_AUDIT_DETAIL_LEN, SaveGroup, SeatRecord, VirtualFenceClock,
    ZERO_GROUP_ID,
};
use d2_realm::GsEndpoint;
use d2_tickets::{
    KeyState, Principal, SEAT_CAP_CLASSIC_114D, SeatCapabilities, SeatGrant, SeatProofKind, SeatTicketBody, SessionKey, PublicKeyEntry, SigningKeyPair, TICKET_TTL_MS, TicketBody, TicketError,
    encode_character_name, encode_node_id, identity_ref_from_user_hash, nonce_hash,
};
use sha2::{Digest, Sha256};

use super::fsm::{
    CODE_LPRO, CODE_LREV, CODE_LSUP, Effect, ExitReason, GameAbortReason, IdSource, LinkConfig,
    LinkCore, LinkSignal, LinkState, MAX_JOURNAL_QUEUE, SeatLostReason, SeatOutcome,
    format_refusal_code, is_public_reflexive_addr,
};
use super::groups::{GameError, SeatImage};
use super::tickets::{
    ClaimStatus, SeatIdentity, StageBError, TakeStatus, TargetGame, TicketReject, abort_reason,
};
use super::transport::{MAX_CONCURRENT_PUNCHES, PunchLimiter};

const WALL0: u64 = 1_700_000_000_000;
const CERT: [u8; 32] = [0x22; 32];
const MANIFEST: [u8; 32] = [0x33; 32];
const USER_HASH: [u8; 32] = [0x55; 32];

pub(super) fn owner(user_hash: [u8; 32], entitlements: u32) -> SeatIdentity {
    SeatIdentity::Owner { user_hash, entitlements }
}
const INCARNATION: [u8; 16] = [0x44; 16];
const GAME: u64 = 100;
const OTHER_GAME: u64 = 200;

struct SeqIds(u64);

impl SeqIds {
    fn next(&mut self, tag: u8) -> [u8; 16] {
        self.0 += 1;
        let mut id = [tag; 16];
        id[8..].copy_from_slice(&self.0.to_le_bytes());
        id
    }
}

impl IdSource for SeqIds {
    fn hello_nonce(&mut self) -> [u8; 16] {
        self.next(0xA0)
    }
    fn group_id(&mut self) -> [u8; 16] {
        self.next(0xB0)
    }
    fn attempt_id(&mut self) -> [u8; 16] {
        self.next(0xC0)
    }
}

fn endpoint() -> GsEndpoint {
    GsEndpoint {
        player_hosted: false,
        candidates: vec!["127.0.0.1:4000".parse().unwrap()],
        node_cert_sha256: CERT,
    }
}

fn signer(key_id: u8) -> SigningKeyPair {
    SigningKeyPair::from_seed(key_id, &[key_id; 32])
}

fn key_entry(key_id: u8, state: KeyState) -> PublicKeyEntry {
    signer(key_id).public_entry(state)
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Everything the core asked for during one step.
struct Fx(Vec<Effect>);

impl Fx {
    fn frames(&self) -> Vec<&ControlFrame> {
        self.0
            .iter()
            .filter_map(|e| {
                if let Effect::Send { frame, .. } = e {
                    Some(frame)
                } else {
                    None
                }
            })
            .collect()
    }
    fn heartbeats(&self) -> Vec<&Heartbeat> {
        self.frames()
            .into_iter()
            .filter_map(|f| {
                if let ControlFrame::Heartbeat(h) = f {
                    Some(h)
                } else {
                    None
                }
            })
            .collect()
    }
    fn groups(&self) -> Vec<Arc<SaveGroup>> {
        self.0
            .iter()
            .filter_map(|e| {
                if let Effect::SendGroup { group, .. } = e {
                    Some(Arc::clone(group))
                } else {
                    None
                }
            })
            .collect()
    }
    fn journals(&self) -> Vec<(u64, u64, Arc<[u8]>)> {
        self.0
            .iter()
            .filter_map(|e| {
                if let Effect::SendJournal {
                    conn_id,
                    seq,
                    bytes,
                } = e
                {
                    Some((*conn_id, *seq, Arc::clone(bytes)))
                } else {
                    None
                }
            })
            .collect()
    }
    fn punches(&self) -> Vec<(SocketAddr, [u8; 32], Duration)> {
        self.0
            .iter()
            .filter_map(|e| {
                if let Effect::Punch {
                    peer,
                    ticket_nonce_hash,
                    initial_delay,
                } = e
                {
                    Some((*peer, *ticket_nonce_hash, *initial_delay))
                } else {
                    None
                }
            })
            .collect()
    }
    fn signals(&self) -> Vec<&LinkSignal> {
        self.0
            .iter()
            .filter_map(|e| {
                if let Effect::Signal(s) = e {
                    Some(s)
                } else {
                    None
                }
            })
            .collect()
    }
    fn dials(&self) -> usize {
        self.0
            .iter()
            .filter(|e| matches!(e, Effect::Dial { .. }))
            .count()
    }
    fn closes(&self) -> usize {
        self.0
            .iter()
            .filter(|e| matches!(e, Effect::Close { .. }))
            .count()
    }
    fn has_frame(&self, pred: impl Fn(&ControlFrame) -> bool) -> bool {
        self.frames().into_iter().any(pred)
    }
    fn aborted_games(&self) -> Vec<(u64, GameAbortReason)> {
        self.signals()
            .into_iter()
            .filter_map(|s| match s {
                LinkSignal::GameAborted {
                    game_uid, reason, ..
                } => Some((*game_uid, reason.clone())),
                _ => None,
            })
            .collect()
    }
}

struct Rig {
    core: LinkCore<VirtualFenceClock>,
    clock: VirtualFenceClock,
    next_gen: u64,
}

impl Rig {
    fn new() -> Self {
        Self::with(false)
    }

    fn with(local_hub: bool) -> Self {
        Self::with_editions(local_hub, 0b11)
    }

    fn with_editions(local_hub: bool, edition_mask: u16) -> Self {
        let clock = VirtualFenceClock::new(1_000);
        let wall_clock = clock.clone();
        let wall = Arc::new(move || {
            use d2_link::FenceClock;
            WALL0 + wall_clock.now_ms()
        });
        let cfg = LinkConfig {
            node_id: "node-a".into(),
            build: "test".into(),
            protocol: 1,
            data_hash: [1; 32],
            manifest: MANIFEST,
            edition_mask,
            max_seats: 8,
            endpoint: endpoint(),
            boot_id: [9; 16],
            gsid: 7,
            local_hub,
        };
        let core = LinkCore::new(clock.clone(), wall, Box::new(SeqIds(0)), cfg).unwrap();
        Self {
            core,
            clock,
            next_gen: 1,
        }
    }

    fn now(&self) -> u64 {
        self.core.now_ms()
    }

    fn fx(&mut self) -> Fx {
        Fx(self.core.take_effects())
    }

    fn advance(&mut self, ms: u64) -> Fx {
        self.clock.advance_ms(ms);
        self.core.tick();
        self.fx()
    }

    fn recv(&mut self, conn: u64, frame: ControlFrame) -> Fx {
        self.core.on_frame(conn, frame);
        self.fx()
    }

    /// Ticks until the core dials, completes the dial and returns the connection and its `Hello`.
    fn dial(&mut self) -> (u64, Hello) {
        self.core.tick();
        let fx = self.fx();
        let conn =
            fx.0.iter()
                .find_map(|e| {
                    if let Effect::Dial { conn_id, .. } = e {
                        Some(*conn_id)
                    } else {
                        None
                    }
                })
                .expect("a dial");
        self.core.on_connected(conn);
        let fx = self.fx();
        let hello = fx
            .frames()
            .into_iter()
            .find_map(|f| {
                if let ControlFrame::Hello(h) = f {
                    Some(h.clone())
                } else {
                    None
                }
            })
            .expect("a hello");
        (conn, hello)
    }

    fn welcome_frame(
        &mut self,
        hello: &Hello,
        gen_: u64,
        verdicts: Vec<WelcomeVerdict>,
    ) -> ControlFrame {
        ControlFrame::Welcome(Welcome {
            hello_nonce: hello.hello_nonce,
            attempt_no: hello.attempt_no,
            gen_,
            incarnation: INCARNATION,
            hub_unix_ms: WALL0 + self.now(),
            heartbeat_ms: 2_000,
            ttl_ms: 30_000,
            margin_ms: 5_000,
            keys: vec![key_entry(1, KeyState::Active)],
            verdicts,
            observed_addr: None,
        })
    }

    fn kept(hello: &Hello) -> Vec<WelcomeVerdict> {
        hello
            .held
            .iter()
            .map(|h| WelcomeVerdict {
                lease_id: h.lease_id,
                verdict: WelcomeVerdictKind::Kept,
            })
            .collect()
    }

    /// Welcomes `hello` with the next generation, keeping every held lease.
    fn welcome(&mut self, conn: u64, hello: &Hello) -> Fx {
        let gen_ = self.next_gen;
        self.next_gen += 1;
        let frame = self.welcome_frame(hello, gen_, Self::kept(hello));
        self.recv(conn, frame)
    }

    fn ack_frame(
        &self,
        hb: &Heartbeat,
        verdict: impl Fn(&HeartbeatSeat) -> HeartbeatVerdictKind,
    ) -> ControlFrame {
        ControlFrame::HeartbeatAck(HeartbeatAck {
            hb_seq: hb.hb_seq,
            hub_unix_ms: WALL0 + self.now(),
            granted_ttl_ms: 30_000,
            verdicts: hb
                .seats
                .iter()
                .map(|s| HeartbeatVerdict {
                    lease_id: s.lease_id,
                    verdict: verdict(s),
                })
                .collect(),
            observed_addr: None,
        })
    }

    /// Acks every heartbeat in `fx` as renewed (or active/admitting for taking seats).
    fn ack(&mut self, conn: u64, fx: &Fx) -> Fx {
        let mut out = Vec::new();
        for hb in fx.heartbeats() {
            let frame = self.ack_frame(hb, |_| HeartbeatVerdictKind::Renewed);
            out.extend(self.recv(conn, frame).0);
        }
        Fx(out)
    }

    /// Dials, welcomes and acks the first heartbeat: the node is linked and unfenced.
    fn link_up(&mut self) -> u64 {
        let (conn, hello) = self.dial();
        let fx = self.welcome(conn, &hello);
        self.ack(conn, &fx);
        assert!(self.core.fence_guard());
        conn
    }

    /// Plays the hub for `total` ms: completes dials with a welcome and acks heartbeats; receipts are left to the test.
    fn run(&mut self, total: u64, step: u64) -> Fx {
        let mut all = Vec::new();
        let mut left = total;
        while left > 0 {
            let s = step.min(left);
            left -= s;
            self.clock.advance_ms(s);
            self.core.tick();
            loop {
                let fx = self.core.take_effects();
                if fx.is_empty() {
                    break;
                }
                for effect in &fx {
                    match effect {
                        Effect::Dial { conn_id, .. } => self.core.on_connected(*conn_id),
                        Effect::Send {
                            conn_id,
                            frame: ControlFrame::Hello(h),
                        } => {
                            let gen_ = self.next_gen;
                            self.next_gen += 1;
                            let frame = self.welcome_frame(h, gen_, Self::kept(h));
                            self.core.on_frame(*conn_id, frame);
                        }
                        Effect::Send {
                            conn_id,
                            frame: ControlFrame::Heartbeat(hb),
                        } => {
                            let frame = self.ack_frame(hb, |_| HeartbeatVerdictKind::Renewed);
                            self.core.on_frame(*conn_id, frame);
                        }
                        _ => {}
                    }
                }
                all.extend(fx);
            }
        }
        Fx(all)
    }

    fn game_open(uid: u64, local_id: u16) -> GameOpen {
        GameOpen {
            game_uid: uid,
            local_id,
            mgen: 0,
            name: format!("game{uid}"),
            difficulty: 0,
            game_flags: 1,
            creator_level: 1,
            level_difference: 0,
            max_players: 8,
        }
    }

    fn open(&mut self, uid: u64, local_id: u16) {
        self.core
            .open_game(Self::game_open(uid, local_id), [0; 32])
            .unwrap();
        self.fx();
    }

    fn target(game_uid: u64) -> TargetGame {
        TargetGame {
            game_uid,
            edition: 1,
            hardcore: false,
            ladder: false,
        }
    }

    /// Delivers a seat offer and its record; returns the ticket for it.
    fn offer(&mut self, conn: u64, game_uid: u64, lease: u64, key_id: u8, stash: bool) -> Vec<u8> {
        self.offer_with_dev_menu(conn, game_uid, lease, key_id, stash, false)
    }

    /// Like `offer`, signing the ticket with the given developer-menu claim.
    fn offer_with_dev_menu(&mut self, conn: u64, game_uid: u64, lease: u64, key_id: u8, stash: bool, dev_menu: bool) -> Vec<u8> {
        let (body, offer, record) = self.offer_parts(game_uid, lease, stash, dev_menu);
        let ticket = signer(key_id).sign(&body).unwrap().to_vec();
        let fx = self.recv(conn, ControlFrame::SeatOffer(offer));
        assert!(fx.frames().is_empty(), "the offer waits for its record");
        self.core.on_seat_record(conn, record);
        let fx = self.fx();
        assert!(fx.has_frame(|f| matches!(f, ControlFrame::SeatOfferAck { ok: true, .. })));
        ticket
    }

    /// The ticket, the offer and the record of one seat.
    fn offer_parts(&self, game_uid: u64, lease: u64, stash: bool, dev_menu: bool) -> (TicketBody, SeatOffer, SeatRecord) {
        let hub_now = WALL0 + self.now();
        let nonce = [lease as u8; 16];
        let identity_ref = identity_ref_from_user_hash(&USER_HASH);
        let account_ref = [lease as u8; 16];
        let body = TicketBody {
            hardcore: false,
            ladder: false,
            edition: 1,
            issued_ms: hub_now,
            ttl_ms: TICKET_TTL_MS,
            nonce,
            lease_id: lease,
            lease_epoch: 1,
            node_id: encode_node_id("node-a").unwrap(),
            node_cert_sha256: CERT,
            gsid: 7,
            game_uid,
            request_id: 5,
            account_ref,
            character: encode_character_name("Hero").unwrap(),
            mod_manifest_sha256: MANIFEST,
            incarnation: INCARNATION,
            identity_ref,
            dev_menu,
        };
        let offer = SeatOffer {
            lease_id: lease,
            lease_epoch: 1,
            game_uid,
            request_id: 5,
            offer_expires_hub_ms: hub_now + 30_000,
            account_ref,
            identity_ref,
            account: format!("Acct{lease}"),
            character: "Hero".into(),
            edition: 1,
            mode_flags: 0,
            requires_stash: stash,
            ticket_nonce_hash: nonce_hash(&nonce),
        };
        let image = vec![0xEE; 32];
        let record = SeatRecord {
            lease_id: lease,
            lease_epoch: 1,
            game_uid,
            char_rev: 10,
            char_sha256: sha(&image),
            char_image: image,
            stash: stash.then(|| (20, sha(&[0xDD; 16]), vec![0xDD; 16])),
        };
        (body, offer, record)
    }

    /// Stage A, the claim ack and stage B: the seat is admitting with its proof verified.
    fn claim(&mut self, conn: u64, game_uid: u64, lease: u64, ticket: &[u8]) -> [u8; 16] {
        let handle = self
            .core
            .claim_ticket(ticket, Self::target(game_uid))
            .unwrap();
        let fx = self.fx();
        assert!(fx.has_frame(|f| matches!(f, ControlFrame::SeatClaim { attempt_id, .. } if *attempt_id == handle.attempt_id)));
        assert_eq!(self.core.claim_status(&handle), ClaimStatus::Pending);
        self.recv(
            conn,
            ControlFrame::SeatClaimAck {
                lease_id: lease,
                lease_epoch: 1,
                attempt_id: handle.attempt_id,
                verdict: SeatClaimVerdict::Admitting,
            },
        );
        assert!(matches!(
            self.core.claim_status(&handle),
            ClaimStatus::Admitting(_)
        ));
        self.core
            .verify_stage_b(lease, 1, MANIFEST, owner(USER_HASH, 4), 4)
            .unwrap();
        handle.attempt_id
    }

    fn take(&mut self, lease: u64) {
        self.core
            .take_seat(lease, 1, owner(USER_HASH, 4), MANIFEST)
            .unwrap();
    }

    fn take_ack(
        &mut self,
        conn: u64,
        lease: u64,
        attempt_id: [u8; 16],
        verdict: SeatTakeVerdict,
    ) -> Fx {
        self.recv(
            conn,
            ControlFrame::SeatTakeAck {
                lease_id: lease,
                lease_epoch: 1,
                attempt_id,
                verdict,
            },
        )
    }

    /// The whole join of one seat up to its attach barrier; returns the seat's `attached_mgen`.
    fn join(&mut self, conn: u64, game_uid: u64, lease: u64, stash: bool) -> u64 {
        let ticket = self.offer(conn, game_uid, lease, 1, stash);
        let attempt = self.claim(conn, game_uid, lease, &ticket);
        self.take(lease);
        self.take_ack(conn, lease, attempt, SeatTakeVerdict::Active);
        let mgen = self.core.attach_seat(game_uid, lease, 1).unwrap();
        self.fx();
        mgen
    }

    fn images(leases: &[u64], tag: u8) -> Vec<SeatImage> {
        leases
            .iter()
            .map(|&lease| SeatImage {
                lease_id: lease,
                char_image: vec![tag, lease as u8, 1, 2, 3],
                stash_image: None,
                sale: None,
            })
            .collect()
    }

    fn capture(&mut self, game: u64, reason: SaveReason, leases: &[u64], tag: u8) -> [u8; 16] {
        self.core
            .capture(game, reason, Self::images(leases, tag))
            .unwrap()
    }

    fn receipt(&mut self, conn: u64, group_id: [u8; 16], outcome: SaveOutcome) -> Fx {
        let reject_reason = if matches!(outcome, SaveOutcome::Stale | SaveOutcome::Rejected) {
            SaveRejectReason::Order
        } else {
            SaveRejectReason::None
        };
        self.recv(
            conn,
            ControlFrame::SaveReceipt(SaveReceipt {
                group_id,
                outcome,
                reject_reason,
                revisions: Vec::new(),
            }),
        )
    }
}

// ---- link state machine ----

#[test]
fn a_fresh_boot_says_hello_with_zero_generation_and_links_on_welcome() {
    let mut rig = Rig::new();
    assert_eq!(rig.core.state(), LinkState::Connecting);
    let (conn, hello) = rig.dial();
    assert_eq!(rig.core.state(), LinkState::AwaitWelcome);
    assert_eq!(
        (hello.resume_gen, hello.incarnation, hello.attempt_no),
        (0, [0; 16], 1)
    );
    assert_eq!(hello.boot_id, [9; 16]);
    assert_ne!(hello.hello_nonce, [0; 16]);
    assert!(hello.held.is_empty());
    assert!(!rig.core.fence_guard());

    let fx = rig.welcome(conn, &hello);
    assert_eq!(rig.core.state(), LinkState::Linked);
    assert_eq!((rig.core.gen_(), rig.core.incarnation()), (1, INCARNATION));
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::GamesSnapshot { .. })));
    assert_eq!(fx.heartbeats().len(), 1);
    assert!(
        !rig.core.fence_guard(),
        "unfenced only by the first heartbeat ack"
    );
    rig.ack(conn, &fx);
    assert!(rig.core.fence_guard());
}

#[test]
fn reconnects_back_off_100ms_doubling_to_a_4s_cap_with_25_percent_jitter() {
    let mut rig = Rig::new();
    let dial_of = |fx: &Fx| {
        fx.0.iter().find_map(|e| {
            if let Effect::Dial { conn_id, .. } = e {
                Some(*conn_id)
            } else {
                None
            }
        })
    };
    rig.core.tick();
    let mut conn = dial_of(&rig.fx()).expect("the first dial is immediate");
    let mut delays = Vec::new();
    for _ in 0..9 {
        rig.core.on_dial_failed(conn);
        rig.fx();
        let mut waited = 0u64;
        conn = loop {
            rig.clock.advance_ms(1);
            waited += 1;
            rig.core.tick();
            if let Some(next) = dial_of(&rig.fx()) {
                break next;
            }
            assert!(waited < 6_000);
        };
        delays.push(waited);
    }
    for (step, delay) in delays.iter().enumerate() {
        let base = (100u64 << step).min(4_000);
        assert!(
            *delay >= base * 75 / 100 && *delay <= base * 125 / 100,
            "step {step}: {delay} vs {base}: {delays:?}"
        );
    }
}

#[test]
fn hello_nonce_survives_retries_until_a_welcome_then_a_new_sequence_gets_a_new_one() {
    let mut rig = Rig::new();
    let (conn1, first) = rig.dial();
    rig.core.on_conn_closed(conn1, None);
    rig.fx();
    rig.clock.advance_ms(200);
    let (conn2, retry) = rig.dial();
    assert_eq!(
        retry.hello_nonce, first.hello_nonce,
        "R5(e): a lost-Welcome retry reuses the nonce"
    );
    assert_eq!(
        (retry.attempt_no, retry.resume_gen, retry.incarnation),
        (2, 0, [0; 16])
    );

    // A Welcome for the abandoned attempt or on the abandoned connection is ignored.
    let stale = rig.welcome_frame(&first, 9, vec![]);
    assert!(rig.recv(conn2, stale.clone()).signals().is_empty());
    assert!(rig.recv(conn1, stale).signals().is_empty());
    assert_eq!(rig.core.state(), LinkState::AwaitWelcome);

    rig.welcome(conn2, &retry);
    assert_eq!(rig.core.state(), LinkState::Linked);

    // Link lost: a new sequence, a new nonce, and the adopted generation.
    rig.core.on_conn_closed(conn2, None);
    rig.fx();
    rig.clock.advance_ms(200);
    let (conn3, next) = rig.dial();
    assert_ne!(next.hello_nonce, first.hello_nonce);
    assert_eq!(
        (next.resume_gen, next.incarnation, next.attempt_no),
        (1, INCARNATION, 3)
    );
    // R5(b): the retry of a Hello whose Welcome was lost carries the same nonce and generation.
    rig.core.on_conn_closed(conn3, None);
    rig.fx();
    rig.clock.advance_ms(400);
    let (_, retry) = rig.dial();
    assert_eq!(
        (retry.hello_nonce, retry.resume_gen, retry.attempt_no),
        (next.hello_nonce, 1, 4)
    );
}

#[test]
fn an_ordinary_hub_restart_resumes_the_same_boot_without_exiting() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.core.on_conn_closed(conn, None);
    let fx = rig.fx();
    assert!(
        fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::LinkLost))
    );
    assert_eq!(rig.core.state(), LinkState::Connecting);
    rig.clock.advance_ms(300);
    let (conn2, hello) = rig.dial();
    assert_eq!((hello.boot_id, hello.resume_gen), ([9; 16], 1));
    rig.welcome(conn2, &hello);
    assert_eq!(rig.core.state(), LinkState::Linked);
    assert_eq!(rig.core.gen_(), 2);
    assert!(rig.core.exit_reason().is_none());
}

#[test]
fn a_tagged_refused_lsup_exits_75_after_fencing_but_a_mismatched_tag_does_not() {
    let mut rig = Rig::new();
    let (conn, hello) = rig.dial();
    let refused = |nonce, attempt_no| {
        ControlFrame::Refused(Refused {
            hello_nonce: nonce,
            attempt_no,
            code: CODE_LSUP,
            reason: "superseded".into(),
        })
    };
    assert!(rig.recv(conn, refused([1; 16], 1)).signals().is_empty());
    assert!(
        rig.recv(conn, refused(hello.hello_nonce, 99))
            .signals()
            .is_empty()
    );
    assert!(rig.core.exit_reason().is_none());
    let fx = rig.recv(conn, refused(hello.hello_nonce, hello.attempt_no));
    assert_eq!(rig.core.exit_reason(), Some(&ExitReason::Superseded));
    assert_eq!(rig.core.state(), LinkState::Superseded);
    assert_eq!(ExitReason::Superseded.code(), 75);
    assert!(fx.signals().iter().any(|s| matches!(s, LinkSignal::Fenced)));
    assert!(
        fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::Exit(ExitReason::Superseded)))
    );
    assert!(!rig.core.fence_guard());
    assert!(
        rig.advance(60_000).dials() == 0,
        "an exited node never dials again"
    );
}

#[test]
fn a_late_lsup_close_on_an_obsolete_connection_is_ignored_but_one_on_the_current_welcomed_connection_exits()
 {
    let mut rig = Rig::new();
    let (old, hello) = rig.dial();
    rig.welcome(old, &hello);
    rig.core.on_conn_closed(old, None);
    rig.fx();
    rig.clock.advance_ms(300);
    let (new, hello) = rig.dial();
    rig.welcome(new, &hello);
    assert_eq!(rig.core.state(), LinkState::Linked);

    // R5(g): the obsolete object's LSUP close arrives after the replacement is welcomed.
    rig.core.on_conn_closed(old, Some(CODE_LSUP));
    assert_eq!(rig.core.state(), LinkState::Linked);
    rig.core.on_frame(old, ControlFrame::GoodbyeAck);
    assert!(rig.core.exit_reason().is_none());

    rig.core.on_conn_closed(new, Some(CODE_LREV));
    assert_eq!(rig.core.exit_reason(), Some(&ExitReason::Superseded));
}

#[test]
fn an_lsup_close_before_the_welcome_is_only_a_lost_link() {
    let mut rig = Rig::new();
    let (conn, _) = rig.dial();
    rig.core.on_conn_closed(conn, Some(CODE_LSUP));
    assert!(rig.core.exit_reason().is_none());
    assert_eq!(rig.core.state(), LinkState::Connecting);
}

#[test]
fn a_fresh_hello_that_gets_no_welcome_for_60s_exits_76_and_never_sends_zero_again() {
    let mut rig = Rig::new();
    let mut hellos = 0;
    for _ in 0..59 {
        let fx = rig.advance(1_000);
        for effect in &fx.0 {
            if let Effect::Dial { conn_id, .. } = effect {
                rig.core.on_connected(*conn_id);
                hellos += 1;
                rig.core.on_dial_failed(*conn_id);
            }
        }
        rig.fx();
    }
    assert!(hellos > 3);
    assert!(rig.core.exit_reason().is_none());
    let fx = rig.advance(2_000);
    assert_eq!(rig.core.exit_reason(), Some(&ExitReason::FreshHelloExpired));
    assert_eq!(rig.core.state(), LinkState::FreshHelloExpired);
    assert_eq!(ExitReason::FreshHelloExpired.code(), 76);
    assert!(
        fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::Exit(ExitReason::FreshHelloExpired)))
    );
    assert_eq!(rig.advance(10_000).dials(), 0);
}

#[test]
fn after_any_welcome_the_resume_generation_is_never_zero_even_past_60s() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    rig.clock.advance_ms(120_000);
    let (_, hello) = rig.dial();
    assert_eq!(hello.resume_gen, 1);
    assert!(rig.core.exit_reason().is_none());
}

#[test]
fn a_refused_protocol_version_exits_with_the_reason() {
    let mut rig = Rig::new();
    let (conn, hello) = rig.dial();
    rig.recv(
        conn,
        ControlFrame::Refused(Refused {
            hello_nonce: hello.hello_nonce,
            attempt_no: hello.attempt_no,
            code: u32::from_be_bytes(*b"LPRO"),
            reason: "protocol 1 is not supported".into(),
        }),
    );
    assert_eq!(rig.core.state(), LinkState::VersionRefused);
    assert_eq!(
        rig.core.exit_reason(),
        Some(&ExitReason::VersionRefused(
            "protocol 1 is not supported".into()
        ))
    );
}

#[test]
fn missing_acks_degrade_the_link_after_the_remote_or_local_window_and_a_new_ack_restores_it() {
    for (local, degraded_at) in [(false, 10_000u64), (true, 4_000)] {
        let mut rig = Rig::with(local);
        let conn = rig.link_up();
        assert_eq!(rig.core.state(), LinkState::Linked);
        let beats = rig.advance(degraded_at - 100);
        assert_eq!(rig.core.state(), LinkState::Linked, "local={local}");
        rig.advance(100);
        assert_eq!(rig.core.state(), LinkState::Degraded, "local={local}");
        rig.ack(conn, &beats);
        assert_eq!(rig.core.state(), LinkState::Linked, "local={local}");
    }
}

#[test]
fn the_fence_deadline_is_the_send_time_plus_ttl_minus_margin() {
    let mut rig = Rig::new();
    rig.link_up();
    // The first heartbeat was sent and acked at link-up: the deadline is that send time + 30 s - 5 s.
    rig.advance(24_900);
    assert!(rig.core.fence_guard());
    let fx = rig.advance(200);
    assert!(!rig.core.fence_guard());
    assert_eq!(rig.core.state(), LinkState::Fenced);
    assert!(fx.signals().iter().any(|s| matches!(s, LinkSignal::Fenced)));
}

#[test]
fn a_new_ack_after_a_fence_lifts_it_and_a_suspend_jump_trips_the_guard_at_once() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    assert!(rig.core.game_view(GAME).is_some());
    // The machine slept for an hour: the suspend-inclusive clock jumps, with no tick in between.
    rig.clock.advance_ms(3_600_000);
    assert!(!rig.core.fence_guard());
    assert!(matches!(
        rig.core.open_game(Rig::game_open(OTHER_GAME, 2), [0; 32]),
        Err(GameError::Fenced)
    ));
    let fx = rig.advance(0);
    assert!(fx.signals().iter().any(|s| matches!(s, LinkSignal::Fenced)));
    assert_eq!(fx.aborted_games(), vec![(GAME, GameAbortReason::Fenced)]);
    assert_eq!(rig.core.state(), LinkState::Fenced);
    // The pre-sleep heartbeat's late ack cannot unfence; a heartbeat sent after resuming can.
    let fx = rig.advance(2_000);
    rig.ack(conn, &fx);
    assert!(rig.core.fence_guard());
    assert_eq!(rig.core.state(), LinkState::Linked);
}

// ---- heartbeat verdicts ----

#[test]
fn a_missing_heartbeat_verdict_counts_as_revoked_and_aborts_the_whole_game() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.join(conn, GAME, 2, false);
    let fx = rig.advance(2_000);
    let hb = fx.heartbeats()[0].clone();
    assert_eq!(hb.games.len(), 1);
    assert_eq!(hb.games[0].mgen, 2);
    assert_eq!(hb.seats.len(), 2);
    assert!(
        hb.seats
            .iter()
            .all(|s| s.local == LocalSeatState::Attached && s.attached_mgen >= 1)
    );
    let ack = ControlFrame::HeartbeatAck(HeartbeatAck {
        hb_seq: hb.hb_seq,
        hub_unix_ms: WALL0 + rig.now(),
        granted_ttl_ms: 30_000,
        verdicts: vec![HeartbeatVerdict {
            lease_id: 1,
            verdict: HeartbeatVerdictKind::Renewed,
        }],
        observed_addr: None,
    });
    let fx = rig.recv(conn, ack);
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::LeaseLost(2))]
    );
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::GameAbort { game_uid: GAME })));
    assert!(rig.core.game_view(GAME).is_none());
}

#[test]
fn revoked_expired_and_unknown_verdicts_are_lost_but_admitting_is_fine_only_for_a_taking_seat() {
    for verdict in [
        HeartbeatVerdictKind::Revoked,
        HeartbeatVerdictKind::Expired,
        HeartbeatVerdictKind::Unknown,
        HeartbeatVerdictKind::Admitting,
    ] {
        let mut rig = Rig::new();
        let conn = rig.link_up();
        rig.open(GAME, 1);
        rig.join(conn, GAME, 1, false);
        let fx = rig.advance(2_000);
        let ack = rig.ack_frame(fx.heartbeats()[0], |_| verdict);
        let fx = rig.recv(conn, ack);
        assert_eq!(fx.aborted_games().len(), 1, "{verdict:?}");
    }
}

// ---- save groups ----

#[test]
fn r1a_a_stale_first_group_discards_the_queued_second_and_aborts_the_game_without_sending_it() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.join(conn, GAME, 2, false);
    let g1 = rig.capture(GAME, SaveReason::Trade, &[1, 2], 1);
    let fx = rig.fx();
    assert_eq!(fx.groups().len(), 1, "one group in flight");
    assert_eq!(fx.groups()[0].group_id, g1);
    let g2 = rig.capture(GAME, SaveReason::Leave, &[1, 2], 2);
    assert!(
        rig.fx().groups().is_empty(),
        "the second capture only queues"
    );
    assert_eq!(rig.core.queued_group_ids(GAME), vec![g1, g2]);

    let fx = rig.receipt(conn, g1, SaveOutcome::Stale);
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::HubRejected(SaveOutcome::Stale))]
    );
    assert!(fx.groups().is_empty(), "G2 is never sent");
    assert!(
        !fx.has_frame(|f| matches!(f, ControlFrame::GameAbort { .. })),
        "the hub aborted it already"
    );
    assert!(rig.core.game_view(GAME).is_none());
    assert!(rig.core.queued_group_ids(GAME).is_empty());
    assert!(rig.advance(60_000).groups().is_empty());
}

#[test]
fn rejected_also_aborts_the_game() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    let g1 = rig.capture(GAME, SaveReason::Periodic, &[1], 1);
    let fx = rig.receipt(conn, g1, SaveOutcome::Rejected);
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::HubRejected(SaveOutcome::Rejected))]
    );
}

#[test]
fn r1b_a_delayed_group_times_out_reconnects_and_resends_the_same_group_id_which_commits_once() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.open(OTHER_GAME, 2);
    rig.join(conn, GAME, 1, false);
    rig.join(conn, OTHER_GAME, 9, false);
    let g1 = rig.capture(GAME, SaveReason::Periodic, &[1], 1);
    let first = rig.fx().groups();
    assert_eq!(first.len(), 1);

    // Heartbeats keep flowing and being acked; the stream never answers.
    let fx = rig.run(19_000, 500);
    assert!(
        fx.groups().is_empty() && fx.closes() == 0,
        "no timeout before 20 s"
    );
    assert_eq!(rig.core.state(), LinkState::Linked);
    let fx = rig.run(2_000, 500);
    assert_eq!(
        fx.closes(),
        1,
        "V-NET-7: the receipt timeout closes the connection"
    );
    let resent = fx.groups();
    assert_eq!(
        resent.len(),
        1,
        "and resends exactly once after the reconnect"
    );
    assert_eq!(resent[0].group_id, g1);
    assert_eq!(*resent[0], *first[0], "unchanged");
    assert!(rig.core.exit_reason().is_none());

    let conn = rig.core.current_conn_id().unwrap();
    let fx = rig.receipt(conn, g1, SaveOutcome::Committed);
    assert!(fx.aborted_games().is_empty());
    assert!(rig.core.queued_group_ids(GAME).is_empty());

    // The idle game is never aborted by dirty exhaustion, however long it idles.
    let fx = rig.run(400_000, 2_000);
    assert!(fx.aborted_games().is_empty());
    assert!(rig.core.game_view(OTHER_GAME).is_some());
}

#[test]
fn the_local_hub_receipt_timeout_is_10s() {
    let mut rig = Rig::with(true);
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.capture(GAME, SaveReason::Periodic, &[1], 1);
    rig.fx();
    assert_eq!(rig.run(9_000, 500).closes(), 0);
    assert_eq!(rig.run(1_500, 500).closes(), 1);
}

#[test]
fn r1c_a_hub_crash_between_commit_and_receipt_resends_and_the_duplicate_pops_g1_then_g2_goes_out() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    let g1 = rig.capture(GAME, SaveReason::Trade, &[1], 1);
    let g2 = rig.capture(GAME, SaveReason::Leave, &[1], 2);
    rig.fx();
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    let fx = rig.run(1_000, 100);
    let resent = fx.groups();
    assert_eq!(resent.len(), 1);
    assert_eq!(resent[0].group_id, g1);
    let conn = rig.core.current_conn_id().unwrap();
    let fx = rig.receipt(conn, g1, SaveOutcome::DuplicateOfCommitted);
    let next = fx.groups();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].group_id, g2);
    assert!(fx.aborted_games().is_empty());
}

#[test]
fn a_late_duplicate_receipt_for_a_popped_group_is_ignored() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    let g1 = rig.capture(GAME, SaveReason::Trade, &[1], 1);
    let g2 = rig.capture(GAME, SaveReason::Leave, &[1], 2);
    rig.fx();
    assert_eq!(
        rig.receipt(conn, g1, SaveOutcome::Committed).groups()[0].group_id,
        g2
    );
    let fx = rig.receipt(conn, g1, SaveOutcome::DuplicateOfCommitted);
    assert!(fx.groups().is_empty() && fx.aborted_games().is_empty());
    assert_eq!(rig.core.queued_group_ids(GAME), vec![g2]);
}

#[test]
fn r1d_a_seat_attaching_during_an_upload_is_not_in_that_group_but_in_the_next() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    assert_eq!(rig.join(conn, GAME, 1, false), 1);
    assert_eq!(rig.join(conn, GAME, 2, false), 2);
    let g1 = rig.capture(GAME, SaveReason::Periodic, &[1, 2], 1);
    let sent = rig.fx().groups();
    assert_eq!((sent[0].mgen, sent[0].seats.len()), (2, 2));

    assert_eq!(
        rig.join(conn, GAME, 3, false),
        3,
        "C attaches at mgen k+1 while G1 uploads"
    );
    let fx = rig.advance(2_000);
    let hb = fx.heartbeats()[0];
    assert_eq!(hb.games[0].mgen, 3);
    assert!(
        hb.seats
            .iter()
            .any(|s| s.lease_id == 3 && s.attached_mgen == 3)
    );
    rig.ack(conn, &fx);

    assert!(
        rig.receipt(conn, g1, SaveOutcome::Committed)
            .aborted_games()
            .is_empty()
    );
    rig.capture(GAME, SaveReason::Periodic, &[1, 2, 3], 2);
    let g2 = rig.fx().groups();
    assert_eq!(g2[0].mgen, 3);
    assert!(
        g2[0]
            .seats
            .iter()
            .any(|s| s.lease_id == 3 && s.attached_mgen == 3 && !s.is_final)
    );
    assert!(g2[0].seats.iter().all(|s| s.attached_mgen <= g2[0].mgen));
}

#[test]
fn r1e_a_departed_seat_stays_pending_final_across_heartbeats_and_a_reconnect_until_its_final_group_commits()
 {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.join(conn, GAME, 2, false);
    let g1 = rig.capture(GAME, SaveReason::Periodic, &[1, 2], 1);
    rig.fx();
    let g2 = rig
        .core
        .depart_seat(GAME, 1, SaveReason::Leave, Rig::images(&[1, 2], 2))
        .unwrap();
    assert!(
        rig.fx().groups().is_empty(),
        "G2 queues behind the in-flight G1"
    );
    let view = rig.core.game_view(GAME).unwrap();
    assert_eq!(view.mgen, 3);
    let seat = view.seats.iter().find(|s| s.lease_id == 1).unwrap();
    assert_eq!((seat.attached_mgen, seat.pending_final), (1, Some(g2)));

    let fx = rig.run(10_000, 2_000);
    let beats = fx.heartbeats();
    assert!(beats.len() >= 5);
    for hb in &beats {
        let a = hb.seats.iter().find(|s| s.lease_id == 1).unwrap();
        assert_eq!(
            (a.local, a.attached_mgen, a.final_group_id),
            (LocalSeatState::PendingFinal, 1, g2)
        );
    }
    assert!(fx.aborted_games().is_empty());

    // R1: the reconnect carries the pending_final seat in Hello.Held.
    let conn = rig.core.current_conn_id().unwrap();
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    rig.clock.advance_ms(300);
    let (conn, hello) = rig.dial();
    let held = hello.held.iter().find(|h| h.lease_id == 1).unwrap();
    assert_eq!(
        (held.local, held.attached_mgen, held.final_group_id),
        (LocalSeatState::PendingFinal, 1, g2)
    );
    let fx = rig.welcome(conn, &hello);
    assert_eq!(fx.groups().len(), 1);
    assert_eq!(fx.groups()[0].group_id, g1, "G1 is resent first");
    assert!(
        rig.core
            .game_view(GAME)
            .unwrap()
            .seats
            .iter()
            .any(|s| s.lease_id == 1)
    );

    let fx = rig.receipt(conn, g1, SaveOutcome::Committed);
    assert_eq!(fx.groups()[0].group_id, g2);
    assert!(
        rig.core
            .game_view(GAME)
            .unwrap()
            .seats
            .iter()
            .any(|s| s.lease_id == 1),
        "still held after G1"
    );
    let fx = rig.receipt(conn, g2, SaveOutcome::Committed);
    assert!(
        fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::SeatReleased { lease_id: 1, .. }))
    );
    assert!(
        !rig.core
            .game_view(GAME)
            .unwrap()
            .seats
            .iter()
            .any(|s| s.lease_id == 1)
    );
    assert!(
        rig.core
            .game_view(GAME)
            .unwrap()
            .seats
            .iter()
            .any(|s| s.lease_id == 2)
    );
}

fn r1f_setup(rig: &mut Rig) -> (u64, [u8; 16]) {
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    let k = rig.join(conn, GAME, 3, false);
    let g = rig
        .core
        .depart_seat(GAME, 3, SaveReason::Leave, Rig::images(&[1, 3], 1))
        .unwrap();
    assert_eq!(k, 2);
    rig.fx();
    // No heartbeat has been sent since C attached and departed; the link drops now.
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    rig.clock.advance_ms(300);
    (k, g)
}

#[test]
fn r1f_attach_and_depart_before_any_heartbeat_then_replay_commits_without_aborting() {
    let mut rig = Rig::new();
    let (k, g) = r1f_setup(&mut rig);
    let (conn, hello) = rig.dial();
    let held = hello.held.iter().find(|h| h.lease_id == 3).unwrap();
    assert_eq!(
        (held.local, held.attached_mgen, held.final_group_id),
        (LocalSeatState::PendingFinal, k, g)
    );
    assert_ne!(
        held.attached_mgen, 0,
        "attached_mgen is never zero on a pending_final lease"
    );
    let fx = rig.welcome(conn, &hello);
    assert_eq!(fx.groups()[0].group_id, g);
    let fx = rig.receipt(conn, g, SaveOutcome::Committed);
    assert!(fx.aborted_games().is_empty());
    assert!(
        fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::SeatReleased { lease_id: 3, .. }))
    );
    assert!(rig.core.game_view(GAME).is_some());
}

#[test]
fn r1f_a_lost_final_receipt_is_a_released_by_final_welcome_verdict_not_a_revocation() {
    let mut rig = Rig::new();
    let (k, g) = r1f_setup(&mut rig);
    let (conn, hello) = rig.dial();
    let verdicts = hello
        .held
        .iter()
        .map(|h| WelcomeVerdict {
            lease_id: h.lease_id,
            verdict: if h.lease_id == 3 {
                WelcomeVerdictKind::ReleasedByFinal
            } else {
                WelcomeVerdictKind::Kept
            },
        })
        .collect();
    assert_eq!(
        hello
            .held
            .iter()
            .find(|h| h.lease_id == 3)
            .unwrap()
            .attached_mgen,
        k
    );
    let frame = rig.welcome_frame(&hello, 2, verdicts);
    let fx = rig.recv(conn, frame);
    assert!(fx.aborted_games().is_empty(), "the game is never aborted");
    assert!(
        fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::SeatReleased { lease_id: 3, .. }))
    );
    assert!(fx.groups().is_empty(), "G is popped, not resent");
    assert!(rig.core.queued_group_ids(GAME).is_empty());
    assert!(
        !rig.core
            .game_view(GAME)
            .unwrap()
            .seats
            .iter()
            .any(|s| s.lease_id == 3)
    );
    let _ = g;
}

#[test]
fn a_released_by_final_heartbeat_verdict_releases_the_seat_without_aborting() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.join(conn, GAME, 2, false);
    rig.core
        .depart_seat(GAME, 2, SaveReason::Leave, Rig::images(&[1, 2], 1))
        .unwrap();
    rig.fx();
    let fx = rig.advance(2_000);
    let ack = rig.ack_frame(fx.heartbeats()[0], |s| {
        if s.local == LocalSeatState::PendingFinal {
            HeartbeatVerdictKind::ReleasedByFinal
        } else {
            HeartbeatVerdictKind::Renewed
        }
    });
    let fx = rig.recv(conn, ack);
    assert!(fx.aborted_games().is_empty());
    assert!(
        fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::SeatReleased { lease_id: 2, .. }))
    );
    assert!(rig.core.queued_group_ids(GAME).is_empty());
}

#[test]
fn busy_retries_the_exact_same_group_after_1_2_then_4_seconds() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    let g1 = rig.capture(GAME, SaveReason::Periodic, &[1], 1);
    rig.fx();
    for wait in [1_000u64, 2_000, 4_000, 4_000] {
        let fx = rig.receipt(conn, g1, SaveOutcome::Busy);
        assert!(fx.groups().is_empty());
        let fx = rig.run(wait - 100, 100);
        assert!(fx.groups().is_empty(), "wait {wait}");
        let fx = rig.run(100, 100);
        assert_eq!(fx.groups().len(), 1, "wait {wait}");
        assert_eq!(fx.groups()[0].group_id, g1);
    }
}

#[test]
fn dirty_exhaustion_counts_from_the_oldest_unresolved_capture_and_spares_an_idle_game() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.open(OTHER_GAME, 2);
    rig.join(conn, GAME, 1, false);
    rig.join(conn, OTHER_GAME, 9, false);
    rig.capture(GAME, SaveReason::Periodic, &[1], 1);
    rig.fx();
    let fx = rig.run(299_000, 1_000);
    assert!(fx.aborted_games().is_empty());
    let fx = rig.run(2_000, 500);
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::DirtyExhaustion)]
    );
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::GameAbort { game_uid: GAME })));
    assert!(rig.core.game_view(OTHER_GAME).is_some());
}

#[test]
fn group_chaining_starts_at_the_zero_genesis_and_revisions_follow_the_predecessor() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, true);
    let image0 = vec![0xEE; 32];
    let mut ids = Vec::new();
    for tag in 1..=3u8 {
        let images = vec![SeatImage {
            lease_id: 1,
            char_image: vec![tag; 8],
            stash_image: Some(vec![tag; 4]),
            sale: None,
        }];
        ids.push(
            rig.core
                .capture(GAME, SaveReason::Periodic, images)
                .unwrap(),
        );
    }
    let fx = rig.fx();
    let first = fx.groups();
    assert_eq!(first.len(), 1, "only the head is on the wire");
    let g1 = &first[0];
    assert_eq!((g1.group_seq, g1.prev_group_id), (1, ZERO_GROUP_ID));
    assert_ne!(g1.group_id, ZERO_GROUP_ID);
    let s1 = &g1.seats[0];
    assert_eq!(
        (s1.save_seq, s1.base_char_rev, s1.base_char_sha256),
        (1, 10, sha(&image0))
    );
    let stash1 = s1.stash.as_ref().unwrap();
    assert_eq!(
        (stash1.base_rev, stash1.base_sha256),
        (20, sha(&[0xDD; 16]))
    );

    let mut prev = g1.clone();
    for (i, id) in ids.iter().enumerate().skip(1) {
        let fx = rig.receipt(conn, prev.group_id, SaveOutcome::Committed);
        let next = fx.groups().pop().unwrap();
        assert_eq!(next.group_id, *id);
        assert_eq!(
            (next.group_seq, next.prev_group_id),
            (i as u64 + 1, prev.group_id)
        );
        let (p, n) = (&prev.seats[0], &next.seats[0]);
        assert_eq!(
            (n.save_seq, n.base_char_rev, n.base_char_sha256),
            (p.save_seq + 1, p.base_char_rev + 1, sha(&p.char_image))
        );
        let (ps, ns) = (p.stash.as_ref().unwrap(), n.stash.as_ref().unwrap());
        assert_eq!(
            (ns.base_rev, ns.base_sha256),
            (ps.base_rev + 1, sha(&ps.image))
        );
        prev = next;
    }
}

#[test]
fn a_capture_must_cover_exactly_the_required_seats_and_three_failures_abort_the_game() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.join(conn, GAME, 2, false);
    let err = rig
        .core
        .capture(GAME, SaveReason::Periodic, Rig::images(&[1], 1))
        .unwrap_err();
    assert_eq!(err, GameError::SeatSetMismatch);
    assert!(
        rig.core.queued_group_ids(GAME).is_empty(),
        "a seat is never omitted"
    );
    rig.core.capture_failed(GAME);
    assert!(rig.fx().aborted_games().is_empty());
    // A good capture resets the counter.
    rig.capture(GAME, SaveReason::Periodic, &[1, 2], 1);
    rig.fx();
    rig.core.capture_failed(GAME);
    rig.core.capture_failed(GAME);
    assert!(rig.fx().aborted_games().is_empty());
    rig.core.capture_failed(GAME);
    let fx = rig.fx();
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::CaptureFailed)]
    );
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::GameAbort { game_uid: GAME })));
}

#[test]
fn at_most_eight_captures_queue_per_game() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    for tag in 0..8 {
        rig.capture(GAME, SaveReason::Periodic, &[1], tag);
    }
    let err = rig
        .core
        .capture(GAME, SaveReason::Periodic, Rig::images(&[1], 9))
        .unwrap_err();
    assert_eq!(err, GameError::QueueFull);
    assert_eq!(rig.core.queued_group_ids(GAME).len(), 8);
}

#[test]
fn captures_queue_while_the_link_is_down_and_send_after_the_welcome() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    let g1 = rig.capture(GAME, SaveReason::Death, &[1], 1);
    assert!(rig.fx().groups().is_empty());
    rig.clock.advance_ms(300);
    let (conn, hello) = rig.dial();
    let fx = rig.welcome(conn, &hello);
    assert_eq!(
        fx.groups().iter().map(|g| g.group_id).collect::<Vec<_>>(),
        vec![g1]
    );
}

#[test]
fn a_game_closes_only_after_every_capture_resolved_and_sends_game_closed() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    assert_eq!(
        rig.core.close_game(GAME),
        Err(GameError::SeatsStillAttached)
    );
    let g = rig
        .core
        .depart_seat(GAME, 1, SaveReason::Close, Rig::images(&[1], 1))
        .unwrap();
    rig.fx();
    rig.core.close_game(GAME).unwrap();
    assert!(
        !rig.fx()
            .has_frame(|f| matches!(f, ControlFrame::GameClosed { .. }))
    );
    let fx = rig.receipt(conn, g, SaveOutcome::Committed);
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::GameClosed { game_uid: GAME })));
    assert!(rig.core.game_view(GAME).is_none());
}

// ---- tickets, claims, takes ----

#[test]
fn stage_a_checks_the_game_flags_the_offer_and_single_use() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let ticket = rig.offer(conn, GAME, 1, 1, false);
    let wrong_edition = TargetGame {
        edition: 2,
        ..Rig::target(GAME)
    };
    assert_eq!(
        rig.core.claim_ticket(&ticket, wrong_edition),
        Err(TicketReject::Ticket(TicketError::WrongEdition))
    );
    let hardcore = TargetGame {
        hardcore: true,
        ..Rig::target(GAME)
    };
    assert_eq!(
        rig.core.claim_ticket(&ticket, hardcore),
        Err(TicketReject::Ticket(TicketError::WrongHardcore))
    );
    let ladder = TargetGame {
        ladder: true,
        ..Rig::target(GAME)
    };
    assert_eq!(
        rig.core.claim_ticket(&ticket, ladder),
        Err(TicketReject::Ticket(TicketError::WrongLadder))
    );
    assert_eq!(
        rig.core.claim_ticket(&ticket, Rig::target(OTHER_GAME)),
        Err(TicketReject::Ticket(TicketError::WrongGameUid))
    );
    assert!(rig.fx().frames().is_empty(), "refused before any SeatClaim");
    assert_eq!(
        rig.core.claim_ticket(&ticket[..100], Rig::target(GAME)),
        Err(TicketReject::Ticket(TicketError::BadLength))
    );

    let handle = rig.core.claim_ticket(&ticket, Rig::target(GAME)).unwrap();
    assert_eq!(rig.core.claim_status(&handle), ClaimStatus::Pending);
    assert_eq!(
        rig.core.claim_ticket(&ticket, Rig::target(GAME)),
        Err(TicketReject::NoMatchingOffer),
        "single use"
    );

    let mut bad = ticket.clone();
    bad[100] ^= 1;
    assert!(matches!(
        rig.core.claim_ticket(&bad, Rig::target(GAME)),
        Err(TicketReject::Ticket(_))
    ));
}

#[test]
fn a_ticket_without_a_matching_offer_is_refused() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let ticket = rig.offer(conn, GAME, 1, 1, false);
    rig.core.on_frame(
        conn,
        ControlFrame::LeaseRevoked {
            lease_id: 1,
            lease_epoch: 1,
            reason: 0,
        },
    );
    assert_eq!(
        rig.core.claim_ticket(&ticket, Rig::target(GAME)),
        Err(TicketReject::NoMatchingOffer)
    );
}

#[test]
fn a_lost_claim_ends_the_admission_and_stage_b_checks_manifest_identity_and_entitlements() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let ticket = rig.offer(conn, GAME, 1, 1, false);
    let handle = rig.core.claim_ticket(&ticket, Rig::target(GAME)).unwrap();
    rig.recv(
        conn,
        ControlFrame::SeatClaimAck {
            lease_id: 1,
            lease_epoch: 1,
            attempt_id: handle.attempt_id,
            verdict: SeatClaimVerdict::Lost,
        },
    );
    assert_eq!(
        rig.core.claim_status(&handle),
        ClaimStatus::Failed(Some(SeatOutcome::ClaimLost))
    );

    let ticket = rig.offer(conn, GAME, 2, 1, false);
    rig.claim(conn, GAME, 2, &ticket);
    assert_eq!(
        rig.core.verify_stage_b(2, 1, [0xFF; 32], owner(USER_HASH, 4), 4),
        Err(StageBError::Manifest)
    );
    assert_eq!(
        rig.core.verify_stage_b(2, 1, MANIFEST, owner([0xAA; 32], 4), 4),
        Err(StageBError::Identity)
    );
    assert_eq!(
        rig.core.verify_stage_b(2, 1, MANIFEST, owner(USER_HASH, 0), 4),
        Err(StageBError::Entitlements)
    );
    assert_eq!(
        rig.core.verify_stage_b(9, 1, MANIFEST, owner(USER_HASH, 4), 4),
        Err(StageBError::UnknownSeat)
    );
}

#[test]
fn r4_a_take_marks_the_seat_taking_in_heartbeats_and_a_duplicate_take_resends_the_same_attempt() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let ticket = rig.offer(conn, GAME, 1, 1, false);
    let attempt = rig.claim(conn, GAME, 1, &ticket);
    assert_eq!(
        rig.core.take_seat(1, 1, owner([0; 32], 0), MANIFEST),
        Ok(()),
        "stage B already verified; the take itself is idempotent"
    );
    rig.fx();
    rig.take(1);
    let fx = rig.fx();
    let takes: Vec<_> = fx
        .frames()
        .into_iter()
        .filter(|f| matches!(f, ControlFrame::SeatTake { .. }))
        .collect();
    assert_eq!(takes.len(), 1);
    assert!(
        matches!(takes[0], ControlFrame::SeatTake { attempt_id, .. } if *attempt_id == attempt)
    );
    assert_eq!(rig.core.take_status(1, 1), TakeStatus::Pending);

    let fx = rig.advance(2_000);
    let seat = fx.heartbeats()[0]
        .seats
        .iter()
        .find(|s| s.lease_id == 1)
        .copied()
        .unwrap();
    assert_eq!(
        (seat.local, seat.attached_mgen),
        (LocalSeatState::Taking, 0)
    );

    // The hub re-acks the same attempt twice; a different attempt is stale.
    assert!(
        rig.take_ack(conn, 1, attempt, SeatTakeVerdict::Active)
            .signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::SeatTakeActive { .. }))
    );
    assert!(
        rig.take_ack(conn, 1, attempt, SeatTakeVerdict::Active)
            .signals()
            .is_empty()
    );
    rig.take_ack(conn, 1, [0xEE; 16], SeatTakeVerdict::Lost);
    assert_eq!(rig.core.take_status(1, 1), TakeStatus::Active);
    assert_eq!(rig.core.attach_seat(GAME, 1, 1), Ok(1));
}

#[test]
fn r4g_a_take_ack_delayed_past_6s_aborts_the_seat_and_the_late_ack_never_attaches_it() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let ticket = rig.offer(conn, GAME, 1, 1, false);
    let attempt = rig.claim(conn, GAME, 1, &ticket);
    rig.take(1);
    rig.fx();

    // Heartbeats list the seat as taking and the hub answers admitting, so nothing is revoked before 6 s.
    let mut aborts = 0;
    for _ in 0..2 {
        let fx = rig.advance(2_000);
        let hb = fx.heartbeats()[0];
        assert_eq!(hb.seats[0].local, LocalSeatState::Taking);
        let ack = rig.ack_frame(hb, |_| HeartbeatVerdictKind::Admitting);
        assert!(rig.recv(conn, ack).aborted_games().is_empty());
        aborts += fx
            .frames()
            .iter()
            .filter(|f| matches!(f, ControlFrame::SeatAbort { .. }))
            .count();
    }
    assert_eq!(aborts, 0);
    assert_eq!(rig.core.take_status(1, 1), TakeStatus::Pending);

    let fx = rig.advance(2_000);
    let abort: Vec<_> = fx
        .frames()
        .into_iter()
        .filter(|f| matches!(f, ControlFrame::SeatAbort { .. }))
        .collect();
    assert_eq!(abort.len(), 1);
    assert!(
        matches!(abort[0], ControlFrame::SeatAbort { attempt_id, reason, .. }
        if *attempt_id == attempt && *reason == abort_reason::TIMEOUT)
    );
    assert_eq!(
        rig.core.take_status(1, 1),
        TakeStatus::Failed(Some(SeatOutcome::TimedOut))
    );
    assert!(fx.signals().iter().any(|s| matches!(
        s,
        LinkSignal::SeatLost {
            reason: SeatLostReason::Timeout,
            ..
        }
    )));

    let fx = rig.advance(1_000);
    assert!(
        !fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::SeatTakeActive { .. }))
    );
    let late = rig.take_ack(conn, 1, attempt, SeatTakeVerdict::Active);
    assert!(late.signals().is_empty());
    assert_eq!(
        rig.core.attach_seat(GAME, 1, 1),
        Err(GameError::SeatNotReady)
    );
    assert!(rig.core.game_view(GAME).unwrap().seats.is_empty());
}

#[test]
fn r4e_a_link_drop_after_the_take_lists_the_seat_aborting_in_the_next_hello_and_it_is_dropped_after_the_welcome()
 {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let ticket = rig.offer(conn, GAME, 1, 1, false);
    let attempt = rig.claim(conn, GAME, 1, &ticket);
    rig.take(1);
    rig.fx();
    rig.core.on_conn_closed(conn, None);
    let fx = rig.fx();
    assert!(fx.signals().iter().any(|s| matches!(
        s,
        LinkSignal::SeatLost {
            reason: SeatLostReason::LinkLost,
            ..
        }
    )));
    assert_eq!(
        rig.core.take_status(1, 1),
        TakeStatus::Failed(Some(SeatOutcome::LinkLost))
    );
    rig.clock.advance_ms(300);
    let (conn2, hello) = rig.dial();
    let held = hello.held.iter().find(|h| h.lease_id == 1).unwrap();
    assert_eq!(held.local, LocalSeatState::Aborting);
    rig.welcome(conn2, &hello);
    assert!(rig.core.admission_record("Acct1", "Hero").is_none());
    assert_eq!(rig.core.pending_seat_count(), 0);

    // R4(h): an ack that arrives afterwards, on either connection, cannot attach the seat.
    rig.take_ack(conn, 1, attempt, SeatTakeVerdict::Active);
    rig.take_ack(conn2, 1, attempt, SeatTakeVerdict::Active);
    assert_eq!(
        rig.core.attach_seat(GAME, 1, 1),
        Err(GameError::SeatNotReady)
    );
}

#[test]
fn an_admitting_seat_survives_a_link_drop_as_admitting_but_an_unanswered_claim_becomes_aborting() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let t1 = rig.offer(conn, GAME, 1, 1, false);
    rig.claim(conn, GAME, 1, &t1);
    let t2 = rig.offer(conn, GAME, 2, 1, false);
    let pending = rig.core.claim_ticket(&t2, Rig::target(GAME)).unwrap();
    rig.fx();
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    assert_eq!(
        rig.core.claim_status(&pending),
        ClaimStatus::Failed(Some(SeatOutcome::LinkLost))
    );
    rig.clock.advance_ms(300);
    let (_, hello) = rig.dial();
    let local = |lease| {
        hello
            .held
            .iter()
            .find(|h| h.lease_id == lease)
            .unwrap()
            .local
    };
    assert_eq!(local(1), LocalSeatState::Admitting);
    assert_eq!(local(2), LocalSeatState::Aborting);
}

#[test]
fn abort_seat_sends_an_idempotent_abort_when_linked_and_lists_aborting_when_not() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let t1 = rig.offer(conn, GAME, 1, 1, false);
    let a1 = rig.claim(conn, GAME, 1, &t1);
    assert_eq!(
        rig.core.abort_seat(1, 1, [1; 16], abort_reason::FAILED),
        Err(super::tickets::SeatError::AttemptMismatch)
    );
    rig.core
        .abort_seat(1, 1, a1, abort_reason::IDENTITY)
        .unwrap();
    assert!(rig.fx().has_frame(
        |f| matches!(f, ControlFrame::SeatAbort { reason, .. } if *reason == abort_reason::IDENTITY)
    ));
    assert_eq!(
        rig.core.abort_seat(1, 1, a1, abort_reason::FAILED),
        Err(super::tickets::SeatError::UnknownSeat)
    );

    let t2 = rig.offer(conn, GAME, 2, 1, false);
    let a2 = rig.claim(conn, GAME, 2, &t2);
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    // Admitting seats survive the drop; an explicit abort while down is recorded for the next Hello.
    rig.core.abort_seat(2, 1, a2, abort_reason::FAILED).unwrap();
    rig.clock.advance_ms(300);
    let (_, hello) = rig.dial();
    assert_eq!(
        hello.held.iter().find(|h| h.lease_id == 2).unwrap().local,
        LocalSeatState::Aborting
    );
}

#[test]
fn the_claim_and_admitting_deadlines_abort_the_attempt() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let t1 = rig.offer(conn, GAME, 1, 1, false);
    let handle = rig.core.claim_ticket(&t1, Rig::target(GAME)).unwrap();
    rig.fx();
    let fx = rig.run(6_100, 100);
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::SeatAbort { attempt_id, .. } if *attempt_id == handle.attempt_id)));
    assert_eq!(
        rig.core.claim_status(&handle),
        ClaimStatus::Failed(Some(SeatOutcome::TimedOut))
    );

    let t2 = rig.offer(conn, GAME, 2, 1, false);
    rig.claim(conn, GAME, 2, &t2);
    assert!(
        !rig.run(19_000, 500)
            .has_frame(|f| matches!(f, ControlFrame::SeatAbort { lease_id: 2, .. }))
    );
    assert!(
        rig.run(1_500, 500)
            .has_frame(|f| matches!(f, ControlFrame::SeatAbort { lease_id: 2, .. }))
    );
}

#[test]
fn an_offer_with_a_mismatched_record_is_nacked_and_an_expired_offer_is_dropped() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let offer = SeatOffer {
        lease_id: 5,
        lease_epoch: 1,
        game_uid: GAME,
        request_id: 1,
        offer_expires_hub_ms: WALL0 + rig.now() + 30_000,
        account_ref: [5; 16],
        identity_ref: [6; 16],
        account: "Acct5".into(),
        character: "Hero".into(),
        edition: 1,
        mode_flags: 0,
        requires_stash: true,
        ticket_nonce_hash: [7; 32],
    };
    rig.recv(conn, ControlFrame::SeatOffer(offer.clone()));
    let record = SeatRecord {
        lease_id: 5,
        lease_epoch: 1,
        game_uid: GAME,
        char_rev: 1,
        char_sha256: [0; 32],
        char_image: vec![1],
        stash: None,
    };
    rig.core.on_seat_record(conn, record);
    assert!(
        rig.fx()
            .has_frame(|f| matches!(f, ControlFrame::SeatOfferAck { ok: false, .. })),
        "the stash is missing"
    );
    assert_eq!(rig.core.pending_seat_count(), 0);

    // The record may arrive before the offer.
    let record = SeatRecord {
        lease_id: 5,
        lease_epoch: 1,
        game_uid: GAME,
        char_rev: 1,
        char_sha256: [0; 32],
        char_image: vec![1],
        stash: Some((1, [0; 32], vec![2])),
    };
    rig.core.on_seat_record(conn, record);
    assert!(rig.fx().frames().is_empty());
    rig.recv(conn, ControlFrame::SeatOffer(offer));
    assert_eq!(rig.core.pending_seat_count(), 1);
    rig.run(31_000, 1_000);
    assert_eq!(rig.core.pending_seat_count(), 0, "30 s offer lifetime");
}

#[test]
fn keys_update_acks_the_active_key_and_a_compromised_key_can_never_come_back() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let old_ticket = rig.offer(conn, GAME, 1, 1, false);

    let fx = rig.recv(
        conn,
        ControlFrame::KeysUpdate {
            keys: vec![
                key_entry(1, KeyState::Compromised),
                key_entry(2, KeyState::Active),
            ],
        },
    );
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::KeysAck { active_key_id: 2 })));
    assert_eq!(rig.core.compromised_key_ids(), vec![1]);
    assert_eq!(
        rig.core.claim_ticket(&old_ticket, Rig::target(GAME)),
        Err(TicketReject::Ticket(TicketError::KeyCompromised))
    );

    // A later update tries to re-activate key 1.
    let fx = rig.recv(
        conn,
        ControlFrame::KeysUpdate {
            keys: vec![key_entry(1, KeyState::Active)],
        },
    );
    assert!(
        fx.has_frame(|f| matches!(f, ControlFrame::KeysAck { active_key_id: 0 })),
        "no usable active key"
    );
    assert_eq!(
        rig.core.claim_ticket(&old_ticket, Rig::target(GAME)),
        Err(TicketReject::Ticket(TicketError::KeyCompromised))
    );

    // And another simply omits key 1.
    rig.recv(
        conn,
        ControlFrame::KeysUpdate {
            keys: vec![key_entry(2, KeyState::Active)],
        },
    );
    assert_eq!(rig.core.compromised_key_ids(), vec![1]);
    assert_eq!(
        rig.core.claim_ticket(&old_ticket, Rig::target(GAME)),
        Err(TicketReject::Ticket(TicketError::KeyCompromised))
    );

    // Key 2 still works.
    let ticket = rig.offer(conn, GAME, 2, 2, false);
    assert!(rig.core.claim_ticket(&ticket, Rig::target(GAME)).is_ok());
}

#[test]
fn a_compromised_key_in_the_welcome_is_remembered_across_reconnects() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    rig.clock.advance_ms(300);
    let (conn, hello) = rig.dial();
    let mut frame = rig.welcome_frame(&hello, 2, vec![]);
    if let ControlFrame::Welcome(w) = &mut frame {
        w.keys = vec![
            key_entry(1, KeyState::Compromised),
            key_entry(2, KeyState::Active),
        ];
    }
    rig.recv(conn, frame);
    assert_eq!(rig.core.compromised_key_ids(), vec![1]);
}

#[test]
fn a_lease_revoked_for_an_attached_seat_aborts_its_game_and_for_an_offer_just_drops_it() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.offer(conn, GAME, 2, 1, false);
    let fx = rig.recv(
        conn,
        ControlFrame::LeaseRevoked {
            lease_id: 2,
            lease_epoch: 1,
            reason: 1,
        },
    );
    assert!(fx.aborted_games().is_empty());
    assert_eq!(rig.core.pending_seat_count(), 0);
    let fx = rig.recv(
        conn,
        ControlFrame::LeaseRevoked {
            lease_id: 1,
            lease_epoch: 1,
            reason: 1,
        },
    );
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::LeaseLost(1))]
    );
}

#[test]
fn the_games_snapshot_after_a_welcome_lists_games_and_a_hub_verdict_abort_drops_the_game() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    rig.clock.advance_ms(300);
    let (conn, hello) = rig.dial();
    let fx = rig.welcome(conn, &hello);
    let snapshot = fx
        .frames()
        .into_iter()
        .find_map(|f| {
            if let ControlFrame::GamesSnapshot { games } = f {
                Some(games.clone())
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(
        (snapshot[0].game_uid, snapshot[0].local_id, snapshot[0].mgen),
        (GAME, 1, 1)
    );
    assert_eq!(snapshot[0].seats.len(), 1);
    let fx = rig.recv(
        conn,
        ControlFrame::GamesVerdict {
            entries: vec![d2_link::control::GameVerdict {
                local_id: 1,
                game_uid: GAME,
                verdict: d2_link::control::GameVerdictKind::Abort,
            }],
        },
    );
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::HubVerdict)]
    );
}

#[test]
fn a_lost_seat_abort_for_a_game_is_resent_after_the_next_welcome() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    for _ in 0..3 {
        rig.core.capture_failed(GAME);
    }
    assert_eq!(rig.fx().aborted_games().len(), 1);
    rig.clock.advance_ms(300);
    let (conn, hello) = rig.dial();
    let fx = rig.welcome(conn, &hello);
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::GameAbort { game_uid: GAME })));
}

// ---- Codex review R1: deadlines enforced before frames, key ack, receipt signals ----

fn saved(fx: &Fx) -> Vec<[u8; 16]> {
    fx.signals()
        .into_iter()
        .filter_map(|s| match s {
            LinkSignal::SaveCommitted { group_id, .. } => Some(*group_id),
            _ => None,
        })
        .collect()
}

fn discarded(fx: &Fx) -> Vec<[u8; 16]> {
    fx.signals()
        .into_iter()
        .filter_map(|s| match s {
            LinkSignal::SaveDiscarded { group_id, .. } => Some(*group_id),
            _ => None,
        })
        .collect()
}

#[test]
fn p0_4_a_queued_heartbeat_ack_cannot_revive_a_world_whose_fence_already_expired() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);

    // The hub stops answering; the last heartbeat goes out at 25 s, one second before the 26 s fence deadline.
    let mut last = None;
    let mut g1 = [0; 16];
    for step in 0..12 {
        if step == 10 {
            g1 = rig.capture(GAME, SaveReason::Periodic, &[1], 1);
            rig.fx();
        }
        let fx = rig.advance(2_000);
        if let Some(hb) = fx.heartbeats().first() {
            last = Some((*hb).clone());
        }
    }
    let hb = last.expect("an unanswered heartbeat");
    assert!(rig.core.fence_guard());

    // The driver was paused past the deadline; the ack arrives before any tick.
    rig.clock.advance_ms(1_500);
    let ack = rig.ack_frame(&hb, |_| HeartbeatVerdictKind::Renewed);
    let fx = rig.recv(conn, ack);

    assert!(fx.signals().iter().any(|s| matches!(s, LinkSignal::Fenced)));
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::Fenced)],
        "the expired world is dropped, not revived"
    );
    assert_eq!(discarded(&fx), vec![g1]);
    assert!(rig.core.game_view(GAME).is_none());
    assert!(
        rig.core.fence_guard(),
        "the newer ack lifts the fence for what comes next"
    );
    assert_eq!(rig.core.open_game(Rig::game_open(GAME, 1), [0; 32]), Ok(()));
}

#[test]
fn p1_5_a_take_ack_at_7s_without_a_tick_is_rejected_and_the_seat_is_aborted() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let ticket = rig.offer(conn, GAME, 1, 1, false);
    let attempt = rig.claim(conn, GAME, 1, &ticket);
    rig.take(1);
    rig.fx();

    rig.clock.advance_ms(7_000);
    let fx = rig.take_ack(conn, 1, attempt, SeatTakeVerdict::Active);

    assert!(!fx.signals().iter().any(|s| matches!(s, LinkSignal::SeatTakeActive { .. })));
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::SeatAbort { attempt_id, reason, .. }
        if *attempt_id == attempt && *reason == abort_reason::TIMEOUT)));
    assert!(fx.signals().iter().any(|s| matches!(
        s,
        LinkSignal::SeatLost {
            reason: SeatLostReason::Timeout,
            ..
        }
    )));
    assert_eq!(
        rig.core.take_status(1, 1),
        TakeStatus::Failed(Some(SeatOutcome::TimedOut))
    );
    assert_eq!(
        rig.core.attach_seat(GAME, 1, 1),
        Err(GameError::SeatNotReady)
    );
    // A repeat of the late ack stays ignored: the attempt is recorded as aborted.
    let again = rig.take_ack(conn, 1, attempt, SeatTakeVerdict::Active);
    assert!(again.signals().is_empty());
}

#[test]
fn p1_5_a_claim_ack_after_its_6s_deadline_without_a_tick_never_admits() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let ticket = rig.offer(conn, GAME, 1, 1, false);
    let handle = rig
        .core
        .claim_ticket(&ticket, Rig::target(GAME))
        .unwrap();
    rig.fx();

    rig.clock.advance_ms(7_000);
    let fx = rig.recv(
        conn,
        ControlFrame::SeatClaimAck {
            lease_id: 1,
            lease_epoch: 1,
            attempt_id: handle.attempt_id,
            verdict: SeatClaimVerdict::Admitting,
        },
    );
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::SeatAbort { attempt_id, .. } if *attempt_id == handle.attempt_id)));
    assert_eq!(
        rig.core.claim_status(&handle),
        ClaimStatus::Failed(Some(SeatOutcome::TimedOut))
    );
}

#[test]
fn p1_5_a_fresh_welcome_at_61s_without_a_tick_exits_76_instead_of_linking() {
    let mut rig = Rig::new();
    let (conn, hello) = rig.dial();
    assert_eq!(hello.resume_gen, 0);

    rig.clock.advance_ms(60_000);
    let frame = rig.welcome_frame(&hello, 1, vec![]);
    let fx = rig.recv(conn, frame);

    assert_eq!(rig.core.exit_reason(), Some(&ExitReason::FreshHelloExpired));
    assert_eq!(rig.core.state(), LinkState::FreshHelloExpired);
    assert!(
        fx.signals()
            .iter()
            .any(|s| matches!(s, LinkSignal::Exit(ExitReason::FreshHelloExpired)))
    );
    assert!(!fx.signals().iter().any(|s| matches!(s, LinkSignal::Linked { .. })));
}

#[test]
fn p1_10_a_welcome_with_an_active_key_acks_it_at_once() {
    let mut rig = Rig::new();
    let (conn, hello) = rig.dial();
    let fx = rig.welcome(conn, &hello);
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::KeysAck { active_key_id: 1 })));

    // No active key in the welcome: nothing to acknowledge.
    let mut rig = Rig::new();
    let (conn, hello) = rig.dial();
    let mut frame = rig.welcome_frame(&hello, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut frame {
        w.keys = vec![key_entry(1, KeyState::Compromised)];
    }
    let fx = rig.recv(conn, frame);
    assert!(!fx.has_frame(|f| matches!(f, ControlFrame::KeysAck { .. })));
}

#[test]
fn p1_7_receipts_report_every_committed_group_and_a_rejection_discards_the_queue() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    let g1 = rig.capture(GAME, SaveReason::Periodic, &[1], 1);
    let g2 = rig.capture(GAME, SaveReason::Periodic, &[1], 2);
    rig.fx();
    assert!(rig.core.has_unresolved_saves());

    let fx = rig.receipt(conn, g1, SaveOutcome::Committed);
    assert_eq!(saved(&fx), vec![g1]);
    let fx = rig.receipt(conn, g2, SaveOutcome::DuplicateOfCommitted);
    assert_eq!(saved(&fx), vec![g2]);
    assert!(!rig.core.has_unresolved_saves());

    let a = rig.capture(GAME, SaveReason::Periodic, &[1], 3);
    let b = rig.capture(GAME, SaveReason::Periodic, &[1], 4);
    rig.fx();
    let fx = rig.receipt(conn, a, SaveOutcome::Stale);
    assert_eq!(discarded(&fx), vec![a, b]);
    assert!(saved(&fx).is_empty());
    assert!(!rig.core.has_unresolved_saves());
}

#[test]
fn p1_7_a_released_by_final_verdict_commits_the_final_group_and_a_fence_discards_unresolved_ones() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    rig.join(conn, GAME, 2, false);
    let departed = rig
        .core
        .depart_seat(GAME, 1, SaveReason::Leave, Rig::images(&[1, 2], 1))
        .unwrap();
    let fx = rig.fx();
    let hb = rig.advance(2_000);
    let ack = rig.ack_frame(hb.heartbeats()[0], |s| {
        if s.lease_id == 1 {
            HeartbeatVerdictKind::ReleasedByFinal
        } else {
            HeartbeatVerdictKind::Renewed
        }
    });
    let fx2 = rig.recv(conn, ack);
    assert!(fx.groups().len() == 1);
    assert_eq!(saved(&fx2), vec![departed]);

    let pending = rig.capture(GAME, SaveReason::Periodic, &[2], 9);
    rig.fx();
    rig.clock.advance_ms(60_000);
    let fx = rig.advance(0);
    assert!(fx.signals().iter().any(|s| matches!(s, LinkSignal::Fenced)));
    assert_eq!(discarded(&fx), vec![pending]);
}

#[test]
fn p1_7_abort_game_local_tells_the_hub_discards_saves_and_reports_whether_the_game_existed() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    rig.join(conn, GAME, 1, false);
    let g1 = rig.capture(GAME, SaveReason::Periodic, &[1], 1);
    rig.fx();

    assert!(rig.core.abort_game_local(GAME, "departure capture failed".into()));
    let fx = rig.fx();
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::GameAbort { game_uid: GAME })));
    assert_eq!(
        fx.aborted_games(),
        vec![(GAME, GameAbortReason::Local("departure capture failed".into()))]
    );
    assert_eq!(discarded(&fx), vec![g1]);
    assert!(!rig.core.abort_game_local(GAME, "again".into()));
    assert!(!rig.core.has_unresolved_saves());
}

// ---- D8 observed_addr + dynamic GsEndpoint refresh ----

#[test]
fn public_reflexive_addr_filtering_rejects_non_public_and_accepts_global() {
    let v4 = |a, b, c, d, port| SocketAddr::from((std::net::Ipv4Addr::new(a, b, c, d), port));
    for addr in [
        v4(0, 0, 0, 0, 4000),
        v4(0, 1, 2, 3, 4000),
        v4(127, 0, 0, 1, 4000),
        v4(10, 0, 0, 1, 4000),
        v4(172, 16, 0, 1, 4000),
        v4(172, 31, 255, 254, 4000),
        v4(192, 168, 1, 1, 4000),
        v4(169, 254, 10, 20, 4000),
        v4(100, 64, 0, 1, 4000),
        v4(100, 127, 255, 254, 4000),
        v4(192, 0, 0, 1, 4000),
        v4(198, 18, 0, 1, 4000),
        v4(198, 19, 255, 254, 4000),
        v4(224, 0, 0, 1, 4000),
        v4(240, 0, 0, 1, 4000),
        v4(255, 255, 255, 255, 4000),
        v4(203, 0, 113, 5, 0),
        "[::]:4000".parse().unwrap(),
        "[::1]:4000".parse().unwrap(),
        "[fe80::1]:4000".parse().unwrap(),
        "[fc00::1]:4000".parse().unwrap(),
        "[fd12:3456::1]:4000".parse().unwrap(),
        "[ff02::1]:4000".parse().unwrap(),
        "[2001:db8::1]:4000".parse().unwrap(),
        "[::ffff:203.0.113.5]:4000".parse().unwrap(),
        "[2001:4860:4860::8888]:0".parse().unwrap(),
    ] {
        assert!(!is_public_reflexive_addr(addr), "{addr} must be rejected");
    }

    for addr in [
        v4(1, 1, 1, 1, 4000),
        v4(8, 8, 8, 8, 6112),
        v4(100, 63, 255, 255, 4000),
        v4(100, 128, 0, 1, 4000),
        v4(172, 15, 255, 255, 4000),
        v4(172, 32, 0, 1, 4000),
        v4(198, 51, 100, 7, 4000),
        v4(203, 0, 113, 5, 4000),
        "[2001:4860:4860::8888]:4000".parse().unwrap(),
        "[2606:4700:4700::1111]:4000".parse().unwrap(),
    ] {
        assert!(is_public_reflexive_addr(addr), "{addr} must be accepted");
    }
}

#[test]
fn welcome_and_heartbeat_observed_addr_refresh_endpoint_and_survive_static_base_updates() {
    let mut rig = Rig::new();
    let static_base = rig.core.cfg.endpoint.clone();
    assert_eq!(static_base.candidates, vec!["127.0.0.1:4000".parse::<SocketAddr>().unwrap()]);

    let (conn, hello) = rig.dial();
    let wan1: SocketAddr = "203.0.113.10:4000".parse().unwrap();
    let mut welcome = rig.welcome_frame(&hello, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut welcome {
        w.observed_addr = Some(wan1);
    }
    let fx = rig.recv(conn, welcome);
    let first_hb = fx.heartbeats()[0];
    assert_eq!(
        first_hb.endpoint.candidates,
        vec![wan1],
        "loopback fallback dropped and public observed_addr published on first heartbeat"
    );

    // Static startup endpoint passed by publish_heartbeat must not clobber dynamic observed_addr.
    rig.core.update_base_endpoint(static_base.clone());
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![wan1]);

    // Private/loopback observed_addr in HeartbeatAck is ignored.
    let mut ack = rig.ack_frame(first_hb, |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack {
        a.observed_addr = Some(SocketAddr::from((std::net::Ipv4Addr::new(192, 168, 1, 50), 4000)));
    }
    rig.recv(conn, ack);
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![wan1]);

    // WAN IP change replaces the previous reflexive addr cleanly.
    let fx = rig.advance(2_000);
    let hb2 = fx.heartbeats()[0];
    let wan2: SocketAddr = "198.51.100.22:4500".parse().unwrap();
    let mut ack2 = rig.ack_frame(hb2, |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack2 {
        a.observed_addr = Some(wan2);
    }
    rig.recv(conn, ack2);
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![wan2]);

    // Next heartbeat carries the updated WAN IP.
    let fx = rig.advance(2_000);
    assert_eq!(fx.heartbeats()[0].endpoint.candidates, vec![wan2]);

    // IPv6 observed_addr with non-zero flowinfo/scope_id is canonicalized to zero flowinfo/scope_id.
    let v6_ip: Ipv6Addr = "2001:4860:4860::8888".parse().unwrap();
    let dirty_v6 = SocketAddr::V6(SocketAddrV6::new(v6_ip, 4000, 7, 3));
    let clean_v6 = SocketAddr::new(IpAddr::V6(v6_ip), 4000);
    let mut ack3 = rig.ack_frame(fx.heartbeats()[0], |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack3 {
        a.observed_addr = Some(dirty_v6);
    }
    rig.recv(conn, ack3);
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![clean_v6]);
    assert!(d2_realm::encode_gs_endpoint(&rig.core.cfg.endpoint).is_ok());

    // Four IPv6 base candidates + public IPv4 observed_addr puts IPv4 first and keeps 3 IPv6s for dual-stack.
    let four_v6 = GsEndpoint {
        player_hosted: false,
        candidates: vec![
            "[2001:4860:4860::1]:4000".parse().unwrap(),
            "[2001:4860:4860::2]:4000".parse().unwrap(),
            "[2001:4860:4860::3]:4000".parse().unwrap(),
            "[2001:4860:4860::4]:4000".parse().unwrap(),
        ],
        node_cert_sha256: CERT,
    };
    rig.core.update_base_endpoint(four_v6);
    let fx = rig.advance(2_000);
    let mut ack4 = rig.ack_frame(fx.heartbeats()[0], |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack4 {
        a.observed_addr = Some(wan1);
    }
    rig.recv(conn, ack4);
    assert_eq!(
        rig.core.cfg.endpoint.candidates,
        vec![
            wan1,
            "[2001:4860:4860::1]:4000".parse::<SocketAddr>().unwrap(),
            "[2001:4860:4860::2]:4000".parse::<SocketAddr>().unwrap(),
            "[2001:4860:4860::3]:4000".parse::<SocketAddr>().unwrap(),
        ]
    );
}

// ---- D7 PunchHint ----

#[test]
fn punch_hint_validates_seat_clamps_delay_and_ignores_stale_without_dropping_link() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let _ticket = rig.offer(conn, GAME, 1, 1, false);
    let peer: SocketAddr = "203.0.113.99:51234".parse().unwrap();
    let nonce_hash = [0xAB; 32];
    let hub_now = WALL0 + rig.now();

    // Exact delay inside 0..=2000ms.
    let fx = rig.recv(
        conn,
        ControlFrame::PunchHint(PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: peer,
            punch_start_hub_ms: hub_now + 750,
        }),
    );
    assert_eq!(fx.punches(), vec![(peer, nonce_hash, Duration::from_millis(750))]);
    assert_eq!(fx.closes(), 0);

    // Delay > 2000ms is clamped to 2000ms.
    let fx = rig.recv(
        conn,
        ControlFrame::PunchHint(PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: peer,
            punch_start_hub_ms: hub_now + 9_999,
        }),
    );
    assert_eq!(fx.punches(), vec![(peer, nonce_hash, Duration::from_millis(2_000))]);

    // Past punch_start_hub_ms saturates to 0ms.
    let fx = rig.recv(
        conn,
        ControlFrame::PunchHint(PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: peer,
            punch_start_hub_ms: hub_now - 500,
        }),
    );
    assert_eq!(fx.punches(), vec![(peer, nonce_hash, Duration::ZERO)]);

    // Stale / mismatched lease_id, lease_epoch, game_uid or bad peer are ignored without closing the link.
    for bad in [
        PunchHint {
            lease_id: 99,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: peer,
            punch_start_hub_ms: hub_now,
        },
        PunchHint {
            lease_id: 1,
            lease_epoch: 2,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: peer,
            punch_start_hub_ms: hub_now,
        },
        PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: OTHER_GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: peer,
            punch_start_hub_ms: hub_now,
        },
        PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: "203.0.113.99:0".parse().unwrap(),
            punch_start_hub_ms: hub_now,
        },
        PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: "0.0.0.0:5000".parse().unwrap(),
            punch_start_hub_ms: hub_now,
        },
        PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: SocketAddr::from((std::net::Ipv4Addr::new(224, 0, 0, 1), 5000)),
            punch_start_hub_ms: hub_now,
        },
    ] {
        let fx = rig.recv(conn, ControlFrame::PunchHint(bad));
        assert!(fx.punches().is_empty(), "invalid hint must not punch: {bad:?}");
        assert_eq!(fx.closes(), 0, "invalid hint must not drop the link");
    }
    assert_eq!(rig.core.state(), LinkState::Linked);

    // Also works for an already attached seat.
    rig.join(conn, GAME, 2, false);
    let fx = rig.recv(
        conn,
        ControlFrame::PunchHint(PunchHint {
            lease_id: 2,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: peer,
            punch_start_hub_ms: hub_now + 250,
        }),
    );
    assert_eq!(fx.punches(), vec![(peer, nonce_hash, Duration::from_millis(250))]);
}

#[test]
fn punch_limiter_enforces_cap_and_releases_on_drop_and_panic() {
    let limiter = PunchLimiter::new(MAX_CONCURRENT_PUNCHES);
    let mut slots = Vec::new();
    for _ in 0..MAX_CONCURRENT_PUNCHES {
        slots.push(limiter.try_acquire().expect("slot below cap"));
    }
    assert_eq!(limiter.active_count(), MAX_CONCURRENT_PUNCHES);
    assert!(limiter.try_acquire().is_none(), "excess hint must be dropped at cap");

    slots.pop();
    assert_eq!(limiter.active_count(), MAX_CONCURRENT_PUNCHES - 1);
    let panic_slot = limiter.try_acquire().expect("reclaimed slot");
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = panic_slot;
        panic!("simulated punch worker unwind");
    }));
    assert_eq!(limiter.active_count(), MAX_CONCURRENT_PUNCHES - 1);
    drop(slots);
    assert_eq!(limiter.active_count(), 0);
}

// ---- D10 D2JR audit chain & seat account_ref ----

#[test]
fn audit_chain_sanitizes_fields_avoids_seq_gaps_on_queue_full_and_retries_across_reconnect() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let mut verifier = AuditChainVerifier::new();

    // Event 0: control chars stripped, UTF-8 char-boundary truncated, detail clamped, hub_unix_ms filled.
    let mut ev0 = AuditEvent::new(AuditEventKind::ItemDrop, 0, GAME);
    ev0.lease_id = 1;
    ev0.account_ref = [0x11; 16];
    ev0.character = format!("He\0ro\n\t{}", "é".repeat(20));
    ev0.detail = vec![0xCD; MAX_AUDIT_DETAIL_LEN + 128];
    assert!(rig.core.emit_audit(ev0));
    let journals = rig.fx().journals();
    assert_eq!(journals.len(), 1);
    let (sent_conn, seq0, bytes0) = &journals[0];
    assert_eq!((*sent_conn, *seq0), (conn, 0));

    let verified0 = verifier.verify_wire(bytes0).unwrap();
    assert_eq!(verified0.seq, 0);
    assert_eq!(verified0.prev_hash, AUDIT_GENESIS_HASH);
    assert_eq!(verified0.event.hub_unix_ms, WALL0 + rig.now());
    assert!(!verified0.event.character.chars().any(char::is_control));
    assert!(verified0.event.character.len() <= MAX_AUDIT_CHARACTER_LEN);
    assert!(verified0.event.character.starts_with("Hero"));
    assert_eq!(verified0.event.detail.len(), MAX_AUDIT_DETAIL_LEN);

    // Simulate transient send failure + disconnect: seq 0 must stay at front and resend on reconnect.
    rig.core.on_journal_sent(conn, 0, false);
    assert!(rig.fx().journals().is_empty());
    assert!(rig.core.has_pending_journal());

    // Emit seq 1 while seq 0 is still queued; nothing new sent while disconnected.
    rig.core.on_conn_closed(conn, None);
    rig.fx();
    assert!(rig.core.emit_audit(AuditEvent::new(AuditEventKind::BossKill, 0, GAME)));
    assert!(rig.fx().journals().is_empty());

    rig.clock.advance_ms(300);
    let (conn2, hello) = rig.dial();
    let fx = rig.welcome(conn2, &hello);
    let resent = fx.journals();
    assert_eq!(resent.len(), 1);
    assert_eq!((resent[0].0, resent[0].1), (conn2, 0));
    assert_eq!(resent[0].2.as_ref(), bytes0.as_ref());

    // Confirm seq 0 -> immediately pumps seq 1.
    rig.core.on_journal_sent(conn2, 0, true);
    let next = rig.fx().journals();
    assert_eq!(next.len(), 1);
    assert_eq!((next[0].0, next[0].1), (conn2, 1));
    let verified1 = verifier.verify_wire(&next[0].2).unwrap();
    assert_eq!(verified1.seq, 1);
    assert_eq!(verified1.prev_hash, verified0.record_digest);
    rig.core.on_journal_sent(conn2, 1, true);
    assert!(!rig.core.has_pending_journal());

    // Disconnect and fill the queue to MAX_JOURNAL_QUEUE; excess drops BEFORE push so no seq gaps occur.
    rig.core.on_conn_closed(conn2, None);
    rig.fx();
    for i in 0..MAX_JOURNAL_QUEUE {
        let mut ev = AuditEvent::new(AuditEventKind::GoldDelta, 0, GAME);
        ev.amount_delta = i as i64;
        assert!(rig.core.emit_audit(ev), "event {i} should enqueue");
    }
    assert!(
        !rig.core.emit_audit(AuditEvent::new(AuditEventKind::XpGain, 0, GAME)),
        "overflow event must be dropped before pushing to chain"
    );

    rig.clock.advance_ms(300);
    let (conn3, hello3) = rig.dial();
    let mut fx = rig.welcome(conn3, &hello3);
    for expected_seq in 2..(2 + MAX_JOURNAL_QUEUE as u64) {
        let batch = fx.journals();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].1, expected_seq);
        verifier.verify_wire(&batch[0].2).unwrap();
        rig.core.on_journal_sent(conn3, expected_seq, true);
        fx = rig.fx();
    }
    assert!(!rig.core.has_pending_journal());

    // Next event after overflow has the exact contiguous sequence number and valid prev_hash.
    assert!(rig.core.emit_audit(AuditEvent::new(AuditEventKind::SeatLeave, 0, GAME)));
    let after = rig.fx().journals();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].1, 2 + MAX_JOURNAL_QUEUE as u64);
    let rec = JournalRecord::decode(&after[0].2).unwrap();
    assert_eq!(rec.seq, 2 + MAX_JOURNAL_QUEUE as u64);
    verifier.verify_wire(&after[0].2).unwrap();
}

#[test]
fn claim_grant_and_seat_account_ref_retain_account_ref_until_release() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let ticket = rig.offer(conn, GAME, 7, 1, false);
    let expected_ref = [7u8; 16];
    assert_eq!(rig.core.seat_account_ref(7), Some(expected_ref));

    let handle = rig.core.claim_ticket(&ticket, Rig::target(GAME)).unwrap();
    rig.fx();
    rig.recv(
        conn,
        ControlFrame::SeatClaimAck {
            lease_id: 7,
            lease_epoch: 1,
            attempt_id: handle.attempt_id,
            verdict: SeatClaimVerdict::Admitting,
        },
    );
    let ClaimStatus::Admitting(grant) = rig.core.claim_status(&handle) else {
        panic!("expected admitting grant");
    };
    assert_eq!(grant.account_ref, expected_ref);

    rig.core
        .verify_stage_b(7, 1, MANIFEST, owner(USER_HASH, 4), 4)
        .unwrap();
    rig.take(7);
    rig.take_ack(conn, 7, handle.attempt_id, SeatTakeVerdict::Active);
    rig.core.attach_seat(GAME, 7, 1).unwrap();
    assert_eq!(
        rig.core.seat_account_ref(7),
        Some(expected_ref),
        "account_ref survives attach_seat"
    );

    let g = rig
        .core
        .depart_seat(GAME, 7, SaveReason::Leave, Rig::images(&[7], 1))
        .unwrap();
    rig.fx();
    rig.receipt(conn, g, SaveOutcome::Committed);
    assert_eq!(rig.core.seat_account_ref(7), None, "cleaned up after release");
}

// ---- Hello refusal diagnostics & rate-limiting ----

#[test]
fn hello_refusal_diagnostics_format_sanitize_rate_limit_and_preserve_exit_codes() {
    assert_eq!(format_refusal_code(CODE_LSUP), "LSUP (0x4c535550)");
    assert_eq!(format_refusal_code(CODE_LREV), "LREV (0x4c524556)");
    assert_eq!(format_refusal_code(CODE_LPRO), "LPRO (0x4c50524f)");
    assert_eq!(format_refusal_code(u32::from_be_bytes(*b"LREF")), "LREF (0x4c524546)");
    assert_eq!(format_refusal_code(u32::from_be_bytes(*b"NAUT")), "NAUT (0x4e415554)");
    assert_eq!(format_refusal_code(0x0001_0203), "0x00010203");

    let mut rig = Rig::new();
    let code_lref = u32::from_be_bytes(*b"LREF");
    let code_naut = u32::from_be_bytes(*b"NAUT");

    // First refusal logs with sanitized reason and never prints hello_nonce.
    let (conn1, hello1) = rig.dial();
    rig.recv(
        conn1,
        ControlFrame::Refused(Refused {
            hello_nonce: hello1.hello_nonce,
            attempt_no: hello1.attempt_no,
            code: code_lref,
            reason: format!("hub\n\t\0 busy {}", "x".repeat(300)),
        }),
    );
    assert_eq!(rig.core.refusal_logs.len(), 1);
    assert!(rig.core.refusal_logs[0].contains("LREF (0x4c524546)"));
    assert!(!rig.core.refusal_logs[0].contains('\n'));
    assert!(!rig.core.refusal_logs[0].contains('\0'));
    assert!(rig.core.refusal_logs[0].len() < 320);
    assert!(rig.core.exit_reason().is_none());

    // Identical refusal within 30s is rate-limited.
    rig.clock.advance_ms(5_000);
    let (conn2, hello2) = rig.dial();
    rig.recv(
        conn2,
        ControlFrame::Refused(Refused {
            hello_nonce: hello2.hello_nonce,
            attempt_no: hello2.attempt_no,
            code: code_lref,
            reason: format!("hub\n\t\0 busy {}", "x".repeat(300)),
        }),
    );
    assert_eq!(rig.core.refusal_logs.len(), 1, "identical refusal within 30s suppressed");

    // Identical refusal after 30s logs again.
    rig.clock.advance_ms(25_000);
    let (conn3, hello3) = rig.dial();
    rig.recv(
        conn3,
        ControlFrame::Refused(Refused {
            hello_nonce: hello3.hello_nonce,
            attempt_no: hello3.attempt_no,
            code: code_lref,
            reason: format!("hub\n\t\0 busy {}", "x".repeat(300)),
        }),
    );
    assert_eq!(rig.core.refusal_logs.len(), 2, "identical refusal after 30s logged");

    // Different (code, reason) logs immediately.
    rig.clock.advance_ms(5_000);
    let (conn4, hello4) = rig.dial();
    rig.recv(
        conn4,
        ControlFrame::Refused(Refused {
            hello_nonce: hello4.hello_nonce,
            attempt_no: hello4.attempt_no,
            code: code_naut,
            reason: "cert denied".into(),
        }),
    );
    assert_eq!(rig.core.refusal_logs.len(), 3);
    assert!(rig.core.refusal_logs[2].contains("NAUT (0x4e415554)"));

    // Terminal LSUP logs and preserves exit code 75.
    rig.clock.advance_ms(5_000);
    let (conn5, hello5) = rig.dial();
    rig.recv(
        conn5,
        ControlFrame::Refused(Refused {
            hello_nonce: hello5.hello_nonce,
            attempt_no: hello5.attempt_no,
            code: CODE_LSUP,
            reason: "replaced".into(),
        }),
    );
    assert_eq!(rig.core.refusal_logs.len(), 4);
    assert!(rig.core.refusal_logs[3].contains("LSUP (0x4c535550)"));
    assert_eq!(rig.core.exit_reason(), Some(&ExitReason::Superseded));
    assert_eq!(ExitReason::Superseded.code(), 75);
}

#[test]
fn transient_journal_send_failure_schedules_wake_and_retries_on_tick() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let mut ev = d2_link::AuditEvent::new(d2_link::AuditEventKind::SeatJoin, 0, GAME);
    ev.lease_id = 11;
    ev.character = "RetryHero".into();
    assert!(rig.core.emit_audit(ev));

    let fx = rig.fx();
    let sent: Vec<u64> = fx
        .0
        .iter()
        .filter_map(|e| match e {
            Effect::SendJournal { seq, .. } => Some(*seq),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [0]);

    // Transient failure while still welcomed must schedule a wake and NOT stall until reconnect.
    rig.core.on_journal_sent(conn, 0, false);
    assert!(rig.core.has_pending_journal());
    let now = rig.core.now_ms();
    let wake = rig.core.next_wake_ms().expect("retry wake scheduled");
    assert!(wake <= now + 500);

    // Before retry deadline, tick does not resend.
    let early = rig.advance(250);
    assert!(
        !early
            .0
            .iter()
            .any(|e| matches!(e, Effect::SendJournal { .. }))
    );

    // At retry deadline, tick retries seq 0 in-order.
    let retry = rig.advance(250);
    let resent: Vec<u64> = retry
        .0
        .iter()
        .filter_map(|e| match e {
            Effect::SendJournal { seq, .. } => Some(*seq),
            _ => None,
        })
        .collect();
    assert_eq!(resent, [0]);

    rig.core.on_journal_sent(conn, 0, true);
    assert!(!rig.core.has_pending_journal());
}

#[test]
fn observed_public_ipv4_replaces_non_public_ipv4_when_base_endpoint_is_full() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    let private_v4 = SocketAddr::from((std::net::Ipv4Addr::new(10, 0, 0, 5), 4000));
    let v6_1: SocketAddr = "[2606:4700::1]:4000".parse().unwrap();
    let v6_2: SocketAddr = "[2606:4700::2]:4000".parse().unwrap();
    let v6_3: SocketAddr = "[2606:4700::3]:4000".parse().unwrap();
    let public_v4: SocketAddr = "203.0.113.34:4000".parse().unwrap();

    rig.core.update_base_endpoint(d2_realm::GsEndpoint {
        player_hosted: false,
        candidates: vec![private_v4, v6_1, v6_2, v6_3],
        node_cert_sha256: [0x11; 32],
    });
    let hb_fx = rig.advance(2_000);
    let hb_seq = hb_fx.heartbeats()[0].hb_seq;
    rig.recv(
        conn,
        ControlFrame::HeartbeatAck(d2_link::HeartbeatAck {
            hb_seq,
            hub_unix_ms: 1_700_000_005_000,
            granted_ttl_ms: 30_000,
            verdicts: Vec::new(),
            observed_addr: Some(public_v4),
        }),
    );
    let next_hb = rig.advance(2_000);
    assert_eq!(
        next_hb.heartbeats()[0].endpoint.candidates,
        vec![public_v4, v6_1, v6_2, v6_3]
    );
}

#[test]
fn welcome_ipv6_observed_addr_populates_first_and_strips_loopback() {
    let mut rig = Rig::new();
    let (conn, hello) = rig.dial();
    let v6: SocketAddr = "[2606:4700:4700::1111]:4000".parse().unwrap();
    let mut welcome = rig.welcome_frame(&hello, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut welcome {
        w.observed_addr = Some(v6);
    }
    let fx = rig.recv(conn, welcome);
    let first_hb = fx.heartbeats()[0];
    assert_eq!(first_hb.endpoint.candidates, vec![v6]);
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6]);

    let v4_pub: SocketAddr = "203.0.113.10:4000".parse().unwrap();
    rig.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec!["127.0.0.1:4000".parse().unwrap(), v4_pub],
        node_cert_sha256: CERT,
    });
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6, v4_pub]);
}

#[test]
fn rotating_ipv6_observed_addr_evicts_previous_addr_even_from_base_endpoint() {
    let v6_old: SocketAddr = "[2605:59c8:1000::10]:4000".parse().unwrap();
    let v6_new: SocketAddr = "[2605:59c8:2000::20]:4000".parse().unwrap();
    let v4_pub: SocketAddr = "203.0.113.44:4000".parse().unwrap();

    // Case (a): V6_old was only observed, never in base_endpoint.
    let mut rig = Rig::new();
    let (conn, hello) = rig.dial();
    let mut welcome = rig.welcome_frame(&hello, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut welcome {
        w.observed_addr = Some(v6_old);
    }
    let fx = rig.recv(conn, welcome);
    let hb1 = fx.heartbeats()[0];
    assert_eq!(hb1.endpoint.candidates, vec![v6_old]);

    let mut ack = rig.ack_frame(hb1, |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack {
        a.observed_addr = Some(v6_new);
    }
    rig.recv(conn, ack);
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6_new]);
    let fx2 = rig.advance(2_000);
    assert_eq!(fx2.heartbeats()[0].endpoint.candidates, vec![v6_new]);

    // Case (b): V6_old was also discovered into base_endpoint at startup.
    let mut rig_b = Rig::new();
    rig_b.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec![v6_old, v4_pub],
        node_cert_sha256: CERT,
    });
    let (conn_b, hello_b) = rig_b.dial();
    let mut welcome_b = rig_b.welcome_frame(&hello_b, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut welcome_b {
        w.observed_addr = Some(v6_old);
    }
    let fx_b = rig_b.recv(conn_b, welcome_b);
    let hb_b1 = fx_b.heartbeats()[0];
    assert_eq!(hb_b1.endpoint.candidates, vec![v6_old, v4_pub]);

    let mut ack_b = rig_b.ack_frame(hb_b1, |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack_b {
        a.observed_addr = Some(v6_new);
    }
    rig_b.recv(conn_b, ack_b);
    assert_eq!(rig_b.core.cfg.endpoint.candidates, vec![v6_new, v4_pub]);
    assert!(!rig_b.core.cfg.endpoint.candidates.contains(&v6_old));
    let fx_b2 = rig_b.advance(2_000);
    assert_eq!(
        fx_b2.heartbeats()[0].endpoint.candidates,
        vec![v6_new, v4_pub]
    );

    // If a previously retired IPv6 later returns, it becomes active again at index 0.
    let mut ack_b2 = rig_b.ack_frame(fx_b2.heartbeats()[0], |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack_b2 {
        a.observed_addr = Some(v6_old);
    }
    rig_b.recv(conn_b, ack_b2);
    assert_eq!(rig_b.core.cfg.endpoint.candidates, vec![v6_old, v4_pub]);
}

#[test]
fn full_base_endpoint_prioritizes_rotated_ipv6_observed_addr_and_preserves_dual_stack() {
    let v6_1: SocketAddr = "[2001:4860:4860::1]:4000".parse().unwrap();
    let v6_2: SocketAddr = "[2001:4860:4860::2]:4000".parse().unwrap();
    let v6_3: SocketAddr = "[2001:4860:4860::3]:4000".parse().unwrap();
    let v6_4: SocketAddr = "[2001:4860:4860::4]:4000".parse().unwrap();
    let v6_new: SocketAddr = "[2605:59c8:3000::99]:4000".parse().unwrap();
    let v4_pub: SocketAddr = "198.51.100.77:4000".parse().unwrap();
    let v4_priv: SocketAddr = SocketAddr::from(([10, 0, 0, 12], 4000));

    // 4 startup IPv6s + rotated IPv6 observed_addr -> V6_new at index 0, never dropped.
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec![v6_1, v6_2, v6_3, v6_4],
        node_cert_sha256: CERT,
    });
    let hb_fx = rig.advance(2_000);
    let mut ack = rig.ack_frame(hb_fx.heartbeats()[0], |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack {
        a.observed_addr = Some(v6_new);
    }
    rig.recv(conn, ack);
    assert_eq!(
        rig.core.cfg.endpoint.candidates,
        vec![v6_new, v6_1, v6_2, v6_3]
    );

    // 3 startup IPv6s + 1 public IPv4 + rotated IPv6 -> V6_new at index 0 and IPv4 preserved.
    rig.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec![v6_1, v6_2, v6_3, v4_pub],
        node_cert_sha256: CERT,
    });
    assert_eq!(
        rig.core.cfg.endpoint.candidates,
        vec![v6_new, v6_1, v6_2, v4_pub]
    );

    // 3 startup IPv6s + 1 non-public IPv4 + rotated IPv6 -> IPv4 still preserved for dual-stack.
    rig.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec![v6_1, v6_2, v6_3, v4_priv],
        node_cert_sha256: CERT,
    });
    assert_eq!(
        rig.core.cfg.endpoint.candidates,
        vec![v6_new, v6_1, v6_2, v4_priv]
    );
}

#[test]
fn full_base_endpoint_prioritizes_rotated_ipv4_observed_addr_and_preserves_ipv6() {
    let v4_1: SocketAddr = "203.0.113.11:4000".parse().unwrap();
    let v4_2: SocketAddr = "203.0.113.12:4000".parse().unwrap();
    let v4_3: SocketAddr = "203.0.113.13:4000".parse().unwrap();
    let v4_new: SocketAddr = "198.51.100.88:4000".parse().unwrap();
    let v6_1: SocketAddr = "[2606:4700::1]:4000".parse().unwrap();
    let v6_2: SocketAddr = "[2606:4700::2]:4000".parse().unwrap();
    let v6_3: SocketAddr = "[2606:4700::3]:4000".parse().unwrap();

    // 1 public IPv4 + 3 IPv6s + rotated public IPv4 -> V4_new at index 0 and IPv6 preserved.
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec![v4_1, v6_1, v6_2, v6_3],
        node_cert_sha256: CERT,
    });
    let hb_fx = rig.advance(2_000);
    let mut ack = rig.ack_frame(hb_fx.heartbeats()[0], |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack {
        a.observed_addr = Some(v4_new);
    }
    rig.recv(conn, ack);
    assert_eq!(
        rig.core.cfg.endpoint.candidates,
        vec![v4_new, v4_1, v6_1, v6_2]
    );

    // 3 public IPv4s + 1 IPv6 at tail + rotated public IPv4 -> V4_new at index 0 and IPv6 preserved.
    rig.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec![v4_1, v4_2, v4_3, v6_1],
        node_cert_sha256: CERT,
    });
    assert_eq!(
        rig.core.cfg.endpoint.candidates,
        vec![v4_new, v4_1, v4_2, v6_1]
    );
}

#[test]
fn punch_hint_accepts_ipv6_and_rejects_v4_mapped_invalid_peers() {
    let mut rig = Rig::new();
    let conn = rig.link_up();
    rig.open(GAME, 1);
    let _ticket = rig.offer(conn, GAME, 1, 1, false);
    let nonce_hash = [0xCD; 32];
    let hub_now = WALL0 + rig.now();

    let v6_ip: Ipv6Addr = "2001:4860:4860::8888".parse().unwrap();
    let dirty_v6 = SocketAddr::V6(SocketAddrV6::new(v6_ip, 51234, 9, 4));
    let clean_v6 = SocketAddr::new(IpAddr::V6(v6_ip), 51234);
    let fx = rig.recv(
        conn,
        ControlFrame::PunchHint(PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: dirty_v6,
            punch_start_hub_ms: hub_now + 300,
        }),
    );
    assert_eq!(
        fx.punches(),
        vec![(clean_v6, nonce_hash, Duration::from_millis(300))]
    );
    assert_eq!(fx.closes(), 0);

    // Valid IPv4-mapped IPv6 unicast folds to canonical IPv4 in Effect::Punch.
    let mapped_valid: SocketAddr = "[::ffff:203.0.113.99]:51234".parse().unwrap();
    let canonical_v4: SocketAddr = "203.0.113.99:51234".parse().unwrap();
    let fx = rig.recv(
        conn,
        ControlFrame::PunchHint(PunchHint {
            lease_id: 1,
            lease_epoch: 1,
            game_uid: GAME,
            ticket_nonce_hash: nonce_hash,
            punch_peer: mapped_valid,
            punch_start_hub_ms: hub_now,
        }),
    );
    assert_eq!(
        fx.punches(),
        vec![(canonical_v4, nonce_hash, Duration::ZERO)]
    );

    for bad_peer in [
        SocketAddr::new(std::net::Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().into(), 4000),
        SocketAddr::new(std::net::Ipv4Addr::new(224, 0, 0, 1).to_ipv6_mapped().into(), 4000),
        SocketAddr::new(std::net::Ipv4Addr::BROADCAST.to_ipv6_mapped().into(), 4000),
    ] {
        let fx = rig.recv(
            conn,
            ControlFrame::PunchHint(PunchHint {
                lease_id: 1,
                lease_epoch: 1,
                game_uid: GAME,
                ticket_nonce_hash: nonce_hash,
                punch_peer: bad_peer,
                punch_start_hub_ms: hub_now,
            }),
        );
        assert!(
            fx.punches().is_empty(),
            "v4-mapped invalid peer {bad_peer} must not punch"
        );
        assert_eq!(fx.closes(), 0);
    }
    assert_eq!(rig.core.state(), LinkState::Linked);
}

#[test]
fn dual_family_welcome_v6_and_alt_v4_publishes_both_and_heartbeats_immediately() {
    let v6_obs: SocketAddr = "[2406:da14:100::10]:4000".parse().unwrap();
    let v4_obs: SocketAddr = "203.0.113.50:41234".parse().unwrap();
    let v6_base: SocketAddr = "[2001:4860:4860::1]:4000".parse().unwrap();
    let v4_base: SocketAddr = "198.51.100.20:4000".parse().unwrap();
    let v6_extra: SocketAddr = "[2001:4860:4860::2]:4000".parse().unwrap();

    let mut rig = Rig::new();
    rig.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec!["127.0.0.1:4000".parse().unwrap(), v6_base, v4_base, v6_extra],
        node_cert_sha256: CERT,
    });
    let (conn, hello) = rig.dial();
    let mut welcome = rig.welcome_frame(&hello, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut welcome {
        w.observed_addr = Some(v6_obs);
    }
    let fx = rig.recv(conn, welcome);
    assert_eq!(fx.heartbeats().len(), 1);
    assert_eq!(
        fx.heartbeats()[0].endpoint.candidates,
        vec![v6_obs, v6_base, v4_base, v6_extra]
    );
    assert_eq!(rig.core.state(), LinkState::Linked);

    assert!(rig.core.on_alt_observed_addr(v4_obs));
    assert_eq!(
        rig.core.cfg.endpoint.candidates,
        vec![v6_obs, v4_obs, v6_base, v4_base]
    );
    let alt_fx = rig.fx();
    assert_eq!(alt_fx.heartbeats().len(), 1);
    assert_eq!(
        alt_fx.heartbeats()[0].endpoint.candidates,
        vec![v6_obs, v4_obs, v6_base, v4_base]
    );

    assert!(!rig.core.on_alt_observed_addr(v4_obs));
    assert!(rig.fx().heartbeats().is_empty());

    // Reverse primary family: Welcome(V4) + alt(V6) puts V4 at index 0 and V6 at index 1.
    let mut rig_v4 = Rig::new();
    let (conn_v4, hello_v4) = rig_v4.dial();
    let mut welcome_v4 = rig_v4.welcome_frame(&hello_v4, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut welcome_v4 {
        w.observed_addr = Some(v4_obs);
    }
    rig_v4.recv(conn_v4, welcome_v4);
    assert!(rig_v4.core.on_alt_observed_addr(v6_obs));
    assert_eq!(rig_v4.core.cfg.endpoint.candidates, vec![v4_obs, v6_obs]);
    let rev_fx = rig_v4.fx();
    assert_eq!(rev_fx.heartbeats().len(), 1);
    assert_eq!(rev_fx.heartbeats()[0].endpoint.candidates, vec![v4_obs, v6_obs]);

    // Before Welcome, on_alt_observed_addr updates the slot without emitting a heartbeat.
    let mut rig_pre = Rig::new();
    let (_conn_pre, _hello_pre) = rig_pre.dial();
    assert_eq!(rig_pre.core.state(), LinkState::AwaitWelcome);
    assert!(rig_pre.core.on_alt_observed_addr(v4_obs));
    assert_eq!(rig_pre.core.cfg.endpoint.candidates, vec![v4_obs]);
    assert!(rig_pre.fx().heartbeats().is_empty());
}

#[test]
fn dual_family_rotation_preserves_other_family_and_evicts_rotated_addr_per_family() {
    let v6_old: SocketAddr = "[2406:da14:100::1]:4000".parse().unwrap();
    let v6_new: SocketAddr = "[2406:da14:200::2]:4000".parse().unwrap();
    let v4_old: SocketAddr = "203.0.113.10:4000".parse().unwrap();
    let v4_new: SocketAddr = "203.0.113.20:41234".parse().unwrap();

    let mut rig = Rig::new();
    rig.core.update_base_endpoint(GsEndpoint {
        player_hosted: false,
        candidates: vec![v6_old, v4_old],
        node_cert_sha256: CERT,
    });
    let (conn, hello) = rig.dial();
    let mut welcome = rig.welcome_frame(&hello, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut welcome {
        w.observed_addr = Some(v6_old);
    }
    let fx = rig.recv(conn, welcome);
    let hb1 = fx.heartbeats()[0];
    assert_eq!(hb1.endpoint.candidates, vec![v6_old, v4_old]);

    // Populate alt observed_v4 with v4_old (same as base, so endpoint does not change yet).
    assert!(!rig.core.on_alt_observed_addr(v4_old));
    assert!(rig.fx().heartbeats().is_empty());

    // Rotating V6_old -> V6_new preserves observed_v4 and evicts V6_old even from base_endpoint.
    let mut ack = rig.ack_frame(hb1, |_| HeartbeatVerdictKind::Renewed);
    if let ControlFrame::HeartbeatAck(a) = &mut ack {
        a.observed_addr = Some(v6_new);
    }
    rig.recv(conn, ack);
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6_new, v4_old]);
    assert!(!rig.core.cfg.endpoint.candidates.contains(&v6_old));

    // Rotating V4_old -> V4_new preserves observed_v6, evicts V4_old, and heartbeats immediately.
    assert!(rig.core.on_alt_observed_addr(v4_new));
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6_new, v4_new]);
    assert!(!rig.core.cfg.endpoint.candidates.contains(&v4_old));
    let hb_fx = rig.fx();
    assert_eq!(hb_fx.heartbeats().len(), 1);
    assert_eq!(hb_fx.heartbeats()[0].endpoint.candidates, vec![v6_new, v4_new]);

    // Rotating IPv4 past the 16-entry per-family retired FIFO cap evicts V4_old from IPv4 history without evicting V6_old.
    for octet in 30..50u8 {
        let next_v4 = SocketAddr::from(([203, 0, 113, octet], 4000));
        assert!(rig.core.on_alt_observed_addr(next_v4));
        rig.fx();
    }
    assert_eq!(
        rig.core.cfg.endpoint.candidates,
        vec![v6_new, "203.0.113.49:4000".parse().unwrap(), v4_old]
    );
    assert!(!rig.core.cfg.endpoint.candidates.contains(&v6_old));
}

#[test]
fn alt_observed_addr_rejects_private_loopback_and_unroutable() {
    let v6_obs: SocketAddr = "[2406:da14:100::55]:4000".parse().unwrap();
    let mut rig = Rig::new();
    let (conn, hello) = rig.dial();
    let mut welcome = rig.welcome_frame(&hello, 1, vec![]);
    if let ControlFrame::Welcome(w) = &mut welcome {
        w.observed_addr = Some(v6_obs);
    }
    rig.recv(conn, welcome);
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6_obs]);

    for addr in [
        "127.0.0.1:4000".parse().unwrap(),
        "[::1]:4000".parse().unwrap(),
        SocketAddr::from(([10, 0, 0, 5], 4000)),
        SocketAddr::from(([172, 16, 0, 5], 4000)),
        SocketAddr::from(([192, 168, 1, 5], 4000)),
        SocketAddr::from(([100, 64, 0, 5], 4000)),
        "[fe80::1]:4000".parse().unwrap(),
        "[fc00::1]:4000".parse().unwrap(),
        "203.0.113.10:0".parse().unwrap(),
        SocketAddr::new(std::net::Ipv4Addr::new(192, 168, 1, 5).to_ipv6_mapped().into(), 4000),
    ] {
        assert!(!is_public_reflexive_addr(addr), "{addr} must be rejected");
        assert!(!rig.core.apply_alt_observed_addr(Some(addr)), "{addr}");
        assert!(!rig.core.on_alt_observed_addr(addr), "{addr}");
        assert!(rig.fx().heartbeats().is_empty(), "{addr}");
    }
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6_obs]);

    // IPv4-mapped public IPv6 canonicalizes to IPv4 and updates observed_v4.
    let mapped: SocketAddr = "[::ffff:203.0.113.55]:41234".parse().unwrap();
    let canonical_v4: SocketAddr = "203.0.113.55:41234".parse().unwrap();
    assert!(rig.core.on_alt_observed_addr(mapped));
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6_obs, canonical_v4]);
    assert_eq!(rig.fx().heartbeats().len(), 1);

    // Same-family alt echo must never overwrite or retire the mTLS-authenticated primary slot.
    let spoofed_v6: SocketAddr = "[2406:da14:100::99]:49999".parse().unwrap();
    assert!(!rig.core.apply_alt_observed_addr(Some(spoofed_v6)));
    assert!(!rig.core.on_alt_observed_addr(spoofed_v6));
    assert!(rig.fx().heartbeats().is_empty());
    assert_eq!(rig.core.cfg.endpoint.candidates, vec![v6_obs, canonical_v4]);
    assert!(!rig.core.is_retired_observed(v6_obs));
}

// ---- seats of the 1.14d client ----

/// `classic_grant` with the `dev-menu` channel.
fn dev_menu_grant() -> SeatGrant {
    let grant = classic_grant();
    let mod_channels = d2_tickets::seat_channel_bit("dev-menu").unwrap();
    SeatGrant { capabilities: SeatCapabilities { mod_channels, ..grant.capabilities }, ..grant }
}

fn classic_grant() -> SeatGrant {
    SeatGrant {
        principal: Principal::Classic,
        proof: SeatProofKind::SessionKey(SessionKey::from_seed(&[3; 32]).public()),
        capabilities: SeatCapabilities { flags: SEAT_CAP_CLASSIC_114D, mod_channels: 0 },
        entitlements: 0,
    }
}

impl Rig {
    /// A node with `--classic-seats`.
    fn classic() -> Self {
        Self::with_editions(false, 0b11 | EDITION_MASK_CLASSIC_SEATS)
    }

    /// The hub offers `lease` with `offered` and signs the ticket for `signed`.
    fn offer_classic(&mut self, conn: u64, lease: u64, offered: SeatGrant, signed: SeatGrant) -> (Vec<u8>, Fx) {
        // The v1 offer has the same shared part; the hub sends it in the classic frame.
        let (ticket, offer, record) = self.offer_parts(GAME, lease, false, false);
        let ticket = signer(1).sign_seat(&SeatTicketBody { ticket, grant: signed }).unwrap().to_vec();
        let mut fx = self.recv(conn, ControlFrame::ClassicSeatOffer(ClassicSeatOffer { offer, grant: offered })).0;
        self.core.on_seat_record(conn, record);
        fx.extend(self.fx().0);
        (ticket, Fx(fx))
    }

    fn end(&mut self, conn: u64, lease: u64, epoch: u64) -> Fx {
        self.recv(conn, ControlFrame::SeatEnd(SeatEnd { lease_id: lease, lease_epoch: epoch, reason: SeatEndReason::AccountClosed }))
    }
}

fn aborts(fx: &Fx) -> Vec<(u64, [u8; 16], u8)> {
    fx.frames()
        .into_iter()
        .filter_map(|frame| match frame {
            ControlFrame::SeatAbort { lease_id, attempt_id, reason, .. } => Some((*lease_id, *attempt_id, *reason)),
            _ => None,
        })
        .collect()
}

fn lost(fx: &Fx) -> usize {
    fx.signals().into_iter().filter(|s| matches!(s, LinkSignal::SeatLost { reason: SeatLostReason::Revoked, .. })).count()
}

const CLASSIC: fn() -> SeatIdentity = || SeatIdentity::Classic { session_key: *classic_grant().session_key() };

#[test]
fn a_classic_seat_is_claimed_proved_and_taken_with_its_session_key() {
    let mut r = Rig::classic();
    let conn = r.link_up();
    r.open(GAME, 1);
    let (ticket, fx) = r.offer_classic(conn, 1, classic_grant(), classic_grant());
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::SeatOfferAck { ok: true, .. })));
    let handle = r.core.claim_ticket(&ticket, Rig::target(GAME)).unwrap();
    r.fx();
    r.recv(conn, ControlFrame::SeatClaimAck { lease_id: 1, lease_epoch: 1, attempt_id: handle.attempt_id, verdict: SeatClaimVerdict::Admitting });
    let ClaimStatus::Admitting(admitted) = r.core.claim_status(&handle) else { panic!("not admitting") };
    assert_eq!((admitted.grant, admitted.dev_menu), (Some(classic_grant()), false));
    // No other key, no realm proof of whoever it is, no other mods.
    for identity in [SeatIdentity::Classic { session_key: SessionKey::from_seed(&[4; 32]).public() }, owner(USER_HASH, 7)] {
        assert_eq!(r.core.verify_stage_b(1, 1, MANIFEST, identity, 0), Err(StageBError::Identity));
    }
    assert_eq!(r.core.verify_stage_b(1, 1, [0; 32], CLASSIC(), 0), Err(StageBError::Manifest));
    assert!(r.core.take_seat(1, 1, CLASSIC(), MANIFEST).is_err(), "no take before the proof");
    r.core.verify_stage_b(1, 1, MANIFEST, CLASSIC(), 0).unwrap();
    r.core.take_seat(1, 1, CLASSIC(), MANIFEST).unwrap();
    let fx = r.fx();
    assert!(fx.has_frame(|f| matches!(f, ControlFrame::SeatTakeDevice(take)
        if take.lease_id == 1 && take.attempt_id == handle.attempt_id && &take.device_key == classic_grant().session_key()
            && take.negotiated_manifest == MANIFEST)));
    assert!(!fx.has_frame(|f| matches!(f, ControlFrame::SeatTake { .. })));
}

#[test]
fn a_classic_seat_has_the_developer_menu_only_by_its_signed_grant() {
    for (grant, dev_menu) in [(classic_grant(), false), (dev_menu_grant(), true)] {
        let mut r = Rig::classic();
        let conn = r.link_up();
        r.open(GAME, 1);
        let (ticket, _) = r.offer_classic(conn, 1, grant, grant);
        let handle = r.core.claim_ticket(&ticket, Rig::target(GAME)).unwrap();
        r.fx();
        r.recv(conn, ControlFrame::SeatClaimAck { lease_id: 1, lease_epoch: 1, attempt_id: handle.attempt_id, verdict: SeatClaimVerdict::Admitting });
        let ClaimStatus::Admitting(admitted) = r.core.claim_status(&handle) else { panic!("not admitting") };
        assert_eq!((admitted.grant, admitted.dev_menu), (Some(grant), dev_menu));
    }
}

#[test]
fn a_ticket_cannot_add_the_developer_menu_to_its_offer() {
    let mut r = Rig::classic();
    let conn = r.link_up();
    r.open(GAME, 1);
    let (ticket, _) = r.offer_classic(conn, 1, classic_grant(), dev_menu_grant());
    assert!(r.core.claim_ticket(&ticket, Rig::target(GAME)).is_err());
    assert!(!r.fx().has_frame(|f| matches!(f, ControlFrame::SeatClaim { .. })));
}

#[test]
fn a_ticket_whose_grant_is_not_the_offers_is_refused() {
    let mut r = Rig::classic();
    let conn = r.link_up();
    r.open(GAME, 1);
    let more = SeatGrant { capabilities: SeatCapabilities { mod_channels: 2, ..classic_grant().capabilities }, ..classic_grant() };
    let (ticket, _) = r.offer_classic(conn, 1, classic_grant(), more);
    assert!(r.core.claim_ticket(&ticket, Rig::target(GAME)).is_err());
    // Neither does a ticket of today open a classic offer, nor a classic ticket an offer of today.
    let (v1, _, _) = r.offer_parts(GAME, 1, false, false);
    assert!(r.core.claim_ticket(&signer(1).sign(&v1).unwrap().to_vec(), Rig::target(GAME)).is_err());
    r.offer(conn, GAME, 2, 1, false);
    let (v2, _, _) = r.offer_parts(GAME, 2, false, false);
    let v2 = signer(1).sign_seat(&SeatTicketBody { ticket: v2, grant: classic_grant() }).unwrap().to_vec();
    assert!(r.core.claim_ticket(&v2, Rig::target(GAME)).is_err());
    assert!(!r.fx().has_frame(|f| matches!(f, ControlFrame::SeatClaim { .. })));
}

#[test]
fn without_the_switch_a_node_neither_announces_nor_takes_classic_seats() {
    for (mut r, on) in [(Rig::new(), false), (Rig::classic(), true)] {
        let (conn, hello) = r.dial();
        assert_eq!(hello.edition_mask & EDITION_MASK_CLASSIC_SEATS != 0, on);
        let fx = r.welcome(conn, &hello);
        r.ack(conn, &fx);
        r.open(GAME, 1);
        let (ticket, fx) = r.offer_classic(conn, 1, classic_grant(), classic_grant());
        assert_eq!(fx.has_frame(|f| matches!(f, ControlFrame::SeatOfferAck { ok: true, .. })), on);
        assert_eq!(r.core.claim_ticket(&ticket, Rig::target(GAME)).is_ok(), on);
        assert_eq!(aborts(&r.end(conn, 1, 1)).is_empty(), !on);
    }
}

#[test]
fn the_end_of_a_seat_that_is_not_in_the_game_aborts_it_once_at_every_stage() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Until {
        Offered,
        Claiming,
        Admitting,
        Taking,
        Taken,
    }
    for until in [Until::Offered, Until::Claiming, Until::Admitting, Until::Taking, Until::Taken] {
        let mut r = Rig::classic();
        let conn = r.link_up();
        r.open(GAME, 1);
        r.join(conn, GAME, 7, false);
        let (ticket, _) = r.offer_classic(conn, 1, classic_grant(), classic_grant());
        let mut attempt = [0; 16];
        if until != Until::Offered {
            let handle = r.core.claim_ticket(&ticket, Rig::target(GAME)).unwrap();
            attempt = handle.attempt_id;
        }
        if matches!(until, Until::Admitting | Until::Taking | Until::Taken) {
            r.recv(conn, ControlFrame::SeatClaimAck { lease_id: 1, lease_epoch: 1, attempt_id: attempt, verdict: SeatClaimVerdict::Admitting });
            r.core.verify_stage_b(1, 1, MANIFEST, CLASSIC(), 0).unwrap();
        }
        if matches!(until, Until::Taking | Until::Taken) {
            r.core.take_seat(1, 1, CLASSIC(), MANIFEST).unwrap();
        }
        if until == Until::Taken {
            r.take_ack(conn, 1, attempt, SeatTakeVerdict::Active);
        }
        r.fx();
        assert!(aborts(&r.end(conn, 1, 2)).is_empty(), "another epoch, {until:?}");
        let fx = r.end(conn, 1, 1);
        assert_eq!(aborts(&fx), [(1, attempt, abort_reason::ENDED)], "{until:?}");
        assert_eq!(lost(&fx), usize::from(until != Until::Offered), "{until:?}");
        let again = r.end(conn, 1, 1);
        assert!(aborts(&again).len() <= 1 && lost(&again) == 0, "{until:?}");
        // The seat is gone for good: its ticket opens nothing and it never attaches.
        assert!(r.core.claim_ticket(&ticket, Rig::target(GAME)).is_err(), "{until:?}");
        assert!(r.core.attach_seat(GAME, 1, 1).is_err(), "{until:?}");
        // The other player's seat stays in its game and is saved.
        assert!(fx.aborted_games().is_empty());
        r.capture(GAME, SaveReason::Periodic, &[7], 1);
        assert_eq!(r.fx().groups().len(), 1, "{until:?}");
    }
}

#[test]
fn the_end_of_a_seat_in_a_game_reaches_only_that_game_until_its_final_save() {
    let mut r = Rig::classic();
    let conn = r.link_up();
    r.open(GAME, 1);
    r.join(conn, GAME, 1, false);
    r.join(conn, GAME, 7, false);
    let ended = |fx: &Fx| {
        fx.signals().into_iter().filter(|s| matches!(s, LinkSignal::SeatEnd { game_uid: GAME, lease_id: 1 })).count()
    };
    for _ in 0..3 {
        let fx = r.end(conn, 1, 1);
        assert_eq!((ended(&fx), aborts(&fx).len(), lost(&fx)), (1, 0, 0));
    }
    assert_eq!(ended(&r.end(conn, 1, 2)), 0);
    assert_eq!(ended(&r.end(conn, 99, 1)), 0);
    let group = r.core.depart_seat(GAME, 1, SaveReason::Leave, Rig::images(&[1, 7], 1)).unwrap();
    r.fx();
    let fx = r.end(conn, 1, 1);
    assert_eq!((ended(&fx), aborts(&fx).len()), (0, 0), "the final save is on its way");
    r.receipt(conn, group, SaveOutcome::Committed);
    let fx = r.end(conn, 1, 1);
    assert_eq!((ended(&fx), aborts(&fx).len()), (0, 0));
}
