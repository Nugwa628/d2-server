//! Phase 1 vertical slice: the exported extended package, booted and played over the wire, headless.
//!
//! Needs `D2_SERVER_TEST_DATA_D2R` (the retail install) and `D2_SERVER_EXTENDED_MOD_DIR` (the package); each
//! check prints one `VSLICE PASS|FAIL <id>` line (run with `--nocapture`) and the test fails if any check does.

use std::{
    collections::VecDeque,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use d2_gs::{
    d2gs::{WorldEvent, decode_world_for_profile},
    d2gs_compression::Inbound,
    d2gs_messages::{ClientMessage, FrameLen, ServerMessage, c2s, s2c, s2c_frame_len_for_profile},
    d2r::{self, ALL_CAPABILITIES, CAP_WIDE_STATS, PROFILE_LEN, Profile},
    movement::MoveCommand,
    skill_casts::{CastCommand, CastHand, CastRepeat, CastTarget},
    unit_states::{SendWidth, StateMessage, decode_state_message_for_profile},
    open_game::{self, ReturnAssembler},
};
use d2_items::{
    d2r_item_codec::{D2rItemData, d2r_from_item, item_from_d2r},
    item_codec::{Extended, F_COMPACT, F_IDENTIFIED, Item, MODE_STORED, NormalData, Quality, Stat},
    items::{InvPage, ItemLocation, decode_item_bits},
};
use d2_save::{
    d2r::{D2rSave, EXTENDED_VERSION},
    d2r::game_version,
    layout::{
        char_stats::CharStat,
        d2r_head::{HeaderLadder, LadderV104, QuestRecord, SkillKey, WaypointRecord},
        d2r_item_lists::{DemonSection, Record},
    },
};
use d2_server::{
    DataProfile, GameRules, RuntimeProfile,
    character::native_load::NativeTables,
    data_source::DataRoot,
    egress::{vitals::{self, PlayerVitals, PotionList}, writers},
    host::StopHandle,
    mods::init_server_mods,
    multi_peer::route_native_realm_logons,
    transport::Compression,
};
use d2_tables::table::Table;

const BUILD: u32 = 95032;
const TIMEOUT: Duration = Duration::from_secs(20);
const LOAD: Duration = Duration::from_secs(120);
const EXPANSION: u32 = 0x0010_0004;
const CLASSES: [&str; 5] = ["ama", "sor", "nec", "pal", "bar"];
const WIDE_STAT: u16 = 538;
const NEW_SKILLS: u16 = 5;
const LEVEL: u32 = 30;
const SKILL_POINTS: u32 = 12;
const BACKPACK_CELL: (u32, u32) = (9, 5);
const CUBE_CELLS: [(u32, u32); 2] = [(9, 7), (4, 5)];
const PROBE: [(&str, u32, &str); 3] = [("p1probe_shared", 60001, "from a"), ("p1probe_only_a", 60002, "A"), ("p1probe_shared", 60003, "from b")];

fn first_path(names: &[&str]) -> PathBuf {
    let value = names.iter().find_map(env::var_os).unwrap_or_else(|| panic!("set one of {names:?}"));
    env::split_paths(&value).next().unwrap()
}

fn table(package: &Path, name: &str) -> Table {
    Table::parse(name, &fs::read(package.join("data/global/excel").join(name)).unwrap())
}

fn profile(data: DataProfile) -> Profile {
    Profile::for_data_profile(BUILD, ALL_CAPABILITIES, data)
}

/// The package's `skills.txt` row this slice spends points on, found by the shape of its `skpoints` formula.
struct Skill {
    id: u16,
    class: u8,
    reqlevel: i32,
    offset: i32,
    mana: i32,
    in_town: bool,
}

fn formula_offset(formula: &str) -> Option<i32> {
    let rest = formula.strip_prefix("((ulvl")?;
    let (offset, rest) = match rest.strip_prefix('-') {
        Some(tail) => (tail[..tail.find(')')?].parse().ok()?, &tail[tail.find(')')?..]),
        None => (0, rest),
    };
    (rest == ")<((blvl-1-stat('skill_more'.accr))*6))?(stat('newskills'.accr)+1):1").then_some(offset)
}

fn formula_skill(package: &Path) -> Skill {
    let skills = table(package, "skills.txt");
    let mut found: Vec<(bool, Skill)> = skills
        .records()
        .into_iter()
        .filter_map(|row| {
            let class = CLASSES.iter().position(|c| *c == skills.get(row, "charclass"))? as u8;
            let blank = |names: &[&str]| names.iter().all(|n| matches!(skills.get(row, n), "" | "0"));
            let ok = blank(&["reqskill1", "reqskill2", "reqskill3", "reqstr", "reqdex", "reqint", "reqvit", "passivestate"]);
            let offset = formula_offset(skills.get(row, "skpoints"))?;
            (ok && skills.get(row, "InGame") == "1").then(|| {
                let skill = Skill { id: skills.int(row, "*Id") as u16, class, reqlevel: skills.int(row, "reqlevel") as i32, offset, mana: skills.int(row, "mana") as i32, in_town: skills.get(row, "InTown") == "1" };
                (skill.in_town && skill.mana > 0, skill)
            })
        })
        .collect();
    found.sort_by_key(|(castable, skill)| (!castable, skill.id));
    found.into_iter().next().expect("a formula-priced skill in the package").1
}

/// Ranks the formula accepts from rank 0 at `LEVEL`: the next rank costs `newskills + 1` once it fails.
fn accepted_ranks(skill: &Skill) -> u32 {
    (0..).take_while(|&rank| skill.reqlevel + rank <= LEVEL as i32 && !((LEVEL as i32 - skill.offset) < (rank - 1) * 6)).count() as u32
}

/// An exact-code cube recipe `N x input -> output`, read from the package's `cubemain.txt`.
fn recipe(package: &Path) -> (String, usize, String) {
    let cube = table(package, "cubemain.txt");
    cube.records()
        .into_iter()
        .find_map(|row| {
            let (code, qty) = cube.get(row, "input 1").split_once(",qty=")?;
            let (qty, output) = (qty.parse::<usize>().ok()?, cube.get(row, "output"));
            let plain = |s: &str| (3..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric());
            (cube.get(row, "enabled") == "1" && cube.int(row, "numinputs") as usize == qty && qty == 2 && cube.get(row, "input 2").is_empty() && plain(code) && plain(output) && cube.get(row, "mod 1").is_empty())
                .then(|| (code.to_owned(), qty, output.to_owned()))
        })
        .expect("a two-input exact-code cube recipe")
}

fn code4(code: &str) -> [u8; 4] {
    let mut out = [b' '; 4];
    out[..code.len()].copy_from_slice(code.as_bytes());
    out
}

fn stored(code: &str, page: u32, (x, y): (u32, u32), quality: Option<Quality>, lists: Vec<Vec<Stat>>) -> Item {
    Item {
        flags: F_IDENTIFIED | if quality.is_none() { F_COMPACT } else { 0 },
        format: 101,
        mode: MODE_STORED,
        ground: None,
        body_loc: 0,
        x,
        y,
        page,
        ear: None,
        code: code4(code),
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        ext: quality.map(|quality| Extended {
            n_socketed: 0,
            seed: 0x0c0b_e000 ^ (x << 4) ^ y,
            ilvl: 3,
            quality,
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

/// A level-two character with one rank in the first class skill and five free stat points.
fn initialized_character(name: &str, class: u8) -> D2rSave {
    let mut save = D2rSave::default();
    let h = &mut save.head.header;
    h.version = d2r::SAVE_VERSION;
    h.class = class;
    h.level = 2;
    h.stats = 16;
    h.skills = 30;
    h.skill_keys = vec![SkillKey { skill: u16::MAX, key: 0 }; 16];
    h.selected_skills.resize(4, Default::default());
    h.component = vec![0; 16];
    h.comp_color = vec![0; 16];
    h.town = vec![0x80, 0, 0];
    h.ladder = HeaderLadder::LadderV104(LadderV104 { game_version: game_version::WARLOCK, save_times: vec![13; 6], experiences: vec![37; 6], ..Default::default() });
    h.preview_items.resize(4, Default::default());
    h.preview_name = vec![0; 96];
    h.preview_name[..name.len()].copy_from_slice(name.as_bytes());
    h.reserved = 0x1234_5678;
    save.head.quests.version = 6;
    save.head.quests.size = 298;
    save.head.quests.records = vec![QuestRecord { words: vec![0; 48] }; 3];
    save.head.waypoints.unk_02 = 1;
    save.head.waypoints.size = 80;
    save.head.waypoints.records = vec![WaypointRecord { history: vec![0x102, 1, 0, 0, 0, 0, 0, 0], ..Default::default() }; 3];
    save.head.intro.size = 52;
    save.head.intro.quest_intro = vec![vec![0; 8]; 3];
    save.head.intro.npc_intro = vec![vec![0; 8]; 3];
    let values = [20, 15, 25, 20, 5, 0, 52 << 8, 52 << 8, 300 << 8, 300 << 8, 85 << 8, 85 << 8, 2, 500, 123, 0];
    save.stats.stats = values.iter().enumerate().map(|(id, &value)| CharStat { id: id as u16, param: Some(0), value: Some(value) }).collect();
    save.stats.stats.push(CharStat { id: 511, ..Default::default() });
    save.skills.ranks = vec![0; 30];
    save.items.tail.get_or_insert_default().demon = Some(DemonSection { section_version: 1, padding: 9, ..Default::default() });
    save.items.trailing = vec![0x51, 0x37];
    save
}

fn extended_character(name: &str, class: u8, items: &[Item], tables: &NativeTables) -> D2rSave {
    let mut save = initialized_character(name, class);
    save.head.header.version = EXTENDED_VERSION;
    save.head.header.level = LEVEL as u8;
    save.skills.ranks = vec![0; 30];
    let end = save.stats.stats.len() - 1;
    save.stats.stats[end].id = 0x3ff;
    for (id, value) in [(NEW_SKILLS, SKILL_POINTS), (12, LEVEL)] {
        save.stats.stats[usize::from(id)] = CharStat { id, param: Some(0), value: Some(u64::from(value)) };
    }
    for item in items {
        let record = d2r_from_item(item, &D2rItemData::default(), 0, EXTENDED_VERSION, tables.save_tables()).unwrap();
        save.items.player.items.push(Record { item: record, socketed: Vec::new() });
    }
    save.items.player.count = items.len() as u16;
    save
}

#[derive(Debug)]
enum Msg {
    Server(ServerMessage),
    Wide { opcode: u8, id: u16, value: u32 },
    Native,
    Other,
    Closed(String),
}

/// One extended native client: reads profile-aware frames, pings like the game client and keeps what it sees.
struct Wire {
    writer: Arc<Mutex<TcpStream>>,
    inbox: Receiver<Msg>,
    seen: VecDeque<Msg>,
    pinging: Arc<AtomicBool>,
}

fn read_frame(inbound: &mut Inbound<TcpStream>) -> Result<Msg, String> {
    let extended = DataProfile::D2r34Extended;
    let mut buffer = Vec::new();
    loop {
        let mut byte = [0];
        inbound.read_exact(&mut byte).map_err(|e| format!("{e} after {buffer:02x?}"))?;
        buffer.push(byte[0]);
        if matches!(buffer[0], d2r::TERROR_ZONE | d2r::WARLOCK_STATE | d2r::WARLOCK_SKILL_SUCCESS | d2r::MONSTER_STATUS | d2r::HIRELING_SPEEDS | d2r::DIFFICULTY_SCALING | d2r::MOD_MESSAGE) {
            if d2r::frame_len(&buffer).map_err(|e| e.to_string())?.is_some() {
                return d2r::Event::decode(&buffer).map(|_| Msg::Native).map_err(|e| e.to_string());
            }
            continue;
        }
        match s2c_frame_len_for_profile(&buffer, extended) {
            FrameLen::Complete(size) if buffer.len() == size => {
                let word = |at: usize| u16::from_le_bytes([buffer[at], buffer[at + 1]]);
                return Ok(match buffer[0] {
                    0x1D..=0x1F => {
                        let stream = [buffer.as_slice(), &[0x04]].concat();
                        let Some((WorldEvent::WideAttribute { id, raw }, used)) = decode_world_for_profile(&stream, extended).map_err(|e| e.to_string())? else { return Err(format!("undecodable {buffer:02x?}")) };
                        assert_eq!((used, id), (size, word(1)), "the world decoder and the frame agree");
                        Msg::Wide { opcode: buffer[0], id, value: raw }
                    }
                    0x20 => Msg::Wide { opcode: 0x20, id: word(5), value: u32::from_le_bytes(buffer[7..11].try_into().unwrap()) },
                    _ => ServerMessage::decode(&buffer).map_or(Msg::Other, Msg::Server),
                });
            }
            FrameLen::Unsupported => return Err(format!("unsupported frame {buffer:02x?}")),
            _ => {}
        }
    }
}

impl Wire {
    fn connect(address: SocketAddr) -> Self {
        let mut socket = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
        socket.set_nodelay(true).unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        d2r::exchange_client_mods(&mut socket, profile(DataProfile::D2r34Extended), accept_every_package).unwrap();
        let writer = Arc::new(Mutex::new(socket.try_clone().unwrap()));
        let mut inbound = Inbound::new(socket);
        let mut greeting = [0; 2];
        inbound.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, open_game::GREETING);
        inbound.apply_compression_info(&greeting, &mut Vec::new());
        inbound.get_ref().set_read_timeout(None).unwrap();
        let (sender, inbox) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let frame = read_frame(&mut inbound).unwrap_or_else(Msg::Closed);
                let closed = matches!(frame, Msg::Closed(_));
                if sender.send(frame).is_err() || closed {
                    return;
                }
            }
        });
        let pinging = Arc::new(AtomicBool::new(false));
        let (ping_writer, active) = (Arc::clone(&writer), Arc::clone(&pinging));
        thread::spawn(move || {
            let started = Instant::now();
            while Arc::strong_count(&active) > 1 {
                thread::sleep(Duration::from_millis(500));
                let ping = ClientMessage::Move(MoveCommand::Ping { tick: started.elapsed().as_millis() as u32, delay: 0 }).encode();
                if active.load(Ordering::Acquire) && ping_writer.lock().unwrap().write_all(&ping).is_err() {
                    return;
                }
            }
        });
        Self { writer, inbox, seen: VecDeque::new(), pinging }
    }

    fn send(&self, message: ClientMessage) {
        self.writer.lock().unwrap().write_all(&message.encode()).unwrap();
    }

    /// The first message `wanted` accepts, waiting for it; the others stay queued in order.
    fn expect<T>(&mut self, what: &str, timeout: Duration, wanted: impl Fn(&Msg) -> Option<T>) -> T {
        let deadline = Instant::now() + timeout;
        let mut scanned = 0;
        loop {
            if let Some(at) = self.seen.iter().skip(scanned).position(|m| wanted(m).is_some()) {
                return wanted(&self.seen.remove(scanned + at).unwrap()).unwrap();
            }
            scanned = self.seen.len();
            if let Some(Msg::Closed(reason)) = self.seen.back() {
                panic!("closed ({reason}) while waiting for {what}");
            }
            let left = deadline.checked_duration_since(Instant::now()).unwrap_or_else(|| {
                let tail: Vec<String> = self.seen.iter().rev().take(8).map(|m| format!("{m:?}").chars().take(110).collect()).collect();
                panic!("no {what} within {timeout:?}; latest {tail:#?}")
            });
            if let Ok(message) = self.inbox.recv_timeout(left.min(Duration::from_millis(50))) {
                self.seen.push_back(message);
            }
        }
    }

    fn server<T>(&mut self, what: &str, wanted: impl Fn(&ServerMessage) -> Option<T>) -> T {
        self.expect(what, TIMEOUT, |m| match m { Msg::Server(s) => wanted(s), _ => None })
    }

    /// Everything that arrives within `wait`, without consuming it.
    fn settle(&mut self, wait: Duration) {
        let deadline = Instant::now() + wait;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            if let Ok(message) = self.inbox.recv_timeout(left) {
                self.seen.push_back(message);
            }
        }
    }

    fn join(&mut self, name: &str, class: u8, save: &[u8]) -> u32 {
        let game = c2s::NewGame { game_name: b"VerticalSlice".to_vec(), game_type: 2, class_id: class, client_name: name.as_bytes().to_vec(), game_flags: EXPANSION, ..Default::default() }.with_d2r_terror_zones(true);
        self.send(ClientMessage::NewGame(game));
        for part in open_game::upload_parts_d2r(save).unwrap() {
            self.send(ClientMessage::SaveUpload(part));
        }
        self.server("0x01 game flags", |m| matches!(m, ServerMessage::GameFlags(_)).then_some(()));
        self.server("0x02 load successful", |m| matches!(m, ServerMessage::LoadSuccessful(_)).then_some(()));
        self.pinging.store(true, Ordering::Release);
        self.send(ClientMessage::JoinAct(c2s::JoinAct {}));
        let owner = self.server("the player", |m| match m { ServerMessage::PlayerJoined(p) if p.name.starts_with(name.as_bytes()) => Some(p.unit_id), _ => None });
        self.server("0x04 load complete", |m| matches!(m, ServerMessage::LoadComplete(_)).then_some(()));
        owner
    }

    fn leave(&mut self) -> Vec<u8> {
        self.pinging.store(false, Ordering::Release);
        self.send(ClientMessage::EndGame(c2s::EndGame {}));
        let mut assembler = ReturnAssembler::new_d2r();
        loop {
            let part = self.server("0xB3 save part", |m| match m { ServerMessage::SavePart(p) => Some(p.clone()), _ => None });
            if let Some(save) = assembler.push(&part).unwrap() {
                return save;
            }
        }
    }
}

