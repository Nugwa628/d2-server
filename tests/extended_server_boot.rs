//! The extended data profile on the server; the live boot needs `D2_SERVER_EXTENDED_MOD_DIR` and `D2_SERVER_TEST_DATA_D2R`.

use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use d2_gs::{
    d2r::{self, ALL_CAPABILITIES, CAP_WIDE_STATS, PROFILE_LEN, Profile},
    layout::d2r_profile::D2rProfile,
    open_game,
};
use d2_items::{
    d2r_item_codec::{D2rItemData, d2r_from_item, item_from_d2r},
    item_codec::{Extended, F_IDENTIFIED, Item, MODE_STORED, NormalData, Quality, Stat},
};
use d2_save::{
    d2r::{EXTENDED_SAVE_SUBDIR, EXTENDED_VERSION, SaveFormat, save_subdir},
    stash::{ChronicleEntry, ChronicleKind, ExtendedSection, ExtendedStash},
};
use d2_server::{
    DataProfile, GameRules, RuntimeProfile,
    host::StopHandle,
    multi_peer::route_native_realm_logons,
    runtime_profile::{ModProfileDeclaration, ProfileOverrides, resolve_runtime_profile},
    transport::Compression,
};
use d2_tables::{table::Table, txt_tables::TxtSaveTables};

const TIMEOUT: Duration = Duration::from_secs(20);
const BUILD: u32 = 95032;

fn extended_profile() -> Profile {
    Profile::for_data_profile(BUILD, ALL_CAPABILITIES, DataProfile::D2r34Extended)
}

fn vanilla_profile() -> Profile {
    Profile::for_data_profile(BUILD, ALL_CAPABILITIES, DataProfile::D2r34Vanilla)
}

fn connect(address: std::net::SocketAddr) -> TcpStream {
    let socket = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    socket.set_write_timeout(Some(TIMEOUT)).unwrap();
    socket
}

/// A client selecting `selected` against a host offering `offered` is refused, and no greeting follows.
fn assert_selection_refused(address: std::net::SocketAddr, offered: Profile, selected: Profile) {
    let mut socket = connect(address);
    let mut block = [0; PROFILE_LEN];
    socket.read_exact(&mut block).unwrap();
    assert_eq!(block, offered.hello().unwrap());
    socket.write_all(&selected.select(&selected.hello().unwrap()).unwrap()).unwrap();
    socket.read_exact(&mut block).unwrap();
    assert_eq!(selected.accepted(&block).unwrap_err().kind(), std::io::ErrorKind::ConnectionRefused);
    assert_eq!(socket.read(&mut [0]).unwrap(), 0, "no greeting after a refused selection");
}

fn assert_selection_accepted(address: std::net::SocketAddr, selected: Profile) {
    let mut socket = connect(address);
    // The client installs every package the host requires, at the version it asks for.
    d2r::exchange_client_mods(&mut socket, selected, |manifest| d2r::ModHandshake {
        mods: manifest
            .mods
            .iter()
            .map(|entry| d2r::ClientModEntry { mod_id: entry.mod_id.clone(), version: entry.min_version.clone() })
            .collect(),
        refusal_reason: None,
    })
    .unwrap();
    let mut greeting = [0; 2];
    socket.read_exact(&mut greeting).unwrap();
    assert_eq!(greeting[0], open_game::GREETING_RAW[0], "the host greets once the profile is accepted");
}

#[test]
fn the_extended_profile_negotiates_wide_stats_and_nothing_else() {
    let (extended, vanilla) = (extended_profile(), vanilla_profile());
    assert_eq!(extended.capabilities, ALL_CAPABILITIES | CAP_WIDE_STATS);
    assert_eq!((vanilla.capabilities, vanilla.data_profile()), (ALL_CAPABILITIES, DataProfile::D2r34Vanilla));
    assert_eq!((extended.stat_id_bits(), extended.stat_id_terminator()), (10, 0x3FF));
    assert_eq!((vanilla.stat_id_bits(), vanilla.stat_id_terminator()), (9, 0x1FF));
    for (offered, accepted, refused) in [(extended, extended, vanilla), (vanilla, vanilla, extended)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stop = StopHandle::until_owner_panics();
        thread::scope(|scope| {
            let router = scope.spawn(|| {
                route_native_realm_logons(listener, Compression::Raw, None, 1, &stop, offered, &mut |_| unreachable!())
            });
            assert_selection_refused(address, offered, refused);
            assert_selection_accepted(address, accepted);
            stop.request_stop();
            router.join().unwrap().unwrap();
        });
    }
}

