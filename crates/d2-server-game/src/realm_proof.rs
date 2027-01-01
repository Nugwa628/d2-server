//! Pure-Rust TLS 1.3 + `bnet-crypt-vm` realm login proof verification gate (wire format v2).
//!
//! When explicitly enabled on a D2GS listener (`serve-realm`, `serve-tcpip`, or `serve-control`),
//! every accepted connection must complete:
//! 1. TLS 1.3 handshake (`ALPN = "d2-realm-proof/1"`, session tickets disabled) via `d2-realm-tls`.
//! 2. Local RFC 5705/8446 exporter derivation (`EXPORTER-Channel-Binding`, 32 bytes).
//! 3. `D2RX` profile negotiation requiring [`d2_gs::d2r::CAP_REALM_PROOF`] (exact match, no downgrade).
//! 4. `0xED` v2 handshake (`ProofChallenge` -> `ProofPresentation` -> `ProofResult`), verified with
//!    `bnet_crypt_vm::Vm::challenge(exporter, ttl)` and `PendingLogin::authorize(&proof, &token, &machine_hash)`.
//! 5. Optional `0xE9..0xEB` mod handshake when [`d2_gs::d2r::CAP_MOD_PROTOCOL`] is also negotiated.
//!
//! # Session, Entitlement, and Ban Policy
//! - **Entitlements:** Trusted exclusively from `bnet_crypt_vm::Login::entitlements` returned by
//!   `PendingLogin::authorize`. Never trusts client-declared flags. Without `ROTW_DLC` (`4`),
//!   RotW games refuse admission with [`ProofStatus::EntitlementMissing`] (at `0xED` when the
//!   listener requires RotW, and at game claim on multi-edition realms), while Classic (edition 1)
//!   and Expansion (edition 2) remain playable.
//! - **Single Active Session per `user_hash`:** Enforced atomically by [`SessionRegistry`]. When an
//!   account already has an active D2GS session for its `user_hash`, newcomers are rejected with
//!   [`ProofStatus::DuplicateIdentity`] until the existing session disconnects and drops its
//!   [`ActiveSessionGuard`].
//! - **Bans:** Keyed by `user_hash: [u8; 32]` via [`BanList`]. Banned hashes are rejected fail-closed.
//! - **Legacy 1.14d Isolation:** When no [`RealmProofGate`] is configured, stock 1.14d and standard
//!   native D2R listeners remain byte-identical with zero probes and zero TLS overhead.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, TcpListener, TcpStream},
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[cfg(feature = "realm-proof")]
use bnet_crypt_vm::{ROTW_DLC, Vm};
#[cfg(not(feature = "realm-proof"))]
const ROTW_DLC: u32 = 4;
use d2_gs::d2r::{
    CAP_REALM_PROOF, ModHandshake, ModManifest, Profile, ProofChallenge, ProofResult, ProofStatus,
    negotiate_server_with_proof_and_mods,
};
#[cfg(feature = "quic")]
use d2_gs::{
    d2r::negotiate_server_with_seat_proof_and_mods,
    seat_proof::SeatChallenge,
};
use d2_realm_tls::export_server_channel_binding;
#[cfg(any(feature = "realm-proof", feature = "rig-proof"))]
use d2_realm_tls::{build_tls_server_config, load_pem_certs, load_pem_private_key};
#[cfg(feature = "quic")]
use d2_transport::PeerStream;
use d2_transport::limits::{AccountKey, AddrKey};
use rustls::{ServerConfig, ServerConnection};

use crate::{host::StopHandle, session::SOCKET_POLL};

/// Default lifetime advertised in `0xED` v2 [`ProofChallenge`] frames and passed to `Vm::challenge`.
pub const DEFAULT_CHALLENGE_TTL_SECS: u16 = 30;

/// Verified identity and entitlements produced by `PendingLogin::authorize`.
///
/// Always derived from the server-side VM authorization result; never populated from client-declared fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedLogin {
    /// Entitlement bitmask returned by `bnet-crypt-vm` (`HD = 1`, `BETA = 2`, `ROTW_DLC = 4`).
    pub entitlements: u32,
    /// Stable 32-byte account hash returned by `bnet-crypt-vm` (session deduplication and ban key).
    pub user_hash: [u8; 32],
}

impl VerifiedLogin {
    /// Returns `true` iff the verified Battle.net token grants the Reign of the Warlock DLC (`ROTW_DLC`).
    pub const fn has_rotw_dlc(&self) -> bool {
        self.entitlements & ROTW_DLC != 0
    }

    /// Returns `true` iff this verified login is allowed to enter a native v105 game of `edition`.
    /// Classic (`1`) and Expansion (`2`) remain playable without `ROTW_DLC`; RotW (`3`) requires it.
    pub const fn allows_native_edition(&self, edition: u8) -> bool {
        edition != d2_save::d2r::game_version::WARLOCK || self.has_rotw_dlc()
    }

    /// Formats `user_hash` as 64 lowercase hexadecimal characters.
    pub fn user_hash_hex(&self) -> String {
        format_user_hash_hex(&self.user_hash)
    }
}

