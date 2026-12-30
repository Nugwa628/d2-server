//! One player whose character cannot be saved must not cost the others in the game theirs.
use d2_save::{
    d2r::D2rSave,
    layout::{d2r_head::Merc, d2r_item_lists::{Corpse, ItemList}},
    stash::Stash,
};

use super::*;
use crate::{
    RuntimeProfile,
    character::{live_world::LiveWorld, native_load::NativeTables, native_starter},
    data_source::DataRoot,
    session::{ApplicationLoad, queue_load_into},
};

pub(super) const HERO: u64 = 1;
pub(super) const MATE: u64 = 2;

pub(super) struct Rig<'a> {
    pub(super) f: Fixture,
    pub(super) app: RealmApplication<'a>,
    pub(super) tables: Arc<NativeTables>,
    pub(super) peers: [Peer; 2],
    pub(super) frame: u32,
    pub(super) root: DataRoot,
    pub(super) empty_stash: Vec<u8>,
}

impl Rig<'_> {
    pub(super) fn world(&mut self) -> &mut LiveWorld {
        self.app.live.as_mut().unwrap().installed().unwrap()
    }

    /// Change a quest word of `client`, which only a new save of that player can keep.
    pub(super) fn progress(&mut self, client: usize, word: u16) {
        self.world().with_quest_fixture(|quests| {
            let player = quests.player_by_client(client).unwrap();
            quests.players[player].record[PROGRESS] = word;
        });
    }

    pub(super) fn step(&mut self) {
        self.frame += 1;
        self.app.live_frame(self.frame, BTreeMap::new()).unwrap();
    }

    pub(super) fn periodic(&mut self) {
        self.app.link_checkpoint(true).unwrap();
    }

    pub(super) fn halted(&self) -> bool {
        self.app.link.as_ref().unwrap().halted()
    }

    /// The next group the hub received, committed. The hub refuses a whole group when one of its images is empty.
    pub(super) fn group(&mut self) -> SaveGroup {
        assert!(!self.halted(), "the game was given up");
        let group = next_group_with_stash(&mut self.f, |_| Ok(true));
        for seat in &group.seats {
            let stash = &seat.stash.as_ref().expect("a stash image").image;
            assert!(!stash.is_empty(), "lease {} saves a stash of 0 bytes: {:?}", seat.lease_id, group.reason);
            Stash::parse_native(stash, self.tables.save_tables()).unwrap();
        }
        receipt_for(&mut self.f, group.group_id);
        group
    }

    /// The next group the hub received, committed: each lease's character.
    pub(super) fn saved(&mut self) -> BTreeMap<u64, D2rSave> {
        let group = self.group();
        let tables = Arc::clone(&self.tables);
        group
            .seats
            .into_iter()
            .map(|seat| (seat.lease_id, D2rSave::parse_native(&seat.char_image, tables.save_tables()).unwrap()))
            .collect()
    }
}

const PROGRESS: usize = 2;

pub(super) fn word(save: &D2rSave) -> u16 {
    save.head.quests.records[0].words[PROGRESS]
}

