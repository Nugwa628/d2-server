//! Direct native realm admission with a server-owned character and account stash.

use super::*;
use d2_gs::{
    d2gs::{Session, WorldEvent},
    stash::{self, Action, Inbox, Request, Snapshot, Tab, Update},
    stash_commands::{StashCommand, UPDATEUI_OPENSTASH},
    ui_commands::ServerUiPacket,
    world_objects::OBJECT_STASH,
};
use d2_mod::net::builtin_wire::stash_send::{self as wire_send, SendStatus};
use d2_save::stash::Stash;
use d2_server::{character::native_starter, data_source::DataSource};

const PRIVATE: d2r::Profile = d2r::Profile::new(95032, d2r::STASH_CAPABILITIES);

fn stale_pair_saves(client: &FixtureStore, since: usize) -> usize {
    client
        .history_since(since)
        .into_iter()
        .filter(|cmd| {
            cmd.args.first().map(Vec::as_slice) == Some(b"D2PAIR.SAVE1") && cmd.nil_reply
        })
        .count()
}

struct Owner {
    session: Session,
    inbox: Inbox,
    /// Unit IDs of the items the server showed.
    items: Vec<u32>,
    replies: Vec<wire_send::Reply>,
}

impl Owner {
    fn read(&mut self, deadline: Instant) -> Option<(WorldEvent, Option<Update>)> {
        assert!(Instant::now() < deadline, "timed out waiting for realm stash traffic");
        let mut frame = Vec::new();
        let event = self.session.next_world_frame(&mut frame).unwrap()?;
        assert_ne!(frame[0], 0xb3, "realm sent a character save");
        let update = match frame[0] {
            stash::CHUNK | stash::CONTROL => self.inbox.push(&frame).unwrap(),
            d2r::MOD_MESSAGE => {
                self.replies.extend(wire_send::parse_reply(&frame[5..]));
                None
            }
            _ => None,
        };
        if let WorldEvent::Item(packet) = &event && !self.items.contains(&packet.item_id) {
            self.items.push(packet.item_id);
        }
        Some((event, update))
    }

    fn expect(&mut self, expected: Update) {
        let deadline = Instant::now() + SOCKET_TIMEOUT;
        loop {
            let (_, update) = self.read(deadline).expect("realm closed before update");
            if let Some(update) = update {
                assert_eq!(update, expected);
                return;
            }
        }
    }

    fn bank(address: SocketAddr, initial: &[u8]) -> Self {
        Self::bank_with_mods(address, initial, &[])
    }

    fn bank_with_mods(address: SocketAddr, initial: &[u8], mods: &[d2r::ClientModEntry]) -> Self {
        let logon = GameLogon {
            game_hash: 0, game_token: GAME, character_class: WARLOCK, locale: 0, character_name: NAME,
        };
        let session = Session::connect_realm_stash_d2r_with_mods(address, &logon, HOST_STARTUP_TIMEOUT, PRIVATE, mods).unwrap();
        assert_eq!(session.d2r_profile(), Some(PRIVATE));
        let mut owner = Self { session, inbox: Inbox::realm(), items: Vec::new(), replies: Vec::new() };
        let deadline = Instant::now() + HOST_STARTUP_TIMEOUT;
        let (mut object, mut loaded, mut received) = (None, false, false);
        while object.is_none() || !loaded || !received {
            let (event, update) = owner.read(deadline).expect("realm closed during load");
            match event {
                WorldEvent::Object(assign) if assign.class == OBJECT_STASH => object = Some(assign.guid),
                WorldEvent::LoadComplete => loaded = true,
                _ => {}
            }
            if let Some(update) = update {
                assert_eq!(update, snapshot(1, false, initial));
                received = true;
            }
        }
        owner.session.set_read_timeout(SOCKET_TIMEOUT).unwrap();
        owner.session.send_stash(&StashCommand::Open { object: object.unwrap() }).unwrap();
        let deadline = Instant::now() + SOCKET_TIMEOUT;
        loop {
            let (event, update) = owner.read(deadline).expect("realm closed approaching stash");
            assert!(update.is_none());
            if matches!(event, WorldEvent::Ui(ServerUiPacket::TradeUi(UPDATEUI_OPENSTASH))) {
                return owner;
            }
        }
    }

    fn withdraw(&mut self) {
        self.session.send_shared_stash(&Request {
            nonce: 1, generation: 1, action: Action::Gold { tab: Tab::Shared(0), amount: -11 },
        }).unwrap();
    }

