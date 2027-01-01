//! `classic-sp`: local loopback single-player host for Classic 1.14d + native mods.
//!
//! Binds strictly to `127.0.0.1:0`, validates a per-launch 32-byte token from stdin via a 38-byte
//! `D2SP` TCP preface, negotiates `D2RX` + Classic-filtered `ModManifest`, loads/upgrades/creates
//! local `.d2s` and shared stash `.d2i` files from `--save-dir`, and atomically flushes both on
//! checkpoints, `0x69` LeaveGame, and shutdown.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use d2_gs::{
    d2gs_messages::{ServerMessage, c2s, s2c},
    d2r::Profile,
    system_error::code,
};
use d2_save::{
    SaveFormat,
    character::{D2rData, Golem},
    d2r::{EXTENDED_VERSION, game_version},
    layout::{
        d2r_head::{HeaderLadder, LadderV104, PreviewItem},
        d2r_item_lists::DemonSection,
    },
    save_header::VERSION as CLASSIC_SAVE_VERSION,
};
use d2_tables::{DataProfile, TxtSaveTables};
use serde::{Deserialize, Serialize};

use crate::{
    DataProfile as ServerDataProfile, RuntimeProfile,
    admission::Admission,
    character::{
        live_world::{LiveData, LiveSave, LiveWorld},
        native_load::{NativeAdmission, NativeTables},
        native_starter,
    },
    data_source::{DataRoot, DataSource},
    host::StopHandle,
    multi_peer::{
        self, AuthorizedPeer, ConnectionId, LiveDeparture, MultiPeerApplication, Peer, PeerIdentity,
        PeerInput, PeerReply, RealmClaim,
    },
    realm::SEAT_IDENTITIES,
    realm_proof::parse_user_hash_hex,
    save_transfer::UploadGameSpec,
    session::{ApplicationLoad, JoinTicket},
    shared_stash,
    tcpip::{self, SessionEnd},
    transport::Compression,
};

const ARENA_CLIENT_UPDATE: u32 = 0x0000_0004;
const ARENA_HARDCORE: u32 = 0x0000_0800;
const ARENA_EXPANSION: u32 = 0x0010_0000;
const ARENA_LADDER: u32 = 0x0020_0000;
const CLASSIC_STUB_LEN: usize = 335;
const CLASSIC_SAVE_MAGIC: u32 = 0xAA55_AA55;
const SAVE_DIR_LOCK_FILE: &str = "SharedStash.lock";
const TXN_STAGED_SUFFIX: &str = ".d2sp-staged";
const TXN_COMMIT_FILE: &str = ".d2sp-commit.json";
const TXN_COMMIT_STAGED: &str = ".d2sp-commit.json.d2sp-staged";
const TXN_MANIFEST_VERSION: u32 = 1;
const MAX_ADMIT_WORKERS: usize = 4;
const ACCEPT_POLL: Duration = Duration::from_millis(4);

/// CLI configuration for `d2-server classic-sp`.
#[derive(Clone, Debug)]
pub struct Config {
    pub data_dir: PathBuf,
    pub mod_mpq_dir: Option<PathBuf>,
    pub save_dir: PathBuf,
    pub difficulty: u8,
    pub expansion: bool,
    pub hardcore: bool,
    pub ladder: bool,
    pub seed: Option<u32>,
    pub runtime_profile: RuntimeProfile,
}

/// First JSON line read from stdin.
#[derive(Clone, Debug, Deserialize)]
pub struct ControlRequest {
    pub token: String,
    pub character: String,
    pub class: u8,
    #[serde(default)]
    pub difficulty: Option<u8>,
    #[serde(default)]
    pub expansion: Option<bool>,
    #[serde(default)]
    pub hardcore: Option<bool>,
    #[serde(default)]
    pub ladder: Option<bool>,
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum OutputEvent<'a> {
    Listening { addr: String },
    Error { message: &'a str },
}

pub fn write_error_event(out: &mut dyn Write, message: &str) {
    if let Ok(line) = serde_json::to_string(&OutputEvent::Error { message }) {
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn write_listening_event(out: &mut dyn Write, addr: SocketAddr) -> io::Result<()> {
    let line = serde_json::to_string(&OutputEvent::Listening {
        addr: addr.to_string(),
    })
    .map_err(io::Error::other)?;
    writeln!(out, "{line}")?;
    out.flush()
}

/// Parse the 1-line JSON control request from stdin and spawn a background watcher that triggers
/// `stop.request_stop()` when stdin reaches EOF (parent-death detection).
pub fn read_control_and_watch_eof(stop: StopHandle) -> io::Result<ControlRequest> {
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "missing JSON control line on stdin",
        ));
    }
    let request: ControlRequest = serde_json::from_str(line.trim()).map_err(|err| {
        io::Error::new(io::ErrorKind::InvalidInput, format!("invalid stdin JSON: {err}"))
    })?;
    thread::Builder::new()
        .name("d2-classic-sp-stdin".into())
        .spawn(move || {
            let mut buf = [0u8; 64];
            loop {
                match io::Read::read(&mut reader, &mut buf) {
                    Ok(0) | Err(_) => {
                        stop.request_stop();
                        break;
                    }
                    Ok(_) => {}
                }
            }
        })?;
    Ok(request)
}