/// Format a 32-byte `user_hash` as 64 lowercase hexadecimal characters.
pub fn format_user_hash_hex(hash: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in hash {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Parse a 64-character hexadecimal `user_hash` string (case-insensitive, surrounding ASCII whitespace trimmed).
pub fn parse_user_hash_hex(raw: &str) -> Result<[u8; 32], String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 {
        return Err(format!(
            "invalid user_hash hex length {} (expected 64 hex characters)",
            trimmed.len()
        ));
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[idx * 2])
            .ok_or_else(|| format!("invalid hex character in user_hash at byte {}", idx * 2))?;
        let lo = hex_nibble(bytes[idx * 2 + 1])
            .ok_or_else(|| format!("invalid hex character in user_hash at byte {}", idx * 2 + 1))?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Server-side login proof verifier abstraction (implemented by [`EmbeddedVmVerifier`] in production).
pub trait RealmProofVerifier: Send + Sync {
    /// Start a single-use challenge bound to the TLS 1.3 `exporter` and `ttl`, invoking `exchange`
    /// with `(nonce, authorize_fn)`.
    fn run_challenge(
        &self,
        exporter: [u8; 32],
        ttl: Duration,
        exchange: &mut dyn FnMut(
            [u8; 32],
            &mut dyn FnMut(&[u8], &[u8], &[u8]) -> Result<VerifiedLogin, u32>,
        ) -> io::Result<()>,
    ) -> io::Result<()>;
}

/// Production verifier backed by the bundled `bnet-crypt-vm` image (`Vm::embedded()`).
#[cfg(feature = "realm-proof")]
pub struct EmbeddedVmVerifier {
    vm: Vm,
}

#[cfg(feature = "realm-proof")]
impl EmbeddedVmVerifier {
    /// Load the bundled `bnet-crypt-vm` image, optionally overriding its concurrent login limit.
    pub fn new(login_limit: Option<NonZeroUsize>) -> io::Result<Self> {
        let mut vm = Vm::embedded()
            .ok_or_else(|| io::Error::other("failed to load bundled bnet-crypt-vm image"))?;
        if let Some(limit) = login_limit {
            vm.set_login_limit(limit);
        }
        Ok(Self { vm })
    }
}

#[cfg(feature = "realm-proof")]
impl RealmProofVerifier for EmbeddedVmVerifier {
    fn run_challenge(
        &self,
        exporter: [u8; 32],
        ttl: Duration,
        exchange: &mut dyn FnMut(
            [u8; 32],
            &mut dyn FnMut(&[u8], &[u8], &[u8]) -> Result<VerifiedLogin, u32>,
        ) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(mut pending) = self.vm.challenge(exporter, ttl) else {
            return Err(io::Error::other(
                "bnet-crypt-vm could not initialize login challenge",
            ));
        };
        let nonce = pending.nonce();
        let mut authorize = |proof: &[u8], token: &[u8], machine_hash: &[u8]| {
            pending.authorize(proof, token, machine_hash).map(|login| VerifiedLogin {
                entitlements: login.entitlements,
                user_hash: login.user_hash,
            })
        };
        exchange(nonce, &mut authorize)
    }
}

/// What a test build calls itself; `None` in every other build.
#[cfg(feature = "rig-proof")]
pub const TEST_BUILD: Option<&str> = Some(d2_tickets::rig::NOTICE);
#[cfg(not(feature = "rig-proof"))]
pub const TEST_BUILD: Option<&str> = None;

/// The verifier of every gate that the programs build.
#[cfg(all(feature = "realm-proof", not(feature = "rig-proof")))]
type GateVerifier = EmbeddedVmVerifier;
#[cfg(feature = "rig-proof")]
type GateVerifier = RigVerifier;

/// TEST ONLY: takes made-up owner proofs (`d2_tickets::rig`) and no real one.
#[cfg(feature = "rig-proof")]
pub struct RigVerifier;

#[cfg(feature = "rig-proof")]
impl RigVerifier {
    /// Takes the limit of the real verifier and ignores it.
    pub fn new(_login_limit: Option<NonZeroUsize>) -> io::Result<Self> {
        Ok(Self)
    }
}

#[cfg(feature = "rig-proof")]
impl RealmProofVerifier for RigVerifier {
    fn run_challenge(
        &self,
        exporter: [u8; 32],
        ttl: Duration,
        exchange: &mut dyn FnMut(
            [u8; 32],
            &mut dyn FnMut(&[u8], &[u8], &[u8]) -> Result<VerifiedLogin, u32>,
        ) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut nonce = [0; 32];
        for half in nonce.chunks_exact_mut(16) {
            half.copy_from_slice(&d2_tickets::generate_nonce().map_err(io::Error::other)?);
        }
        let deadline = Instant::now() + ttl;
        let mut consumed = false;
        let mut authorize = |proof: &[u8], token: &[u8], machine_hash: &[u8]| {
            if std::mem::replace(&mut consumed, true) {
                return Err(bnet_crypt_vm::STATUS_INVALID);
            }
            if Instant::now() >= deadline {
                return Err(bnet_crypt_vm::STATUS_EXPIRED);
            }
            d2_tickets::rig::verify(&nonce, &exporter, proof, token, machine_hash)
                .map(|login| VerifiedLogin {
                    entitlements: login.entitlements,
                    user_hash: login.user_hash,
                })
                .ok_or(bnet_crypt_vm::STATUS_INVALID_SIGNATURE)
        };
        exchange(nonce, &mut authorize)
    }
}

/// Tracks active verified sessions by `user_hash`.
///
/// Policy: at most one active D2GS session per `user_hash`; newcomers arriving while an active
/// session exists are rejected with [`ProofStatus::DuplicateIdentity`].
///
/// With the `quic` feature the ticket's `identity_ref` counts too: a 1.14d seat has no `user_hash`, and it must not
/// play beside a D2R client of the same account.
#[derive(Default)]
pub struct SessionRegistry {
    active: Mutex<ActiveIdentities>,
}

#[derive(Default)]
struct ActiveIdentities {
    user_hashes: HashSet<[u8; 32]>,
    #[cfg(feature = "quic")]
    identity_refs: HashSet<[u8; 16]>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Atomically claim the active-session slot for `user_hash`. Returns `None` if already active.
    pub fn try_acquire(self: &Arc<Self>, user_hash: [u8; 32]) -> Option<ActiveSessionGuard> {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "quic")]
        let identity_ref = d2_tickets::identity_ref_from_user_hash(&user_hash);
        #[cfg(feature = "quic")]
        if !active.identity_refs.insert(identity_ref) {
            return None;
        }
        if active.user_hashes.insert(user_hash) {
            Some(ActiveSessionGuard {
                registry: Arc::clone(self),
                user_hash: Some(user_hash),
                #[cfg(feature = "quic")]
                identity_ref,
                _slot: None,
            })
        } else {
            None
        }
    }

    /// [`Self::try_acquire`] for a seat that proved a session key, which has no `user_hash`.
    #[cfg(feature = "quic")]
    pub fn try_acquire_identity(self: &Arc<Self>, identity_ref: [u8; 16]) -> Option<ActiveSessionGuard> {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.identity_refs.insert(identity_ref).then(|| ActiveSessionGuard {
            registry: Arc::clone(self),
            user_hash: None,
            identity_ref,
            _slot: None,
        })
    }

    pub fn is_active(&self, user_hash: &[u8; 32]) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .user_hashes
            .contains(user_hash)
    }

    pub fn active_count(&self) -> usize {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "quic")]
        return active.identity_refs.len();
        #[cfg(not(feature = "quic"))]
        active.user_hashes.len()
    }
}

/// RAII lease releasing a `user_hash` from [`SessionRegistry`] when its D2GS connection drops.
pub struct ActiveSessionGuard {
    registry: Arc<SessionRegistry>,
    /// `None` for a seat that proved a session key.
    user_hash: Option<[u8; 32]>,
    #[cfg(feature = "quic")]
    identity_ref: [u8; 16],
    // Released with the session so a QUIC connection holds its source-prefix slot for its whole life.
    _slot: Option<ConnectionSlot>,
}

