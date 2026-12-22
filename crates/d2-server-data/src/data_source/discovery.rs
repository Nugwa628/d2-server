//! Discover data roots and index mounted loose assets.

use super::{
    ArchiveError, AssetOverlays, BUILD, DataKind, DataRoot, LooseDirectory, OverlayLayer, is_installed_storage,
};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const EXCEL_BASE_PREFIX: &str = "data/global/excel/base/";

impl AssetOverlays {
    pub(crate) fn mount(packages: &[(&Path, d2_mod::ModManifest)]) -> io::Result<Option<Arc<Self>>> {
        let roots = d2_mod::resolve_asset_overlays(packages.iter().map(|(dir, manifest)| (*dir, manifest)))
            .map_err(io::Error::other)?;
        if roots.is_empty() {
            return Ok(None);
        }
        let mut index = Self::default();
        for overlay in roots {
            let package = packages[overlay.mod_order].0.canonicalize()?;
            let root = checked_path(&package, &overlay.dir)?;
            let mut files = BTreeMap::new();
            walk(&root, &overlay.virtual_prefix, &mut Vec::new(), &mut files, true)
                .map_err(io::Error::other)?;
            let root = Arc::new(root);
            let has_base_bank = files.keys().any(|key| key.starts_with(EXCEL_BASE_PREFIX));
            index
                .files
                .extend(files.iter().map(|(key, path)| (key.clone(), (root.clone(), path.clone()))));
            index.layers.push(OverlayLayer { root, files, has_base_bank });
        }
        index.has_legacy_tables = super::data_tables::source_files().any(|file| {
            index.files.contains_key(&format!("data/global/excel/{file}").to_ascii_lowercase())
        });
        Ok((!index.files.is_empty()).then(|| Arc::new(index)))
    }
}

pub(super) fn checked_path(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let target = path.canonicalize().map_err(|err| {
        io::Error::new(err.kind(), format!("{}: {err}", path.display()))
    })?;
    if !target.starts_with(root) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} escapes {}", path.display(), root.display()),
        ));
    }
    Ok(target)
}