/// Run one Classic single-player session until the player leaves (`SessionEnd::LastPlayerLeft`) or
/// `stop` is requested (`SessionEnd::Stopped`).
pub fn serve(
    config: Config,
    request: ControlRequest,
    stop: &StopHandle,
    events_out: &mut dyn Write,
) -> io::Result<SessionEnd> {
    let expected_token = parse_user_hash_hex(&request.token)
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid token: {msg}")))?;
    if !is_valid_character_name(&request.character) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid character name {:?}", request.character),
        ));
    }
    let difficulty = request.difficulty.unwrap_or(config.difficulty);
    if difficulty > 2 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "difficulty must be 0, 1 or 2"));
    }
    let hardcore = request.hardcore.unwrap_or(config.hardcore);
    let ladder = request.ladder.unwrap_or(config.ladder);
    let expansion = request.expansion.unwrap_or(config.expansion) || request.class == 7;
    let edition = if expansion {
        game_version::WARLOCK
    } else {
        game_version::CLASSIC
    };
    let max_class = if edition == game_version::CLASSIC { 4 } else { 7 };
    if request.class > max_class {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("class {} is invalid for edition {edition}", request.class),
        ));
    }

    let runtime_profile = if config.runtime_profile.data_profile.is_d2r_schema() {
        config.runtime_profile
    } else {
        RuntimeProfile::from_data_profile(ServerDataProfile::D2r34Vanilla)
    };
    let data_root = DataRoot::classic_mpq_native(&config.data_dir, config.mod_mpq_dir.clone())
        .with_data_profile(runtime_profile.data_profile)?
        .for_native_edition(edition);
    data_root.share_reads();

    let mut source = data_root.open(true).map_err(io::Error::other)?;
    let build = source.data_build().map_err(io::Error::other)?;
    let profile = tcpip::native_profile_for(build, true, runtime_profile.data_profile)?;
    let native_tables = Arc::new(NativeTables::read(&mut source)?);

    fs::create_dir_all(&config.save_dir)?;
    let _save_dir_lock = acquire_save_dir_lock(&config.save_dir)?;
    recover_save_transactions(&config.save_dir)?;
    let save_path = resolve_save_path(&config.save_dir, &request.character);
    let stash_path = config.save_dir.join(if hardcore {
        "SharedStashHardCoreV2.d2i"
    } else {
        "SharedStashSoftCoreV2.d2i"
    });

    let save_bytes = load_or_create_save(
        &save_path,
        &mut source,
        &native_tables,
        &request.character,
        request.class,
        edition,
        hardcore,
        ladder,
        config.seed.unwrap_or(crate::seed::streams::FORCED_SEED_SENTINEL),
    )?;
    let stash_bytes = match fs::read(&stash_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err),
    };
    drop(source);

    let live_data = LiveData::load(&data_root, expansion, difficulty)?;
    let forced_seed = config.seed.unwrap_or(crate::seed::streams::FORCED_SEED_SENTINEL);
    let mut world = LiveWorld::create_game_with_profile(
        Some(live_data),
        &data_root,
        runtime_profile,
        expansion,
        difficulty,
        ladder,
        forced_seed,
    )?;
    world.set_session_policy(d2_mod::SessionPolicy::SinglePlayer);

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let local_addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    write_listening_event(events_out, local_addr)?;

    let (logons_tx, logons_rx) = mpsc::channel();
    let mut application = ClassicSpApplication {
        character: request.character,
        class_id: request.class,
        difficulty,
        expansion,
        hardcore,
        ladder,
        edition,
        save_path,
        stash_path,
        initial_save: Some(save_bytes),
        initial_stash: Some(stash_bytes),
        tables: native_tables,
        world,
        seat: None,
        next_unit_id: AtomicU32::new(1),
        game_frame: 0,
        final_saved: false,
        departed: false,
    };

    thread::scope(|scope| {
        let accept_stop = stop.clone();
        thread::Builder::new()
            .name("d2-classic-sp-accept".into())
            .spawn_scoped(scope, move || {
                accept_single_client(listener, &expected_token, profile, &accept_stop, logons_tx);
            })?;
        multi_peer::run_realm_routed(
            logons_rx,
            Compression::Huffman,
            &SEAT_IDENTITIES[..1],
            &mut application,
            stop,
        )?;
        Ok(if application.departed && !stop.is_requested() {
            SessionEnd::LastPlayerLeft
        } else {
            SessionEnd::Stopped
        })
    })
}

fn accept_single_client(
    listener: TcpListener,
    expected_token: &[u8; 32],
    profile: Profile,
    stop: &StopHandle,
    tx: mpsc::Sender<multi_peer::RealmLogon>,
) {
    let admitted = AtomicBool::new(false);
    let active = AtomicUsize::new(0);
    let expected_token = *expected_token;
    thread::scope(|scope| {
        while !stop.is_requested() && !admitted.load(Ordering::Acquire) {
            if active.load(Ordering::Acquire) >= MAX_ADMIT_WORKERS {
                thread::sleep(ACCEPT_POLL);
                continue;
            }
            match listener.accept() {
                Ok((stream, peer_addr)) => {
                    if !peer_addr.ip().is_loopback() {
                        continue;
                    }
                    active.fetch_add(1, Ordering::AcqRel);
                    let tx = tx.clone();
                    let admitted = &admitted;
                    let active = &active;
                    let spawned = thread::Builder::new()
                        .name("d2-classic-sp-admit".into())
                        .spawn_scoped(scope, move || {
                            struct ActiveGuard<'a>(&'a AtomicUsize);
                            impl Drop for ActiveGuard<'_> {
                                fn drop(&mut self) {
                                    self.0.fetch_sub(1, Ordering::AcqRel);
                                }
                            }
                            let _guard = ActiveGuard(active);
                            if let Ok(Some(logon)) = multi_peer::admit_classic_sp_tcp(
                                stream,
                                &expected_token,
                                profile,
                                Compression::Huffman,
                                stop,
                            ) && !admitted.swap(true, Ordering::AcqRel)
                            {
                                let _ = tx.send(logon);
                            }
                        });
                    if spawned.is_err() {
                        active.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                Err(err)
                    if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) =>
                {
                    thread::sleep(ACCEPT_POLL);
                }
                Err(_) => break,
            }
        }
    });
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn is_valid_character_name(name: &str) -> bool {
    native_starter::valid_name(name) && !is_windows_reserved_name(name)
}

