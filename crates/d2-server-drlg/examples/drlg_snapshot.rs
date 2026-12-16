//! Dumps generated levels as canonical JSONL (`drlg/snapshot_schema.md` in the tools repo, v1).
//!
//! Usage: drlg_snapshot [--game-dir DIR] [--mods-dir DIR] [--data-profile d2r34-vanilla|d2r34-extended]
//!                      [--levels list|all|1,2,0x08,10..12] [--seeds A..B|N] [--diff A..B|N]
//! Env defaults: `D2_SERVER_TEST_DATA_D2R` (game dir), `D2R_MOD_DIR` (mods dir). The data profile
//! defaults to the `data_profile` of `<mods-dir>/mod.toml`, else `d2r34-vanilla`.

use std::collections::HashMap;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use d2_server_drlg::DataProfile;
use d2_server_drlg::data_source::{DataRoot, DataSource};
use d2_server_drlg::mods::{ServerMods, init_server_mods};
use d2_server_drlg::preset_resources::{
    act1_town::moor_border::{
        PrimaryBorder,
        room_tiles::{MoorTileStage, OtherLevelLinks},
    },
    act45::{self, rof::generate_river_of_flame_stage},
    maze::{generate_indoor_level_cached, tile_stage::{MazeStageCache, maze_tile_stage_cached}},
    outdoor_grid::OutdoorRoom,
    preset_ds1_name, read_table, table_records,
};

const LEVEL_DEFS_MEMBER: &str = r"data\global\excel\leveldefs.bin";
const LEVEL_DEF_RECORD_SIZE: usize = 0x9c;
const LEVEL_DEF_DRLG_TYPE_OFFSET: usize = 0x30;
const TOWNS: [i32; 5] = [1, 0x28, 0x4b, 0x67, 0x6d];
const WALK_BLOCK_MASK: u16 = 0x09;
const NO_ROOM: u8 = 2;

#[derive(Debug, PartialEq)]
enum LevelSel {
    List,
    All,
    Ids(Vec<i32>),
}

#[derive(Debug, PartialEq)]
struct Args {
    game_dir: Option<PathBuf>,
    mods_dir: Option<PathBuf>,
    profile: Option<DataProfile>,
    levels: LevelSel,
    seeds: (u32, u32),
    diffs: (u8, u8),
}

fn parse_int(text: &str) -> Result<i64, String> {
    let text = text.trim();
    let parsed = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => i64::from_str_radix(hex, 16),
        None => text.parse(),
    };
    parsed.map_err(|_| format!("not a number: {text:?}"))
}

fn parse_range(text: &str) -> Result<(i64, i64), String> {
    let (a, b) = match text.split_once("..") {
        Some((a, b)) => (parse_int(a)?, parse_int(b)?),
        None => {
            let n = parse_int(text)?;
            (n, n)
        }
    };
    if a > b {
        return Err(format!("empty range {text:?}"));
    }
    Ok((a, b))
}

fn parse_levels(text: &str) -> Result<LevelSel, String> {
    match text {
        "list" => return Ok(LevelSel::List),
        "all" => return Ok(LevelSel::All),
        _ => {}
    }
    let mut ids = Vec::new();
    for part in text.split(',').filter(|part| !part.trim().is_empty()) {
        let (a, b) = parse_range(part)?;
        if a < 0 || b > i64::from(i32::MAX) {
            return Err(format!("level out of range: {part:?}"));
        }
        ids.extend(a as i32..=b as i32);
    }
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Err("--levels names no level".into());
    }
    Ok(LevelSel::Ids(ids))
}

fn parse_profile(text: &str) -> Result<DataProfile, String> {
    [DataProfile::D2r34Vanilla, DataProfile::D2r34Extended]
        .into_iter()
        .find(|profile| profile.as_str() == text.trim())
        .ok_or_else(|| format!("unknown data profile {text:?}"))
}

