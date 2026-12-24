//! Every item the installed tables can create, at its lowest and highest rolls, against the save fields.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use super::*;
use crate::{
    DataProfile, GameRules, RuntimeProfile,
    character::native_load::NativeTables,
    data_source::DataSource,
    item::{
        affix::{self, CTX_FORCE_NAMED_ROW, ModList, PINNED_ROLL},
        cube::{input_flag, kind},
        drop::quality,
        generate::{create_item_instance, drop_context},
        serialize::{action, item_message_oversized, item_unit_packet},
        socket::roll_runeword,
        tables::{Property, item_type},
    },
    ruleset::classic_113c::uber_tests::{open_package, profile},
};
use d2_items::item_codec::grouped;
use d2_tables::TxtSaveTables;

const QUANTITY_BITS: u32 = 9;

fn installed(mut source: DataSource, rules: RuntimeProfile) -> (Arc<LootData>, NativeTables) {
    let native = NativeTables::read(&mut source).expect("read the save tables");
    (Arc::new(LootData::load(&mut source).expect("load the item tables").with_runtime_profile(rules)), native)
}

fn package() -> Option<(Arc<LootData>, NativeTables)> {
    Some(installed(open_package()?, profile()))
}

fn retail() -> Option<(Arc<LootData>, NativeTables)> {
    let game = std::env::var_os("D2_SERVER_TEST_DATA_D2R")?;
    let source = crate::data_source::DataRoot::native_d2r(std::path::PathBuf::from(game)).open(true).expect("open the install");
    Some(installed(source, RuntimeProfile::new(DataProfile::D2r34Vanilla, GameRules::default())))
}

fn pinned<T>(high: bool, make: impl FnOnce() -> T) -> T {
    PINNED_ROLL.set(Some(high));
    let made = make();
    PINNED_ROLL.set(None);
    made
}

/// The unsigned field a stored stat value lands in, computed without the code under test.
fn overflows(list: &ModList, tables: &ItemTables) -> Vec<(u32, u32, i32, i64, i64)> {
    let mut followers = BTreeSet::<u32>::new();
    let mut out = Vec::new();
    for &(key, value) in &list.stats {
        let (id, param) = (key >> 16, key & 0xffff);
        let save = tables.stat_save[id as usize];
        if save.save_bits == 0 || save.save_bits >= 32 {
            continue;
        }
        let shift = if param == 0 && followers.contains(&id) { 0 } else { save.val_shift & 31 };
        followers.extend(grouped(id));
        let stored = i64::from(value >> shift);
        let low = -i64::from(save.save_add);
        let high = (1i64 << save.save_bits) - 1 + low;
        let wide = param != 0 && (save.save_param_bits <= 0 || i64::from(param) >> save.save_param_bits != 0);
        if !(low..=high).contains(&stored) || wide || (value >> shift) << shift != value {
            out.push((id, param, value, low, high));
        }
    }
    out
}

/// The model fields the written record does not return.
fn lost_fields(item: &d2_items::item_codec::Item, read: &d2_items::item_codec::Item) -> String {
    let (before, after) = (format!("{item:#?}"), format!("{read:#?}"));
    before.lines().zip(after.lines()).filter(|(a, b)| a != b).take(1).map(|(a, b)| format!("{} -> {}", a.trim(), b.trim())).collect()
}

struct Scan {
    data: Arc<LootData>,
    save: Arc<TxtSaveTables>,
    loot: Loot,
    checked: usize,
    skipped: BTreeMap<String, usize>,
    /// `(source, stat)` to the extremes, the field, the count and one item.
    wide: BTreeMap<(String, u32), (i32, i32, i64, i64, usize, String)>,
    failed: BTreeMap<String, (usize, String)>,
}

impl Scan {
    fn new((data, native): (Arc<LootData>, NativeTables)) -> Self {
        let mut loot = Loot::new(Arc::clone(&data), 0x1234);
        loot.set_native_inventory_owner(0, 1, 3).expect("an inventory grid");
        let save = Arc::new(native.save_tables().clone());
        Self { data, save, loot, checked: 0, skipped: BTreeMap::new(), wide: BTreeMap::new(), failed: BTreeMap::new() }
    }

    fn fail(&mut self, why: String, name: &str) {
        self.failed.entry(why).or_insert_with(|| (0, name.to_owned())).0 += 1;
    }