impl ActiveSessionGuard {
    pub const fn user_hash(&self) -> Option<&[u8; 32]> {
        self.user_hash.as_ref()
    }

    #[cfg(feature = "quic")]
    pub(crate) fn holding(mut self, slot: Option<ConnectionSlot>) -> Self {
        self._slot = slot;
        self
    }
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        let mut active = self.registry.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(user_hash) = &self.user_hash {
            active.user_hashes.remove(user_hash);
        }
        #[cfg(feature = "quic")]
        active.identity_refs.remove(&self.identity_ref);
    }
}

/// Default cap on simultaneous QUIC connections per source prefix (IPv4 /32, IPv6 /64); CGNAT-safe.
pub const DEFAULT_MAX_CONNECTIONS_PER_PREFIX: usize = 64;

/// Concurrent QUIC connection counts per source prefix, keyed by the address seen at accept time.
pub struct ConnectionCaps {
    limit: NonZeroUsize,
    active: Mutex<HashMap<AddrKey, usize>>,
}

impl ConnectionCaps {
    pub fn new(limit: NonZeroUsize) -> Self {
        Self {
            limit,
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Claims a slot for `ip`'s prefix, or `None` at the cap; the slot releases the same prefix whatever the peer's address becomes.
    pub fn try_acquire(self: &Arc<Self>, ip: IpAddr) -> Option<ConnectionSlot> {
        let key = AddrKey::of(ip);
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let count = active.entry(key).or_insert(0);
        if *count >= self.limit.get() {
            return None;
        }
        *count += 1;
        Some(ConnectionSlot {
            caps: Arc::clone(self),
            key,
        })
    }

    /// Connections currently holding a slot in `ip`'s prefix.
    pub fn count(&self, ip: IpAddr) -> usize {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.get(&AddrKey::of(ip)).copied().unwrap_or(0)
    }

    pub fn total(&self) -> usize {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.values().sum()
    }

    pub const fn limit(&self) -> usize {
        self.limit.get()
    }
}

impl Default for ConnectionCaps {
    fn default() -> Self {
        Self::new(NonZeroUsize::new(DEFAULT_MAX_CONNECTIONS_PER_PREFIX).expect("the default cap is nonzero"))
    }
}

/// RAII claim on one source prefix's connection cap; releases the exact prefix recorded at accept time.
pub struct ConnectionSlot {
    caps: Arc<ConnectionCaps>,
    key: AddrKey,
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        let mut active = self.caps.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = active.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.key);
            }
        }
    }
}

/// Default cap on simultaneous realm sessions per authoritative account name.
pub const DEFAULT_MAX_SESSIONS_PER_ACCOUNT: usize = 1;

/// Concurrent realm session counts per account name (trimmed, ASCII case-folded).
pub struct AccountCaps {
    limit: NonZeroUsize,
    active: Mutex<HashMap<AccountKey, usize>>,
}

impl AccountCaps {
    pub fn new(limit: NonZeroUsize) -> Self {
        Self {
            limit,
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Claims a concurrency slot for `account`, or `None` when the account is at its cap.
    pub fn try_acquire(self: &Arc<Self>, account: &str) -> Option<AccountSlot> {
        let key = AccountKey::new(account);
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let count = active.entry(key.clone()).or_insert(0);
        if *count >= self.limit.get() {
            return None;
        }
        *count += 1;
        Some(AccountSlot {
            caps: Arc::clone(self),
            key,
        })
    }

    pub fn count(&self, account: &str) -> usize {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.get(&AccountKey::new(account)).copied().unwrap_or(0)
    }

    pub fn total(&self) -> usize {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.values().sum()
    }

    pub const fn limit(&self) -> usize {
        self.limit.get()
    }
}

impl Default for AccountCaps {
    fn default() -> Self {
        Self::new(
            NonZeroUsize::new(DEFAULT_MAX_SESSIONS_PER_ACCOUNT)
                .expect("the default per-account cap is nonzero"),
        )
    }
}

/// RAII lease releasing one account concurrency slot when the session retires or drops.
pub struct AccountSlot {
    caps: Arc<AccountCaps>,
    key: AccountKey,
}

impl Drop for AccountSlot {
    fn drop(&mut self) {
        let mut active = self.caps.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = active.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.key);
            }
        }
    }
}

/// Realm ban list keyed by `user_hash: [u8; 32]`.
#[derive(Default)]
pub struct BanList {
    banned: Mutex<HashSet<[u8; 32]>>,
}

impl BanList {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load banned 64-hex `user_hash` entries from a UTF-8 file (one per line; blank lines and
    /// `#` comments are ignored).
    pub fn from_file(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("failed to read realm proof ban list {}: {err}", path.display()),
            )
        })?;
        let mut entries = HashSet::new();
        for (line_no, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let hash = parse_user_hash_hex(line).map_err(|msg| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("{}:{}: {msg}", path.display(), line_no + 1),
                )
            })?;
            entries.insert(hash);
        }
        Ok(Self {
            banned: Mutex::new(entries),
        })
    }

    pub fn ban(&self, user_hash: [u8; 32]) {
        self.banned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(user_hash);
    }

    pub fn unban(&self, user_hash: &[u8; 32]) -> bool {
        self.banned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(user_hash)
    }

    pub fn is_banned(&self, user_hash: &[u8; 32]) -> bool {
        self.banned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(user_hash)
    }

    /// Whether a banned account's `identity_ref` is `identity_ref`: the ban of a seat without a `user_hash`.
    #[cfg(feature = "quic")]
    pub fn is_identity_banned(&self, identity_ref: &[u8; 16]) -> bool {
        self.banned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|user_hash| d2_tickets::identity_ref_from_user_hash(user_hash) == *identity_ref)
    }

    pub fn len(&self) -> usize {
        self.banned.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Complete server-side TLS 1.3 + `bnet-crypt-vm` v2 proof gate shared across accepted connections.
#[derive(Clone)]
pub struct RealmProofGate {
    // `None` on a QUIC-only gate, which refuses every TCP connection.
    tls_config: Option<Arc<ServerConfig>>,
    verifier: Arc<dyn RealmProofVerifier>,
    sessions: Arc<SessionRegistry>,
    bans: Arc<BanList>,
    connections: Arc<ConnectionCaps>,
    require_rotw_dlc: bool,
    ttl_secs: u16,
}

fn validate_ttl(ttl_secs: u16) -> io::Result<()> {
    if ttl_secs == 0 || ttl_secs > d2_gs::d2r::MAX_PROOF_TTL_SECS {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "realm proof TTL must be between 1 and 300 seconds",
        ));
    }
    Ok(())
}