fn walk(
    dir: &Path,
    prefix: &str,
    ancestors: &mut Vec<PathBuf>,
    files: &mut BTreeMap<String, PathBuf>,
    follow_links: bool,
) -> Result<(), ArchiveError> {
    let error = |source| ArchiveError::Directory { path: dir.to_owned(), source };
    if ancestors.iter().any(|path| path == dir) {
        return Err(error(io::Error::new(io::ErrorKind::InvalidData, "directory symlink cycle")));
    }
    ancestors.push(dir.to_owned());
    for entry in fs::read_dir(dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        let path = if follow_links {
            checked_path(&ancestors[0], &entry.path()).map_err(error)?
        } else if entry.file_type().map_err(error)?.is_symlink() {
            continue;
        } else {
            entry.path()
        };
        let name = entry.file_name().into_string().map_err(|_| {
            error(io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 asset name"))
        })?;
        let key = super::asset_key(&format!("{prefix}/{name}"))?;
        let metadata = fs::metadata(&path).map_err(error)?;
        if metadata.is_dir() {
            walk(&path, &key, ancestors, files, follow_links)?;
        } else if metadata.is_file() && let Some(first) = files.insert(key, path.clone()) {
            return Err(ArchiveError::Ambiguous { first, second: path });
        }
    }
    ancestors.pop();
    Ok(())
}

pub(super) fn loose_members(dir: &Path, prefix: &str) -> Result<Vec<String>, ArchiveError> {
    let mut files = BTreeMap::new();
    walk(dir, prefix, &mut Vec::new(), &mut files, false)?;
    Ok(files.into_keys().collect())
}

impl DataRoot {
    /// An explicit path is authoritative, even if it is missing or incomplete.
    pub fn from_options(kind: Option<DataKind>, dir: Option<PathBuf>) -> Result<Self, String> {
        resolve(kind, dir, windows_installs)
    }
}

fn resolve(
    kind: Option<DataKind>,
    dir: Option<PathBuf>,
    candidates: impl FnOnce() -> Vec<PathBuf>,
) -> Result<DataRoot, String> {
    if let Some(dir) = dir {
        if dir.as_os_str().is_empty() {
            return Err("--data-dir requires a nonempty path".into());
        }
        let layout = kind.unwrap_or_else(|| {
            if is_installed_storage(&dir) || has_build_marker(&dir) {
                DataKind::D2r
            } else {
                DataKind::Legacy
            }
        });
        return Ok(DataRoot::new(layout, dir));
    }
    if kind == Some(DataKind::Legacy) {
        return Err("--data legacy requires --data-dir PATH to the classic MPQ archives".into());
    }
    candidates()
        .into_iter()
        .find(|dir| dir.is_absolute() && is_installed_storage(dir) && dir.join("Data/data").is_dir())
        .map(|dir| DataRoot::new(kind.unwrap_or(DataKind::D2r), dir))
        .ok_or_else(|| "No D2R installation found. Use --data-dir PATH for an installation or a complete extraction, or --data legacy --data-dir PATH for classic MPQs.".into())
}

fn has_build_marker(dir: &Path) -> bool {
    if dir.join("data/global/dataversionbuild.txt").is_file() {
        return true;
    }
    // Extractions can preserve mixed-case member names on a case-sensitive filesystem.
    // Use the loose reader's lookup without reading or validating the build during parsing.
    matches!(
        LooseDirectory::open(dir).and_then(|mut files| files.resolve(BUILD)),
        Ok(Some((path, _))) if path.is_file()
    )
}

#[cfg(not(windows))]
fn windows_installs() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(windows)]
fn windows_installs() -> Vec<PathBuf> {
    use std::{env, ffi::OsString, os::windows::ffi::OsStringExt, ptr};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
        RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };

    let key = windows_sys::w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Diablo II Resurrected");
    let mut dirs = Vec::new();
    let mut buf = vec![0u16; 32768];
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY] {
            let mut size = (buf.len() * 2) as u32;
            // SAFETY: Both constant strings are terminated. The writable buffer holds
            // exactly the supplied number of bytes and remains live throughout the call.
            #[allow(unsafe_code)]
            let status = unsafe {
                RegGetValueW(
                    hive, key, windows_sys::w!("InstallLocation"), view | RRF_RT_REG_SZ,
                    ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size,
                )
            };
            if status == 0 && size >= 4 && size % 2 == 0 {
                let value = &buf[..size as usize / 2 - 1];
                dirs.push(PathBuf::from(OsString::from_wide(value)));
            }
        }
    }
    for variable in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(base) = env::var_os(variable) {
            dirs.push(PathBuf::from(base).join("Diablo II Resurrected"));
        }
    }
    dirs.push(PathBuf::from(r"C:\Program Files (x86)\Diablo II Resurrected"));
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, name: &str, bytes: &[u8]) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn package(dir: &Path, id: &str, options: &str) -> PathBuf {
        let root = dir.join(id);
        let text = format!("id = '{id}'\nname = '{id}'\n{options}");
        write(&root, "mod.toml", text.as_bytes());
        root
    }

    #[test]
    fn enabled_packages_overlay_the_source_before_table_hooks() {
        // Process-global hooks and mounts must not change unrelated parallel tests.
        const CHILD: &str = "D2_SERVER_OVERLAY_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env(CHILD, "1")
                .arg("--exact")
                .arg(std::thread::current().name().unwrap())
                .status()
                .unwrap();
            assert!(result.success());
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mods = tmp.path().join("packages");
        let game = tmp.path().join("game");
        let table = "data/global/excel/extra.txt";
        let map = "data/global/tiles/new.ds1";
        let tile = "data/global/tiles/new.dt1";
        let json = "data/local/catalog.json";
        write(&game, "data/global/dataversionbuild.txt", b"95032");
        write(&game, "data/global/tiles/base.ds1", b"base");
        write(&game, json, b"original");
        {
            use stormlib_rs::{AddFileOptions, CreateOptions, MpqArchive};
            let mut mpq = MpqArchive::create(game.join("d2data.mpq"), CreateOptions::default()).unwrap();
            mpq.add_file_from_bytes(json, b"retail", AddFileOptions::default()).unwrap();
        }
        let legacy = DataRoot::legacy(&game);
        assert_eq!(legacy.open(false).unwrap().read(json).unwrap().unwrap().bytes, b"retail");
        let root = DataRoot::native_d2r(&game);
        root.share_reads();
        let mut plain = root.open(true).unwrap();
        assert!(!plain.contains(map).unwrap());
        assert_eq!(plain.read(json).unwrap().unwrap().bytes, b"original");

        let first = package(&mods, "z-first", r#"
load_order = -1
[[asset_overlays]]
dir = "assets"
virtual_prefix = "DATA"
[[asset_overlays]]
dir = "higher"
priority = 10
"#);
        write(&first, "assets/Global/Tiles/New.DS1", b"first");
        write(&first, "assets/global/tiles/new.dt1", b"tile");
        write(&first, "assets/global/excel/extra.txt", b"code\tamount\nrow\t1\n");
        write(&first, "higher/data/local/catalog.json", b"higher");
        let second = package(&mods, "a-second", r#"
[[asset_overlays]]
dir = "assets"
[[asset_overlays]]
dir = "last"
[[raw_overrides]]
virtual_path = "data/extra.json"
file_path = "raw.json"
[[data_patches.tables]]
table = "extra"
key_column = "code"
row_key = "row"
column = "amount"
op = "set"
value = "42"
"#);
        write(&second, "assets/data/extra.json", b"{}");
        write(&second, "raw.json", b"[42]");
        write(&second, "assets/data/global/tiles/new.ds1", b"second");
        write(&second, "assets/data/global/tiles/new.dt1", b"second");
        write(&second, "last/data/global/tiles/new.dt1", b"last");
        write(&second, "last/data/local/catalog.json", b"lower");
        for (id, flag) in [("off", "enabled = false"), ("ui", "client_only = true")] {
            package(&mods, id, &format!("{flag}\n[[asset_overlays]]\ndir = 'missing'"));
        }
        let guard = crate::mods::init_server_mods(Some(&mods), false, None).unwrap().unwrap();
        for mut source in [
            root.open(true).unwrap(),
            DataRoot::native_d2r_base(&game).open(true).unwrap(),
            DataRoot::new(DataKind::D2r, &game).open(true).unwrap(),
            legacy.open(false).unwrap(),
        ] {
            for path in [map, tile, table, json] {
                assert!(source.contains(path).unwrap());
            }
            assert_eq!(source.read(r"\DATA\GLOBAL//TILES\NEW.ds1").unwrap().unwrap().bytes, b"second");
            assert_eq!(source.read(tile).unwrap().unwrap().bytes, b"last");
            assert_eq!(source.read("data/extra.json").unwrap().unwrap().bytes, b"[42]");
            assert!(matches!(source.read_bounded("data/extra.json", 2), Err(ArchiveError::ReadLimit { .. })));
            assert_eq!(source.read(json).unwrap().unwrap().bytes, b"higher");
            assert!(String::from_utf8(source.read(table).unwrap().unwrap().bytes).unwrap().contains("row\t42"));
            assert!(matches!(source.read_bounded(tile, 3), Err(ArchiveError::ReadLimit { .. })));
            assert!(source.read("data/../escape").is_err());
            assert!(source.list_prefix("../data").is_err());
            let mut expected = vec![map, tile];
            if source.kind() != DataKind::Legacy {
                expected.insert(0, "data/global/tiles/base.ds1");
            }
            assert_eq!(source.list_prefix(r"DATA\Global\Tiles\").unwrap(), expected);
        }
        drop(guard);
        let mut reopened = root.open(true).unwrap();
        assert_eq!(reopened.read(json).unwrap().unwrap().bytes, b"original");
        assert!(!reopened.contains(map).unwrap());
        assert_eq!(reopened.list_prefix("data/global/tiles").unwrap(), ["data/global/tiles/base.ds1"]);
    }

    #[test]
    fn overlay_text_supplies_legacy_gameplay_records_without_hooks() {
        use super::super::{DataSource, NoMembers, data_tables};
        let tmp = tempfile::tempdir().unwrap();
        for file in data_tables::source_files() {
            write(tmp.path(), &format!("assets/{file}"), b"*comment\r\nrow\r\n");
        }
        write(tmp.path(), "assets/levels.txt", b"Id\r\n1\r\n2\r\n");
        let manifest = d2_mod::ModManifest::parse_toml(
            "id='test'\nname='Test'\n[[asset_overlays]]\ndir='assets'\nvirtual_prefix='data/global/excel'",
        ).unwrap();
        let mut source = DataSource::from_store(DataKind::Legacy, Box::new(NoMembers));
        source.overlays = AssetOverlays::mount(&[(tmp.path(), manifest)]).unwrap();
        let records = source.read_gameplay("data/global/excel/levels.bin").unwrap().unwrap();
        assert_eq!(&records.bytes[..4], &2u32.to_le_bytes());
    }

    #[test]
    fn overlay_rejects_ambiguous_paths_in_one_root() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "assets/name", b"one");
        if tmp.path().join("assets/NAME").exists() {
            return;
        }
        write(tmp.path(), "assets/NAME", b"two");
        let manifest = d2_mod::ModManifest::parse_toml(
            "id='test'\nname='Test'\n[[asset_overlays]]\ndir='assets'",
        ).unwrap();
        assert!(AssetOverlays::mount(&[(tmp.path(), manifest)]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn overlay_rejects_escaping_links_and_cycles_but_allows_internal_links() {
        use std::os::unix::fs::symlink;

        for (link, target) in [
            ("assets/file", "../outside/file"),
            ("assets/dir", "../outside"),
            ("assets/loop", "."),
            ("assets", "../outside"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("pkg");
            write(&dir, "outside/file", b"outside");
            write(tmp.path(), "outside/file", b"outside");
            fs::create_dir_all(dir.join(link).parent().unwrap()).unwrap();
            symlink(target, dir.join(link)).unwrap();
            let manifest = d2_mod::ModManifest::parse_toml(
                "id='test'\nname='Test'\n[[asset_overlays]]\ndir='assets'",
            ).unwrap();
            assert!(AssetOverlays::mount(&[(&dir, manifest)]).is_err(), "{link}");
        }
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "assets/file", b"inside");
        symlink("file", tmp.path().join("assets/alias")).unwrap();
        let manifest = d2_mod::ModManifest::parse_toml(
            "id='test'\nname='Test'\n[[asset_overlays]]\ndir='assets'",
        ).unwrap();
        let index = AssetOverlays::mount(&[(tmp.path(), manifest)]).unwrap().unwrap();
        assert_eq!(index.read("alias", 6).unwrap().unwrap().bytes, b"inside");
    }

    #[test]
    fn explicit_paths_and_layouts_bypass_discovery() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Game Files");
        let explicit = |kind| resolve(kind, Some(dir.clone()), || panic!("unexpected discovery")).unwrap();
        assert_eq!(explicit(None), DataRoot::legacy(&dir));
        assert_eq!(explicit(Some(DataKind::D2r)).dir, dir);
        fs::create_dir_all(dir.join("data/global")).unwrap();
        fs::write(dir.join("data/global/dataversionbuild.txt"), "93847").unwrap();
        assert_eq!(explicit(None).kind, DataKind::D2r);
        assert_eq!(explicit(Some(DataKind::D2rNative)), DataRoot::native_d2r(&dir));
        assert_eq!(explicit(Some(DataKind::Legacy)).kind, DataKind::Legacy);
        assert!(resolve(Some(DataKind::Legacy), None, || panic!("unexpected discovery")).is_err());
    }

    #[test]
    fn mixed_case_extraction_marker_selects_compatibility_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::create_dir_all(dir.join("Data/Global")).unwrap();
        fs::write(dir.join("Data/Global/DataVersionBuild.txt"), "95032").unwrap();

        let root = DataRoot::from_options(None, Some(dir.to_owned())).unwrap();
        assert_eq!(root.kind, DataKind::D2r);
        assert_eq!(root.open(true).unwrap().data_build().unwrap(), Some(95032));
    }

    #[test]
    fn discovery_skips_stale_entries_and_prefers_the_first_install() {
        let tmp = tempfile::tempdir().unwrap();
        let stale = tmp.path().join("stale");
        let registered = tmp.path().join("custom location");
        let default = tmp.path().join("default");
        for dir in [&stale, &registered, &default] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(".build.info"), "").unwrap();
        }
        assert!(resolve(None, None, || vec![stale.clone()]).unwrap_err().contains("--data-dir"));
        for dir in [&registered, &default] {
            fs::create_dir_all(dir.join("Data/data")).unwrap();
        }
        let dirs = || vec![stale.clone(), registered.clone(), default.clone()];
        assert_eq!(resolve(None, None, dirs).unwrap(), DataRoot::new(DataKind::D2r, &registered));
        assert_eq!(resolve(Some(DataKind::D2rNative), None, dirs).unwrap(), DataRoot::native_d2r(&registered));
        assert_eq!(resolve(Some(DataKind::D2r), None, || vec![stale, default.clone()]).unwrap().dir, default);
        assert_eq!(resolve(None, Some(registered), Vec::new).unwrap().kind, DataKind::D2r);
    }
}
