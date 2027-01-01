//! The string tables: string keys resolved to the 16-bit string ids the compiled tables and
//! messages carry.
//!
//! Native D2R keys use the IDs in the JSON string files. Classic layouts search three tables:
//! the patch table first (its index plus 10000), then the expansion
//! table (its index plus 20000), then the base table. An empty or unknown key resolves to 0.
//!
//! Native layouts also layer the mod files `data/local/lng/strings/<namespace>/<file>.json` over them, in the engine's order.

mod native;

use std::cell::OnceCell;
use std::collections::HashMap;

use serde::Deserialize;

use super::{ArchiveError, DataSource, MemberStore};

/// String keys for a single data source, shared by table and live record readers.
pub struct StringIds(Ids);

enum Ids {
    Classic([Option<Vec<u8>>; 3]),
    Native(native::Keys),
    Layered(Layered),
    NativeWithClassicFallback {
        native: Box<Ids>,
        classic: [Option<Vec<u8>>; 3],
    },
}

/// Native keys with the entries of the namespaced string files laid over them.
struct Layered {
    base: native::Keys,
    /// Key to (numeric ID, member that supplied it): the last file in [`namespaced_members`] order wins.
    extra: HashMap<Vec<u8>, (u32, String)>,
}

impl Layered {
    fn resolve(&self, key: &[u8]) -> Result<u16, ArchiveError> {
        let Some((id, member)) = self.extra.get(key) else { return self.base.resolve(key) };
        u16::try_from(*id).map_err(|_| ArchiveError::FieldWidth {
            member: member.clone(),
            cells: vec![format!("string key {:?} has ID {id}, exceeding 16 bits", String::from_utf8_lossy(key))],
        })
    }
}

/// The native string folder below which each namespace has its own folder.
const NAMESPACED_FOLDER: &str = "data/local/lng/strings";

/// A namespaced entry: its `id` is optional, as an entry without one changes a text but never an ID.
#[derive(Deserialize)]
struct NamespacedEntry {
    #[serde(rename = "Key")]
    key: String,
    #[serde(default)]
    id: Option<u32>,
}

impl StringIds {
    pub(super) fn classic(mut read: impl FnMut(&str) -> Result<Option<Vec<u8>>, ArchiveError>) -> Result<Self, ArchiveError> {
        let [base, expansion, patch] = STRING_MEMBERS;
        Ok(Self(Ids::Classic([read(base)?, read(expansion)?, read(patch)?])))
    }

    /// Live readers historically treat an unreadable classic string table as absent.
    pub fn for_game(source: &mut DataSource) -> Result<Self, ArchiveError> {
        if source.data_profile().is_d2r_schema() {
            return source.load_strings();
        }
        Self::classic(|member| Ok(source.read(member).ok().flatten().map(|found| found.bytes)))
    }

    /// Resolve a key for a 16-bit record or message field.
    pub fn resolve(&self, key: &[u8]) -> Result<u16, ArchiveError> {
        if key.is_empty() {
            return Ok(0);
        }
        match &self.0 {
            Ids::Classic(files) => {
                let tables = files.each_ref().map(|file| file.as_deref().and_then(StringTable::new));
                Ok(lookup_string(&tables, key))
            }
            Ids::Native(keys) => keys.resolve(key),
            Ids::Layered(layered) => layered.resolve(key),
            Ids::NativeWithClassicFallback { native, classic } => {
                let id = match native.as_ref() {
                    Ids::Native(keys) => keys.resolve(key)?,
                    Ids::Layered(layered) => layered.resolve(key)?,
                    _ => 0,
                };
                if id != 0 {
                    return Ok(id);
                }
                let tables = classic.each_ref().map(|file| file.as_deref().and_then(StringTable::new));
                Ok(lookup_string(&tables, key))
            }
        }
    }