fn player_at(wire: &Wire, owner: u32) -> (u32, u32) {
    wire.seen.iter().rev().find_map(|m| match m {
        Msg::Server(ServerMessage::PlayerMove(p)) if p.unit_type == 0 && p.unit_id == owner => Some((u32::from(p.x), u32::from(p.y))),
        Msg::Server(ServerMessage::Reassign(p)) if p.unit_type == 0 && p.unit_id == owner => Some((u32::from(p.x), u32::from(p.y))),
        _ => None,
    }).unwrap_or_default()
}

fn accept_every_package(manifest: &d2r::ModManifest) -> d2r::ModHandshake {
    d2r::ModHandshake {
        mods: manifest.mods.iter().map(|e| d2r::ClientModEntry { mod_id: e.mod_id.clone(), version: e.min_version.clone() }).collect(),
        refusal_reason: None,
    }
}

/// A selection by `selected` against a host offering `offered` is refused and no greeting follows.
fn assert_refused(address: SocketAddr, offered: Profile, selected: Profile) {
    let mut socket = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut block = [0; PROFILE_LEN];
    socket.read_exact(&mut block).unwrap();
    assert_eq!(block, offered.hello().unwrap());
    socket.write_all(&selected.select(&selected.hello().unwrap()).unwrap()).unwrap();
    socket.read_exact(&mut block).unwrap();
    assert_eq!(selected.accepted(&block).unwrap_err().kind(), std::io::ErrorKind::ConnectionRefused);
    assert_eq!(socket.read(&mut [0]).unwrap(), 0, "no greeting after a refused selection");
}