pub fn acquire_save_dir_lock(save_dir: &Path) -> io::Result<fs::File> {
    fs::create_dir_all(save_dir)?;
    let lock_path = save_dir.join(SAVE_DIR_LOCK_FILE);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "save directory is locked by another session",
        )),
        Err(fs::TryLockError::Error(err)) => Err(err),
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct TxnEntry {
    staged: String,
    target: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct TxnManifest {
    version: u32,
    entries: Vec<TxnEntry>,
}

fn is_safe_basename(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// Replay any committed multi-file save transaction interrupted between renames,
/// then remove only positively identified server-owned `*.d2sp-staged` leftovers.
pub fn recover_save_transactions(save_dir: &Path) -> io::Result<()> {
    let commit_path = save_dir.join(TXN_COMMIT_FILE);
    match fs::read(&commit_path) {
        Ok(bytes) => {
            let manifest: TxnManifest = serde_json::from_slice(&bytes).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("corrupt save commit manifest {TXN_COMMIT_FILE}: {err}"),
                )
            })?;
            if manifest.version != TXN_MANIFEST_VERSION {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unsupported save commit manifest version {}", manifest.version),
                ));
            }
            for entry in &manifest.entries {
                if !is_safe_basename(&entry.staged)
                    || !is_safe_basename(&entry.target)
                    || !entry.staged.ends_with(TXN_STAGED_SUFFIX)
                    || entry.target == TXN_COMMIT_FILE
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid file name in save commit manifest",
                    ));
                }
            }
            for entry in &manifest.entries {
                let staged_path = save_dir.join(&entry.staged);
                let target_path = save_dir.join(&entry.target);
                if staged_path.exists() {
                    fs::rename(&staged_path, &target_path)?;
                }
            }
            #[cfg(unix)]
            sync_dir(save_dir)?;
            fs::remove_file(&commit_path)?;
            #[cfg(unix)]
            sync_dir(save_dir)?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    // Only after transaction recovery succeeds, remove uncommitted server-owned `*.d2sp-staged` files.
    let Ok(entries) = fs::read_dir(save_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str()
            && name.ends_with(TXN_STAGED_SUFFIX)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

pub fn is_valid_classic_v96_stub(bytes: &[u8], expected_name: &str) -> bool {
    if bytes.len() != CLASSIC_STUB_LEN {
        return false;
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let file_size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if magic != CLASSIC_SAVE_MAGIC
        || version != CLASSIC_SAVE_VERSION
        || (file_size != 0 && file_size != CLASSIC_STUB_LEN as u32)
    {
        return false;
    }
    let name_field = &bytes[0x14..0x24];
    let name_end = name_field.iter().position(|&b| b == 0).unwrap_or(name_field.len());
    let Ok(name) = std::str::from_utf8(&name_field[..name_end]) else {
        return false;
    };
    if !name.eq_ignore_ascii_case(expected_name) {
        return false;
    }
    let class_id = bytes[0x28];
    let level = bytes[0x2B];
    if class_id > 7 || level > 1 {
        return false;
    }
    !bytes[0xD2..].windows(2).any(|w| w == b"gf")
}

fn resolve_save_path(save_dir: &Path, character: &str) -> PathBuf {
    let target = format!("{character}.d2s");
    let exact = save_dir.join(&target);
    if exact.exists() {
        return exact;
    }
    if let Ok(entries) = fs::read_dir(save_dir) {
        for entry in entries.flatten() {
            if let Ok(name) = entry.file_name().into_string()
                && name.eq_ignore_ascii_case(&target)
            {
                return entry.path();
            }
        }
    }
    exact
}

#[allow(clippy::too_many_arguments)]
fn load_or_create_save(
    save_path: &Path,
    source: &mut DataSource,
    native_tables: &NativeTables,
    character: &str,
    class: u8,
    edition: u8,
    hardcore: bool,
    ladder: bool,
    seed: u32,
) -> io::Result<Vec<u8>> {
    let existing = match fs::read(save_path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    let bytes = match existing {
        None => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
            return native_starter::create_for_edition(
                source, character, class, edition, hardcore, ladder, seed, now,
            );
        }
        Some(bytes) if is_valid_classic_v96_stub(&bytes, character) => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
            return native_starter::create_for_edition(
                source, character, class, edition, hardcore, ladder, seed, now,
            );
        }
        Some(bytes) if bytes.len() <= CLASSIC_STUB_LEN => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "corrupted or truncated save file {:?} ({} bytes)",
                    save_path.file_name().unwrap_or_default(),
                    bytes.len()
                ),
            ));
        }
        Some(bytes) => bytes,
    };
    if bytes.len() >= 8 && u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) == CLASSIC_SAVE_VERSION {
        return upgrade_v96_to_v105(&bytes, source, native_tables, edition);
    }
    Ok(bytes)
}