    /// Save, reload and send one item. Nothing may be refused and every party must hold the same stats.
    fn check(&mut self, source: &str, name: &str, item: &Item) {
        let data = Arc::clone(&self.data);
        let tables = &data.tables;
        self.checked += 1;
        for list in &item.mods {
            for (id, param, value, low, high) in overflows(list, tables) {
                let row = self.wide.entry((source.to_owned(), id)).or_insert((value, value, low, high, 0, format!("{name} param {param}")));
                (row.0, row.1, row.4) = (row.0.min(value), row.1.max(value), row.4 + 1);
            }
        }
        let stack = tables.item(item.class_id).filter(|row| row.stackable() && !tables.is_a(item.class_id, item_type::GOLD)).map_or(0, |row| row.max_stack() + affix::mod_total(item, 254));
        if stack >= 1 << QUANTITY_BITS {
            self.fail(format!("{source}: a full stack of {stack} does not fit"), name);
        }
        for id in [stat::ARMORCLASS, stat::MAXDURABILITY, stat::DURABILITY, stat::ITEM_NUMSOCKETS, stat::QUANTITY] {
            let save = tables.stat_save[id as usize];
            let bits = if id == stat::QUANTITY { QUANTITY_BITS } else { u32::from(save.save_bits) };
            let (value, low) = (item.stat(id), if id == stat::QUANTITY { 0 } else { -i64::from(save.save_add) });
            let high = (1i64 << bits) - 1 + low;
            if item.stats.contains_key(&id) && !(low..=high).contains(&i64::from(value)) {
                let row = self.wide.entry((format!("{source} base"), id)).or_insert((value, value, low, high, 0, name.to_owned()));
                (row.0, row.1, row.4) = (row.0.min(value), row.1.max(value), row.4 + 1);
            }
        }
        let mut item = item.clone();
        item.flags |= flag::IDENTIFIED;
        (item.mode, item.page, item.body_loc, item.pos) = (mode::CONTAINER, 0, 0, (0, 0));
        let saved = match native::snapshot(tables, &item) {
            Ok(saved) => saved,
            Err(error) => return self.fail(format!("snapshot: {error}"), name),
        };
        let stored = match record(&saved, &*self.save) {
            Ok(stored) => stored,
            Err(error) => {
                let lost = d2r_from_item(&saved.item, &saved.d2r, 0, version(&*self.save), &*self.save)
                    .and_then(|item| item_from_d2r(&item, &*self.save))
                    .map_or_else(|_| "refused".into(), |(read, _)| lost_fields(&saved.item, &read));
                return self.fail(format!("record: {source}: {} [{lost}]", error.to_string().replace(&saved.item.code_str(), "X")), name);
            }
        };
        let again = read_record(&stored, false, &*self.save).expect("read the written record");
        assert_eq!(again, saved, "{name}");
        if item_message_oversized(tables, &item) {
            *self.skipped.entry(format!("{source}: message above the size limit")).or_default() += 1;
        } else if item_unit_packet(tables, &item, action::UPDATE_STATS, 0, (0, 1)).is_none() {
            self.fail("no item packet".into(), name);
        }
        self.loot.inventory(0).items.clear();
        self.loot.restore_loaded(0, &[again.tree()], 0, 1);
        let Some(restored) = self.loot.inventory(0).items.pop() else {
            return self.fail("not placed on reload".into(), name);
        };
        let lists = |item: &Item| -> Vec<(u16, Vec<(u32, i32)>)> {
            let mut lists: Vec<_> = item.mods.iter().map(|list| (list.state, list.stats.iter().copied().filter(|(key, _)| tables.stat_save[(key >> 16) as usize].save_bits != 0).collect::<Vec<_>>())).filter(|(_, stats)| !stats.is_empty()).collect();
            lists.sort();
            lists
        };
        if lists(&restored) != lists(&item) {
            self.fail("stats differ after the reload".into(), name);
        }
        for id in [stat::ARMORCLASS, stat::MAXDURABILITY, stat::ITEM_NUMSOCKETS, stat::QUANTITY] {
            if restored.stat(id) != item.stat(id) {
                self.fail(format!("base stat {id} differs after the reload"), name);
            }
        }
    }

    fn made(&mut self, source: &str, name: &str, class: i32, kind: i32, row: Option<usize>, level: i32, high: bool) -> Option<Item> {
        let flags = if row.is_some() { CTX_FORCE_NAMED_ROW as i32 } else { 0 };
        let ctx = drop_context(class, kind, row.map_or(-1, |row| row as i32 + 1), flags, 0, level, (0, 0), true, 0);
        let data = Arc::clone(&self.data);
        let made = pinned(high, || create_item_instance(&data.tables, &mut self.loot, &ctx));
        let made = made.filter(|item| item.quality == kind && row.is_none_or(|row| item.file_index == row as i32));
        let Some(item) = made.filter(|item| item.unported.is_empty()) else {
            *self.skipped.entry(format!("{source}: not made")).or_default() += 1;
            return None;
        };
        self.check(source, name, &item);
        Some(item)
    }