impl RealmProofGate {
    /// Build a production gate from PEM certificate/key files and the bundled `bnet-crypt-vm` image.
    pub fn from_pem_files(
        cert_path: &Path,
        key_path: &Path,
        bans_path: Option<&Path>,
        require_rotw_dlc: bool,
        ttl_secs: u16,
        login_limit: Option<NonZeroUsize>,
    ) -> io::Result<Self> {
        #[cfg(not(any(feature = "realm-proof", feature = "rig-proof")))]
        {
            let _ = (cert_path, key_path, bans_path, require_rotw_dlc, ttl_secs, login_limit);
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "realm proof verification requires the `realm-proof` feature",
            ));
        }
        #[cfg(any(feature = "realm-proof", feature = "rig-proof"))]
        {
            let certs = load_pem_certs(cert_path)
                .map_err(|msg| io::Error::new(ErrorKind::InvalidInput, msg))?;
            let key = load_pem_private_key(key_path)
                .map_err(|msg| io::Error::new(ErrorKind::InvalidInput, msg))?;
            let tls_config = build_tls_server_config(certs, key)
                .map_err(|msg| io::Error::new(ErrorKind::InvalidInput, msg))?;
            let verifier = Arc::new(GateVerifier::new(login_limit)?);
            let bans = match bans_path {
                Some(path) => Arc::new(BanList::from_file(path)?),
                None => Arc::new(BanList::new()),
            };
            Self::with_verifier(
                tls_config,
                verifier,
                Arc::new(SessionRegistry::new()),
                bans,
                require_rotw_dlc,
                ttl_secs,
            )
        }
    }

    /// Build a gate with explicit TLS config, verifier, session registry, and ban list.
    pub fn with_verifier(
        tls_config: Arc<ServerConfig>,
        verifier: Arc<dyn RealmProofVerifier>,
        sessions: Arc<SessionRegistry>,
        bans: Arc<BanList>,
        require_rotw_dlc: bool,
        ttl_secs: u16,
    ) -> io::Result<Self> {
        validate_ttl(ttl_secs)?;
        Ok(Self {
            tls_config: Some(tls_config),
            verifier,
            sessions,
            bans,
            connections: Arc::default(),
            require_rotw_dlc,
            ttl_secs,
        })
    }

    /// Build a QUIC-only production gate on the bundled `bnet-crypt-vm` image; it refuses TCP connections.
    pub fn new_quic(
        bans: BanList,
        challenge_ttl_secs: u16,
        login_limit: NonZeroUsize,
        require_rotw_dlc: bool,
    ) -> io::Result<Self> {
        #[cfg(not(any(feature = "realm-proof", feature = "rig-proof")))]
        {
            let _ = (bans, challenge_ttl_secs, login_limit, require_rotw_dlc);
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "realm proof verification requires the `realm-proof` feature",
            ));
        }
        #[cfg(any(feature = "realm-proof", feature = "rig-proof"))]
        {
            let verifier = GateVerifier::new(Some(login_limit))?;
            Self::quic_with_verifier(
                Arc::new(verifier),
                Arc::new(SessionRegistry::new()),
                Arc::new(bans),
                require_rotw_dlc,
                challenge_ttl_secs,
            )
        }
    }

    /// Build a QUIC-only gate with an explicit verifier, session registry, and ban list.
    pub fn quic_with_verifier(
        verifier: Arc<dyn RealmProofVerifier>,
        sessions: Arc<SessionRegistry>,
        bans: Arc<BanList>,
        require_rotw_dlc: bool,
        ttl_secs: u16,
    ) -> io::Result<Self> {
        validate_ttl(ttl_secs)?;
        Ok(Self {
            tls_config: None,
            verifier,
            sessions,
            bans,
            connections: Arc::default(),
            require_rotw_dlc,
            ttl_secs,
        })
    }

    /// Return a lightweight clone sharing the same TLS config, VM, session registry, and ban list,
    /// with an updated `require_rotw_dlc` flag (e.g., per hosted game edition in `serve-control`).
    pub fn with_require_rotw_dlc(&self, require_rotw_dlc: bool) -> Self {
        Self {
            tls_config: self.tls_config.clone(),
            verifier: Arc::clone(&self.verifier),
            sessions: Arc::clone(&self.sessions),
            bans: Arc::clone(&self.bans),
            connections: Arc::clone(&self.connections),
            require_rotw_dlc,
            ttl_secs: self.ttl_secs,
        }
    }

    /// Replaces the per-prefix QUIC connection cap; clones made afterwards share the new counters.
    pub fn with_connection_cap(mut self, per_prefix: NonZeroUsize) -> Self {
        self.connections = Arc::new(ConnectionCaps::new(per_prefix));
        self
    }

    pub fn sessions(&self) -> &Arc<SessionRegistry> {
        &self.sessions
    }

    pub fn bans(&self) -> &Arc<BanList> {
        &self.bans
    }

    pub fn connections(&self) -> &Arc<ConnectionCaps> {
        &self.connections
    }

    pub const fn require_rotw_dlc(&self) -> bool {
        self.require_rotw_dlc
    }

    /// Authenticate one accepted TCP socket:
    /// 1. Complete TLS 1.3 handshake (`ALPN = "d2-realm-proof/1"`).
    /// 2. Export 32-byte RFC 5705/8446 channel binding.
    /// 3. Negotiate `D2RX` (`CAP_REALM_PROOF`), v2 `0xED` proof, and optional `0xE9..0xEB` mods.
    /// 4. Enforce bans, `require_rotw_dlc`, and single active session per `user_hash`.
    /// 5. Spawn the bidirectional TLS-to-loopback bridge and return the internal `TcpStream`
    ///    ready for `0xAF` greeting, alongside the [`VerifiedLogin`] and [`ActiveSessionGuard`].
    pub(crate) fn authenticate_and_bridge(
        &self,
        socket: TcpStream,
        profile: Profile,
        manifest: &ModManifest,
        stop: &StopHandle,
        deadline: Instant,
    ) -> io::Result<(TcpStream, VerifiedLogin, ActiveSessionGuard, ModHandshake)> {
        if !profile.supports(CAP_REALM_PROOF) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "RealmProofGate requires a profile with CAP_REALM_PROOF",
            ));
        }
        let Some(tls_config) = &self.tls_config else {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "a QUIC-only realm proof gate refuses TCP connections",
            ));
        };
        let _ = socket.set_nodelay(true);
        socket.set_nonblocking(true)?;
        let mut conn = ServerConnection::new(Arc::clone(tls_config))
            .map_err(|err| io::Error::other(format!("TLS server connection init failed: {err}")))?;

        let mut io_socket = DeadlineSocket {
            socket,
            stop,
            deadline,
        };
        complete_tls_handshake(&mut conn, &mut io_socket)?;
        let exporter = export_server_channel_binding(&conn)?;

        let mut admitted: Option<(VerifiedLogin, ActiveSessionGuard)> = None;
        let mut negotiated = ModHandshake::default();
        let ttl = Duration::from_secs(u64::from(self.ttl_secs));
        let ttl_secs = self.ttl_secs;

        let negotiation = self.verifier.run_challenge(exporter, ttl, &mut |nonce, authorize| {
            let challenge = ProofChallenge::new(ttl_secs, nonce);
            let mut tls_stream = rustls::Stream::new(&mut conn, &mut io_socket);
            negotiate_server_with_proof_and_mods(
                &mut tls_stream,
                profile,
                &challenge,
                |pres| {
                    let authorized = authorize(&pres.proof, &pres.token, &pres.machine_hash);
                    self.verdict(authorized, &mut admitted)
                },
                manifest,
            )
            .map(|(_, handshake)| negotiated = handshake)
        });

        if let Err(err) = negotiation {
            conn.send_close_notify();
            let _ = flush_tls_writes(&mut conn, &mut io_socket);
            return Err(err);
        }

        let Some((login, guard)) = admitted else {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "realm proof accepted without verified login state",
            ));
        };

        let ext_socket = io_socket.socket;
        let app_socket = spawn_tls_bridge(conn, ext_socket, stop.clone())?;
        Ok((app_socket, login, guard, negotiated))
    }

    /// The final `0xED` result for the VM's answer; an admitted login is recorded with its session lease.
    fn verdict(
        &self,
        authorized: Result<VerifiedLogin, u32>,
        admitted: &mut Option<(VerifiedLogin, ActiveSessionGuard)>,
    ) -> ProofResult {
        let login = match authorized {
            Ok(login) => login,
            Err(vm_status) => return ProofResult::from_vm_status(vm_status),
        };
        if self.bans.is_banned(&login.user_hash) {
            return ProofResult::rejected(ProofStatus::InvalidProof, "account is banned from this realm");
        }
        if self.require_rotw_dlc && !login.has_rotw_dlc() {
            return ProofResult::rejected(
                ProofStatus::EntitlementMissing,
                "Reign of the Warlock DLC entitlement required",
            );
        }
        match self.sessions.try_acquire(login.user_hash) {
            Some(guard) => {
                *admitted = Some((login, guard));
                ProofResult::accepted()
            }
            None => ProofResult::rejected(
                ProofStatus::DuplicateIdentity,
                "account already has an active session",
            ),
        }
    }

    /// Authenticates one QUIC stream natively (no TLS bridge) on its connection's own exporter; a rejection is flushed before it returns.
    #[cfg(feature = "quic")]
    pub(crate) fn authenticate_quic(
        &self,
        stream: &mut PeerStream,
        conn: &d2_transport::quic::QuicConn,
        profile: Profile,
        manifest: &ModManifest,
        stop: &StopHandle,
        deadline: Instant,
    ) -> io::Result<QuicAdmission> {
        if !profile.supports(CAP_REALM_PROOF) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "RealmProofGate requires a profile with CAP_REALM_PROOF",
            ));
        }
        let exporter = conn.channel_binding()?;
        let previous_read = stream.read_timeout()?;
        let mut admitted: Option<(VerifiedLogin, ActiveSessionGuard)> = None;
        let mut negotiated: Option<ModHandshake> = None;
        let ttl = Duration::from_secs(u64::from(self.ttl_secs));
        let ttl_secs = self.ttl_secs;
        let negotiation = self.verifier.run_challenge(exporter, ttl, &mut |nonce, authorize| {
            let challenge = ProofChallenge::new(ttl_secs, nonce);
            let mut io_stream = PeerDeadline {
                stream: &mut *stream,
                stop,
                deadline,
            };
            let verify = |pres: &d2_gs::d2r::ProofPresentation| {
                let authorized = authorize(&pres.proof, &pres.token, &pres.machine_hash);
                self.verdict(authorized, &mut admitted)
            };
            negotiate_server_with_proof_and_mods(&mut io_stream, profile, &challenge, verify, manifest)
                .map(|(_, handshake)| negotiated = Some(handshake))
        });
        if let Err(err) = negotiation {
            drain_rejection(stream, &err, deadline);
            return Err(err);
        }
        let (Some((login, session_guard)), Some(mod_handshake)) = (admitted, negotiated) else {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "realm proof accepted without verified login state",
            ));
        };
        stream.set_read_timeout(previous_read)?;
        stream.set_write_timeout(None)?;
        let manifest_digest = canonical_mod_handshake_digest(&mod_handshake);
        Ok(QuicAdmission {
            login: Some(login),
            session_guard,
            mod_handshake,
            manifest_digest,
        })
    }

    /// Authenticates the 1.14d seat of a verified `ticket` that names `session_key`: one signature over a fresh nonce,
    /// this connection's exporter and the whole ticket. The bans and the one-session rule apply by `identity_ref`.
    #[cfg(feature = "quic")]
    #[expect(clippy::too_many_arguments, reason = "the inputs of one negotiation")]
    pub(crate) fn authenticate_classic_seat(
        &self,
        stream: &mut PeerStream,
        conn: &d2_transport::quic::QuicConn,
        profile: Profile,
        manifest: &ModManifest,
        (ticket, session_key, identity_ref): (&[u8], &[u8; 32], [u8; 16]),
        stop: &StopHandle,
        deadline: Instant,
    ) -> io::Result<QuicAdmission> {
        let mut binding = d2_tickets::ProofBinding { exporter: conn.channel_binding()?, nonce: [0; 32] };
        for half in binding.nonce.as_chunks_mut::<16>().0 {
            *half = d2_tickets::generate_nonce().map_err(io::Error::other)?;
        }
        let previous_read = stream.read_timeout()?;
        let challenge = SeatChallenge { ttl_secs: self.ttl_secs, nonce: binding.nonce };
        let expires = Instant::now() + Duration::from_secs(u64::from(self.ttl_secs));
        let mut admitted = None;
        let negotiation = negotiate_server_with_seat_proof_and_mods(
            &mut PeerDeadline { stream: &mut *stream, stop, deadline: deadline.min(expires) },
            profile,
            &challenge,
            |proof| {
                if d2_tickets::verify_seat_proof(session_key, &proof.signature, &binding, ticket).is_err() {
                    return ProofResult::rejected(ProofStatus::InvalidProof, "the seat proof does not fit the ticket");
                }
                if self.bans.is_identity_banned(&identity_ref) {
                    return ProofResult::rejected(ProofStatus::InvalidProof, "account is banned from this realm");
                }
                match self.sessions.try_acquire_identity(identity_ref) {
                    Some(guard) => {
                        admitted = Some(guard);
                        ProofResult::accepted()
                    }
                    None => ProofResult::rejected(
                        ProofStatus::DuplicateIdentity,
                        "account already has an active session",
                    ),
                }
            },
            manifest,
        );
        let mod_handshake = match negotiation {
            Ok(handshake) => handshake,
            Err(err) => {
                drain_rejection(stream, &err, deadline);
                return Err(err);
            }
        };
        let session_guard =
            admitted.ok_or_else(|| io::Error::new(ErrorKind::PermissionDenied, "seat proof accepted without a session"))?;
        stream.set_read_timeout(previous_read)?;
        stream.set_write_timeout(None)?;
        let manifest_digest = canonical_mod_handshake_digest(&mod_handshake);
        Ok(QuicAdmission { login: None, session_guard, mod_handshake, manifest_digest })
    }
}