fn upgrade_v96_to_v105(
    bytes: &[u8],
    source: &mut DataSource,
    native_tables: &NativeTables,
    edition: u8,
) -> io::Result<Vec<u8>> {
    let read_table = |source: &mut DataSource, name: &str| -> io::Result<d2_tables::table::Table> {
        let member = format!(r"data\global\excel\{name}");
        let bytes = source
            .read(&member)
            .map_err(io::Error::other)?
            .map(|found| found.bytes)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("missing {member}")))?;
        Ok(d2_tables::table::Table::parse(name, &bytes))
    };
    let isc = read_table(source, "itemstatcost.txt")?;
    let types = read_table(source, "itemtypes.txt")?;
    let weapons = read_table(source, "weapons.txt")?;
    let armor = read_table(source, "armor.txt")?;
    let misc = read_table(source, "misc.txt")?;
    let classic_tables = TxtSaveTables::from_d2r_with_profile(
        &isc,
        &types,
        [&weapons, &armor, &misc],
        DataProfile::Legacy114d,
    )
    .map_err(|detail| io::Error::new(io::ErrorKind::InvalidData, detail))?;

    let mut hero = d2_save::character::read(bytes, &classic_tables)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, format!("classic v96 read failed: {err}")))?;

    let target_version = if native_tables.data_profile().is_extended() {
        EXTENDED_VERSION
    } else {
        d2_gs::d2r::SAVE_VERSION
    };
    let expansion = edition != game_version::CLASSIC;
    hero.header.expansion = expansion;
    if expansion {
        if hero.items.mercenary.is_none() {
            hero.items.mercenary = Some(None);
        }
        if hero.items.golem.is_none() {
            hero.items.golem = Some(Golem {
                present: 0,
                item: None,
            });
        }
    }
    let mut preview_name = hero.header.name.clone();
    preview_name.resize(96, 0);
    hero.d2r = Some(D2rData {
        version: target_version,
        name_field: None,
        status_bit_20: false,
        ladder: HeaderLadder::LadderV104(LadderV104 {
            game_version: edition,
            save_times: vec![0; 6],
            experiences: vec![0; 6],
            ..Default::default()
        }),
        preview_items: vec![PreviewItem::default(); 16],
        preview_name,
        reserved: 0,
        demon: (edition == game_version::WARLOCK).then(DemonSection::default),
    });

    d2_save::character::write(&hero, SaveFormat::D2r(target_version), native_tables.save_tables())
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, format!("v105 upgrade encode failed: {err}")))
}

fn staged_path_for(path: &Path) -> io::Result<PathBuf> {
    let mut staged_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "save path has no file name"))?
        .to_os_string();
    staged_name.push(TXN_STAGED_SUFFIX);
    Ok(path.with_file_name(staged_name))
}

#[cfg(unix)]
fn sync_dir(dir_path: &Path) -> io::Result<()> {
    fs::File::open(dir_path)?.sync_all()
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

fn write_and_sync_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(err);
    }
    drop(file);
    Ok(())
}

/// Stage and `sync_all` all target files before committing via a durable commit manifest
/// (for multi-file pairs) and `rename`. If interrupted between renames, `recover_save_transactions`
/// rolls forward the remaining staged files on next startup.
pub fn atomic_write_staged(entries: &[(&Path, &[u8])]) -> io::Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut staged: Vec<(PathBuf, &Path)> = Vec::with_capacity(entries.len());
    for &(path, bytes) in entries {
        let stage_res = (|| -> io::Result<PathBuf> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let staged_path = staged_path_for(path)?;
            write_and_sync_file(&staged_path, bytes)?;
            Ok(staged_path)
        })();
        match stage_res {
            Ok(staged_path) => staged.push((staged_path, path)),
            Err(err) => {
                for (staged_path, _) in staged {
                    let _ = fs::remove_file(staged_path);
                }
                return Err(err);
            }
        }
    }

    let commit_manifest_path = if staged.len() > 1 {
        let common_dir = staged[0].1.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "save path has no parent directory")
        })?;
        let mut manifest_entries = Vec::with_capacity(staged.len());
        for (staged_path, target_path) in &staged {
            if target_path.parent() != Some(common_dir) {
                for (p, _) in &staged {
                    let _ = fs::remove_file(p);
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "atomic_write_staged multi-file entries must share a directory",
                ));
            }
            let staged_name = staged_path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "non-UTF-8 staged name"))?;
            let target_name = target_path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "non-UTF-8 target name"))?;
            manifest_entries.push(TxnEntry {
                staged: staged_name.to_owned(),
                target: target_name.to_owned(),
            });
        }
        let manifest_bytes = serde_json::to_vec(&TxnManifest {
            version: TXN_MANIFEST_VERSION,
            entries: manifest_entries,
        })
        .map_err(io::Error::other)?;
        let manifest_staged = common_dir.join(TXN_COMMIT_STAGED);
        let manifest_live = common_dir.join(TXN_COMMIT_FILE);
        if let Err(err) = write_and_sync_file(&manifest_staged, &manifest_bytes)
            .and_then(|()| fs::rename(&manifest_staged, &manifest_live))
        {
            let _ = fs::remove_file(&manifest_staged);
            for (p, _) in &staged {
                let _ = fs::remove_file(p);
            }
            return Err(err);
        }
        #[cfg(unix)]
        sync_dir(common_dir)?;
        Some(manifest_live)
    } else {
        None
    };

    // Commit point reached: apply renames in order. If interrupted here, the durable
    // commit manifest remains on disk so startup recovery rolls forward the rest.
    for (staged_path, path) in &staged {
        fs::rename(staged_path, path)?;
    }
    #[cfg(unix)]
    {
        let mut synced_dirs: Vec<&Path> = Vec::new();
        for (_, path) in &staged {
            if let Some(parent) = path.parent()
                && !synced_dirs.contains(&parent)
            {
                sync_parent_dir(path)?;
                synced_dirs.push(parent);
            }
        }
    }
    if let Some(manifest_live) = commit_manifest_path {
        fs::remove_file(&manifest_live)?;
        #[cfg(unix)]
        sync_parent_dir(&manifest_live)?;
    }
    Ok(())
}