    fn report(&self) -> String {
        let mut out = format!("checked {} items, skipped {:?}\n", self.checked, self.skipped);
        for ((source, id), (min, max, low, high, count, name)) in &self.wide {
            writeln!(out, "WIDE {source}: stat {id} reaches {min}..{max}, field holds {low}..{high}, {count} items, e.g. {name}").unwrap();
        }
        for (why, (count, name)) in &self.failed {
            writeln!(out, "FAIL {why}: {count} items, e.g. {name}").unwrap();
        }
        out
    }
}

type Totals = BTreeMap<u32, i32>;

fn totals(item: &Item) -> Totals {
    let mut out = Totals::new();
    for &(key, value) in item.mods.iter().filter(|list| list.state == 0).flat_map(|list| &list.stats) {
        *out.entry(key).or_default() += value;
    }
    out
}

fn scan(installed: (Arc<LootData>, NativeTables)) -> Scan {
    let mut s = Scan::new(installed);
    let data = Arc::clone(&s.data);
    let tables = &data.tables;
    let mut named: Vec<(String, Item)> = Vec::new();
    for (kind, rows) in [(quality::UNIQUE, &tables.uniques), (quality::SET, &tables.sets)] {
        let source = if kind == quality::UNIQUE { "unique" } else { "set item" };
        for (index, row) in rows.iter().enumerate() {
            let name = format!("{} ({index})", String::from_utf8_lossy(&row.name));
            let Some(class) = tables.class_from_code(row.code) else {
                *s.skipped.entry(format!("{source}: no base item")).or_default() += 1;
                continue;
            };
            for high in [false, true] {
                named.extend(s.made(source, &name, class, kind, Some(index), 120, high).map(|item| (name.clone(), item)));
            }
        }
    }
    for class in 0..tables.items.len() as i32 {
        let row = tables.item(class).unwrap();
        let name = String::from_utf8_lossy(&row.code_bytes()).into_owned();
        // Four retired potions stack in a record without a quantity; nothing creates them.
        if row.compact_save() && row.stackable() && !row.spawnable() {
            *s.skipped.entry("retired stacking potion".into()).or_default() += 1;
            continue;
        }
        for high in [false, true] {
            for (kind, source) in [(quality::LOW, "low quality"), (quality::NORMAL, "normal"), (quality::SUPERIOR, "superior"), (quality::MAGIC, "magic"), (quality::RARE, "rare"), (quality::CRAFTED, "crafted")] {
                for level in [1, 50, 110] {
                    s.made(source, &name, class, kind, None, level, high);
                }
            }
        }
        if tables.gem_offsets.contains_key(&class) {
            for (parent, high) in [(0, false), (0, true), (1, false), (1, true), (2, false), (2, true)] {
                let mut filler = make_item(tables, 9, &tables.item(class).unwrap().code_bytes(), mode::SOCKETED, PAGE_NONE, 0);
                pinned(high, || affix::apply_gem_stats(tables, &mut filler, parent));
                s.checked += 1;
                for list in &filler.mods {
                    for (id, param, value, low, max) in overflows(list, tables) {
                        s.wide.insert(("gem or rune".into(), id), (value, value, low, max, 1, format!("{name} param {param}")));
                    }
                }
            }
        }
    }
    for rune in tables.runes.iter().filter(|rune| rune.complete) {
        let name = String::from_utf8_lossy(&rune.name).into_owned();
        let fillers: Vec<i32> = rune.runes.iter().copied().take_while(|&class| class > 0).collect();
        let bases: Vec<i32> = (0..tables.items.len() as i32)
            .filter(|&class| {
                let is = |types: &[i16]| types.iter().take_while(|&&kind| kind != 0).any(|&kind| tables.is_a(class, i32::from(kind)));
                is(&rune.itypes) && !is(&rune.etypes) && tables.item(class).is_some_and(|row| row.has_inv() && !row.quest() && !row.compact_save())
            })
            .collect();
        let mut types = BTreeSet::new();
        for class in bases.into_iter().filter(|&class| types.insert(tables.item(class).unwrap().item_type())) {
            for high in [false, true] {
                let mut item = make_item(tables, 1, &tables.item(class).unwrap().code_bytes(), mode::CONTAINER, 0, 0);
                item.flags |= flag::SOCKETED;
                item.set(stat::ITEM_NUMSOCKETS, fillers.len() as i32);
                let made = pinned(high, || {
                    for (slot, &filler) in fillers.iter().enumerate() {
                        let mut rune = make_item(tables, 2 + slot as u32, &tables.item(filler).unwrap().code_bytes(), mode::SOCKETED, PAGE_NONE, 0);
                        rune.pos = (slot as i32, 0);
                        affix::apply_gem_stats(tables, &mut rune, tables.item(class).unwrap().gem_apply_type());
                        item.socketed.push(rune);
                    }
                    roll_runeword(tables, &mut item)
                });
                if made { s.check("runeword", &name, &item) } else { *s.skipped.entry("runeword: not made".into()).or_default() += 1 }
            }
        }
    }
    let worst = affix_bounds(&mut s);
    recipes(&mut s, &named, &worst);
    s
}