fn mod_toml_profile(text: &str) -> Option<DataProfile> {
    let line = text.lines().find(|line| line.trim_start().starts_with("data_profile"))?;
    parse_profile(line.split_once('=')?.1.trim().trim_matches('"')).ok()
}

/// Keeps the mounted package overlays (and the staging folder behind them) alive for the run.
struct Overlays {
    _mods: Option<ServerMods>,
    _stage: Option<tempfile::TempDir>,
}

/// Mounts the mod package's asset overlays (its DS1 and DT1 files) the way the server does.
/// A folder holding `mod.toml` is one package: it is linked into a private packages folder first.
fn mount_overlays(mods_dir: &Path) -> Result<Overlays, String> {
    let (root, stage) = if mods_dir.join("mod.toml").is_file() {
        let stage = tempfile::tempdir().map_err(|error| format!("cannot stage mod package: {error}"))?;
        let package = mods_dir.canonicalize().map_err(|error| format!("cannot read {}: {error}", mods_dir.display()))?;
        link_dir(&package, &stage.path().join("package")).map_err(|error| format!("cannot stage mod package: {error}"))?;
        (stage.path().to_path_buf(), Some(stage))
    } else {
        (mods_dir.to_path_buf(), None)
    };
    let mods = init_server_mods(Some(&root), false, None).map_err(|error| format!("cannot mount mod overlays: {error}"))?;
    Ok(Overlays { _mods: mods, _stage: stage })
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn link_dir(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("pass the folder that holds the mod packages, not one package"))
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out = Args { game_dir: None, mods_dir: None, profile: None, levels: LevelSel::All, seeds: (1, 1), diffs: (0, 0) };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let (key, inline) = match arg.split_once('=') {
            Some((key, value)) => (key, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned()).ok_or_else(|| format!("{key} needs a value"));
        match key {
            "--game-dir" => out.game_dir = Some(value()?.into()),
            "--mods-dir" => out.mods_dir = Some(value()?.into()),
            "--data-profile" => out.profile = Some(parse_profile(&value()?)?),
            "--levels" => out.levels = parse_levels(&value()?)?,
            "--seeds" => {
                let (a, b) = parse_range(&value()?)?;
                if a < 0 || b > i64::from(u32::MAX) {
                    return Err("--seeds out of u32 range".into());
                }
                out.seeds = (a as u32, b as u32);
            }
            "--diff" => {
                let (a, b) = parse_range(&value()?)?;
                if a < 0 || b > 2 {
                    return Err("--diff must be within 0..=2".into());
                }
                out.diffs = (a as u8, b as u8);
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(out)
}

fn json_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Clone, Copy)]
struct Fnv1a64(u64);

impl Fnv1a64 {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn hex(self) -> String {
        format!("{:016x}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gen {
    Town,
    Act1Outdoor,
    Cow,
    Desert,
    Jungle,
    Act4Outdoor,
    RiverOfFlame,
    Act5Outdoor,
    Act5Preset,
    ForgottenSands,
    Indoor,
    NoGenerator,
}

impl Gen {
    fn name(self) -> &'static str {
        match self {
            Gen::Town => "town",
            Gen::Act1Outdoor => "act1-outdoor",
            Gen::Cow => "cow-level",
            Gen::Desert => "act2-desert",
            Gen::Jungle => "act3-jungle",
            Gen::Act4Outdoor => "act4-outdoor",
            Gen::RiverOfFlame => "river-of-flame",
            Gen::Act5Outdoor => "act5-outdoor",
            Gen::Act5Preset => "act5-preset",
            Gen::ForgottenSands => "forgotten-sands",
            Gen::Indoor => "indoor",
            Gen::NoGenerator => "none",
        }
    }
}

fn classify(level: i32, drlg_type: i32) -> Gen {
    match level {
        _ if TOWNS.contains(&level) => Gen::Town,
        2..=7 | 0x11 => Gen::Act1Outdoor,
        act45::COW_LEVEL => Gen::Cow,
        0x29..=0x2e => Gen::Desert,
        0x4c..=0x53 => Gen::Jungle,
        act45::OUTER_STEPPES | act45::PLAINS_OF_DESPAIR | act45::CITY_OF_THE_DAMNED | act45::CHAOS_SANCTUARY => Gen::Act4Outdoor,
        act45::RIVER_OF_FLAME => Gen::RiverOfFlame,
        act45::BLOODY_FOOTHILLS | act45::FRIGID_HIGHLANDS | act45::ARREAT_PLATEAU | act45::FROZEN_TUNDRA => Gen::Act5Outdoor,
        act45::ARREAT_SUMMIT | act45::NIHILATHAKS_TEMPLE => Gen::Act5Preset,
        act45::FORGOTTEN_SANDS => Gen::ForgottenSands,
        _ if matches!(drlg_type, 1 | 2) => Gen::Indoor,
        _ => Gen::NoGenerator,
    }
}

struct NoLinks;

impl OtherLevelLinks for NoLinks {
    fn update_or_find(&mut self, _: usize, _: [i32; 2], _: [i32; 2], _: u32, _: i32) -> io::Result<bool> {
        Ok(false)
    }
}

struct Built {
    generator: &'static str,
    rect: [i32; 4],
    vis: [i32; 8],
    stage: MoorTileStage,
    presets: Vec<Option<(i32, usize)>>,
}

fn outdoor_presets(rooms: &[OutdoorRoom]) -> Vec<Option<(i32, usize)>> {
    rooms.iter().map(|room| room.preset().map(|(def, slot)| (def, usize::from(slot)))).collect()
}

fn outdoor(generator: &'static str, border: &PrimaryBorder, rooms: &[OutdoorRoom], stage: MoorTileStage) -> Built {
    let (origin, size) = border.level_rect();
    Built {
        generator,
        rect: [origin[0], origin[1], size[0], size[1]],
        vis: *border.vis(),
        stage,
        presets: outdoor_presets(rooms),
    }
}

fn generate(
    archives: &mut DataSource,
    maze_cache: &mut MazeStageCache,
    gen_kind: Gen,
    level: i32,
    seed: u32,
    diff: u8,
) -> io::Result<Built> {
    let name = gen_kind.name();
    match gen_kind {
        Gen::Act1Outdoor => {
            let (mut border, _) = PrimaryBorder::generate_level(archives, seed, diff, level)?;
            border.link_outdoor_room_exits()?;
            border.spawn_level_presets(archives)?;
            let rooms = border.plan_rooms(archives)?;
            let stage = border.room_tile_stage(&rooms, archives)?;
            Ok(outdoor(name, &border, &rooms.plan.rooms, stage))
        }
        Gen::Cow => {
            let border = act45::cow::generate_cow_level(archives, seed, diff)?;
            let rooms = border.plan_rooms(archives)?;
            let stage = border.room_tile_stage(&rooms, archives)?;
            Ok(outdoor(name, &border, &rooms.plan.rooms, stage))
        }
        Gen::Desert | Gen::Jungle | Gen::Act4Outdoor | Gen::Act5Outdoor => {
            let border = match gen_kind {
                Gen::Desert => PrimaryBorder::generate_desert_level(archives, seed, diff, level)?.0,
                Gen::Jungle => PrimaryBorder::generate_jungle_level(archives, seed, diff, level)?.0,
                Gen::Act4Outdoor => act45::act4::generate_act4_outdoor(archives, seed, diff, level)?.0,
                _ => act45::act5::generate_act5_outdoor(archives, seed, diff, level)?.0,
            };
            let rooms = border.plan_rooms(archives)?;
            let stage = border.room_tile_stage(&rooms, archives)?;
            Ok(outdoor(name, &border, &rooms.plan.rooms, stage))
        }
        Gen::ForgottenSands => {
            let border = act45::ubers::generate_forgotten_sands(archives, seed, diff)?;
            let rooms = border.plan_rooms(archives)?;
            let stage = border.room_tile_stage(&rooms, archives)?;
            Ok(outdoor(name, &border, &rooms.plan.rooms, stage))
        }
        Gen::RiverOfFlame => {
            let (border, rooms, stage) = generate_river_of_flame_stage(archives, seed, diff)?;
            Ok(outdoor(name, &border, &rooms.plan.rooms, stage))
        }
        Gen::Act5Preset => {
            let (border, rooms, stage) = act45::act5::generate_act5_preset_stage(archives, seed, diff, level)?;
            Ok(outdoor(name, &border, &rooms.plan.rooms, stage))
        }
        Gen::Indoor => {
            let maze = generate_indoor_level_cached(archives, maze_cache, seed, usize::from(diff), level)?;
            let stage = maze_tile_stage_cached(&maze, archives, maze_cache)?;
            let (origin, size) = (maze.origin(), maze.size());
            Ok(Built {
                generator: name,
                rect: [origin[0], origin[1], size[0], size[1]],
                vis: maze.vis,
                stage,
                presets: maze.room_presets().map(Some).collect(),
            })
        }
        Gen::Town | Gen::NoGenerator => Err(io::Error::new(io::ErrorKind::Unsupported, format!("no generator for {name}"))),
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RoomOut {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    def: Option<i32>,
    ds1: Option<String>,
    variant: Option<usize>,
    flags: u32,
}

impl RoomOut {
    fn json(&self) -> String {
        let def = self.def.map_or("null".into(), |v| v.to_string());
        let ds1 = self.ds1.as_deref().map_or("null".into(), json_str);
        let variant = self.variant.map_or("null".into(), |v| v.to_string());
        format!(
            "{{\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"flags\":{},\"preset_def\":{def},\"ds1\":{ds1},\"variant\":{variant}}}",
            self.x, self.y, self.w, self.h, self.flags
        )
    }
}

fn warp_dest(flags: u32, vis: &[i32; 8]) -> i32 {
    (0..8).find(|&k| flags & (0x10 << k) != 0 && vis[k] != -1).map_or(-1, |k| vis[k])
}

struct Collision {
    walk_hash: String,
    raw_hash: String,
    walkable: usize,
    cells: usize,
}

fn collision(built: &Built) -> Collision {
    let [rx, ry, rw, rh] = built.rect;
    let (width, height) = ((rw * 5).max(0) as usize, (rh * 5).max(0) as usize);
    let mut walk = vec![NO_ROOM; width * height];
    let mut raw = vec![0xffff_u16; width * height];
    for room in &built.stage.rooms {
        let Some(active) = &room.active else { continue };
        let room_width = (room.size[0] * 5) as usize;
        for (index, &cell) in active.cells.iter().enumerate() {
            let sx = room.origin[0] * 5 + (index % room_width) as i32 - rx * 5;
            let sy = room.origin[1] * 5 + (index / room_width) as i32 - ry * 5;
            if sx < 0 || sy < 0 || sx as usize >= width || sy as usize >= height {
                continue;
            }
            let at = sy as usize * width + sx as usize;
            walk[at] = u8::from(cell & WALK_BLOCK_MASK != 0);
            raw[at] = cell;
        }
    }
    let (mut walk_hash, mut raw_hash) = (Fnv1a64::new(), Fnv1a64::new());
    walk_hash.update(&walk);
    for cell in &raw {
        raw_hash.update(&cell.to_le_bytes());
    }
    Collision {
        walk_hash: walk_hash.hex(),
        raw_hash: raw_hash.hex(),
        walkable: walk.iter().filter(|&&cell| cell == 0).count(),
        cells: walk.len(),
    }
}

fn snapshot(archives: &mut DataSource, mut built: Built, level: i32, seed: u32, diff: u8, drlg_type: i32) -> io::Result<String> {
    if built.presets.len() != built.stage.rooms.len() {
        return Err(io::Error::other(format!(
            "{} preset entries for {} stage rooms",
            built.presets.len(),
            built.stage.rooms.len()
        )));
    }
    for room in 0..built.stage.rooms.len() {
        built.stage.activate_with(room, &mut NoLinks)?;
    }
    let mut names: HashMap<(i32, usize), String> = HashMap::new();
    let mut rooms = Vec::with_capacity(built.presets.len());
    let mut warps = Vec::new();
    for (room, preset) in built.stage.rooms.iter().zip(&built.presets) {
        let (def, ds1, variant) = match *preset {
            Some((def, slot)) => {
                let name = match names.get(&(def, slot)) {
                    Some(name) => name.clone(),
                    None => {
                        let name = preset_ds1_name(archives, def, slot)?;
                        names.insert((def, slot), name.clone());
                        name
                    }
                };
                (Some(def), Some(name), Some(slot))
            }
            None => (None, None, None),
        };
        rooms.push(RoomOut {
            x: room.origin[0],
            y: room.origin[1],
            w: room.size[0],
            h: room.size[1],
            def,
            ds1,
            variant,
            flags: room.flags,
        });
        if let Some([x, y]) = room.warp_point() {
            warps.push((x, y, warp_dest(room.flags, &built.vis)));
        }
    }
    rooms.sort();
    warps.sort();
    let hashes = collision(&built);
    let rooms_json: Vec<String> = rooms.iter().map(RoomOut::json).collect();
    let warps_json: Vec<String> = warps.iter().map(|(x, y, dest)| format!("{{\"x\":{x},\"y\":{y},\"dest\":{dest}}}")).collect();
    let [x, y, w, h] = built.rect;
    Ok(format!(
        "{{\"level\":{level},\"seed\":{seed},\"diff\":{diff},\"status\":\"ok\",\"rect\":[{x},{y},{w},{h}],\"drlg_type\":{drlg_type},\
         \"rooms\":[{}],\"warps\":[{}],\"collision_fnv1a64\":\"{}\",\"x_walkable\":{},\"x_cells\":{},\
         \"x_collision_raw_fnv1a64\":\"{}\",\"x_generator\":{}}}",
        rooms_json.join(","),
        warps_json.join(","),
        hashes.walk_hash,
        hashes.walkable,
        hashes.cells,
        hashes.raw_hash,
        json_str(built.generator),
    ))
}

fn failure_line(level: i32, seed: u32, diff: u8, status: &str, error: &str) -> String {
    let error = error.lines().collect::<Vec<_>>().join(" | ");
    format!("{{\"level\":{level},\"seed\":{seed},\"diff\":{diff},\"status\":\"{status}\",\"error\":{}}}", json_str(&error))
}

fn level_types(archives: &mut DataSource) -> io::Result<Vec<i32>> {
    let table = read_table(archives, LEVEL_DEFS_MEMBER)?;
    let (_, rows) = table_records(&table.bytes, "leveldefs.bin", LEVEL_DEF_RECORD_SIZE)?;
    Ok(rows
        .chunks_exact(LEVEL_DEF_RECORD_SIZE)
        .map(|row| i32::from_le_bytes(row[LEVEL_DEF_DRLG_TYPE_OFFSET..LEVEL_DEF_DRLG_TYPE_OFFSET + 4].try_into().expect("four bytes")))
        .collect())
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

struct Out(io::BufWriter<io::Stdout>);

impl Out {
    fn line(&mut self, text: &str) -> Result<(), String> {
        writeln!(self.0, "{text}").and_then(|()| self.0.flush()).map_err(|error| {
            if error.kind() == io::ErrorKind::BrokenPipe {
                std::process::exit(0);
            }
            format!("cannot write stdout: {error}")
        })
    }
}

fn run() -> Result<(), String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(&argv).map_err(|error| format!("usage: drlg_snapshot [--game-dir DIR] [--mods-dir DIR] [--levels list|all|1,2,3] [--seeds A..B] [--diff A..B]\n{error}"))?;
    let first_path = |var: &str| std::env::var_os(var).and_then(|value| std::env::split_paths(&value).next());
    let game_dir = args
        .game_dir
        .clone()
        .or_else(|| first_path("D2_SERVER_TEST_DATA_D2R"))
        .ok_or("no game dir: pass --game-dir or set D2_SERVER_TEST_DATA_D2R")?;
    let mods_dir = args.mods_dir.clone().or_else(|| first_path("D2R_MOD_DIR"));
    let profile = match (args.profile, &mods_dir) {
        (Some(profile), _) => profile,
        (None, Some(dir)) => std::fs::read_to_string(dir.join("mod.toml")).ok().and_then(|text| mod_toml_profile(&text)).unwrap_or_default(),
        (None, None) => DataProfile::default(),
    };
    let _overlays = mods_dir.as_deref().map(mount_overlays).transpose()?;
    let mut archives = DataRoot::native_d2r(&game_dir)
        .with_data_profile(profile)
        .map_err(|error| error.to_string())?
        .with_mod_dir(mods_dir)
        .open(true)
        .map_err(|error| format!("cannot open game data: {error}"))?;
    let types = level_types(&mut archives).map_err(|error| format!("cannot read leveldefs.bin: {error}"))?;
    let levels: Vec<i32> = match &args.levels {
        LevelSel::List | LevelSel::All => (1..types.len() as i32).collect(),
        LevelSel::Ids(ids) => ids.clone(),
    };
    let mut out = Out(io::BufWriter::new(io::stdout()));
    if args.levels == LevelSel::List {
        for level in levels {
            let drlg_type = types[level as usize];
            out.line(&format!("{{\"level\":{level},\"drlg_type\":{drlg_type},\"generator\":{}}}", json_str(classify(level, drlg_type).name())))?;
        }
        return Ok(());
    }
    let mut maze_cache = MazeStageCache::new(&mut archives).map_err(|error| format!("cannot read maze tables: {error}"))?;
    for level in levels {
        let Some(&drlg_type) = usize::try_from(level).ok().and_then(|index| types.get(index)) else {
            for seed in args.seeds.0..=args.seeds.1 {
                for diff in args.diffs.0..=args.diffs.1 {
                    out.line(&failure_line(level, seed, diff, "error", "level is not in leveldefs.bin"))?;
                }
            }
            continue;
        };
        let kind = classify(level, drlg_type);
        for seed in args.seeds.0..=args.seeds.1 {
            for diff in args.diffs.0..=args.diffs.1 {
                let line = match kind {
                    Gen::Town => failure_line(level, seed, diff, "skipped", "town level, not generated by the level generators"),
                    Gen::NoGenerator => failure_line(level, seed, diff, "skipped", &format!("DrlgType {drlg_type} has no generator")),
                    _ => {
                        let result = catch_unwind(AssertUnwindSafe(|| {
                            let built = generate(&mut archives, &mut maze_cache, kind, level, seed, diff)?;
                            snapshot(&mut archives, built, level, seed, diff, drlg_type)
                        }));
                        match result {
                            Ok(Ok(line)) => line,
                            Ok(Err(error)) => failure_line(level, seed, diff, "error", &error.to_string()),
                            Err(payload) => failure_line(level, seed, diff, "error", &format!("panic: {}", panic_text(&*payload))),
                        }
                    }
                };
                out.line(&line)?;
            }
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn json_escapes_quotes_backslashes_and_controls() {
        assert_eq!(json_str("a\"b\\c\n\t\u{1}é"), "\"a\\\"b\\\\c\\n\\t\\u0001é\"");
        assert_eq!(json_str(""), "\"\"");
    }

    #[test]
    fn fnv1a64_matches_the_reference_vectors() {
        let hash = |bytes: &[u8]| {
            let mut h = Fnv1a64::new();
            h.update(bytes);
            h.hex()
        };
        assert_eq!(hash(b""), "cbf29ce484222325");
        assert_eq!(hash(b"a"), "af63dc4c8601ec8c");
        assert_eq!(hash(b"foobar"), "85944171f73967e8");
    }

    #[test]
    fn rooms_sort_by_position_then_preset_with_null_first() {
        let room = |x, def: Option<i32>, ds1: Option<&str>, variant| RoomOut {
            x,
            y: 0,
            w: 8,
            h: 8,
            def,
            ds1: ds1.map(str::to_owned),
            variant,
            flags: 0,
        };
        let mut rooms = vec![
            room(8, None, None, None),
            room(0, Some(2), Some("b"), Some(0)),
            room(0, Some(1), Some("z"), Some(1)),
            room(0, None, None, None),
            room(0, Some(1), Some("a"), Some(1)),
        ];
        rooms.sort();
        let order: Vec<_> = rooms.iter().map(|r| (r.x, r.def, r.ds1.clone())).collect();
        assert_eq!(
            order,
            [(0, None, None), (0, Some(1), Some("a".into())), (0, Some(1), Some("z".into())), (0, Some(2), Some("b".into())), (8, None, None)]
        );
        assert_eq!(rooms[1].json(), "{\"x\":0,\"y\":0,\"w\":8,\"h\":8,\"flags\":0,\"preset_def\":1,\"ds1\":\"a\",\"variant\":1}");
    }

    #[test]
    fn warp_destination_is_the_lowest_linked_slot() {
        let vis = [-1, 7, -1, 9, -1, -1, -1, -1];
        assert_eq!(warp_dest(0x10 | 0x20 | 0x80, &vis), 7);
        assert_eq!(warp_dest(0x10 | 0x80, &vis), 9);
        assert_eq!(warp_dest(0x30000, &vis), -1);
    }

    #[test]
    fn cli_parses_ranges_lists_and_defaults() {
        let args = parse_args(&strings(&["--levels", "2,0x08,10..12", "--seeds=3..5", "--diff", "1"])).unwrap();
        assert_eq!(args.levels, LevelSel::Ids(vec![2, 8, 10, 11, 12]));
        assert_eq!((args.seeds, args.diffs), ((3, 5), (1, 1)));
        let defaults = parse_args(&[]).unwrap();
        assert_eq!((defaults.levels, defaults.seeds, defaults.diffs), (LevelSel::All, (1, 1), (0, 0)));
        assert_eq!(parse_args(&strings(&["--levels", "list"])).unwrap().levels, LevelSel::List);
    }

    #[test]
    fn data_profile_comes_from_the_flag_or_mod_toml() {
        assert_eq!(parse_args(&strings(&["--data-profile", "d2r34-extended"])).unwrap().profile, Some(DataProfile::D2r34Extended));
        assert!(parse_args(&strings(&["--data-profile", "legacy-114d"])).is_err());
        assert_eq!(mod_toml_profile("id = \"x\"\ndata_profile = \"d2r34-extended\"\n"), Some(DataProfile::D2r34Extended));
        assert_eq!(mod_toml_profile("id = \"x\"\n"), None);
    }

    #[test]
    fn cli_rejects_bad_input() {
        for bad in [
            &["--diff", "3"][..],
            &["--seeds", "5..2"],
            &["--levels", ""],
            &["--seeds", "-1"],
            &["--bogus"],
            &["--game-dir"],
        ] {
            assert!(parse_args(&strings(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn levels_classify_by_act_then_drlg_type() {
        assert_eq!(classify(1, 3), Gen::Town);
        assert_eq!(classify(2, 3), Gen::Act1Outdoor);
        assert_eq!(classify(0x08, 1), Gen::Indoor);
        assert_eq!(classify(0x6b, 1), Gen::RiverOfFlame);
        assert_eq!(classify(0x300, 3), Gen::NoGenerator);
        assert_eq!(classify(0x300, 2), Gen::Indoor);
    }

    #[test]
    fn failure_lines_are_one_line_json() {
        assert_eq!(
            failure_line(3, 1, 0, "error", "a\nb \"c\""),
            "{\"level\":3,\"seed\":1,\"diff\":0,\"status\":\"error\",\"error\":\"a | b \\\"c\\\"\"}"
        );
    }
}