    /// Lay the namespaced files over native keys: a later file wins, and in one file the first entry of a key.
    pub(super) fn layer_namespaced(self, source: &mut DataSource) -> Result<Self, ArchiveError> {
        let Ids::Native(base) = self.0 else { return Ok(self) };
        let members = namespaced_members(source)?;
        let mut extra = HashMap::new();
        for member in members {
            let Some(bytes) = read_member(source, &member)? else { continue };
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            let entries: Vec<NamespacedEntry> = serde_json::from_slice(bytes).map_err(|error| ArchiveError::Layout {
                member: member.clone(),
                problems: vec![error.to_string()],
            })?;
            let mut file = HashMap::new();
            for entry in entries {
                if let Some(id) = entry.id {
                    file.entry(entry.key.into_bytes()).or_insert(id);
                }
            }
            extra.extend(file.into_iter().map(|(key, id)| (key, (id, member.clone()))));
        }
        if extra.is_empty() {
            return Ok(Self(Ids::Native(base)));
        }
        Ok(Self(Ids::Layered(Layered { base, extra })))
    }

    pub(super) fn with_classic_fallback(self, source: &mut DataSource) -> Result<Self, ArchiveError> {
        let [base, expansion, patch] = STRING_MEMBERS;
        let classic = [
            source.read(base)?.map(|found| found.bytes),
            source.read(expansion)?.map(|found| found.bytes),
            source.read(patch)?.map(|found| found.bytes),
        ];
        Ok(Self(Ids::NativeWithClassicFallback {
            native: Box::new(self.0),
            classic,
        }))
    }

    /// The compiler accepts an infallible callback. Discard its output if any referenced ID
    /// was too wide, preserving the first offending key and its full ID.
    pub fn with_lookup<T>(&self, compile: impl FnOnce(&dyn Fn(&[u8]) -> u16) -> T) -> Result<T, ArchiveError> {
        let failure = OnceCell::new();
        let result = compile(&|key| {
            self.resolve(key).unwrap_or_else(|error| {
                failure.get_or_init(|| error);
                0
            })
        });
        match failure.into_inner() {
            Some(error) => Err(error),
            None => Ok(result),
        }
    }
}

/// Read a string member: a mounted overlay first, then the override directory, then the installed storage.
pub(super) fn read_member(source: &mut DataSource, member: &str) -> Result<Option<Vec<u8>>, ArchiveError> {
    if let Some(index) = &source.overlays && index.files.contains_key(&super::asset_key(member)?) {
        return Ok(source.read(member)?.map(|found| found.bytes));
    }
    if let Some(mods) = source.mods.as_mut()
        && let Some(found) = mods.read(member)?
    {
        return Ok(Some(found.bytes));
    }
    Ok(source.read(member)?.map(|found| found.bytes))
}

/// Overlay and override-directory files `data/local/lng/strings/<namespace>/<file>.json`, sorted by lower-case path; storage is never listed.
fn namespaced_members(source: &mut DataSource) -> Result<Vec<String>, ArchiveError> {
    let folder = format!("{NAMESPACED_FOLDER}/");
    let mut names: Vec<String> = source.overlays.as_ref().map_or_else(Vec::new, |index| {
        index.files.range(folder.clone()..).take_while(|(key, _)| key.starts_with(&folder)).map(|(key, _)| key.clone()).collect()
    });
    if let Some(mods) = source.mods.as_mut() {
        names.extend(mods.list(&folder)?);
    }
    let mut members: Vec<String> = names
        .iter()
        .filter_map(|name| super::asset_key(name).ok())
        .filter(|name| {
            let Some(rest) = name.strip_prefix(&folder) else { return false };
            let mut parts = rest.split('/');
            matches!((parts.next(), parts.next(), parts.next()), (Some(ns), Some(file), None)
                if !ns.is_empty() && file.len() > 5 && file.ends_with(".json"))
        })
        .collect();
    members.sort_unstable();
    members.dedup();
    Ok(members)
}