/// Atomically write `bytes` to `path` via `<path>.d2sp-staged` + `sync_all` + `rename`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_staged(&[(path, bytes)])
}

struct SpSeat {
    peer: Peer,
    admission: Result<Admission, u32>,
    unit_id: Option<NonZeroU32>,
    loaded: bool,
}

struct ClassicSpApplication {
    character: String,
    class_id: u8,
    difficulty: u8,
    expansion: bool,
    hardcore: bool,
    ladder: bool,
    edition: u8,
    save_path: PathBuf,
    stash_path: PathBuf,
    initial_save: Option<Vec<u8>>,
    initial_stash: Option<Vec<u8>>,
    tables: Arc<NativeTables>,
    world: LiveWorld,
    seat: Option<SpSeat>,
    next_unit_id: AtomicU32,
    game_frame: u32,
    final_saved: bool,
    departed: bool,
}

impl ClassicSpApplication {
    fn seat_for(&self, peer: Peer) -> io::Result<&SpSeat> {
        self.seat
            .as_ref()
            .filter(|s| s.peer == peer)
            .ok_or_else(|| io::Error::other("unknown peer"))
    }

    fn seat_mut(&mut self, peer: Peer) -> io::Result<&mut SpSeat> {
        self.seat
            .as_mut()
            .filter(|s| s.peer == peer)
            .ok_or_else(|| io::Error::other("unknown peer"))
    }

    fn persist_to_disk(&mut self, peer: Peer, snapshot: Option<LiveSave>) -> io::Result<()> {
        let snap = snapshot.unwrap_or_else(|| self.world.save_state(peer));
        let save_path = self.save_path.clone();
        let stash_path = self.stash_path.clone();
        let seat = self.seat_mut(peer)?;
        let Ok(admission) = &mut seat.admission else {
            return Ok(());
        };
        let char_bytes = admission.network_save(Some(snap))?;
        if let Ok(stash) = admission.stash_mut() {
            let image = stash.image();
            let mut writes: Vec<(&Path, &[u8])> = Vec::with_capacity(2);
            if let Some(ref bytes) = char_bytes {
                writes.push((&save_path, bytes));
            }
            writes.push((&stash_path, &image.bytes));
            atomic_write_staged(&writes)?;
            image.confirm();
        } else if let Some(ref bytes) = char_bytes {
            atomic_write_staged(&[(&save_path, bytes)])?;
        }
        Ok(())
    }
}

impl MultiPeerApplication for ClassicSpApplication {
    fn claim_realm(
        &mut self,
        connection: ConnectionId,
        request: &c2s::JoinGame,
        available: &[PeerIdentity],
    ) -> io::Result<RealmClaim> {
        let Some(&identity) = available.first() else {
            return Ok(RealmClaim::Rejected);
        };
        if self.seat.is_some() {
            return Ok(RealmClaim::Rejected);
        }
        let end = request
            .client_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(request.client_name.len());
        let client_name = std::str::from_utf8(&request.client_name[..end]).unwrap_or("");
        if !client_name.eq_ignore_ascii_case(&self.character) {
            return Ok(RealmClaim::Rejected);
        }
        if request.class_id != self.class_id {
            return Ok(RealmClaim::Rejected);
        }
        let ticket = JoinTicket::for_character(0, request.game_id, &self.character, self.class_id)?
            .with_hardcore(self.hardcore);
        let spec = UploadGameSpec {
            char_name: &self.character,
            expansion: self.expansion,
            hardcore: self.hardcore,
            difficulty: self.difficulty,
            ladder: self.ladder,
            is_bnet: false,
        };
        let save_bytes = self
            .initial_save
            .take()
            .ok_or_else(|| io::Error::other("classic-sp save already consumed"))?;
        let stash_bytes = self.initial_stash.take().unwrap_or_default();
        let hero = NativeAdmission::from_network_save(&save_bytes, &spec, self.edition, &self.tables)?;
        let admission = match hero {
            Ok(hero) => {
                if hero.saved_class_and_level().0 != self.class_id {
                    Err(code::BAD_CHARACTER)
                } else {
                    let mut seat_adm = Admission::native(hero, self.difficulty, &self.tables);
                    let revision = if stash_bytes.is_empty() { Some(0) } else { Some(1) };
                    if seat_adm.attach_stash(stash_bytes, revision).is_ok() {
                        Ok(seat_adm)
                    } else {
                        Err(code::BAD_CHARACTER)
                    }
                }
            }
            Err(err_code) => Err(err_code),
        };
        let peer = Peer {
            identity,
            connection,
        };
        self.seat = Some(SpSeat {
            peer,
            admission,
            unit_id: None,
            loaded: false,
        });
        Ok(RealmClaim::Accepted(AuthorizedPeer { identity, ticket }))
    }

    fn game_flags(&self, _peer: Peer) -> s2c::GameFlags {
        let arena_flags = ARENA_CLIENT_UPDATE
            | (u32::from(self.difficulty) << 12)
            | if self.hardcore { ARENA_HARDCORE } else { 0 }
            | if self.expansion { ARENA_EXPANSION } else { 0 }
            | if self.ladder { ARENA_LADDER } else { 0 };
        s2c::GameFlags {
            difficulty: self.difficulty,
            arena_flags,
            expansion: u8::from(self.expansion),
            ladder: u8::from(self.ladder),
        }
    }