/// A QUIC peer that passed the proof its ticket asks for: its login, the session lease, and the negotiated mods.
#[cfg(feature = "quic")]
pub struct QuicAdmission {
    /// `None` when the peer proved the session key of its ticket.
    pub login: Option<VerifiedLogin>,
    /// Held on the connection for the whole session, never dropped at the end of admission.
    pub session_guard: ActiveSessionGuard,
    pub mod_handshake: ModHandshake,
    /// [`canonical_mod_handshake_digest`] of `mod_handshake`; for a 1.14d seat, which is offered only part of the mods,
    /// the digest of the node's whole manifest.
    pub manifest_digest: [u8; 32],
}

/// `SHA-256("d2-mod-manifest/v1\0" || u16_le(count) || per (id, version) by id: u16_le(len) || id || u16_le(len) || version)`.
#[cfg(feature = "quic")]
fn canonical_mod_digest<'a>(mut mods: Vec<(&'a str, &'a str)>) -> [u8; 32] {
    use sha2::{Digest, Sha256};

    let len = |value: usize| u16::try_from(value).unwrap_or(u16::MAX).to_le_bytes();
    mods.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut hasher = Sha256::new();
    hasher.update(b"d2-mod-manifest/v1\0");
    hasher.update(len(mods.len()));
    for (id, version) in mods {
        hasher.update(len(id.len()));
        hasher.update(id.as_bytes());
        hasher.update(len(version.len()));
        hasher.update(version.as_bytes());
    }
    hasher.finalize().into()
}