struct Host(Child);

impl Drop for Host {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Host {
    fn spawn(args: &[&Path]) -> (Self, SocketAddr) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_d2-server"));
        command.args(["serve-tcpip", "-ip", "127.0.0.1:0", "--data-profile", "d2r34-extended", "--game-rules", "classic-113c", "--exit-on-input-end"]);
        command.arg("--data-dir").arg(args[0]).arg("--mods-dir").arg(args[1]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (ready, listening) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(bound) = line.strip_prefix("listening on ") {
                    let _ = ready.send(bound.trim().parse::<SocketAddr>().unwrap());
                }
            }
        });
        (Self(child), listening.recv_timeout(LOAD).expect("the host announces its listener"))
    }

    fn stop(mut self) {
        drop(self.0.stdin.take());
        let status = self.0.wait().unwrap();
        assert!(status.success(), "the host exited with {status}");
    }
}

/// The package with `states.txt` cut below 256 rows, hard-linked from the real one.
fn states_trimmed_package(package: &Path, root: &Path) -> PathBuf {
    fn link_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap().map(Result::unwrap) {
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() { link_tree(&entry.path(), &target) } else { fs::hard_link(entry.path(), target).unwrap() }
        }
    }
    let copy = root.join("trimmed-src");
    link_tree(package, &copy);
    let states = copy.join("data/global/excel/states.txt");
    let text = fs::read_to_string(&states).unwrap();
    fs::remove_file(&states).unwrap();
    fs::write(states, text.lines().take(255).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    copy
}