/// Two native players in one linked game, both saved once.
fn with_two_players(run: impl FnOnce(&mut Rig<'_>)) {
    with_two_seats(linked, attach_native, run);
}

/// Like `with_two_players`; `seat` offers and attaches the seat of a lease with the character image and stash.
fn with_two_seats(
    linked: impl FnOnce() -> Fixture,
    seat: impl Fn(&mut Fixture, u64, &str, Vec<u8>, Vec<u8>),
    run: impl FnOnce(&mut Rig<'_>),
) {
    with_two_seats_on(vanilla(), linked, seat, run);
}

/// Like `with_two_seats`, on the given data.
pub(super) fn with_two_seats_on(
    data: Option<Data>,
    linked: impl FnOnce() -> Fixture,
    seat: impl Fn(&mut Fixture, u64, &str, Vec<u8>, Vec<u8>),
    run: impl FnOnce(&mut Rig<'_>),
) {
    with_players(data, 2, linked, seat, |rig| {
        rig.progress(0, 0x10);
        rig.progress(1, 0x10);
        rig.periodic();
        assert!(rig.saved().values().all(|save| word(save) == 0x10));
        run(rig);
    });
}

pub(super) type Data = (DataRoot, RuntimeProfile);

pub(super) fn vanilla() -> Option<Data> {
    let path = std::env::var_os("D2_SERVER_TEST_DATA_D2R")?;
    Some((DataRoot::native_d2r(path), RuntimeProfile::d2r34_vanilla()))
}

/// The first `players` of two in a linked game that has not saved yet.
fn with_players(
    data: Option<Data>,
    players: usize,
    linked: impl FnOnce() -> Fixture,
    seat: impl Fn(&mut Fixture, u64, &str, Vec<u8>, Vec<u8>),
    run: impl FnOnce(&mut Rig<'_>),
) {
    let Some((root, profile)) = data else {
        eprintln!("skipped: no native D2R installation configured");
        return;
    };
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    root.share_reads();
    let mut source = root.open(true).unwrap();
    let native = Arc::new(NativeTables::read(&mut source).unwrap());
    let tables = Tables::Native { rotw: Arc::clone(&native), base: Arc::clone(&native) };
    let stash = if native.data_profile().is_extended() { Stash::empty_extended_bytes() } else { Stash::empty_bytes() };
    let images = ["Hero", "Mate"].map(|name| native_starter::create_for_edition(&mut source, name, 4, 3, false, false, 1, 1).unwrap());
    // The slow part comes first: the link fences itself while nobody answers its heartbeats.
    let world = LiveWorld::create_game_with_profile(None, &root, profile, true, 0, false, 1);
    let mut f = linked();
    for ((lease, name), image) in [(HERO, "Hero"), (MATE, "Mate")].into_iter().zip(&images).take(players) {
        seat(&mut f, lease, name, image.clone(), stash.clone());
    }
    let (bank, promotion, stop) = (Mutex::new(SeatBank::new(3)), PromotionGate::default(), StopHandle::default());
    let window = Arc::new(InitialFrameWindow::default());
    let (lifecycle, _events) = sync_channel(16);
    let settings = Game { name: "isolation".into(), expansion: true, hardcore: false, difficulty: 0, ladder: false, edition: 3 };
    let link = LinkGame::new(f.node.clone(), GAME, &tables, settings, true, Arc::default());
    let mut app = RealmApplication {
        bank: &bank,
        promotion: &promotion,
        game_id: 1,
        game_edition: 3,
        catalogue: None,
        account_caps: Arc::default(),
        dev_menu_accounts: Arc::default(),
        attached: [const { None }; MAX_REALM_SEATS],
        next_unit_id: Arc::new(AtomicU32::new(1)),
        lifecycle,
        stop: &stop,
        window: &window,
        frames: AnnouncedRealmFrames::every(LINK_PERIODIC_SAVE_FRAMES),
        live: Some(LiveRealm { zones: RealmZones::Off, initial_frame: 0, building: None, built: Some(world), world: None }),
        soj: None,
        link: Some(link),
    };
    let peers = [0, 1].map(|index| Peer { identity: SEAT_IDENTITIES[index], connection: ConnectionId(index as u64 + 1) });
    for (index, name) in ["Hero", "Mate"].into_iter().enumerate().take(players) {
        let bytes = images[index].clone();
        let (_, mut application) = Admission::from_realm_mode_save(bytes.clone(), 1, name, true, false, 0, false, 3, &tables).unwrap();
        application.attach_stash(stash.clone(), Some(1)).unwrap();
        app.attached[index] = Some(AttachedCharacter {
            peer: peers[index],
            pending_unit_id: NonZeroU32::new(index as u32 + 1),
            unit_id: None,
            application,
            saves: None,
            sale: None,
            pending_death_save: None,
            cleanup_result: None,
            account: format!("Acct{}", index + 1),
            dev_menu: false,
            _account_slot: None,
        });
        let mut seat = seat_state(index as u64 + 1, &bytes);
        seat.last_stash = Some(stash.clone());
        seat.live = false;
        app.link.as_mut().unwrap().seats[index] = Some(seat);
        let ApplicationLoad::ReadyGrouped(load) = app.load(peers[index]).unwrap() else { panic!("native load") };
        let (client, priming) = app.egress_client(peers[index]).unwrap();
        app.live_admit(peers[index], client, &load, priming, &queue_load_into).unwrap();
        app.stash_output(peers[index], false).unwrap();
    }
    let mut rig = Rig { f, app, tables: native, peers, frame: 0, root, empty_stash: stash };
    let mut entered = 0;
    for _ in 0..50 {
        rig.frame += 1;
        entered += rig.app.live_frame(rig.frame, BTreeMap::new()).unwrap().len();
    }
    assert_eq!(entered, players, "every player enters the game");
    run(&mut rig);
}

#[test]
fn an_unsaveable_item_leaves_only_itself_out_of_every_save() {
    with_two_players(|rig| {
        let [hero, mate] = rig.peers;
        let carried = rig.world().carried_units(hero).len();
        let spoiled = rig.world().spoil_item(hero).unwrap();
        for round in 0..4 {
            rig.progress(0, 0x20 + round);
            rig.progress(1, 0x40 + round);
            rig.periodic();
            let saved = rig.saved();
            assert_eq!((word(&saved[&HERO]), word(&saved[&MATE])), (0x20 + round, 0x40 + round));
            assert_eq!(saved[&HERO].items.player.items.len(), carried - 1);
            assert_eq!(saved[&MATE].items.player.items.len(), carried);
        }
        assert!(rig.world().carried_units(hero).contains(&spoiled), "the item stays in the game");
        assert!(rig.app.take_disconnect_requests().is_empty());

        rig.progress(0, 0x60);
        rig.progress(1, 0x61);
        rig.app.live_remove(hero, multi_peer::LiveDeparture::Left);
        rig.app.save_on_cleanup(hero).unwrap();
        let saved = rig.saved();
        assert_eq!((word(&saved[&HERO]), word(&saved[&MATE])), (0x60, 0x61));
        assert_eq!(saved[&HERO].items.player.items.len(), carried - 1);
        rig.app.retire(hero).unwrap();

        rig.step();
        rig.progress(1, 0x70);
        rig.periodic();
        assert_eq!(word(&rig.saved()[&MATE]), 0x70);
        rig.progress(1, 0x71);
        rig.app.live_remove(mate, multi_peer::LiveDeparture::Left);
        rig.app.save_on_cleanup(mate).unwrap();
        assert_eq!(word(&rig.saved()[&MATE]), 0x71);
        assert!(!rig.halted());
    });
}

#[test]
fn a_player_who_cannot_be_saved_at_all_keeps_the_last_save_and_leaves_alone() {
    with_two_players(|rig| {
        let [hero, _] = rig.peers;
        rig.progress(0, 0x20);
        rig.progress(1, 0x40);
        rig.world().spoil_inventory(hero);
        rig.periodic();
        let saved = rig.saved();
        assert_eq!((word(&saved[&HERO]), word(&saved[&MATE])), (0x10, 0x40));
        assert_eq!(rig.app.take_disconnect_requests(), [(hero, multi_peer::DISCONNECT_TIMED_OUT)]);
        rig.progress(1, 0x41);
        rig.app.live_remove(hero, multi_peer::LiveDeparture::Disconnected(multi_peer::DISCONNECT_TIMED_OUT));
        rig.app.save_on_cleanup(hero).unwrap();
        let saved = rig.saved();
        assert_eq!((word(&saved[&HERO]), word(&saved[&MATE])), (0x10, 0x41));
        rig.app.retire(hero).unwrap();
        rig.step();
        rig.progress(1, 0x42);
        rig.periodic();
        assert_eq!(word(&rig.saved()[&MATE]), 0x42);
    });
}

#[test]
fn a_leaver_who_cannot_be_saved_does_not_end_the_game() {
    with_two_players(|rig| {
        let [hero, _] = rig.peers;
        rig.progress(0, 0x20);
        rig.progress(1, 0x40);
        rig.world().spoil_inventory(hero);
        rig.app.live_remove(hero, multi_peer::LiveDeparture::Left);
        rig.app.save_on_cleanup(hero).unwrap();
        let saved = rig.saved();
        assert_eq!((word(&saved[&HERO]), word(&saved[&MATE])), (0x10, 0x40));
        assert!(!rig.app.stop.is_requested());
    });
}

#[test]
fn an_older_save_never_joins_a_group_that_holds_an_exchange() {
    with_two_players(|rig| {
        let hero = rig.peers[0];
        rig.world().spoil_inventory(hero);
        rig.app.link_exchanged();
        rig.app.link_event_capture(SaveReason::Trade).unwrap();
        assert!(rig.app.take_disconnect_requests().is_empty());
        rig.periodic();
        rig.periodic();
        assert!(rig.f.node.game_view(GAME).is_none(), "every seat goes back to the same group");
        while let Ok(mut stream) = rig.f.conn.conn.accept_uni_timeout(Duration::from_millis(100)) {
            let bytes = stream.read_to_end(d2_link::MAX_SAVE_GROUP_LEN, WAIT).unwrap();
            assert!(bytes.starts_with(b"D2JR"), "a group left the node");
        }
    });
}

/// The order of the peer loop when the server ends the session of a player in the world.
#[test]
fn a_player_the_server_disconnects_departs_once_with_their_last_progress() {
    with_two_players(|rig| {
        let [hero, _] = rig.peers;
        let carried = rig.world().carried_units(hero).len();
        rig.progress(0, 0x20);
        rig.progress(1, 0x40);
        rig.app.live_remove(hero, multi_peer::LiveDeparture::Disconnected(multi_peer::DISCONNECT_TIMED_OUT));
        rig.app.save_on_cleanup(hero).unwrap();
        let saved = rig.saved();
        assert_eq!((word(&saved[&HERO]), word(&saved[&MATE])), (0x20, 0x40));
        assert_eq!(saved[&HERO].items.player.items.len(), carried);
        rig.app.retire(hero).unwrap();
        rig.step();
        rig.progress(1, 0x42);
        rig.periodic();
        let saved = rig.saved();
        assert_eq!(saved.len(), 1);
        assert_eq!(word(&saved[&MATE]), 0x42);
    });
}

pub(super) fn attach_native(f: &mut Fixture, lease: u64, name: &str, _: Vec<u8>, stash: Vec<u8>) {
    let ticket = offer_with_options(f, lease, name, GAME, 1, false, Some(stash));
    attach_ticket(f, lease, name, ticket);
}

/// A third player whose seat is attached and whose character has not loaded; with the image the hub knows.
pub(super) fn join_late(
    rig: &mut Rig<'_>,
    lease: u64,
    attach: impl FnOnce(&mut Fixture, u64, &str, Vec<u8>, Vec<u8>),
) -> (Peer, Vec<u8>) {
    join_late_as(rig, lease, attach, |_| {})
}

/// Like `join_late`, with the character changed by `edit` first.
fn join_late_as(
    rig: &mut Rig<'_>,
    lease: u64,
    attach: impl FnOnce(&mut Fixture, u64, &str, Vec<u8>, Vec<u8>),
    edit: impl FnOnce(&mut D2rSave),
) -> (Peer, Vec<u8>) {
    let stash = Stash::empty_bytes();
    let mut source = DataRoot::native_d2r(std::env::var_os("D2_SERVER_TEST_DATA_D2R").unwrap()).open(true).unwrap();
    let bytes = native_starter::create_for_edition(&mut source, "Late", 4, 3, false, false, 1, 1).unwrap();
    let mut save = D2rSave::parse_native(&bytes, rig.tables.save_tables()).unwrap();
    edit(&mut save);
    let bytes = save.encode_native(rig.tables.save_tables()).unwrap();
    attach(&mut rig.f, lease, "Late", bytes.clone(), stash.clone());
    let mut seat = seat_state(lease, &bytes);
    seat.last_stash = Some(stash);
    seat.live = false;
    let peer = Peer { identity: SEAT_IDENTITIES[2], connection: ConnectionId(3) };
    let tables = Tables::Native { rotw: Arc::clone(&rig.tables), base: Arc::clone(&rig.tables) };
    let (_, application) = Admission::from_realm_mode_save(bytes.clone(), 1, "Late", true, false, 0, false, 3, &tables).unwrap();
    rig.app.attached[2] = Some(AttachedCharacter {
        peer,
        pending_unit_id: NonZeroU32::new(3),
        unit_id: None,
        application,
        saves: None,
        sale: None,
        pending_death_save: None,
        cleanup_result: None,
        account: "Acct3".into(),
        dev_menu: false,
        _account_slot: None,
    });
    rig.app.link.as_mut().unwrap().seats[2] = Some(seat);
    (peer, bytes)
}

/// An idle game that closes lets its players go without taking them out of the world first.
#[test]
fn a_player_still_in_the_world_is_never_saved_with_an_older_image() {
    with_two_players(|rig| {
        let hero = rig.peers[0];
        rig.progress(0, 0x20);
        rig.progress(1, 0x40);
        rig.app.retire(hero).unwrap();
        while let Ok(mut stream) = rig.f.conn.conn.accept_uni_timeout(Duration::from_millis(300)) {
            let bytes = stream.read_to_end(d2_link::MAX_SAVE_GROUP_LEN, WAIT).unwrap();
            assert!(bytes.starts_with(b"D2JR"), "a group left the node");
        }
    });
}

/// A joiner whose connection ends before their character loads: the peer loop only retires them.
#[test]
fn a_joiner_who_drops_before_loading_does_not_stop_the_saves_of_the_others() {
    with_two_players(|rig| {
        let (late, bytes) = join_late(rig, LATE, attach_native);
        late_leaves_unchanged_and_the_others_play_on(rig, late, &bytes);
    });
}

pub(super) const LATE: u64 = 3;

pub(super) fn late_leaves_unchanged_and_the_others_play_on(rig: &mut Rig<'_>, late: Peer, bytes: &[u8]) {
    rig.progress(0, 0x30);
    rig.progress(1, 0x50);

    rig.app.retire(late).unwrap();
    let group = rig.group();
    assert_eq!(group.reason, SaveReason::Leave);
    let own = group.seats.iter().find(|seat| seat.lease_id == LATE).expect("the seat of the joiner");
    assert_eq!(own.char_image, bytes);
    assert_eq!(group.seats.len(), 3);

    for round in 0..3 {
        rig.step();
        rig.progress(0, 0x60 + round);
        rig.progress(1, 0x70 + round);
        rig.periodic();
        let saved = rig.saved();
        assert_eq!(saved.len(), 2);
        assert_eq!((word(&saved[&HERO]), word(&saved[&MATE])), (0x60 + round, 0x70 + round));
    }
    let [hero, mate] = rig.peers;
    for (peer, lease, word_saved) in [(hero, HERO, 0x62), (mate, MATE, 0x72)] {
        rig.app.live_remove(peer, multi_peer::LiveDeparture::Left);
        rig.app.save_on_cleanup(peer).unwrap();
        assert_eq!(word(&rig.saved()[&lease]), word_saved);
        rig.app.retire(peer).unwrap();
    }
    assert!(!rig.app.link.as_ref().unwrap().shared.is_aborted());
}

pub(super) fn refuse_load(_: &mut crate::egress::frame::Client, _: &[ServerMessage], _: Option<usize>) -> io::Result<()> {
    Err(io::Error::other("no such stat"))
}

pub(super) fn reject(rig: &mut Rig<'_>, late: Peer, queue_load: multi_peer::QueueLoad<'_>) {
    let ApplicationLoad::ReadyGrouped(load) = rig.app.load(late).unwrap() else { panic!("native load") };
    let (client, priming) = rig.app.egress_client(late).unwrap();
    let entered = rig.app.live_admit(late, client, &load, priming, queue_load);
    assert!(matches!(entered, Err(multi_peer::AdmitError::Rejected(_))), "{entered:?}");
    assert!(rig.world().carried_units(late).is_empty(), "the rejected player is still in the world");
}

/// The packets waiting for `peer`.
fn sent(rig: &mut Rig<'_>, peer: Peer) -> Vec<Vec<u8>> {
    let mut sent = Vec::new();
    rig.app.live_flush(peer, false, &mut |packet| {
        sent.push(packet.to_vec());
        packet.len()
    });
    sent
}

/// The order of the peer loop for a joiner whose save cannot enter the world: refused, then retired without a save.
fn a_late_joiner_is_rejected(rig: &mut Rig<'_>, late: Peer, bytes: &[u8], queue_load: multi_peer::QueueLoad<'_>) {
    let others = rig.peers;
    for peer in others {
        sent(rig, peer);
    }
    reject(rig, late, queue_load);
    for peer in others {
        assert_eq!(sent(rig, peer), Vec::<Vec<u8>>::new(), "another player heard of the refused one");
    }
    // A frame and a save of the others can pass before the connection ends.
    rig.step();
    rig.progress(0, 0x20);
    rig.periodic();
    let group = next_group_with_stash(&mut rig.f, |_| Ok(true));
    receipt_for(&mut rig.f, group.group_id);
    assert_eq!(group.seats.iter().find(|seat| seat.lease_id == LATE).unwrap().char_image, bytes);
    late_leaves_unchanged_and_the_others_play_on(rig, late, bytes);
}

#[test]
fn a_joiner_whose_items_overlap_departs_once_with_the_stored_image() {
    with_two_players(|rig| {
        let (late, bytes) = join_late_as(rig, LATE, attach_native, |save| {
            let twin = save.items.player.items.iter().find(|r| r.item.stored.is_some()).unwrap().clone();
            save.items.player.items.push(twin);
            save.items.player.count += 1;
        });
        a_late_joiner_is_rejected(rig, late, &bytes, &queue_load_into);
    });
}

#[test]
fn a_joiner_refused_with_the_items_already_restored_departs_once_with_the_stored_image() {
    with_two_players(|rig| {
        let (late, bytes) = join_late_as(rig, LATE, attach_native, |save| {
            let worn: Vec<_> = save.items.player.items.iter().filter(|r| r.item.mode == 1).take(1).cloned().collect();
            assert_eq!(worn.len(), 1);
            let worn = ItemList { count: 1, items: worn };
            save.head.header.merc = Merc { flags: 0, seed: 0x1234, name: 3, hireling_id: 1, experience: 100_000 };
            save.items.tail.as_mut().unwrap().mercenary.items = Some(worn.clone());
            save.items.corpses.count = 1;
            save.items.corpses.corpses = vec![Corpse { unknown: 0, x: 0, y: 0, items: worn }];
        });
        a_late_joiner_is_rejected(rig, late, &bytes, &refuse_load);
    });
}

#[test]
fn a_refused_only_player_frees_the_lease_with_the_stored_image_and_the_game_closes() {
    with_players(vanilla(), 0, linked, attach_native, |rig| {
        let mut host = LinkHost::new(rig.f.node.clone(), Arc::clone(&rig.f.games));
        host.track(GAME, Arc::clone(&rig.app.link.as_ref().unwrap().shared));
        let (late, bytes) = join_late(rig, LATE, attach_native);
        reject(rig, late, &refuse_load);
        rig.step();
        assert!(!rig.app.stop.is_requested(), "the host still serves the connection that ends");
        rig.app.retire(late).unwrap();
        assert!(rig.app.stop.is_requested(), "a game without players ends");
        assert!(!rig.halted());

        let group = next_group_with_stash(&mut rig.f, |_| Ok(true));
        let [seat] = group.seats.as_slice() else { panic!("one seat departs: {:?}", group.seats.len()) };
        assert_eq!((group.reason, seat.lease_id, &seat.char_image), (SaveReason::Leave, LATE, &bytes));
        host.close_admissions(GAME);
        receipt_for(&mut rig.f, group.group_id);
        let node = rig.f.node.clone();
        wait_for_signal(&node, &mut host, |signal| {
            assert!(!matches!(signal, LinkSignal::GameAborted { .. }), "{signal:?}");
            matches!(signal, LinkSignal::GameClosed { game_uid: GAME })
        });
        assert!(rig.f.node.game_view(GAME).is_none());
        assert!(!rig.app.link.as_ref().unwrap().shared.is_aborted());
    });
}

#[test]
fn a_joiner_whose_stash_overlaps_departs_once_with_the_stored_image() {
    with_two_players(|rig| {
        let (late, bytes) = join_late(rig, LATE, attach_native);
        let save = D2rSave::parse_native(&bytes, rig.tables.save_tables()).unwrap();
        let mut item = save.items.player.items.into_iter().find(|r| r.item.stored.is_some()).unwrap();
        item.item.mode = 0;
        let stored = item.item.stored.as_mut().unwrap();
        (stored.page, stored.x, stored.y) = (5, 0, 0);
        let mut stash = Stash::empty();
        stash.pages[0].items = vec![item.clone(), item];
        let stash = stash.encode_native(rig.tables.save_tables()).unwrap();
        rig.app.character_mut(late).unwrap().application.attach_stash(stash, Some(1)).unwrap();
        a_late_joiner_is_rejected(rig, late, &bytes, &queue_load_into);
    });
}

/// A third player who has entered the world, with everybody saved once.
fn join_live(rig: &mut Rig<'_>) -> Peer {
    let (late, _) = join_late(rig, LATE, attach_native);
    rig.app.character_mut(late).unwrap().application.attach_stash(Stash::empty_bytes(), Some(1)).unwrap();
    let ApplicationLoad::ReadyGrouped(load) = rig.app.load(late).unwrap() else { panic!("native load") };
    let (client, priming) = rig.app.egress_client(late).unwrap();
    rig.app.live_admit(late, client, &load, priming, &queue_load_into).unwrap();
    rig.app.stash_output(late, false).unwrap();
    let entered = (0..50).any(|_| {
        rig.frame += 1;
        rig.app.live_frame(rig.frame, BTreeMap::new()).unwrap().contains(&late)
    });
    assert!(entered, "the third player enters the game");
    rig.progress(2, 0x10);
    rig.periodic();
    assert_eq!(rig.saved().len(), 3);
    late
}

/// The hero leaves; their connection still flushes, so the seat is not retired yet.
fn hero_leaves(rig: &mut Rig<'_>) {
    rig.progress(0, 0x20);
    let hero = rig.peers[0];
    rig.app.live_remove(hero, multi_peer::LiveDeparture::Left);
    rig.app.save_on_cleanup(hero).unwrap();
    let saved = rig.saved();
    assert_eq!((saved.len(), word(&saved[&HERO])), (3, 0x20));
}

#[test]
fn a_trade_of_the_others_is_saved_while_a_leaver_still_disconnects() {
    with_two_players(|rig| {
        join_live(rig);
        hero_leaves(rig);
        rig.progress(1, 0x40);
        rig.progress(2, 0x50);
        rig.app.link_exchanged();
        rig.app.link_event_capture(SaveReason::Trade).unwrap();
        // A capture that failed is sealed again in the next frames; the third failure ends the game.
        rig.app.link_checkpoint(false).unwrap();
        rig.app.link_checkpoint(false).unwrap();
        assert!(rig.f.node.game_view(GAME).is_some(), "the trade ended the game for everybody");
        let group = next_group_with_stash(&mut rig.f, |_| Ok(true));
        receipt_for(&mut rig.f, group.group_id);
        assert_eq!((group.reason, group.seats.len()), (SaveReason::Trade, 2));
        assert!(rig.app.take_disconnect_requests().is_empty());

        rig.app.retire(rig.peers[0]).unwrap();
        rig.step();
        rig.progress(1, 0x41);
        rig.progress(2, 0x51);
        rig.periodic();
        let saved = rig.saved();
        assert_eq!(saved.keys().collect::<Vec<_>>(), [&MATE, &LATE]);
        assert_eq!((word(&saved[&MATE]), word(&saved[&LATE])), (0x41, 0x51));
    });
}

#[test]
fn a_second_leaver_takes_an_unsaved_trade_along_while_the_first_still_disconnects() {
    with_two_players(|rig| {
        join_live(rig);
        hero_leaves(rig);
        let mate = rig.peers[1];
        rig.progress(1, 0x40);
        rig.progress(2, 0x50);
        rig.app.link_exchanged();
        rig.app.live_remove(mate, multi_peer::LiveDeparture::Left);
        rig.app.save_on_cleanup(mate).unwrap();
        let saved = rig.saved();
        assert_eq!(saved.keys().collect::<Vec<_>>(), [&MATE, &LATE]);
        assert_eq!((word(&saved[&MATE]), word(&saved[&LATE])), (0x40, 0x50));
        rig.app.retire(rig.peers[0]).unwrap();
        rig.app.retire(mate).unwrap();
        rig.step();
        rig.progress(2, 0x51);
        rig.periodic();
        assert_eq!(word(&rig.saved()[&LATE]), 0x51);
    });
}

#[test]
fn a_departed_seat_is_not_held_by_a_later_save() {
    with_two_players(|rig| {
        join_live(rig);
        hero_leaves(rig);
        rig.progress(1, 0x40);
        rig.periodic();
        assert_eq!(rig.saved().keys().collect::<Vec<_>>(), [&MATE, &LATE]);
        assert!(!rig.app.link_held(0), "the final save of the leaver counts as one that failed");
    });
}