    fn load(&mut self, peer: Peer) -> io::Result<ApplicationLoad> {
        let unit_id = NonZeroU32::new(self.next_unit_id.fetch_add(1, Ordering::Relaxed))
            .ok_or_else(|| io::Error::other("player unit IDs exhausted"))?;
        let seat = self.seat_mut(peer)?;
        let admission = match &mut seat.admission {
            Ok(admission) => admission,
            Err(error_code) => {
                return Ok(ApplicationLoad::Refused(s2c::SystemError {
                    error_code: *error_code,
                }));
            }
        };
        let load = admission.load_for_peer(unit_id)?;
        if !matches!(load, ApplicationLoad::Refused(_)) {
            seat.unit_id = Some(unit_id);
            seat.loaded = true;
        }
        Ok(load)
    }

    fn game_frame(&mut self, game_frame: u32) {
        self.game_frame = game_frame;
    }

    fn queue_active_pongs(&self, _peer: Peer) -> bool {
        true
    }

    fn leave_precedes_pending_hotkeys(&self) -> bool {
        true
    }

    fn owns_egress_game(&self) -> bool {
        true
    }

    fn egress_client(
        &mut self,
        peer: Peer,
    ) -> Option<(crate::egress::frame::Client, Option<usize>)> {
        let seat = self.seat_for(peer).ok()?;
        let unit_id = seat.unit_id?;
        let admission = seat.admission.as_ref().ok()?;
        let player = admission.live_player(unit_id).ok()?;
        Some((player.client, admission.load_priming_at()))
    }

    fn join_act_pending(&mut self, peer: Peer) -> io::Result<bool> {
        let saved_act = match self.seat_for(peer)?.admission.as_ref() {
            Ok(admission) => admission.saved_act(),
            Err(_) => return Ok(false),
        };
        Ok(!self.world.join_act_ready(saved_act))
    }

    fn live_admit(
        &mut self,
        peer: Peer,
        client: crate::egress::frame::Client,
        bootstrap: &[ServerMessage],
        priming_at: Option<usize>,
        queue_load: multi_peer::QueueLoad<'_>,
    ) -> Result<(), multi_peer::AdmitError> {
        let (unit_id, player, stash) = {
            let seat = self.seat_for(peer)?;
            let unit_id = seat
                .unit_id
                .ok_or_else(|| io::Error::other("unloaded character"))?;
            let admission = seat
                .admission
                .as_ref()
                .map_err(|_| io::Error::other("refused character"))?;
            let player = admission
                .live_player(unit_id)
                .map_err(multi_peer::AdmitError::Rejected)?;
            let stash = admission.stash().map(|s| s.value.clone());
            (unit_id, player, stash)
        };
        let _ = unit_id;
        self.world.set_open_host(false);
        if let Some(stash) = stash {
            self.world
                .validate_shared_stash(&player, &stash)
                .map_err(multi_peer::AdmitError::Rejected)?;
        }
        self.world
            .stage_admit(peer, client, &player, bootstrap, priming_at, queue_load)?;
        let original = self.world.save_state(peer);
        if let Ok(admission) = &mut self.seat_mut(peer)?.admission {
            admission
                .establish_baseline(original)
                .map_err(multi_peer::AdmitError::Rejected)?;
        }
        self.world.commit_admit(peer)?;
        Ok(())
    }

    fn live_remove(&mut self, peer: Peer, departure: LiveDeparture) {
        self.world.depart(peer, departure);
    }

    fn live_queue(&mut self, peer: Peer, messages: &[ServerMessage]) {
        self.world.queue(peer, messages);
    }

    fn live_pong_pending(&self, peer: Peer) -> bool {
        self.world.pong_pending(peer)
    }

    fn live_frame(
        &mut self,
        game_frame: u32,
        room_output: BTreeMap<Peer, Vec<ServerMessage>>,
    ) -> io::Result<Vec<Peer>> {
        let entered = self.world.frame(game_frame, room_output)?;
        for peer in self.world.take_death_saves() {
            if let Ok(seat) = self.seat_mut(peer)
                && seat.loaded
                && let Ok(admission) = &mut seat.admission
                && let Ok(stash) = admission.stash_mut()
            {
                stash.checkpoint();
            }
        }
        Ok(entered)
    }

    fn live_flush(
        &mut self,
        peer: Peer,
        send_status_updates: bool,
        send: &mut dyn FnMut(&[u8]) -> usize,
    ) -> crate::egress::flush::FlushOutcome {
        self.world.flush_with(peer, send_status_updates, send)
    }

    fn advance(&mut self, _game_frame: u32, inputs: &[PeerInput]) -> io::Result<Vec<PeerReply>> {
        for input in inputs {
            self.world.apply(input.peer, &input.frame);
        }
        Ok(Vec::new())
    }

    fn difficulty_scaling_request(&mut self, _peer: Peer, custom: Option<u8>) -> io::Result<()> {
        self.world.set_difficulty_scaling(custom, true);
        Ok(())
    }

    fn mod_message_request(
        &mut self,
        peer: Peer,
        channel_id: u16,
        payload: Vec<u8>,
    ) -> io::Result<()> {
        let Some(seat) = self.seat.as_mut().filter(|s| s.peer == peer && s.loaded) else {
            return Ok(());
        };
        let hero = seat.admission.as_mut().ok();
        match hero.and_then(Admission::mod_stash) {
            Some(mut account) => self
                .world
                .handle_mod_message_with_stash(peer, channel_id, &payload, Some(&mut account)),
            None => self.world.handle_mod_message(peer, channel_id, &payload),
        }
        Ok(())
    }

    fn take_mod_messages(&mut self, peer: Peer) -> Vec<Vec<u8>> {
        self.world.take_mod_messages(peer)
    }

    fn take_injected_packets(&mut self, peer: Peer) -> Vec<Vec<u8>> {
        self.world.take_injected_packets(peer)
    }

