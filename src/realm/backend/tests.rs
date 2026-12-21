use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
};

use super::*;
use crate::realm::{
    store::{Store, test_store::TestStore},
    wire::valid_identity,
};

type Identity = (Vec<u8>, Vec<u8>);

const ACCOUNT: &[u8] = b"Acct";
const HERO: &[u8] = b"Hero";
const BEFORE: [u8; 0x40] = [1; 0x40];
const AFTER: [u8; 0x40] = [2; 0x40];
const REV: u64 = 17;
const SCOPE: SojScope = SojScope {
    expansion: true,
    ladder: false,
    hardcore: false,
};
const HEARTBEAT: [u8; 20] = [0x5a; 20];

fn invalid_input() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid realm operation")
}

fn sale(id: u128) -> SojSale {
    SojSale {
        id,
        weight: 1,
        threshold: 3,
    }
}

#[derive(Default)]
struct MemoryBackend {
    requests: VecDeque<Vec<u8>>,
    replies: BTreeMap<u32, Vec<u8>>,
    events: Vec<Vec<u8>>,
    heartbeats: BTreeMap<u32, (Vec<u8>, Option<Vec<u8>>)>,
    entitlements: BTreeMap<Vec<u8>, u32>,
    characters: BTreeMap<Identity, (u64, Vec<u8>)>,
    stashes: BTreeMap<Vec<u8>, LoadedStash>,
    dirty: BTreeSet<Identity>,
    ledgers: BTreeMap<SojScope, Vec<SojCursor>>,
    weight: BTreeMap<SojScope, u64>,
    sale_ids: BTreeSet<u128>,
}

impl MemoryBackend {
    fn head(&self, scope: SojScope) -> SojCursor {
        self.ledgers
            .get(&scope)
            .and_then(|ledger| ledger.last().copied())
            .unwrap_or(SojCursor { sold: 0, epoch: 0 })
    }

    fn compare_and_swap(
        &mut self,
        account: &[u8],
        character: &[u8],
        expected: u64,
        original: &[u8],
        snapshot: &[u8],
    ) -> io::Result<SaveOutcome> {
        if !valid_identity(account, character) || snapshot.is_empty() {
            return Err(invalid_input());
        }
        let key = (account.to_vec(), character.to_vec());
        let current = self.characters.get(&key);
        if current.map_or((0, &[][..]), |(revision, bytes)| {
            (*revision, bytes.as_slice())
        }) != (expected, original)
        {
            return Ok(SaveOutcome::Stale);
        }
        self.characters
            .insert(key.clone(), (expected + 1, snapshot.to_vec()));
        self.dirty.insert(key);
        Ok(SaveOutcome::Stored(expected + 1))
    }

    fn record_sale(&mut self, scope: SojScope, sale: SojSale) {
        if !self.sale_ids.insert(sale.id) {
            return;
        }
        let total = self.weight.entry(scope).or_default();
        *total += u64::from(sale.weight);
        let epoch = (*total / u64::from(sale.threshold)) as u32;
        let sold = self.head(scope).sold + 1;
        self.ledgers
            .entry(scope)
            .or_default()
            .push(SojCursor { sold, epoch });
    }
}

impl RealmBackend for MemoryBackend {
    fn publish_heartbeat(
        &mut self,
        gsid: u32,
        heartbeat: &[u8],
        endpoint: Option<&[u8]>,
    ) -> io::Result<()> {
        if !(15..=111).contains(&heartbeat.len()) || endpoint.is_some_and(<[u8]>::is_empty) {
            return Err(invalid_input());
        }
        self.heartbeats
            .insert(gsid, (heartbeat.to_vec(), endpoint.map(<[u8]>::to_vec)));
        Ok(())
    }

    fn pop_request(&mut self, _gsid: u32) -> io::Result<Option<Vec<u8>>> {
        Ok(self.requests.pop_front())
    }

    fn put_reply(&mut self, seq: u32, packet: &[u8]) -> io::Result<()> {
        if packet.is_empty() || packet.len() > 1024 {
            return Err(invalid_input());
        }
        self.replies.insert(seq, packet.to_vec());
        Ok(())
    }

    fn push_events(&mut self, packets: &[&[u8]]) -> io::Result<()> {
        if packets
            .iter()
            .any(|packet| packet.is_empty() || packet.len() > 1024)
        {
            return Err(invalid_input());
        }
        self.events
            .extend(packets.iter().map(|packet| packet.to_vec()));
        Ok(())
    }

