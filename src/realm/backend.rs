//! The realm host's persistence and request seam: typed realm operations with no wire format in them.

use std::{io, net::SocketAddr};

use super::store::Store;

#[cfg(test)]
mod tests;

/// A character image and its fence revision.
pub(super) struct LoadedCharacter {
    pub(super) version: u64,
    pub(super) bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SaveOutcome {
    Stored(u64),
    Stale,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::realm) struct LoadedStash {
    /// Zero and an empty image together represent an account without a stash.
    pub version: u64,
    pub bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::realm) enum PairSaveOutcome {
    Stored { character: u64, stash: u64 },
    Stale,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(in crate::realm) struct SojScope {
    pub expansion: bool,
    pub ladder: bool,
    pub hardcore: bool,
}

/// Assign a unique ID before the first attempt and keep all three fields stable on retry.
/// The first contribution to a cycle selects its threshold for the entire partition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::realm) struct SojSale {
    pub id: u128,
    pub weight: u32,
    pub threshold: u32,
}

/// The raw number of sales and number of thresholds crossed through this sale, in one scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::realm) struct SojCursor {
    pub sold: u32,
    pub epoch: u32,
}

/// Everything the realm host asks of its realm; saves compare-and-swap on the loaded revision and mark the character dirty.
pub(super) trait RealmBackend: Send {
    /// Registers this game server with the realm, with its optional QUIC endpoint record.
    fn publish_heartbeat(
        &mut self,
        gsid: u32,
        heartbeat: &[u8],
        endpoint: Option<&[u8]>,
    ) -> io::Result<()>;

    /// Takes the next pending realm request for this server, if any.
    fn pop_request(&mut self, gsid: u32) -> io::Result<Option<Vec<u8>>>;

    /// Answers the request with sequence number `seq`.
    fn put_reply(&mut self, seq: u32, packet: &[u8]) -> io::Result<()>;

    /// Appends realm events in order.
    fn push_events(&mut self, packets: &[&[u8]]) -> io::Result<()>;

    /// The events, then the heartbeat; both are attempted and the first failure is reported.
    fn push_events_and_heartbeat(
        &mut self,
        packets: &[&[u8]],
        gsid: u32,
        heartbeat: &[u8],
        endpoint: Option<&[u8]>,
    ) -> io::Result<()> {
        let pushed = self.push_events(packets);
        let registered = self.publish_heartbeat(gsid, heartbeat, endpoint);
        pushed.and(registered)
    }

    /// Records the server-verified entitlement bitmask of `account`.
    fn put_account_entitlements(&mut self, account: &[u8], entitlements: u32) -> io::Result<()>;

    /// The character's image and revision, or `None` when it is absent or unusable.
    fn load_character(
        &mut self,
        account: &[u8],
        character: &[u8],
    ) -> io::Result<Option<LoadedCharacter>>;

    /// The account stash that goes with the character image `original` at `revision`.
    fn load_pair(
        &mut self,
        account: &[u8],
        character: &[u8],
        revision: u64,
        original: &[u8],
    ) -> io::Result<Option<LoadedStash>>;

    fn save_character(
        &mut self,
        account: &[u8],
        character: &[u8],
        expected_revision: u64,
        original: &[u8],
        snapshot: &[u8],
    ) -> io::Result<SaveOutcome>;

    /// Commits the seller and its Stone sale together.
    #[allow(clippy::too_many_arguments)]
    fn save_character_with_soj(
        &mut self,
        account: &[u8],
        character: &[u8],
        expected_revision: u64,
        original: &[u8],
        snapshot: &[u8],
        scope: SojScope,
        sale: SojSale,
    ) -> io::Result<SaveOutcome>;

    /// Commits the character and the account stash together, with an optional sale.
    #[allow(clippy::too_many_arguments)]
    fn save_pair(
        &mut self,
        account: &[u8],
        character: &[u8],
        revision: u64,
        original: &[u8],
        snapshot: &[u8],
        stash: &LoadedStash,
        updated: &[u8],
        sale: Option<(SojScope, SojSale)>,
    ) -> io::Result<PairSaveOutcome>;