fn probe_package(root: &Path) -> PathBuf {
    let package = root.join("probe-src");
    let strings = package.join("data/local/lng/strings/probe-ns");
    fs::create_dir_all(&strings).unwrap();
    fs::write(package.join("mod.toml"), "id = \"string-probe\"\nname = \"String probe\"\nversion = \"0.1.0\"\n\n[[asset_overlays]]\ndir = \"data\"\nvirtual_prefix = \"data\"\npriority = 1\n").unwrap();
    for (file, entries) in [("a.json", &PROBE[..2]), ("b.json", &PROBE[2..])] {
        let rows: Vec<String> = entries.iter().map(|(key, id, text)| format!("{{\"Key\":\"{key}\",\"id\":{id},\"enUS\":\"{text}\"}}")).collect();
        fs::write(strings.join(file), format!("[{}]", rows.join(","))).unwrap();
    }
    package
}

#[cfg(unix)]
fn link_package(package: &Path, link: &Path) {
    std::os::unix::fs::symlink(package.canonicalize().unwrap(), link).unwrap();
}

#[cfg(not(unix))]
fn link_package(package: &Path, link: &Path) {
    panic!("link {} to {}: the vertical slice needs a unix host", link.display(), package.display());
}

struct Report(Vec<(&'static str, Result<(), String>)>);

impl Report {
    fn check(&mut self, name: &'static str, run: impl FnOnce()) {
        let result = catch_unwind(AssertUnwindSafe(run)).map_err(|e| e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned())).unwrap_or_default());
        eprintln!("VSLICE {} {name} {}", if result.is_ok() { "PASS" } else { "FAIL" }, result.as_ref().err().map_or("", |e| e.lines().next().unwrap_or("")));
        self.0.push((name, result));
    }
}