    fn put_account_entitlements(&mut self, account: &[u8], entitlements: u32) -> io::Result<()> {
        if !valid_identity(account, b"a") {
            return Err(invalid_input());
        }
        self.entitlements
            .insert(account.to_ascii_lowercase(), entitlements);
        Ok(())
    }

    fn load_character(
        &mut self,
        account: &[u8],
        character: &[u8],
    ) -> io::Result<Option<LoadedCharacter>> {
        if !valid_identity(account, character) {
            return Err(invalid_input());
        }
        Ok(self
            .characters
            .get(&(account.to_vec(), character.to_vec()))
            .map(|(version, bytes)| LoadedCharacter {
                version: *version,
                bytes: bytes.clone(),
            }))
    }

    fn load_pair(
        &mut self,
        account: &[u8],
        character: &[u8],
        revision: u64,
        original: &[u8],
    ) -> io::Result<Option<LoadedStash>> {
        let held = self.characters.get(&(account.to_vec(), character.to_vec()));
        if held.is_none_or(|(version, bytes)| *version != revision || bytes != original) {
            return Ok(None);
        }
        let stash = self.stashes.get(&account.to_ascii_lowercase());
        Ok(Some(stash.map_or(
            LoadedStash {
                version: 0,
                bytes: Vec::new(),
            },
            |stash| LoadedStash {
                version: stash.version,
                bytes: stash.bytes.clone(),
            },
        )))
    }

    fn save_character(
        &mut self,
        account: &[u8],
        character: &[u8],
        expected_revision: u64,
        original: &[u8],
        snapshot: &[u8],
    ) -> io::Result<SaveOutcome> {
        self.compare_and_swap(account, character, expected_revision, original, snapshot)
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
        let outcome =
            self.compare_and_swap(account, character, expected_revision, original, snapshot)?;
        if matches!(outcome, SaveOutcome::Stored(_)) {
            self.record_sale(scope, sale);
        }
        Ok(outcome)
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
        let key = account.to_ascii_lowercase();
        let held = self.stashes.get(&key).map_or(0, |held| held.version);
        if held != stash.version {
            return Ok(PairSaveOutcome::Stale);
        }
        let saved = match self.compare_and_swap(account, character, revision, original, snapshot)? {
            SaveOutcome::Stored(character) => character,
            SaveOutcome::Stale => return Ok(PairSaveOutcome::Stale),
        };
        let version = held + 1;
        self.stashes.insert(
            key,
            LoadedStash {
                version,
                bytes: updated.to_vec(),
            },
        );
        if let Some((scope, sale)) = sale {
            self.record_sale(scope, sale);
        }
        Ok(PairSaveOutcome::Stored {
            character: saved,
            stash: version,
        })
    }

    fn soj_enroll(&mut self, scope: SojScope) -> io::Result<SojCursor> {
        Ok(self.head(scope))
    }

    fn soj_poll(&mut self, scope: SojScope, after: SojCursor) -> io::Result<Vec<SojCursor>> {
        let ledger = self.ledgers.get(&scope).map_or(&[][..], Vec::as_slice);
        Ok(ledger
            .iter()
            .filter(|cursor| cursor.sold > after.sold)
            .copied()
            .take(64)
            .collect())
    }
}

trait Fixture {
    fn backend(&mut self) -> &mut dyn RealmBackend;
    fn seed_request(&mut self, packet: &[u8]);
    fn seed_character(&mut self, revision: u64, bytes: &[u8]);
}

impl Fixture for MemoryBackend {
    fn backend(&mut self) -> &mut dyn RealmBackend {
        self
    }

    fn seed_request(&mut self, packet: &[u8]) {
        self.requests.push_back(packet.to_vec());
    }

    fn seed_character(&mut self, revision: u64, bytes: &[u8]) {
        self.characters.insert(
            (ACCOUNT.to_vec(), HERO.to_vec()),
            (revision, bytes.to_vec()),
        );
    }
}

struct RespFixture {
    backend: RespRealmBackend,
    seeder: Store,
    _service: TestStore,
}

impl RespFixture {
    fn start() -> Self {
        let service = TestStore::start();
        Self {
            backend: RespRealmBackend::new(service.address()),
            seeder: Store::new(service.address()),
            _service: service,
        }
    }

    fn command(&mut self, args: &[&[u8]]) {
        self.seeder
            .command(args, |reader| reader.skip_until(b'\n').map(drop))
            .unwrap();
    }
}

impl Fixture for RespFixture {
    fn backend(&mut self) -> &mut dyn RealmBackend {
        &mut self.backend
    }

    fn seed_request(&mut self, packet: &[u8]) {
        self.command(&[b"RPUSH", b"realmd:gsq:7", packet]);
    }