    /// Sends the first item of the bag to shared page 0. Worn and belt items are refused.
    fn send_one(&mut self) {
        let channel = self.session.mod_manifest().unwrap().mods[0].channel_id;
        for guid in self.items.clone() {
            self.session.send_mod_message(channel, &wire_send::encode_request(wire_send::Request { guid, tab: 0 })).unwrap();
            let deadline = Instant::now() + SOCKET_TIMEOUT;
            while self.replies.is_empty() {
                let (_, update) = self.read(deadline).expect("realm closed before the reply");
                assert!(update.is_none(), "a snapshot came before the reply");
            }
            let reply = self.replies.remove(0);
            assert_eq!(reply.request.guid, guid);
            if reply.status == SendStatus::Sent {
                return;
            }
        }
        panic!("no item could be sent");
    }

    fn update(&mut self) -> Update {
        let deadline = Instant::now() + SOCKET_TIMEOUT;
        loop {
            if let (_, Some(update)) = self.read(deadline).expect("realm closed before update") {
                return update;
            }
        }
    }

    fn closed(mut self) {
        let deadline = Instant::now() + SOCKET_TIMEOUT;
        while let Some((_, update)) = self.read(deadline) {
            assert!(update.is_none(), "unexpected realm update before EOF: {update:?}");
        }
        assert_eq!(self.session.dropped_frames(), 0);
    }
}

fn snapshot(generation: u64, final_save: bool, bytes: &[u8]) -> Update {
    Update::Snapshot(Snapshot { generation, final_save, character: Vec::new(), stash: bytes.to_vec() })
}

#[test]
#[ignore = "requires D2R build 95032 in D2_SERVER_TEST_DATA_D2R or D2_SERVER_TEST_DATA_D2R_INSTALL"]
fn withdraw_rejoin_and_refuse_stale_pair() {
    let mut ran = false;
    for path in fixture::native_paths() {
        let (ordinary, native) = fixture::native_tables(&path);
        if ordinary.build != PRIVATE.build {
            continue;
        }
        ran = true;
        let tables = native.save_tables();
        let initial = fixture::initialized_character(NAME, WARLOCK).encode_native(tables).unwrap();
        let mut stash = Stash::empty();
        stash.pages[0].gold = 37;
        let seeded = stash.encode_native(tables).unwrap();
        stash.pages[0].gold = 26;
        let withdrawn = stash.encode_native(tables).unwrap();

        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u32 ^ std::process::id();
        let account = format!("bank{nonce:08x}");
        let character = format!("realmd:char:{account}:{NAME}");
        let cv = format!("realmd:charver:{account}/{NAME}");
        let shared = format!("realmd:stash:{account}:sc");
        let sv = format!("realmd:stashver:{account}:sc");
        let mut client = FixtureStore::start();
        let store = client.address();
        client.seed(&character, &initial);
        client.seed(&cv, b"7");
        client.seed(&shared, &seeded);
        client.seed(&sv, b"19");

        let start_owner = |client: &mut FixtureStore, seq, bytes: &[u8]| {
            let mark = client.history_len();
            let (host, address) = start_with_options(&path, store, client, &["--shared-stash"]);
            grant(client, seq, &account);
            (host, mark, Owner::bank(address, bytes))
        };
        let seq = nonce & 0xffff_fff0;
        let (mut host, mark, mut owner) = start_owner(&mut client, seq, &seeded);
        owner.withdraw();
        owner.expect(Update::Result { nonce: 1, generation: 1, accepted: true });
        owner.expect(snapshot(2, false, &withdrawn));
        // Success must wait for the store, even before the terminal checkpoint.
        assert_store_snapshot(&mut client, &shared, &withdrawn, &sv, Some(b"20"));
        assert_eq!(client.get(&cv).unwrap(), b"8");
        let check_character = |bytes: &[u8]| {
            let hero = D2rSave::parse_native(bytes, tables).unwrap();
            assert_eq!(hero.name(), NAME);
            assert_eq!(hero.stats.stats.iter().find(|s| s.id == 14).unwrap().value, Some(134));
            assert_eq!(hero.encode_native(tables).unwrap(), bytes);
        };
        check_character(&client.get(&character).unwrap());
        owner.session.send_message(&ClientMessage::EndGame(c2s::EndGame {})).unwrap();
        owner.expect(snapshot(3, true, &withdrawn));
        owner.closed();
        drop(host.child.stdin.take());
        host.finish();
        assert_eq!(stale_pair_saves(&client, mark), 0);

        let saved = client.get(&character).unwrap();
        check_character(&saved);
        let revision = client.get(&cv).unwrap();
        let stamp = client.get(&sv).unwrap();
        // Departure can commit a further character change, always with its stash.
        let number = |bytes: &[u8]| std::str::from_utf8(bytes).unwrap().parse::<u64>().unwrap();
        assert!(number(&revision) >= 8);
        assert_eq!(number(&stamp), number(&revision) + 12);
        assert_eq!(client.get(&shared).unwrap(), withdrawn);

        let (mut host, mark, mut owner) = start_owner(&mut client, seq + 2, &withdrawn);
        // Another writer advances only the account fence after admission.
        let newer = (number(&stamp) + 1).to_string();
        client.replace(&sv, newer.as_bytes());
        owner.withdraw();
        owner.closed();
        drop(host.child.stdin.take());
        host.finish();
        assert_eq!(stale_pair_saves(&client, mark), 1, "expected exactly one refused paired write");
        assert_store_snapshot(&mut client, &character, &saved, &cv, Some(&revision));
        assert_store_snapshot(&mut client, &shared, &withdrawn, &sv, Some(newer.as_bytes()));
    }
    assert!(ran, "no native D2R build 95032 supplied");
}