/// Canonical digest of the client's reported mods, excluding built-in core handshake entries so gateway-signed tickets stay compatible.
#[cfg(feature = "quic")]
pub fn canonical_mod_handshake_digest(handshake: &ModHandshake) -> [u8; 32] {
    canonical_mod_digest(
        handshake
            .mods
            .iter()
            .filter(|entry| !d2_gs::d2r::is_core_handshake_mod(&entry.mod_id))
            .map(|entry| (entry.mod_id.as_str(), entry.version.as_str()))
            .collect(),
    )
}

/// The canonical digest of a server mod manifest (`entry.min_version`), the encoding the gateway signs into tickets.
#[cfg(feature = "quic")]
pub fn canonical_mod_manifest_digest(manifest: &ModManifest) -> [u8; 32] {
    canonical_mod_digest(
        manifest
            .mods
            .iter()
            .map(|entry| (entry.mod_id.as_str(), entry.min_version.as_str()))
            .collect(),
    )
}

/// The longest a rejected QUIC peer gets to take the final rejection bytes before the connection closes.
#[cfg(feature = "quic")]
const REJECTION_DRAIN: Duration = Duration::from_secs(2);
/// How often a blocked QUIC read wakes to look for a host stop.
#[cfg(feature = "quic")]
const STOP_SLICE: Duration = Duration::from_millis(50);

/// Flushes a rejection to a live peer within a bounded budget before the caller closes the connection.
#[cfg(feature = "quic")]
pub(crate) fn drain_rejection(stream: &mut d2_transport::PeerStream, error: &io::Error, deadline: Instant) {
    let dead = matches!(
        error.kind(),
        ErrorKind::TimedOut
            | ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionReset
            | ErrorKind::NotConnected
            | ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof
    );
    if !dead {
        let budget = deadline.saturating_duration_since(Instant::now()).min(REJECTION_DRAIN);
        let _ = stream.finish_and_drain(budget);
    }
}

/// A blocking QUIC stream bounded by the admission deadline and the host stop.
#[cfg(feature = "quic")]
struct PeerDeadline<'a> {
    stream: &'a mut PeerStream,
    stop: &'a StopHandle,
    deadline: Instant,
}

#[cfg(feature = "quic")]
impl PeerDeadline<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        if self.stop.is_requested() {
            return Err(ErrorKind::ConnectionAborted.into());
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(remaining)
    }
}

#[cfg(feature = "quic")]
impl Read for PeerDeadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let remaining = self.remaining()?;
            self.stream.set_read_timeout(Some(remaining.min(STOP_SLICE)))?;
            match self.stream.read(buf) {
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                result => return result,
            }
        }
    }
}

#[cfg(feature = "quic")]
impl Write for PeerDeadline<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            let remaining = self.remaining()?;
            self.stream.set_write_timeout(Some(remaining))?;
            match self.stream.write(buf) {
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

struct DeadlineSocket<'a> {
    socket: TcpStream,
    stop: &'a StopHandle,
    deadline: Instant,
}

impl DeadlineSocket<'_> {
    fn poll(
        &mut self,
        mut op: impl FnMut(&mut TcpStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            if self.stop.is_requested() {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            match op(&mut self.socket) {
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(SOCKET_POLL.min(remaining));
                }
                result => return result,
            }
        }
    }
}

impl Read for DeadlineSocket<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.poll(|s| s.read(buf))
    }
}

impl Write for DeadlineSocket<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.poll(|s| s.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

fn complete_tls_handshake(
    conn: &mut ServerConnection,
    socket: &mut DeadlineSocket<'_>,
) -> io::Result<()> {
    while conn.is_handshaking() {
        while conn.wants_write() {
            conn.write_tls(socket)?;
        }
        if !conn.is_handshaking() {
            break;
        }
        if conn.wants_read() {
            let n = conn.read_tls(socket)?;
            if n == 0 {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "EOF during TLS 1.3 handshake",
                ));
            }
            conn.process_new_packets()
                .map_err(|err| io::Error::new(ErrorKind::InvalidData, format!("TLS error: {err}")))?;
        }
    }
    flush_tls_writes(conn, socket)
}