    fn seed_character(&mut self, revision: u64, bytes: &[u8]) {
        let revision = revision.to_string();
        self.command(&[
            b"MSET",
            b"realmd:char:Acct:Hero",
            bytes,
            b"realmd:charver:Acct/Hero",
            revision.as_bytes(),
        ]);
    }
}

fn exercise_contract(fixture: &mut dyn Fixture) {
    fixture
        .backend()
        .publish_heartbeat(7, &HEARTBEAT, None)
        .unwrap();
    fixture
        .backend()
        .publish_heartbeat(7, &HEARTBEAT, Some(b"endpoint"))
        .unwrap();
    assert_eq!(
        fixture
            .backend()
            .publish_heartbeat(7, &[0; 3], None)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );

    assert_eq!(fixture.backend().pop_request(7).unwrap(), None);
    fixture.seed_request(b"first");
    fixture.seed_request(b"second");
    assert_eq!(
        fixture.backend().pop_request(7).unwrap().as_deref(),
        Some(&b"first"[..])
    );
    assert_eq!(
        fixture.backend().pop_request(7).unwrap().as_deref(),
        Some(&b"second"[..])
    );
    assert_eq!(fixture.backend().pop_request(7).unwrap(), None);

    let backend = fixture.backend();
    backend.put_reply(1, b"reply").unwrap();
    assert_eq!(
        backend.put_reply(2, b"").unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );

    backend.push_events(&[]).unwrap();
    backend.push_events(&[b"one", b"two"]).unwrap();
    backend
        .push_events_and_heartbeat(&[b"three"], 7, &HEARTBEAT, None)
        .unwrap();
    backend
        .push_events_and_heartbeat(&[], 7, &HEARTBEAT, Some(b"endpoint"))
        .unwrap();

    backend.put_account_entitlements(ACCOUNT, 0b101).unwrap();
    assert_eq!(
        backend
            .put_account_entitlements(b"bad name", 1)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );

    assert!(backend.load_character(ACCOUNT, HERO).unwrap().is_none());
    fixture.seed_character(REV, &BEFORE);
    let backend = fixture.backend();
    let loaded = backend.load_character(ACCOUNT, HERO).unwrap().unwrap();
    assert_eq!(
        (loaded.version, loaded.bytes.as_slice()),
        (REV, &BEFORE[..])
    );

    assert_eq!(
        backend
            .save_character(ACCOUNT, HERO, REV, &BEFORE, &AFTER)
            .unwrap(),
        SaveOutcome::Stored(REV + 1)
    );
    let loaded = backend.load_character(ACCOUNT, HERO).unwrap().unwrap();
    assert_eq!(
        (loaded.version, loaded.bytes.as_slice()),
        (REV + 1, &AFTER[..])
    );
    assert_eq!(
        backend
            .save_character(ACCOUNT, HERO, REV, &BEFORE, &AFTER)
            .unwrap(),
        SaveOutcome::Stale
    );

    let head = backend.soj_enroll(SCOPE).unwrap();
    assert!(backend.soj_poll(SCOPE, head).unwrap().is_empty());
    assert_eq!(
        backend
            .save_character_with_soj(ACCOUNT, HERO, REV + 1, &AFTER, &BEFORE, SCOPE, sale(1))
            .unwrap(),
        SaveOutcome::Stored(REV + 2)
    );
    assert_eq!(
        backend
            .save_character_with_soj(ACCOUNT, HERO, REV + 1, &AFTER, &BEFORE, SCOPE, sale(2))
            .unwrap(),
        SaveOutcome::Stale
    );
    let sold = SojCursor {
        sold: head.sold + 1,
        epoch: head.epoch,
    };
    assert_eq!(backend.soj_poll(SCOPE, head).unwrap(), [sold]);
    assert_eq!(backend.soj_enroll(SCOPE).unwrap(), sold);
    let other = SojScope {
        ladder: true,
        ..SCOPE
    };
    assert_eq!(
        backend.soj_enroll(other).unwrap(),
        SojCursor { sold: 0, epoch: 0 }
    );
}

#[test]
fn the_seam_contract_holds_without_resp() {
    exercise_contract(&mut MemoryBackend::default());
}

#[test]
fn the_resp_backend_honours_the_same_contract() {
    exercise_contract(&mut RespFixture::start());
}