#[test]
fn the_extended_package_plays_end_to_end_headless() {
    let (game, package) = (first_path(&["D2_SERVER_TEST_DATA_D2R", "D2R_GAME"]), first_path(&["D2_SERVER_EXTENDED_MOD_DIR", "D2R_MOD_DIR"]));
    let cache = env::var_os("D2R_CACHE_DIR").map(PathBuf::from).unwrap_or_else(env::temp_dir);
    let root = tempfile::Builder::new().prefix("p1-vs-server-").tempdir_in(cache).unwrap();
    let mut report = Report(Vec::new());

    // The retail tables, read before any package is mounted: the vanilla reference.
    let mut retail = DataRoot::native_d2r(&game).open(true).unwrap();
    let vanilla = NativeTables::read(&mut retail).unwrap();
    let retail_ids = retail.load_strings().unwrap();

    let mods = root.path().join("mods");
    fs::create_dir_all(&mods).unwrap();
    link_package(&package, &mods.join("package"));
    link_package(&probe_package(root.path()), &mods.join("string-probe"));
    let (mut host, mut address) = Host::spawn(&[&game, &mods]);
    let _server_mods = init_server_mods(Some(&mods), false, None).unwrap();
    let mut source = DataRoot::native_d2r(&game).with_data_profile(DataProfile::D2r34Extended).unwrap().open(true).unwrap();
    let extended = NativeTables::read(&mut source).unwrap();

    report.check("mod-boot-extended-profile", || {
        let isc = table(&package, "itemstatcost.txt");
        assert!(isc.records().len() > 511, "{} stats", isc.records().len());
        assert_eq!(extended.data_profile(), DataProfile::D2r34Extended);
        assert_eq!(RuntimeProfile::new(DataProfile::D2r34Extended, GameRules::Classic113cExtended).uses_d2r_data(), true);
        let grids = table(&package, "inventory.txt");
        let dims = |class: &str| grids.records().into_iter().find(|r| grids.get(r, "class") == class).map(|r| (grids.int(r, "gridX"), grids.int(r, "gridY")));
        assert_eq!((dims("Amazon"), dims("Transmogrify Box Page 1")), (Some((10, 6)), Some((10, 8))));
        eprintln!("VSLICE DATA stats={} backpack=10x6 cube=10x8", isc.records().len());
    });
    report.check("handshake-wide-stats-both-directions", || {
        let (extended_profile, vanilla_profile) = (profile(DataProfile::D2r34Extended), profile(DataProfile::D2r34Vanilla));
        assert_eq!(extended_profile.capabilities, ALL_CAPABILITIES | CAP_WIDE_STATS);
        assert_refused(address, extended_profile, vanilla_profile);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let vanilla_address = listener.local_addr().unwrap();
        let stop = StopHandle::until_owner_panics();
        thread::scope(|scope| {
            let router = scope.spawn(|| route_native_realm_logons(listener, Compression::Raw, None, 1, &stop, vanilla_profile, &mut |_| unreachable!()));
            assert_refused(vanilla_address, vanilla_profile, extended_profile);
            stop.request_stop();
            router.join().unwrap().unwrap();
        });
    });

    let skill = formula_skill(&package);
    let (gem, quantity, output) = recipe(&package);
    let amulet = {
        let misc = table(&package, "misc.txt");
        misc.records().into_iter().find(|r| misc.get(r, "type") == "amul" && misc.int(r, "invwidth") == 1 && misc.int(r, "invheight") == 1).map(|r| misc.get(r, "code").to_owned()).expect("a 1x1 amulet")
    };
    let items = [
        stored("box", 1, (0, 0), Some(Quality::Normal(NormalData::default())), vec![Vec::new()]),
        stored(&gem, 1, BACKPACK_CELL, None, Vec::new()),
        stored(&gem, 1, (0, 5), None, Vec::new()),
        stored(&amulet, 1, (3, 5), Some(Quality::Magic { prefix: 0, suffix: 0 }), vec![vec![Stat { id: 513, param: 0, value: 7 }]]),
        stored(&gem, 4, CUBE_CELLS[0], None, Vec::new()),
        stored(&gem, 4, CUBE_CELLS[1], None, Vec::new()),
    ];
    let upload = extended_character("Slice", skill.class, &items, &extended).encode_extended(extended.save_tables()).unwrap();
    let mut wire = Wire::connect(address);
    let mut joined = None;
    report.check("live-world-joins-real-package", || joined = Some(wire.join("Slice", skill.class, &upload)));
    if joined.is_none() {
        eprintln!("VSLICE NOTE the real package cannot be joined; the remaining wire checks run on a states-trimmed copy");
        drop(wire);
        drop(host);
        let trimmed = root.path().join("trimmed-mods");
        fs::create_dir_all(&trimmed).unwrap();
        link_package(&states_trimmed_package(&package, root.path()), &trimmed.join("package"));
        (host, address) = Host::spawn(&[&game, &trimmed]);
        wire = Wire::connect(address);
        joined = Some(wire.join("Slice", skill.class, &upload));
    }
    let owner = joined.unwrap();
    let stored_at = |item: &s2c::ItemWorld| match decode_item_bits(&item.bits).location {
        Some(ItemLocation::Stored { x, y, page: Some(page), .. }) => Some((u32::from(x), u32::from(y), page)),
        _ => None,
    };

    report.check("wide-stat-frames-two-byte-ids", || {
        wire.settle(Duration::from_millis(500));
        let seen: Vec<_> = wire.seen.iter().filter_map(|m| match m { Msg::Wide { opcode, id, value } => Some((*opcode, *id, *value)), _ => None }).collect();
        assert!(seen.iter().any(|&(op, id, value)| op <= 0x1F && id == NEW_SKILLS && value == SKILL_POINTS), "newskills as a 2-byte id: {seen:?}");
        for (opcode, value) in [(0x1D, 0x12), (0x1E, 0x1234), (0x1F, 0x0012_3456)] {
            let frame = writers::set_attribute(DataProfile::D2r34Extended, WIDE_STAT, value).unwrap();
            let stream = [frame.as_slice(), &[0x04]].concat();
            assert_eq!(frame[0], opcode);
            assert_eq!(decode_world_for_profile(&stream, DataProfile::D2r34Extended).unwrap(), Some((WorldEvent::WideAttribute { id: WIDE_STAT, raw: value }, frame.len())));
        }
        assert_eq!(writers::set_attribute(DataProfile::D2r34Extended, WIDE_STAT, 0x12).unwrap(), [0x1D, 0x1A, 0x02, 0x12]);
        assert_eq!(writers::stat_change_player(DataProfile::D2r34Extended, 0x20, 1, WIDE_STAT, 0x63).unwrap(), [0x20, 1, 0, 0, 0, 0x1A, 0x02, 0x63, 0, 0, 0]);
        assert!(writers::set_attribute(DataProfile::D2r34Vanilla, WIDE_STAT, 1).is_err(), "a nine-bit client cannot carry the wide id");
        let potion = PlayerVitals {
            state_gfx: vitals::GFX_HEALTHPOT,
            health_pot: Some(PotionList { regen: 5, expire_frame: 100, send: vitals::StateStat { stat: WIDE_STAT, send_bits: 12, send_param_bits: 0, signed: false } }),
            ..PlayerVitals::default()
        };
        let packet = vitals::state_delta_packets(DataProfile::D2r34Extended, 0, 1, &potion).remove(0);
        let width = |_| Some(SendWidth { bits: 12, param_bits: 0, signed: false });
        let (decoded, used) = decode_state_message_for_profile(&packet, DataProfile::D2r34Extended, width).unwrap();
        assert!(used == packet.len() && matches!(decoded, StateMessage::Set { ref stats, .. } if stats.first().is_some_and(|s| s.stat == WIDE_STAT)), "0xA8 carries the ten-bit id: {decoded:?}");
    });
    // Every stored item the join announced: (guid, x, y, page).
    let announced = |wire: &Wire| -> Vec<(u32, u32, u32, InvPage)> {
        wire.seen.iter().filter_map(|m| match m {
            Msg::Server(ServerMessage::ItemWorld(i)) => stored_at(i).map(|(x, y, p)| (i.item_id, x, y, p)),
            _ => None,
        }).collect()
    };
    report.check("backpack-10x6-cell-9-5", || {
        wire.settle(Duration::from_secs(1));
        let cells = announced(&wire);
        for cell in [BACKPACK_CELL, (0, 5), (3, 5)] {
            assert!(cells.iter().any(|&(_, x, y, p)| (x, y, p) == (cell.0, cell.1, InvPage::Inventory)), "{cell:?} in {cells:?}");
        }
        let (moved, ..) = *cells.iter().find(|c| (c.1, c.2) == (0, 5)).unwrap();
        wire.send(ClientMessage::PickupBufferItem(c2s::PickupBufferItem { item_id: moved }));
        wire.send(ClientMessage::ItemToBuffer(c2s::ItemToBuffer { item_id: moved, x: 7, y: 5, page: 0 }));
        wire.server("the gem at (7, 5)", |m| match m { ServerMessage::ItemWorld(i) if i.item_id == moved => stored_at(i).filter(|&(x, y, _)| (x, y) == (7, 5)), _ => None });
    });
    report.check("formula-skill-points-spend", || {
        let accepted = accepted_ranks(&skill);
        assert!((2..SKILL_POINTS).contains(&accepted), "{accepted} ranks accepted at level {LEVEL}");
        eprintln!("VSLICE DATA skill={} ranks={accepted}", skill.id);
        for rank in 1..=accepted {
            wire.send(ClientMessage::SkillPoint(c2s::SkillPoint { skill: skill.id }));
            let level = wire.server("the new rank", |m| match m { ServerMessage::ItemOskill(s) if s.skill == skill.id && s.unit_id == owner => Some(s.level), _ => None });
            assert_eq!(u32::from(level), rank);
            wire.expect("newskills", TIMEOUT, |m| match m { Msg::Wide { id, value, .. } if *id == NEW_SKILLS && *value == SKILL_POINTS - rank => Some(()), _ => None });
        }
        wire.send(ClientMessage::SkillPoint(c2s::SkillPoint { skill: skill.id }));
        wire.settle(Duration::from_millis(500));
        assert!(!wire.seen.iter().any(|m| matches!(m, Msg::Server(ServerMessage::ItemOskill(s)) if s.skill == skill.id && u32::from(s.level) > accepted)), "the formula's cost exceeded the points, so no rank");
    });
    report.check("skill-select-and-cast-dispatch", || {
        wire.send(ClientMessage::SelectSkill(c2s::SelectSkill { skill: skill.id, hand: 0, source: u32::MAX }));
        wire.server("the right-hand skill", |m| match m { ServerMessage::SetSkill(s) if s.unit_id == owner && s.skill == skill.id => Some(()), _ => None });
        let at = player_at(&wire, owner);
        let before = wire.seen.len();
        wire.send(ClientMessage::Cast(CastCommand { hand: CastHand::Right, repeat: CastRepeat::Press, target: CastTarget::Point { x: at.0 as u16, y: at.1 as u16 }, stand: false }));
        wire.settle(Duration::from_secs(1));
        let after: Vec<&Msg> = wire.seen.iter().skip(before).collect();
        assert!(after.iter().any(|m| matches!(m, Msg::Server(ServerMessage::Vitals(v)) if i64::from(v.mana) < 300)), "the cast spent mana: {after:?}");
        assert!(after.iter().any(|m| matches!(m, Msg::Server(ServerMessage::AssignNpc(_) | ServerMessage::PetUpdate(_)))), "the cast reached the summon egress: {after:?}");
        assert!(!after.iter().any(|m| matches!(m, Msg::Closed(_) | Msg::Server(ServerMessage::Reassign(_)))), "the host accepted the cast");
    });
    report.check("cube-10x8-transmute", || {
        let cells = announced(&wire);
        let cube = cells.iter().find(|c| (c.1, c.2, c.3) == (0, 0, InvPage::Inventory)).expect("the cube item").0;
        let inputs: Vec<u32> = cells.iter().filter(|c| c.3 == InvPage::Cube).map(|c| c.0).collect();
        for cell in CUBE_CELLS {
            assert!(cells.iter().any(|&(_, x, y, p)| (x, y, p) == (cell.0, cell.1, InvPage::Cube)), "{cell:?} in {cells:?}");
        }
        assert_eq!(inputs.len(), quantity);
        let at = player_at(&wire, owner);
        wire.send(ClientMessage::UseItem(c2s::UseItem { item_id: cube, x: at.0, y: at.1 }));
        wire.send(ClientMessage::UiButton(c2s::UiButton { button: 0x18, param_high: 0, param_low: 0 }));
        let removed: Vec<u32> = (0..quantity).map(|_| wire.server("an input leaves", |m| match m { ServerMessage::ItemOwned(i) if i.action == 5 => Some(i.item_id), _ => None })).collect();
        assert!(inputs.iter().all(|id| removed.contains(id)), "{inputs:?} vs {removed:?}");
        let made = wire.server("the output", |m| match m { ServerMessage::ItemWorld(i) if stored_at(i).is_some_and(|(_, _, p)| p == InvPage::Cube) && !inputs.contains(&i.item_id) => Some(i.item_id), _ => None });
        assert!(made != 0, "{output} produced in the cube");
    });

    let leave = wire.leave();
    report.check("extended-save-round-trip-and-cross-rejection", || {
        let saved = D2rSave::parse_extended(&leave, extended.save_tables()).unwrap();
        assert_eq!(saved.version(), EXTENDED_VERSION);
        assert_eq!(saved.encode_extended(extended.save_tables()).unwrap(), leave, "byte-clean re-encode");
        assert_eq!(saved.stats.stats.last().map(|s| s.id), Some(0x3ff), "ten-bit stat list terminator");
        assert!(saved.stats.stats.iter().any(|s| s.id == NEW_SKILLS && s.value == Some(u64::from(SKILL_POINTS - accepted_ranks(&skill)))));
        let ranks: u32 = saved.skills.ranks.iter().map(|&r| u32::from(r)).sum();
        assert_eq!(ranks, accepted_ranks(&skill), "the spent ranks are saved");
        let amulet_back = saved.items.player.items.iter().filter_map(|r| item_from_d2r(&r.item, extended.save_tables()).ok()).find(|(i, _)| i.code == code4(&amulet)).expect("the wide-stat amulet");
        assert_eq!(amulet_back.0.ext.as_ref().unwrap().lists[0], [Stat { id: 513, param: 0, value: 7 }]);
        assert!(D2rSave::parse_native(&leave, vanilla.save_tables()).is_err(), "the vanilla reader refuses an extended save");
        let vanilla_save = initialized_character("Vanilla", skill.class).encode_native(vanilla.save_tables()).unwrap();
        assert!(D2rSave::parse_extended(&vanilla_save, extended.save_tables()).is_err(), "the extended reader refuses a vanilla save");
        assert!(vanilla.inspect_realm(&leave).is_err() && extended.inspect_realm(&vanilla_save).is_err());
    });
    report.check("namespaced-strings-server-side", || {
        let ids = source.load_strings().unwrap();
        assert_eq!(ids.resolve(b"p1probe_shared").unwrap(), PROBE[2].1 as u16, "the later file wins");
        assert_eq!(ids.resolve(b"p1probe_only_a").unwrap(), PROBE[1].1 as u16);
        for key in [&b"merca239"[..], b"BloodOathLongDesc"] {
            assert_eq!(ids.resolve(key).unwrap(), retail_ids.resolve(key).unwrap(), "retail ids are untouched");
        }
    });
    drop(wire);
    host.stop();
    let failed: Vec<_> = report.0.iter().filter_map(|(name, r)| r.as_ref().err().map(|e| format!("{name}: {e}"))).collect();
    assert!(failed.is_empty(), "{} of {} checks failed: {failed:#?}", failed.len(), report.0.len());
}