fn flush_tls_writes(conn: &mut ServerConnection, socket: &mut DeadlineSocket<'_>) -> io::Result<()> {
    while conn.wants_write() {
        conn.write_tls(socket)?;
    }
    socket.flush()
}

/// Create a connected loopback TCP pair `(bridge_end, app_end)` and spawn the TLS pump thread.
fn spawn_tls_bridge(
    conn: ServerConnection,
    ext_socket: TcpStream,
    stop: StopHandle,
) -> io::Result<TcpStream> {
    let pair_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let pair_addr = pair_listener.local_addr()?;
    let app_end = TcpStream::connect(pair_addr)?;
    let (bridge_end, _) = pair_listener.accept()?;
    let _ = app_end.set_nodelay(true);
    let _ = bridge_end.set_nodelay(true);
    ext_socket.set_nonblocking(true)?;
    bridge_end.set_nonblocking(true)?;

    thread::Builder::new()
        .name("d2r-tls-bridge".into())
        .spawn(move || {
            pump_tls_loop(conn, ext_socket, bridge_end, stop);
        })?;
    Ok(app_end)
}

fn pump_tls_loop(
    mut conn: ServerConnection,
    mut ext: TcpStream,
    mut local: TcpStream,
    stop: StopHandle,
) {
    let mut pending_to_local: Vec<u8> = Vec::new();
    let mut pending_to_local_off: usize = 0;
    let mut ext_eof = false;
    let mut local_eof = false;
    let mut close_sent = false;
    let mut plain_buf = [0u8; 8192];

    loop {
        let mut progress = false;

        // 1. Drain TLS ciphertext from the external client socket.
        if !ext_eof {
            match conn.read_tls(&mut ext) {
                Ok(0) => {
                    ext_eof = true;
                    progress = true;
                }
                Ok(_) => {
                    progress = true;
                    if conn.process_new_packets().is_err() {
                        break;
                    }
                }
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => break,
            }
        }

        // 2. Drain decrypted plaintext from rustls into `pending_to_local`.
        if pending_to_local_off == pending_to_local.len() {
            pending_to_local.clear();
            pending_to_local_off = 0;
            loop {
                match conn.reader().read(&mut plain_buf) {
                    Ok(0) => {
                        ext_eof = true;
                        progress = true;
                        break;
                    }
                    Ok(n) => {
                        pending_to_local.extend_from_slice(&plain_buf[..n]);
                        progress = true;
                        if pending_to_local.len() >= 32 * 1024 {
                            break;
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        ext_eof = true;
                        break;
                    }
                }
            }
        }

        // 3. Flush decrypted plaintext to the local D2GS socket.
        if pending_to_local_off < pending_to_local.len() {
            match local.write(&pending_to_local[pending_to_local_off..]) {
                Ok(0) => break,
                Ok(n) => {
                    pending_to_local_off += n;
                    progress = true;
                    if pending_to_local_off == pending_to_local.len() {
                        pending_to_local.clear();
                        pending_to_local_off = 0;
                    }
                }
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => break,
            }
        } else if ext_eof {
            let _ = local.shutdown(Shutdown::Write);
        }

        // 4. Read plaintext D2GS responses from the local socket and encrypt into rustls.
        if !local_eof {
            match local.read(&mut plain_buf) {
                Ok(0) => {
                    local_eof = true;
                    if !close_sent {
                        conn.send_close_notify();
                        close_sent = true;
                    }
                    progress = true;
                }
                Ok(n) => {
                    if conn.writer().write_all(&plain_buf[..n]).is_err() {
                        break;
                    }
                    progress = true;
                }
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => {
                    local_eof = true;
                    if !close_sent {
                        conn.send_close_notify();
                        close_sent = true;
                    }
                }
            }
        }

        // 5. Flush encrypted TLS ciphertext to the external client socket.
        while conn.wants_write() {
            match conn.write_tls(&mut ext) {
                Ok(0) => {
                    local_eof = true;
                    ext_eof = true;
                    break;
                }
                Ok(_) => {
                    progress = true;
                }
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    break;
                }
                Err(_) => {
                    local_eof = true;
                    ext_eof = true;
                    break;
                }
            }
        }

        if local_eof && !conn.wants_write() {
            let _ = ext.shutdown(Shutdown::Write);
            if ext_eof && pending_to_local_off == pending_to_local.len() {
                break;
            }
            if ext_eof || stop.is_requested() {
                break;
            }
        }
        if ext_eof && local_eof && !conn.wants_write() && pending_to_local_off == pending_to_local.len() {
            break;
        }
        if !progress {
            if stop.is_requested() && local_eof && !conn.wants_write() {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
    let _ = local.shutdown(Shutdown::Both);
    let _ = ext.shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn caps(limit: usize) -> Arc<ConnectionCaps> {
        Arc::new(ConnectionCaps::new(NonZeroUsize::new(limit).unwrap()))
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn the_cap_counts_per_prefix_and_releases_on_drop() {
        let caps = caps(2);
        let a = caps.try_acquire(ip("203.0.113.7")).unwrap();
        let b = caps.try_acquire(ip("203.0.113.7")).unwrap();
        assert!(caps.try_acquire(ip("203.0.113.7")).is_none());
        let other = caps.try_acquire(ip("203.0.113.8")).expect("another IPv4 address has its own prefix");
        assert_eq!(caps.count(ip("203.0.113.7")), 2);
        drop(a);
        assert_eq!(caps.count(ip("203.0.113.7")), 1);
        let c = caps.try_acquire(ip("203.0.113.7")).unwrap();
        drop((b, c));
        assert_eq!(caps.count(ip("203.0.113.7")), 0);
        assert_eq!(caps.total(), 1, "only the other address's slot is left");
        drop(other);
        assert_eq!(caps.total(), 0);
    }

    #[test]
    fn mapped_and_native_ipv4_share_a_prefix_and_ipv6_counts_per_64() {
        let caps = caps(2);
        let _a = caps.try_acquire(ip("::ffff:198.51.100.1")).unwrap();
        let _b = caps.try_acquire(ip("198.51.100.1")).unwrap();
        assert!(caps.try_acquire(ip("::ffff:198.51.100.1")).is_none());

        let _c = caps.try_acquire(ip("2001:db8:1:2::1")).unwrap();
        let _d = caps.try_acquire(ip("2001:db8:1:2:ffff::9")).unwrap();
        assert!(caps.try_acquire(ip("2001:db8:1:2::3")).is_none(), "one /64 is one prefix");
        let _e = caps.try_acquire(ip("2001:db8:1:3::1")).expect("the next /64 is another");
    }

    #[test]
    fn a_slot_releases_the_prefix_it_was_acquired_for() {
        let caps = caps(1);
        let slot = caps.try_acquire(ip("192.0.2.1")).unwrap();
        // The peer address changing later cannot re-key the slot: only the recorded key is released.
        let other = caps.try_acquire(ip("192.0.2.2")).unwrap();
        drop(slot);
        assert_eq!(caps.count(ip("192.0.2.1")), 0);
        assert_eq!(caps.count(ip("192.0.2.2")), 1);
        drop(other);
        assert_eq!(caps.total(), 0);
    }

    /// Runs one challenge of the verifier that real gates get and answers it `attempts` times with a made-up owner.
    #[cfg(any(feature = "realm-proof", feature = "rig-proof"))]
    fn made_up_owner(attempts: usize, exporter_seen_by_client: [u8; 32]) -> Vec<Result<VerifiedLogin, u32>> {
        let mut results = Vec::new();
        GateVerifier::new(None)
            .unwrap()
            .run_challenge([1; 32], Duration::from_secs(30), &mut |nonce, authorize| {
                let token = [&b"RIGP\x01"[..], &5u32.to_le_bytes(), b"\x07rig-one"].concat();
                let machine_hash = [0x52; 20];
                // Written out, so that a build without the feature is asked with a proof the test build would take.
                let mut made = Sha256::new();
                made.update(b"d2-rig-proof/v1\0");
                made.update(nonce);
                made.update(exporter_seen_by_client);
                made.update(Sha256::digest(&token));
                made.update(machine_hash);
                let mut proof = made.finalize().to_vec();
                proof.resize(4125, 0);
                #[cfg(feature = "rig-proof")]
                {
                    let same = d2_tickets::rig::present("rig-one", 5, &nonce, &exporter_seen_by_client).unwrap();
                    assert_eq!((&same.token, same.machine_hash, &same.proof), (&token, machine_hash, &proof));
                }
                for _ in 0..attempts {
                    results.push(authorize(&proof, &token, &machine_hash));
                }
                Ok(())
            })
            .unwrap();
        results
    }

    #[cfg(any(feature = "realm-proof", feature = "rig-proof"))]
    #[test]
    fn only_a_test_build_takes_a_made_up_owner_and_only_once_and_on_its_own_connection() {
        let results = made_up_owner(2, [1; 32]);
        assert_eq!(results[0].is_ok(), cfg!(feature = "rig-proof"));
        assert!(results[1].is_err());
        assert!(made_up_owner(1, [2; 32])[0].is_err());
        #[cfg(feature = "rig-proof")]
        assert_eq!(
            results[0],
            Ok(VerifiedLogin { entitlements: 5, user_hash: d2_tickets::rig::user_hash("rig-one") })
        );
        assert_eq!(TEST_BUILD.is_some(), cfg!(feature = "rig-proof"));
    }

    #[cfg(feature = "realm-proof")]
    #[test]
    fn a_quic_gate_has_no_tls_and_clones_share_the_counters() {
        let gate = RealmProofGate::quic_with_verifier(
            Arc::new(EmbeddedVmVerifier::new(None).unwrap()),
            Arc::new(SessionRegistry::new()),
            Arc::new(BanList::new()),
            false,
            DEFAULT_CHALLENGE_TTL_SECS,
        )
        .unwrap();
        assert!(gate.tls_config.is_none());
        let clone = gate.with_require_rotw_dlc(true);
        assert!(clone.tls_config.is_none() && clone.require_rotw_dlc());
        let _slot = gate.connections().try_acquire(ip("192.0.2.9")).unwrap();
        assert_eq!(clone.connections().total(), 1);
        assert_eq!(gate.connections().limit(), DEFAULT_MAX_CONNECTIONS_PER_PREFIX);
        assert!(
            RealmProofGate::quic_with_verifier(
                Arc::new(EmbeddedVmVerifier::new(None).unwrap()),
                Arc::new(SessionRegistry::new()),
                Arc::new(BanList::new()),
                false,
                0,
            )
            .is_err()
        );
    }

    #[cfg(any(feature = "realm-proof", feature = "rig-proof"))]
    #[test]
    fn new_quic_builds_a_production_gate() {
        let gate = RealmProofGate::new_quic(BanList::new(), 30, NonZeroUsize::new(4).unwrap(), true).unwrap();
        assert!(gate.tls_config.is_none() && gate.require_rotw_dlc());
        assert!(gate.bans().is_empty());
    }

    #[test]
    fn account_caps_enforce_case_folded_limits_and_release_on_drop() {
        let caps = Arc::new(AccountCaps::default());
        assert_eq!(caps.limit(), DEFAULT_MAX_SESSIONS_PER_ACCOUNT);
        let slot = caps.try_acquire("HeroAccount").unwrap();
        assert!(caps.try_acquire("heroaccount").is_none());
        assert!(caps.try_acquire(" HEROACCOUNT ").is_none());
        assert_eq!(caps.count("heroaccount"), 1);
        let other = caps.try_acquire("OtherAccount").unwrap();
        assert_eq!(caps.total(), 2);
        drop(slot);
        assert_eq!(caps.count("HeroAccount"), 0);
        let reacquired = caps.try_acquire("HEROACCOUNT").unwrap();
        drop((other, reacquired));
        assert_eq!(caps.total(), 0);
    }

    #[cfg(feature = "quic")]
    #[test]
    fn core_handshake_mods_do_not_change_canonical_digest() {
        let entry = |id: &str, version: &str| d2_gs::d2r::ClientModEntry {
            mod_id: id.to_owned(),
            version: version.to_owned(),
        };
        let base = ModHandshake { mods: vec![entry("example-mod", "1.0.0")], refusal_reason: None };
        let with_missile_outcomes = ModHandshake {
            mods: vec![
                entry("example-mod", "1.0.0"),
                entry(d2_gs::d2r::MISSILE_OUTCOMES, d2_gs::d2r::MISSILE_OUTCOMES_VERSION),
            ],
            refusal_reason: None,
        };
        let with_both = ModHandshake {
            mods: vec![
                entry(d2_gs::d2r::WIDE_STATES, d2_gs::d2r::WIDE_STATES_VERSION),
                entry("example-mod", "1.0.0"),
                entry(d2_gs::d2r::MISSILE_OUTCOMES, d2_gs::d2r::MISSILE_OUTCOMES_VERSION),
            ],
            refusal_reason: None,
        };
        let base_digest = canonical_mod_handshake_digest(&base);
        assert_eq!(canonical_mod_handshake_digest(&with_missile_outcomes), base_digest);
        assert_eq!(canonical_mod_handshake_digest(&with_both), base_digest);
    }
}