#[test]
fn saves_mark_their_character_dirty_and_failed_saves_do_not() {
    let mut memory = MemoryBackend::default();
    memory.seed_character(REV, &BEFORE);
    let key = (ACCOUNT.to_vec(), HERO.to_vec());
    assert!(memory.dirty.is_empty());
    assert_eq!(
        memory
            .save_character(ACCOUNT, HERO, REV + 1, &BEFORE, &AFTER)
            .unwrap(),
        SaveOutcome::Stale
    );
    assert!(memory.dirty.is_empty());
    memory
        .save_character(ACCOUNT, HERO, REV, &BEFORE, &AFTER)
        .unwrap();
    assert_eq!(memory.dirty, BTreeSet::from([key]));
}

#[test]
fn events_replies_registrations_and_entitlements_land_in_order() {
    let mut memory = MemoryBackend::default();
    memory.push_events(&[b"a", b"b"]).unwrap();
    memory
        .push_events_and_heartbeat(&[b"c"], 3, &HEARTBEAT, Some(b"ep"))
        .unwrap();
    memory.put_reply(9, b"nine").unwrap();
    memory.put_account_entitlements(b"MixedCase", 5).unwrap();
    assert_eq!(memory.events, [b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
    assert_eq!(
        memory.heartbeats[&3],
        (HEARTBEAT.to_vec(), Some(b"ep".to_vec()))
    );
    assert_eq!(memory.replies[&9], b"nine");
    assert_eq!(memory.entitlements[&b"mixedcase".to_vec()], 5);
}

#[test]
fn the_default_event_and_heartbeat_write_attempts_both_and_reports_the_first_failure() {
    let mut memory = MemoryBackend::default();
    let error = memory
        .push_events_and_heartbeat(&[b""], 3, &HEARTBEAT, None)
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(memory.events.is_empty());
    assert!(
        memory.heartbeats.contains_key(&3),
        "the heartbeat is still attempted"
    );
}

#[test]
fn paired_saves_move_the_character_and_stash_together_and_refuse_a_stale_stash() {
    let mut memory = MemoryBackend::default();
    memory.seed_character(REV, &BEFORE);
    let stash = memory
        .load_pair(ACCOUNT, HERO, REV, &BEFORE)
        .unwrap()
        .unwrap();
    assert_eq!(
        stash,
        LoadedStash {
            version: 0,
            bytes: Vec::new()
        }
    );
    assert!(
        memory
            .load_pair(ACCOUNT, HERO, REV + 1, &BEFORE)
            .unwrap()
            .is_none()
    );

    let stored = memory
        .save_pair(
            ACCOUNT,
            HERO,
            REV,
            &BEFORE,
            &AFTER,
            &stash,
            b"stash",
            Some((SCOPE, sale(1))),
        )
        .unwrap();
    assert_eq!(
        stored,
        PairSaveOutcome::Stored {
            character: REV + 1,
            stash: 1
        }
    );
    assert_eq!(memory.soj_enroll(SCOPE).unwrap().sold, 1);
    let reloaded = memory
        .load_pair(ACCOUNT, HERO, REV + 1, &AFTER)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded,
        LoadedStash {
            version: 1,
            bytes: b"stash".to_vec()
        }
    );

    let stale = memory
        .save_pair(
            ACCOUNT,
            HERO,
            REV + 1,
            &AFTER,
            &BEFORE,
            &stash,
            b"other",
            None,
        )
        .unwrap();
    assert_eq!(stale, PairSaveOutcome::Stale);
    assert_eq!(
        memory
            .load_character(ACCOUNT, HERO)
            .unwrap()
            .unwrap()
            .version,
        REV + 1
    );
}

#[test]
fn a_sale_retried_by_id_does_not_advance_the_ledger_twice() {
    let mut memory = MemoryBackend::default();
    memory.seed_character(REV, &BEFORE);
    memory
        .save_character_with_soj(ACCOUNT, HERO, REV, &BEFORE, &AFTER, SCOPE, sale(1))
        .unwrap();
    memory.record_sale(SCOPE, sale(1));
    memory.record_sale(SCOPE, sale(2));
    memory.record_sale(SCOPE, sale(3));
    let polled = memory
        .soj_poll(SCOPE, SojCursor { sold: 0, epoch: 0 })
        .unwrap();
    assert_eq!(
        polled.iter().map(|cursor| cursor.sold).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(polled.last().unwrap().epoch, 1);
}

#[test]
fn backends_are_object_safe_and_send() {
    fn assert_send<T: Send + ?Sized>() {}
    assert_send::<dyn RealmBackend>();
    let boxed: Box<dyn RealmBackend> = Box::new(MemoryBackend::default());
    std::thread::spawn(move || drop(boxed)).join().unwrap();
}