    /// The current head of the sale ledger of `scope`.
    fn soj_enroll(&mut self, scope: SojScope) -> io::Result<SojCursor>;

    /// The sales after `after`, at most one page, oldest first.
    fn soj_poll(&mut self, scope: SojScope, after: SojCursor) -> io::Result<Vec<SojCursor>>;
}

/// The single-host realm backend: a RESP store client.
pub(super) struct RespRealmBackend {
    store: Store,
}

impl RespRealmBackend {
    pub(super) fn new(address: SocketAddr) -> Self {
        Self {
            store: Store::new(address),
        }
    }

    /// Only the native listener accepts larger save images.
    pub(super) fn new_native(address: SocketAddr, expected_save_version: u32) -> Self {
        Self {
            store: Store::new_native(address, expected_save_version),
        }
    }
}

impl RealmBackend for RespRealmBackend {
    fn publish_heartbeat(
        &mut self,
        gsid: u32,
        heartbeat: &[u8],
        endpoint: Option<&[u8]>,
    ) -> io::Result<()> {
        self.store.put_heartbeat(gsid, heartbeat, endpoint)
    }

    fn pop_request(&mut self, gsid: u32) -> io::Result<Option<Vec<u8>>> {
        self.store.pop_request(gsid)
    }

    fn put_reply(&mut self, seq: u32, packet: &[u8]) -> io::Result<()> {
        self.store.put_reply(seq, packet)
    }

    fn push_events(&mut self, packets: &[&[u8]]) -> io::Result<()> {
        self.store.push_events(packets)
    }

    fn push_events_and_heartbeat(
        &mut self,
        packets: &[&[u8]],
        gsid: u32,
        heartbeat: &[u8],
        endpoint: Option<&[u8]>,
    ) -> io::Result<()> {
        self.store
            .push_events_and_heartbeat(packets, gsid, heartbeat, endpoint)
    }

    fn put_account_entitlements(&mut self, account: &[u8], entitlements: u32) -> io::Result<()> {
        self.store.put_account_entitlements(account, entitlements)
    }

    fn load_character(
        &mut self,
        account: &[u8],
        character: &[u8],
    ) -> io::Result<Option<LoadedCharacter>> {
        self.store.load_character(account, character)
    }

    fn load_pair(
        &mut self,
        account: &[u8],
        character: &[u8],
        revision: u64,
        original: &[u8],
    ) -> io::Result<Option<LoadedStash>> {
        self.store.load_pair(account, character, revision, original)
    }

    fn save_character(
        &mut self,
        account: &[u8],
        character: &[u8],
        expected_revision: u64,
        original: &[u8],
        snapshot: &[u8],
    ) -> io::Result<SaveOutcome> {
        self.store
            .save_character(account, character, expected_revision, original, snapshot)
    }

    fn save_character_with_soj(
        &mut self,
        account: &[u8],
        character: &[u8],
        expected_revision: u64,
        original: &[u8],
        snapshot: &[u8],
        scope: SojScope,
        sale: SojSale,
    ) -> io::Result<SaveOutcome> {
        self.store.save_character_with_soj(
            account,
            character,
            expected_revision,
            original,
            snapshot,
            scope,
            sale,
        )
    }

    fn save_pair(
        &mut self,
        account: &[u8],
        character: &[u8],
        revision: u64,
        original: &[u8],
        snapshot: &[u8],
        stash: &LoadedStash,
        updated: &[u8],
        sale: Option<(SojScope, SojSale)>,
    ) -> io::Result<PairSaveOutcome> {
        self.store.save_pair(
            account, character, revision, original, snapshot, stash, updated, sale,
        )
    }

    fn soj_enroll(&mut self, scope: SojScope) -> io::Result<SojCursor> {
        self.store.soj_enroll(scope)
    }

    fn soj_poll(&mut self, scope: SojScope, after: SojCursor) -> io::Result<Vec<SojCursor>> {
        self.store.soj_poll(scope, after)
    }
}