#[test]
fn a_host_offering_wide_stats_still_refuses_partial_capability_sets() {
    let stop = StopHandle::default();
    stop.request_stop();
    for capabilities in [
        d2r::REQUIRED_CAPABILITIES | CAP_WIDE_STATS,
        (ALL_CAPABILITIES & !d2r::CAP_MONSTER_STATUS) | CAP_WIDE_STATS,
    ] {
        let error = route_native_realm_logons(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            Compression::Raw,
            None,
            1,
            &stop,
            Profile::new(BUILD, capabilities),
            &mut |_| unreachable!(),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
}

#[test]
fn an_enabled_package_selects_the_extended_profile_and_its_rules() {
    let declaration = ModProfileDeclaration {
        mod_id: "extended-package".into(),
        data_profile: Some(DataProfile::D2r34Extended),
        game_rules: Some("classic-113c".into()),
    };
    let profile = resolve_runtime_profile(ProfileOverrides::default(), &[declaration], false).unwrap();
    assert_eq!(profile, RuntimeProfile::new(DataProfile::D2r34Extended, GameRules::Classic113cExtended));
    assert!(profile.uses_d2r_data() && profile.uses_classic_113c_rules() && !profile.uses_d2r34_rules());
    assert_eq!(resolve_runtime_profile(ProfileOverrides::default(), &[], true), Ok(RuntimeProfile::d2r34_vanilla()));
}

const WIDE_IDS: [u16; 4] = [511, 520, 538, 1022];

/// A stat table of 539 rows with the saved-item rows the codec needs, plus a sparse tail up to id 1022.
fn extended_stat_table() -> String {
    let mut text = String::from("Stat\tID\tSave Bits\tSave Add\tSave Param Bits\tCSvBits\tCSvParam\tValShift\n");
    for (id, name) in [(31, "armorclass"), (72, "durability"), (73, "maxdurability"), (194, "item_numsockets"), (356, "questitemdifficulty")] {
        let bits = if id == 31 { 16 } else if id == 194 { 4 } else if id == 356 { 2 } else { 10 };
        text.push_str(&format!("{name}\t{id}\t{bits}\t0\t0\t0\t0\t0\n"));
    }
    for id in (511..539).chain([1022]) {
        let param = if id == 520 { 4 } else { 0 };
        text.push_str(&format!("synthetic_stat_{id}\t{id}\t10\t0\t{param}\t0\t0\t0\n"));
    }
    text
}

const TYPES: &str = "ItemType\tCode\tEquiv1\tEquiv2\nMisc\tmisc\t\t\nCharm\tchar\tmisc\t\nSmall Charm\tscha\tchar\t\n";
const EMPTY: &str = "name\tcode\ttype\ttype2\n";
const MISC: &str = "name\tcode\ttype\ttype2\tstackable\tquest\tquestdiffcheck\tAdvancedStashStackable\n\
    Extended Charm\tx1x\tscha\t\t0\t0\t0\t0\n";

fn extended_tables(profile: DataProfile) -> TxtSaveTables {
    let parse = |name: &str, text: &str| Table::parse(name, text.as_bytes());
    TxtSaveTables::from_tables_with_profile(
        &parse("itemstatcost.txt", &extended_stat_table()),
        &parse("itemtypes.txt", TYPES),
        [&parse("weapons.txt", EMPTY), &parse("armor.txt", EMPTY), &parse("misc.txt", MISC)],
        profile,
    )
}

fn wide_charm() -> Item {
    let lists = vec![WIDE_IDS.iter().map(|&id| Stat { id: u32::from(id), param: if id == 520 { 9 } else { 0 }, value: i64::from(id) / 4 }).collect()];
    Item {
        flags: F_IDENTIFIED,
        format: 101,
        mode: MODE_STORED,
        ground: None,
        body_loc: 0,
        x: 15,
        y: 15,
        page: 1,
        ear: None,
        code: *b"x1x ",
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        ext: Some(Extended {
            n_socketed: 0,
            seed: 0xAABB_CCDD,
            ilvl: 105,
            quality: Quality::Normal(NormalData { charm: None, body_part: None, scroll: None }),
            gfx: None,
            auto_affix: None,
            runeword: None,
            defense: None,
            max_dur: None,
            cur_dur: None,
            gold: None,
            quantity: None,
            sockets: None,
            set_mask: None,
            lists,
        }),
        socketed: Vec::new(),
    }
}

#[test]
fn stat_ids_past_the_nine_bit_range_save_only_under_the_extended_profile() {
    let extended = extended_tables(DataProfile::D2r34Extended);
    let item = wide_charm();
    let record = d2r_from_item(&item, &D2rItemData::default(), 0, EXTENDED_VERSION, &extended).unwrap();
    let (back, _) = item_from_d2r(&record, &extended).unwrap();
    assert_eq!(back, item, "ids 511..=538 and 1022 survive a round trip");

    let vanilla = extended_tables(DataProfile::D2r34Vanilla);
    assert!(
        d2r_from_item(&item, &D2rItemData::default(), 0, d2r::SAVE_VERSION, &vanilla).is_err(),
        "the nine-bit profile refuses an id that collides with its terminator"
    );
}

#[test]
fn the_extended_stash_keeps_gold_pages_and_chronicle_entries() {
    let tables = extended_tables(DataProfile::D2r34Extended);
    let mut stash = ExtendedStash::empty(6, 2, 1);
    if let ExtendedSection::Regular(tab) = &mut stash.sections[0] {
        tab.gold = 2_000_000;
    }
    let entry = ChronicleEntry { kind: ChronicleKind::Unique, id: 2478, source: 0x1234, minutes: 30_000_000 };
    assert!(stash.record_discovery(entry).unwrap());
    let bytes = stash.encode(&tables).unwrap();
    let parsed = ExtendedStash::parse(&bytes, &tables).unwrap();
    assert_eq!(parsed, stash);
    assert_eq!((parsed.regular_tabs().count(), parsed.extended_grid_tabs().count()), (6, 1));
    assert_eq!(parsed.chronicle_entries().unwrap()[0].id, 2478);
    assert!(ExtendedStash::parse(&bytes, &extended_tables(DataProfile::D2r34Vanilla)).is_err());
}

#[test]
fn extended_saves_live_in_their_own_folder_and_version() {
    assert_eq!(save_subdir(DataProfile::D2r34Extended), Some(EXTENDED_SAVE_SUBDIR));
    assert_eq!(save_subdir(DataProfile::D2r34Vanilla), None);
    assert!(SaveFormat::D2r(EXTENDED_VERSION).is_extended());
    assert!(!SaveFormat::D2r(d2r::SAVE_VERSION).is_extended());
}

struct Host {
    child: Child,
    lines: mpsc::Receiver<String>,
}

impl Host {
    fn spawn(args: &[OsString]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_d2-server"));
        command.arg("serve-tcpip").args(args).arg("--exit-on-input-end");
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let (sender, lines) = mpsc::channel();
        let out = child.stdout.take().unwrap();
        let err = child.stderr.take().unwrap();
        for stream in [Box::new(out) as Box<dyn Read + Send>, Box::new(err)] {
            let sender = sender.clone();
            thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    eprintln!("d2-server: {line}");
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        Self { child, lines }
    }

    /// The first line containing `needle`, in at most five minutes; an earlier exit fails the test.
    fn wait_for(&self, needle: &str) -> String {
        loop {
            let line = self.lines.recv_timeout(Duration::from_secs(300)).unwrap_or_else(|_| panic!("no {needle:?} line"));
            if line.contains(needle) {
                return line;
            }
        }
    }
}

#[cfg(unix)]
fn link_package(package: &std::path::Path, link: &std::path::Path) {
    std::os::unix::fs::symlink(package.canonicalize().unwrap(), link).unwrap();
}

#[cfg(not(unix))]
fn link_package(package: &std::path::Path, link: &std::path::Path) {
    panic!("link {} to {}: the live boot needs a unix host", link.display(), package.display());
}

fn install_dirs() -> Vec<PathBuf> {
    ["D2_SERVER_TEST_DATA_D2R", "D2_SERVER_TEST_DATA_D2R_INSTALL"]
        .into_iter()
        .filter_map(env::var_os)
        .flat_map(|value| env::split_paths(&value).collect::<Vec<_>>())
        .filter(|path| !path.as_os_str().is_empty())
        .collect()
}

/// Boots the exported package with the extended profile and checks the wide-stat selection live.
#[test]
fn the_exported_package_boots_and_negotiates_wide_stats() {
    let Some(package) = env::var_os("D2_SERVER_EXTENDED_MOD_DIR").map(PathBuf::from) else {
        eprintln!("skipped: set D2_SERVER_EXTENDED_MOD_DIR to an extended package directory");
        return;
    };
    let Some(install) = install_dirs().into_iter().next() else {
        eprintln!("skipped: set D2_SERVER_TEST_DATA_D2R or D2_SERVER_TEST_DATA_D2R_INSTALL");
        return;
    };
    assert!(package.join("mod.toml").is_file(), "{} holds no mod.toml", package.display());
    // Other packages beside this one must not take part, so the package gets a mods directory of its own.
    let mods = tempfile::tempdir().unwrap();
    link_package(&package, &mods.path().join("package"));
    let args: Vec<OsString> = [
        OsString::from("-ip"),
        "127.0.0.1:0".into(),
        "--data-dir".into(),
        install.into_os_string(),
        "--mods-dir".into(),
        mods.path().as_os_str().to_owned(),
        "--data-profile".into(),
        "d2r34-extended".into(),
        "--game-rules".into(),
        "classic-113c".into(),
    ]
    .into();
    let mut host = Host::spawn(&args);
    let listening = host.wait_for("listening on ");
    let address = listening.rsplit("listening on ").next().unwrap().trim().parse().unwrap();
    host.wait_for("game world built");

    let mut socket = connect(address);
    let mut block = [0; PROFILE_LEN];
    socket.read_exact(&mut block).unwrap();
    let offered = D2rProfile::decode(&block).unwrap();
    assert_eq!(offered.capabilities, ALL_CAPABILITIES | CAP_WIDE_STATS, "the host offers wide stats");
    drop(socket);
    let (extended, vanilla) = (
        Profile::new(offered.build, offered.capabilities),
        Profile::new(offered.build, ALL_CAPABILITIES),
    );
    assert_selection_refused(address, extended, vanilla);
    assert_selection_accepted(address, extended);

    drop(host.child.stdin.take());
    let status = host.child.wait().unwrap();
    assert!(status.success(), "the host exited with {status}");
}