/// The English string tables: base, expansion and patch.
pub const STRING_MEMBERS: [&str; 3] = [
    r"data\local\lng\eng\string.tbl",
    r"data\local\lng\eng\expansionstring.tbl",
    r"data\local\lng\eng\patchstring.tbl",
];

/// One string table, searched by key through its hash nodes.
pub struct StringTable<'a>(&'a [u8]);

impl<'a> StringTable<'a> {
    /// `None` when the 21-byte header does not fit.
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        (bytes.len() >= 21).then_some(Self(bytes))
    }

    fn u16_at(&self, at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.0.get(at..at + 2)?.try_into().ok()?))
    }

    fn u32_at(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.0.get(at..at + 4)?.try_into().ok()?))
    }

    /// The index of `key` in this table, or 0xFFFF.
    pub fn find(&self, key: &[u8]) -> u16 {
        let (Some(index_count), Some(nodes), Some(tries)) = (self.u16_at(2), self.u32_at(4), self.u32_at(0x0D)) else {
            return 0xFFFF;
        };
        if nodes == 0 {
            return 0xFFFF;
        }
        let slots = 21 + usize::from(index_count) * 2;
        let mut slot = hash_string(key, nodes);
        for _ in 0..tries {
            let at = slots + slot as usize * 17;
            if self.0.get(at) == Some(&1) {
                let key_at = self.u32_at(at + 7).unwrap_or(u32::MAX) as usize;
                if self.0.get(key_at..).is_some_and(|k| k.split(|&b| b == 0).next() == Some(key)) {
                    return self.u16_at(at + 1).unwrap_or(0xFFFF);
                }
            }
            slot = (slot + 1) % nodes;
        }
        0xFFFF
    }
}

/// The hash slot of `key`: a running shift-and-add over its signed bytes, folded to 28 bits.
pub fn hash_string(key: &[u8], buckets: u32) -> u32 {
    let mut hash: u32 = 0;
    for &b in key {
        hash = (hash << 4).wrapping_add(b as i8 as i32 as u32);
        let high = hash & 0xF000_0000;
        if high != 0 {
            hash = ((high >> 0x18) ^ hash) & 0x0FFF_FFFF;
        }
    }
    hash % buckets
}