#[test]
#[ignore = "requires D2R build 95032 in D2_SERVER_TEST_DATA_D2R or D2_SERVER_TEST_DATA_D2R_INSTALL"]
fn a_sent_item_is_stored_with_its_character_or_not_at_all() {
    let mods = tempfile::tempdir().unwrap();
    std::fs::create_dir(mods.path().join("send")).unwrap();
    let manifest = "id = 'send'\nname = 'Send'\nversion = '0.1.0'\nbuiltin_plugin = 'stash-send'\n[config.stash-send]\nenabled = true\n";
    std::fs::write(mods.path().join("send/mod.toml"), manifest).unwrap();
    let installed = [d2r::ClientModEntry { mod_id: "send".into(), version: "0.1.0".into() }];
    let mut ran = false;
    for path in fixture::native_paths() {
        let (ordinary, native) = fixture::native_tables(&path);
        if ordinary.build != PRIVATE.build {
            continue;
        }
        ran = true;
        let tables = native.save_tables();
        let mut source = DataSource::open_native_d2r(&path).unwrap();
        let initial = native_starter::create_for_edition(&mut source, NAME, WARLOCK, 3, false, false, 1, 1).unwrap();
        let carried = |bytes: &[u8]| D2rSave::parse_native(bytes, tables).unwrap().items.player.items.len();
        let empty = Stash::empty().encode_native(tables).unwrap();

        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u32 ^ std::process::id();
        let account = format!("send{nonce:08x}");
        let character = format!("realmd:char:{account}:{NAME}");
        let cv = format!("realmd:charver:{account}/{NAME}");
        let shared = format!("realmd:stash:{account}:sc");
        let sv = format!("realmd:stashver:{account}:sc");
        let mut client = FixtureStore::start();
        let store = client.address();
        client.seed(&character, &initial);
        client.seed(&cv, b"7");
        client.seed(&shared, &empty);
        client.seed(&sv, b"19");

        let options = ["--shared-stash", "--mods-dir", mods.path().to_str().unwrap()];
        let start_owner = |client: &mut FixtureStore, seq, bytes: &[u8]| {
            let mark = client.history_len();
            let (host, address) = start_with_options(&path, store, client, &options);
            grant(client, seq, &account);
            (host, mark, Owner::bank_with_mods(address, bytes, &installed))
        };
        let seq = nonce & 0xffff_fff0;
        let (mut host, mark, mut owner) = start_owner(&mut client, seq, &empty);
        owner.send_one();
        let Update::Snapshot(shown) = owner.update() else { panic!("a sent item has no request to answer") };
        assert_eq!((shown.generation, shown.final_save), (2, false));
        // The snapshot is the image the store already has.
        assert_store_snapshot(&mut client, &shared, &shown.stash, &sv, Some(b"20"));
        assert_eq!(client.get(&cv).unwrap(), b"8");
        assert_eq!(Stash::parse_native(&shown.stash, tables).unwrap().pages[0].items.len(), 1);
        assert_eq!(carried(&client.get(&character).unwrap()), carried(&initial) - 1);
        owner.session.send_message(&ClientMessage::EndGame(c2s::EndGame {})).unwrap();
        owner.expect(snapshot(3, true, &shown.stash));
        owner.closed();
        drop(host.child.stdin.take());
        host.finish();
        assert_eq!(stale_pair_saves(&client, mark), 0);

        let saved = client.get(&character).unwrap();
        let revision = client.get(&cv).unwrap();
        let stamp: u64 = String::from_utf8(client.get(&sv).unwrap()).unwrap().parse().unwrap();
        let (mut host, mark, mut owner) = start_owner(&mut client, seq + 2, &shown.stash);
        // Another writer advances only the account fence, so the write of the next send fails.
        let newer = (stamp + 1).to_string();
        client.replace(&sv, newer.as_bytes());
        owner.send_one();
        owner.closed();
        drop(host.child.stdin.take());
        host.finish();
        assert_eq!(stale_pair_saves(&client, mark), 1, "expected exactly one refused paired write");
        assert_store_snapshot(&mut client, &character, &saved, &cv, Some(&revision));
        assert_store_snapshot(&mut client, &shared, &shown.stash, &sv, Some(newer.as_bytes()));
    }
    assert!(ran, "no native D2R build 95032 supplied");
}