    fn peer_unit_id(&self, peer: Peer) -> u32 {
        self.world.peer_unit_id(peer)
    }

    fn stash_request(&mut self, peer: Peer, request: d2_gs::stash::Request) -> io::Result<()> {
        let Some(seat) = self.seat.as_mut().filter(|s| s.peer == peer && s.loaded) else {
            return Err(io::Error::other("unknown peer"));
        };
        let hero = seat
            .admission
            .as_mut()
            .map_err(|_| io::Error::other("refused peer"))?;
        hero.apply_stash(&mut self.world, peer, request)?;
        Ok(())
    }

    fn stash_output(&mut self, peer: Peer, final_save: bool) -> io::Result<Vec<Vec<u8>>> {
        let needs = {
            let seat = self.seat_mut(peer)?;
            if !seat.loaded {
                return Ok(Vec::new());
            }
            let hero = seat
                .admission
                .as_mut()
                .map_err(|_| io::Error::other("refused peer"))?;
            hero.stash_mut()?.needs_snapshot(final_save)
        };
        if needs {
            self.persist_to_disk(peer, None)?;
            if final_save {
                self.final_saved = true;
            }
        }
        let seat = self.seat_mut(peer)?;
        let hero = seat
            .admission
            .as_mut()
            .map_err(|_| io::Error::other("refused peer"))?;
        hero.stash_mut()?.output(final_save, Vec::new())
    }

    fn take_save_file_drains(&mut self) -> io::Result<Vec<(Peer, Vec<s2c::SavePart>)>> {
        while let Some(saves) = self.world.take_save_file_request() {
            for (peer, save) in saves {
                if self.seat.as_ref().is_some_and(|s| s.peer == peer && s.loaded) {
                    self.persist_to_disk(peer, Some(save))?;
                }
            }
        }
        Ok(Vec::new())
    }

    fn checkpoint_due(&self, _frame: u32) -> bool {
        self.game_frame.is_multiple_of(shared_stash::INTERVAL)
    }

    fn save_periodic(&mut self, _frame: u32, peers: &[Peer]) -> io::Result<()> {
        for &peer in peers {
            if let Ok(seat) = self.seat_mut(peer)
                && seat.loaded
                && let Ok(admission) = &mut seat.admission
                && let Ok(stash) = admission.stash_mut()
            {
                stash.checkpoint();
            }
        }
        Ok(())
    }

    fn save(&mut self, peer: Peer) -> io::Result<()> {
        if !self.final_saved && self.seat.as_ref().is_some_and(|s| s.peer == peer && s.loaded) {
            let snap = self.world.save_state(peer);
            self.persist_to_disk(peer, Some(snap))?;
            self.final_saved = true;
        }
        self.world.forget(peer);
        if let Ok(seat) = self.seat_mut(peer) {
            seat.loaded = false;
        }
        Ok(())
    }

    fn departure_ends_game(&self, _peer: Peer) -> bool {
        true
    }

    fn stop_ends_open_game(&self) -> bool {
        true
    }