/// The largest and smallest total three prefixes, three suffixes and an automatic affix can reach for each stat,
/// built as real items.
fn affix_bounds(s: &mut Scan) -> Vec<Item> {
    let data = Arc::clone(&s.data);
    let tables = &data.tables;
    let a = &tables.affix;
    let mut types = BTreeSet::new();
    let mut best: BTreeMap<(u32, bool), (i32, i32, Vec<usize>)> = BTreeMap::new();
    for class in 0..tables.items.len() as i32 {
        let row = tables.item(class).unwrap();
        if row.compact_save() || !types.insert((row.item_type(), row.max_dam2() != 0)) {
            continue;
        }
        let bare = make_item(tables, 1, &row.code_bytes(), mode::CONTAINER, 0, 0);
        let mut gains: BTreeMap<(u32, bool), [Vec<(i32, i32, usize)>; 3]> = BTreeMap::new();
        for (index, line) in a.magic.iter().enumerate() {
            let is = |kinds: &mut dyn Iterator<Item = i16>| kinds.take_while(|&kind| kind > 0).any(|kind| tables.is_a(class, i32::from(kind)));
            if !is(&mut (0..7).map(|k| line.include_type(k))) || is(&mut (0..5).map(|k| line.exclude_type(k))) {
                continue;
            }
            let group = if index < a.prefix_start { 0 } else if index < a.automagic_start { 1 } else { 2 };
            for high in [false, true] {
                let mut item = bare.clone();
                pinned(high, || affix::apply_affix_stats(tables, &mut item, 0, Some(&line.0)));
                s.checked += 1;
                for (key, value) in totals(&item) {
                    if (value > 0) == high {
                        gains.entry((key, high)).or_default()[group].push((value, line.group(), index));
                    }
                }
            }
        }
        for ((key, high), groups) in gains {
            let (mut total, mut picks) = (0i32, Vec::new());
            for (kind, mut lines) in groups.into_iter().enumerate() {
                lines.sort_by_key(|line| if high { -line.0 } else { line.0 });
                let mut used = BTreeSet::new();
                for (value, group, index) in lines {
                    if used.len() < if kind == 2 { 1 } else { 3 } && used.insert(group) {
                        total += value;
                        picks.push(index);
                    }
                }
            }
            let entry = best.entry((key, high)).or_insert((total, class, picks.clone()));
            if (high && total > entry.0) || (!high && total < entry.0) {
                *entry = (total, class, picks);
            }
        }
    }
    let mut worst = Vec::new();
    for ((key, high), (_, class, picks)) in best {
        let mut item = make_item(tables, 1, &tables.item(class).unwrap().code_bytes(), mode::CONTAINER, 0, 0);
        item.quality = quality::RARE;
        for index in picks {
            pinned(high, || affix::apply_affix_stats(tables, &mut item, 0, Some(&a.magic[index].0)));
        }
        settle(tables, &mut item);
        s.check("three prefixes, three suffixes and automagic", &format!("stat {} param {}", key >> 16, key & 0xffff), &item);
        worst.push(item);
    }
    worst
}