/// The string id of `key` in the `[base, expansion, patch]` tables.
pub fn lookup_string(tables: &[Option<StringTable<'_>>; 3], key: &[u8]) -> u16 {
    if key.is_empty() {
        return 0;
    }
    if let Some(patch) = &tables[2] {
        let id = patch.find(key);
        if id != 0xFFFF {
            return id.wrapping_add(10000);
        }
    }
    if let Some(expansion) = &tables[1] {
        let id = expansion.find(key);
        if id != 0xFFFF {
            return id.wrapping_add(20000);
        }
    }
    match &tables[0] {
        Some(base) => match base.find(key) {
            0xFFFF => 0,
            id => id,
        },
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::data_source::{AssetOverlays, DataRoot};

    const SAMPLE: &str = "data/local/lng/strings/sample_mod";

    fn write(root: &Path, member: &str, bytes: &[u8]) {
        let path = root.join(member);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn retail() -> tempfile::TempDir {
        let tree = tempfile::tempdir().unwrap();
        write(tree.path(), "data/global/dataversionbuild.txt", b"95032");
        let runes = r#"[{"Key":"Runeword1","id":5},{"Key":"keep","id":6},{"Key":"retail_only","id":7}]"#;
        write(tree.path(), "data/local/lng/strings/item-runes.json", runes.as_bytes());
        write(tree.path(), "data/local/lng/strings/metadata/audio.json", br#"[{"Name":"not a string table"}]"#);
        tree
    }

    fn ids(source: &mut DataSource, keys: &[&str]) -> Vec<u16> {
        let ids = source.load_strings().unwrap();
        keys.iter().map(|key| ids.resolve(key.as_bytes()).unwrap()).collect()
    }

    fn mount(source: &mut DataSource, package: &Path, toml: &str) {
        let manifest = d2_mod::ModManifest::parse_toml(toml).unwrap();
        source.overlays = AssetOverlays::mount(&[(package, manifest)]).unwrap();
    }

    #[test]
    fn retail_only_keys_are_unchanged_and_top_level_files_are_not_namespaced() {
        let tree = retail();
        write(tree.path(), "data/local/lng/strings/loose.json", br#"[{"Key":"Runeword1","id":99}]"#);
        let mut source = DataRoot::native_d2r(tree.path()).open(true).unwrap();
        assert!(namespaced_members(&mut source).unwrap().is_empty());
        assert!(matches!(source.load_strings().unwrap().0, Ids::Native(_)));
        assert_eq!(ids(&mut source, &["Runeword1", "keep", "absent"]), [5, 6, 0]);
    }

    #[test]
    fn namespaced_override_directory_files_merge_in_path_order_over_retail() {
        let tree = retail();
        let mods = tempfile::tempdir().unwrap();
        write(mods.path(), &format!("{SAMPLE}/a.json"), b"\xef\xbb\xbf[\r\n{\"Key\":\"Runeword1\",\"id\":100,\"enUS\":\"A\"},\
            {\"Key\":\"Runeword1\",\"id\":101},{\"Key\":\"only_a\",\"id\":102},{\"Key\":\"keep\",\"enUS\":\"text only\"}]");
        write(mods.path(), &format!("{SAMPLE}/z_overrides.json"), br#"[{"Key":"Runeword1","id":200},{"Key":"only_z","id":201}]"#);
        write(mods.path(), &format!("{SAMPLE}/Mid.JSON"), br#"[{"Key":"only_a","id":150},{"Key":"mid","id":151}]"#);
        write(mods.path(), &format!("{SAMPLE}/notes.txt"), br#"[{"Key":"txt","id":1}]"#);
        write(mods.path(), &format!("{SAMPLE}/deeper/x.json"), br#"[{"Key":"deep","id":2}]"#);
        write(mods.path(), "data/local/lng/strings/top.json", br#"[{"Key":"top","id":3}]"#);
        let mut source = DataRoot::native_d2r(tree.path()).open(true).unwrap().with_mod_dir(mods.path()).unwrap();
        assert_eq!(
            namespaced_members(&mut source).unwrap(),
            [format!("{SAMPLE}/a.json"), format!("{SAMPLE}/mid.json"), format!("{SAMPLE}/z_overrides.json")]
        );
        let keys = ["Runeword1", "keep", "retail_only", "only_a", "only_z", "mid", "txt", "deep", "top"];
        assert_eq!(ids(&mut source, &keys), [200, 6, 7, 150, 201, 151, 0, 0, 0]);
    }

    #[test]
    fn stacked_overlays_resolve_a_shared_path_by_priority_and_distinct_paths_by_name() {
        let tree = retail();
        let package = tempfile::tempdir().unwrap();
        let low = "low/data/local/lng/strings";
        let high = "high/data/local/lng/strings";
        write(package.path(), &format!("{low}/sample_mod/shared.json"), br#"[{"Key":"Runeword1","id":10},{"Key":"low_only","id":11}]"#);
        write(package.path(), &format!("{high}/sample_mod/shared.json"), br#"[{"Key":"Runeword1","id":20}]"#);
        write(package.path(), &format!("{low}/custom_pack/zz.json"), br#"[{"Key":"Runeword1","id":30},{"Key":"pack","id":31}]"#);
        write(package.path(), &format!("{high}/custom_pack/aa.json"), br#"[{"Key":"Runeword1","id":40}]"#);
        let toml = "id='test'\nname='Test'\n[[asset_overlays]]\ndir='high'\npriority=5\n[[asset_overlays]]\ndir='low'\n";
        let mut source = DataRoot::native_d2r(tree.path()).open(true).unwrap();
        mount(&mut source, package.path(), toml);
        let members = namespaced_members(&mut source).unwrap();
        assert_eq!(members, [
            "data/local/lng/strings/custom_pack/aa.json",
            "data/local/lng/strings/custom_pack/zz.json",
            "data/local/lng/strings/sample_mod/shared.json",
        ]);
        // shared.json comes from the high overlay and sorts last, so it beats zz.json and aa.json.
        assert_eq!(ids(&mut source, &["Runeword1", "pack", "low_only", "keep"]), [20, 31, 0, 6]);
    }

    #[test]
    fn namespaced_files_check_width_and_reject_malformed_json() {
        let tree = retail();
        let mods = tempfile::tempdir().unwrap();
        write(mods.path(), &format!("{SAMPLE}/wide.json"), br#"[{"Key":"wide","id":251780},{"Key":"ok","id":4}]"#);
        let mut source = DataRoot::native_d2r(tree.path()).open(true).unwrap().with_mod_dir(mods.path()).unwrap();
        let strings = source.load_strings().unwrap();
        assert_eq!(strings.resolve(b"ok").unwrap(), 4);
        let error = strings.resolve(b"wide").unwrap_err().to_string();
        assert!(error.contains("wide.json") && error.contains("251780"), "{error}");
        for bad in ["{}", r#"[{"id":2}]"#, r#"[{"Key":"x","id":-1}]"#, "[1,]"] {
            write(mods.path(), &format!("{SAMPLE}/wide.json"), bad.as_bytes());
            let mut source = DataRoot::native_d2r(tree.path()).open(true).unwrap().with_mod_dir(mods.path()).unwrap();
            assert!(matches!(source.load_strings(), Err(ArchiveError::Layout { member, .. }) if member.ends_with("sample_mod/wide.json")));
        }
    }

    /// Live parity with the engine order; needs `D2_SERVER_TEST_DATA_D2R` and `D2R_MOD_DIR` (or `D2_SERVER_EXTENDED_MOD_DIR`).
    #[test]
    #[ignore = "needs an installed game and an exported package"]
    fn live_package_namespaced_files_match_the_engine_order() {
        let package = ["D2R_MOD_DIR", "D2_SERVER_EXTENDED_MOD_DIR"].iter().find_map(std::env::var_os).expect("package directory");
        let package = Path::new(&package);
        let install = std::env::split_paths(&std::env::var_os("D2_SERVER_TEST_DATA_D2R").expect("game directory")).next().unwrap();
        let mut expected = Vec::new();
        let base = package.join(NAMESPACED_FOLDER);
        for namespace in fs::read_dir(&base).unwrap().map(|entry| entry.unwrap().path()).filter(|path| path.is_dir()) {
            for file in fs::read_dir(&namespace).unwrap().map(|entry| entry.unwrap().path()) {
                let name = file.file_name().unwrap().to_string_lossy().to_ascii_lowercase();
                if name.ends_with(".json") {
                    expected.push(format!("{}/{}/{name}", NAMESPACED_FOLDER, namespace.file_name().unwrap().to_string_lossy().to_ascii_lowercase()));
                }
            }
        }
        expected.sort();
        assert!(!expected.is_empty(), "the package has no namespaced string files");
        let mut source = DataSource::open_native_d2r(&install).unwrap();
        let plain = ids(&mut source, &["merca239", "BloodOathLongDesc"]);
        let manifest = d2_mod::ModManifest::load_from_file(&package.join("mod.toml")).unwrap();
        source.overlays = AssetOverlays::mount(&[(package, manifest)]).unwrap();
        assert_eq!(namespaced_members(&mut source).unwrap(), expected);
        eprintln!("live namespaced files: {expected:?}");
        // The package entries carry no numeric IDs, so every retail key keeps its ID.
        assert_eq!(ids(&mut source, &["merca239", "BloodOathLongDesc"]), plain);
    }
}