    fn retire(&mut self, peer: Peer) -> io::Result<()> {
        if let Some(seat) = self.seat.take()
            && seat.peer == peer
            && seat.unit_id.is_some()
        {
            self.departed = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_v96_stub(name: &str, class_id: u8, level: u8, file_size: u32) -> Vec<u8> {
        let mut buf = vec![0u8; CLASSIC_STUB_LEN];
        buf[0..4].copy_from_slice(&CLASSIC_SAVE_MAGIC.to_le_bytes());
        buf[4..8].copy_from_slice(&CLASSIC_SAVE_VERSION.to_le_bytes());
        buf[8..12].copy_from_slice(&file_size.to_le_bytes());
        let name_bytes = name.as_bytes();
        buf[0x14..0x14 + name_bytes.len()].copy_from_slice(name_bytes);
        buf[0x28] = class_id;
        buf[0x29] = 0x10;
        buf[0x2A] = 0x1E;
        buf[0x2B] = level;
        buf
    }

    #[test]
    fn save_dir_lock_blocks_second_session_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let lock1 = acquire_save_dir_lock(dir.path()).expect("first lock must succeed");
        let err = acquire_save_dir_lock(dir.path()).expect_err("second lock must fail");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(err.to_string(), "save directory is locked by another session");
        drop(lock1);
        let _lock2 = acquire_save_dir_lock(dir.path()).expect("lock after drop must succeed");
    }

    #[test]
    fn classic_v96_stub_validation_accepts_valid_and_rejects_corrupted() {
        let valid_335 = make_v96_stub("Hero", 1, 1, CLASSIC_STUB_LEN as u32);
        assert!(is_valid_classic_v96_stub(&valid_335, "hero"));

        let valid_zero_size = make_v96_stub("Warlock", 7, 0, 0);
        assert!(is_valid_classic_v96_stub(&valid_zero_size, "Warlock"));

        // Truncated 100-byte file must be rejected.
        assert!(!is_valid_classic_v96_stub(&valid_335[..100], "Hero"));

        // Bad magic must be rejected.
        let mut bad_magic = valid_335.clone();
        bad_magic[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        assert!(!is_valid_classic_v96_stub(&bad_magic, "Hero"));

        // Wrong version must be rejected.
        let mut bad_ver = valid_335.clone();
        bad_ver[4..8].copy_from_slice(&105u32.to_le_bytes());
        assert!(!is_valid_classic_v96_stub(&bad_ver, "Hero"));

        // Mismatched name must be rejected.
        assert!(!is_valid_classic_v96_stub(&valid_335, "Other"));

        // Invalid class (> 7) and level (> 1) must be rejected.
        let bad_class = make_v96_stub("Hero", 8, 1, CLASSIC_STUB_LEN as u32);
        assert!(!is_valid_classic_v96_stub(&bad_class, "Hero"));
        let bad_level = make_v96_stub("Hero", 1, 2, CLASSIC_STUB_LEN as u32);
        assert!(!is_valid_classic_v96_stub(&bad_level, "Hero"));

        // Embedded `gf` tag in reserved tail must be rejected.
        let mut has_gf = valid_335.clone();
        has_gf[0x100..0x102].copy_from_slice(b"gf");
        assert!(!is_valid_classic_v96_stub(&has_gf, "Hero"));
    }

    #[test]
    fn atomic_write_staged_commits_pair_and_preserves_existing_on_stage_failure() {
        let dir = tempfile::tempdir().unwrap();
        let char_path = dir.path().join("Hero.d2s");
        let stash_path = dir.path().join("SharedStashSoftCoreV2.d2i");

        atomic_write_staged(&[(&char_path, b"char-v1"), (&stash_path, b"stash-v1")]).unwrap();
        assert_eq!(fs::read(&char_path).unwrap(), b"char-v1");
        assert_eq!(fs::read(&stash_path).unwrap(), b"stash-v1");
        assert!(!staged_path_for(&char_path).unwrap().exists());
        assert!(!staged_path_for(&stash_path).unwrap().exists());
        assert!(!dir.path().join(TXN_COMMIT_FILE).exists());

        // Block staging of the second file by placing a directory at its staged path.
        let blocked_stash_staged = staged_path_for(&stash_path).unwrap();
        fs::create_dir(&blocked_stash_staged).unwrap();
        let err = atomic_write_staged(&[(&char_path, b"char-v2"), (&stash_path, b"stash-v2")])
            .expect_err("staging must fail when second staged path is a directory");
        assert_ne!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read(&char_path).unwrap(), b"char-v1");
        assert_eq!(fs::read(&stash_path).unwrap(), b"stash-v1");
        assert!(!staged_path_for(&char_path).unwrap().exists());
        assert!(!dir.path().join(TXN_COMMIT_FILE).exists());
        fs::remove_dir(&blocked_stash_staged).unwrap();

        // Startup recovery cleans uncommitted `*.d2sp-staged` files only, never touching
        // live saves, lockfile, or unrelated user files containing `.tmp.`.
        let orphan = staged_path_for(&char_path).unwrap();
        let user_tmp = dir.path().join("MyBackup.tmp.d2s");
        let lockfile = dir.path().join(SAVE_DIR_LOCK_FILE);
        fs::write(&orphan, b"partial").unwrap();
        fs::write(&user_tmp, b"keep-me").unwrap();
        fs::write(&lockfile, b"").unwrap();
        recover_save_transactions(dir.path()).unwrap();
        assert!(!orphan.exists());
        assert_eq!(fs::read(&user_tmp).unwrap(), b"keep-me");
        assert_eq!(fs::read(&char_path).unwrap(), b"char-v1");
        assert_eq!(fs::read(&stash_path).unwrap(), b"stash-v1");
        assert!(lockfile.exists());
    }

    #[test]
    fn recover_save_transactions_rolls_forward_interrupted_commit_between_renames() {
        let dir = tempfile::tempdir().unwrap();
        let char_path = dir.path().join("Hero.d2s");
        let stash_path = dir.path().join("SharedStashSoftCoreV2.d2i");
        let user_tmp = dir.path().join("notes.tmp.txt");

        // Simulate a crash right after rename #1 (Hero.d2s updated to v2, staged gone)
        // and before rename #2 (SharedStashSoftCoreV2.d2i still v1, staged has v2),
        // with the durable `.d2sp-commit.json` manifest present.
        fs::write(&char_path, b"char-v2").unwrap();
        fs::write(&stash_path, b"stash-v1").unwrap();
        fs::write(staged_path_for(&stash_path).unwrap(), b"stash-v2").unwrap();
        fs::write(&user_tmp, b"user-file").unwrap();

        let manifest = TxnManifest {
            version: TXN_MANIFEST_VERSION,
            entries: vec![
                TxnEntry {
                    staged: format!("Hero.d2s{TXN_STAGED_SUFFIX}"),
                    target: "Hero.d2s".to_owned(),
                },
                TxnEntry {
                    staged: format!("SharedStashSoftCoreV2.d2i{TXN_STAGED_SUFFIX}"),
                    target: "SharedStashSoftCoreV2.d2i".to_owned(),
                },
            ],
        };
        fs::write(
            dir.path().join(TXN_COMMIT_FILE),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        recover_save_transactions(dir.path()).unwrap();

        // Both files must now match generation v2, commit manifest removed, user file untouched.
        assert_eq!(fs::read(&char_path).unwrap(), b"char-v2");
        assert_eq!(fs::read(&stash_path).unwrap(), b"stash-v2");
        assert!(!staged_path_for(&stash_path).unwrap().exists());
        assert!(!dir.path().join(TXN_COMMIT_FILE).exists());
        assert_eq!(fs::read(&user_tmp).unwrap(), b"user-file");
    }

    #[test]
    fn windows_reserved_device_names_are_rejected() {
        for bad in [
            "CON", "con", "Prn", "AUX", "nul", "COM1", "com9", "LPT1", "lpt9",
        ] {
            assert!(is_windows_reserved_name(bad), "{bad} must be flagged reserved");
            assert!(!is_valid_character_name(bad), "{bad} must be rejected");
        }
        assert!(!is_windows_reserved_name("Com10"));
        for good in ["Hero", "Conan", "Auxin", "Nulled"] {
            assert!(is_valid_character_name(good), "{good} must be accepted");
        }
    }
}