/// Apply every recipe's modifiers to every named item its input accepts and to the worst rare items.
fn recipes(s: &mut Scan, named: &[(String, Item)], worst: &[Item]) {
    let data = Arc::clone(&s.data);
    let tables = &data.tables;
    let mut seen = BTreeSet::new();
    for (index, recipe) in data.cube_recipes.iter().enumerate().filter(|(_, recipe)| recipe.enabled != 0) {
        for out in recipe.outputs.iter().filter(|out| out.kind != 0) {
            let mods: Vec<_> = out.mods.iter().filter(|m| m.code >= 0).map(|m| Property { code: m.code, param: i32::from(m.param), min: i32::from(m.min), max: i32::from(m.max) }).collect();
            if mods.is_empty() {
                continue;
            }
            let input = recipe.inputs[0];
            let accepts = |item: &Item| {
                let class = if input.flags & input_flag::TYPE != 0 { tables.is_a(item.class_id, i32::from(input.class)) } else { input.flags & input_flag::ITEM == 0 || item.class_id == i32::from(input.class) };
                match out.kind {
                    kind::USE_ITEM => class && (input.quality == 0 || i32::from(input.quality) == item.quality) && (input.flags & input_flag::NAMED == 0 || item.file_index == i32::from(input.unique_id) - 1),
                    kind::USE_TYPE => class && i32::from(out.quality) == item.quality,
                    kind::ITEM => item.class_id == i32::from(out.class),
                    kind::ITEM_TYPE => tables.is_a(item.class_id, i32::from(out.class)),
                    _ => false,
                }
            };
            let shape = format!("{mods:?}");
            let bases = named.iter().map(|(name, item)| (name.as_str(), item)).chain(worst.iter().map(|item| ("worst rare", item)));
            for (_, (name, base)) in bases.enumerate().filter(|(at, (_, item))| accepts(item) && seen.insert((shape.clone(), *at))) {
                for high in [false, true] {
                    let mut item = base.clone();
                    pinned(high, || mods.iter().for_each(|&prop| affix::apply_property(tables, &mut item, 7, prop, 0, 0x40)));
                    settle(tables, &mut item);
                    s.check("cube recipe", &format!("recipe {index} on {name}"), &item);
                }
            }
        }
    }
}

/// The step the game takes after changing an item outside `create_item_instance`.
fn settle(tables: &ItemTables, item: &mut Item) {
    crate::item::save_limit::limit_item(tables, item);
}

#[test]
fn every_item_of_the_package_fits_its_save_fields() {
    let Some(installed) = package() else { return };
    let scan = scan(installed);
    eprintln!("package: {}", scan.report());
    assert!(scan.failed.is_empty() && scan.wide.is_empty(), "items outside their save fields");
}

#[test]
fn every_retail_item_fits_its_save_fields() {
    let Some(installed) = retail() else { return };
    let scan = scan(installed);
    eprintln!("retail: {}", scan.report());
    assert!(scan.failed.is_empty() && scan.wide.is_empty(), "items outside their save fields");
}

const COLD_LENGTH: u32 = 56;

fn stored(saved: &SavedItem, id: u32) -> Vec<i64> {
    saved.item.ext.as_ref().unwrap().lists.iter().flatten().filter(|stat| stat.id == id).map(|stat| stat.value).collect()
}

/// The unique's row asks for 1899 frames, the save field stores 1023.
#[test]
fn a_unique_with_a_cold_length_beyond_its_field_saves_and_reloads() {
    let Some(installed) = package() else { return };
    let mut s = Scan::new(installed);
    let data = Arc::clone(&s.data);
    let asks = |row: &crate::item::tables::NamedItem| (0..12).any(|k| Property::at(&row.row, 0x8C + 16 * k).min == 1899);
    let Some(index) = data.tables.uniques.iter().position(asks) else { return };
    let class = data.tables.class_from_code(data.tables.uniques[index].code).unwrap();
    let made = s.made("unique", "cold length 1899", class, quality::UNIQUE, Some(index), 120, true).expect("made");
    assert_eq!(affix::mod_total(&made, COLD_LENGTH), 1023);
    assert!(s.failed.is_empty() && s.wide.is_empty(), "{}", s.report());

    // One made before the limit existed is stored at the same value.
    let mut old = made;
    old.mods.iter_mut().find(|list| list.state == 0).unwrap().set(COLD_LENGTH, 0, 1899);
    let saved = native::snapshot(&data.tables, &old).unwrap();
    assert_eq!(stored(&saved, COLD_LENGTH), [1023]);
    let written = record(&saved, &*s.save).unwrap();
    assert_eq!(read_record(&written, false, &*s.save).unwrap(), saved);
}

#[test]
fn a_rare_item_made_this_session_saves_and_reloads() {
    for installed in [package(), retail()].into_iter().flatten() {
        let mut s = Scan::new(installed);
        let class = s.data.tables.class_from_code(u32::from_le_bytes(*b"rin ")).unwrap();
        for high in [false, true] {
            s.made("rare", "ring", class, quality::RARE, None, 50, high).expect("made");
        }
        assert!(s.failed.is_empty() && s.wide.is_empty(), "{}", s.report());
    }
}
