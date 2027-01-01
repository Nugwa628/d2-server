//! Anya's class 7 reward against item tables with the native items, the fallback items or neither.

use std::collections::HashMap;
use std::path::PathBuf;

use super::a5q3::{FALLBACK_CLASS7_REWARDS, TIERED_CLASS7_REWARDS, class_rewards};
use super::{Quests, Seeds, Target, code, qs, real, unit};
use crate::seed::Seed;

/// Level and reward codes drawn by each difficulty's row.
const TIERS: [(u8, i32); 3] = [(0, 30), (1, 46), (2, 66)];

#[derive(Default)]
struct Items {
    known: Vec<u32>,
    grants: Vec<u32>,
    full: bool,
}

impl Items {
    fn with(rows: &[&[&[u8; 4]]]) -> Self {
        Self { known: rows.iter().flat_map(|row| row.iter().map(|&item| code(item))).collect(), ..Self::default() }
    }
}

impl Seeds for Items {
    fn player_seed(&mut self, _: usize) -> Option<&mut Seed> {
        None
    }

    fn has_item(&self, item: u32) -> bool {
        self.known.contains(&item)
    }

    fn reward_item_now(&mut self, _: usize, item: u32, _: i32, _: u8, _: bool) -> Option<u32> {
        if self.full {
            return None;
        }
        self.grants.push(item);
        Some(item)
    }
}

fn awaiting(class: u8, difficulty: u8, level: i32) -> Quests {
    let mut q = Quests::new(0x2468_ACE1, true, 0);
    q.add_player(0, 1, 4, 0xFFFF, [0; 48]);
    q.players[0].level = Some(0x6D);
    q.players[0].room = Some(1);
    q.players[0].class = class;
    q.players[0].char_level = level;
    q.picked = true;
    q.difficulty = difficulty;
    q.qset(0, real::PRISON_OF_ICE, qs::REWARD_AWAITS);
    q.qset(0, real::PRISON_OF_ICE, qs::STEP8);
    q.seed = Seed::from_words(2, 666);
    q
}

fn ask(q: &mut Quests, items: &mut Items) {
    let anya = Target { guid: 10, class: 0x200, unit_type: unit::MONSTER, room: Some(1), mode: 1, x: 100, y: 200 };
    q.on_npc_gossip(0, Some(anya), 0x4EA8, items);
}

/// The second entry of the row, which the fixed quest seed draws from five.
fn drawn(row: &[&[u8; 4]]) -> u32 {
    code(row[1])
}

fn assert_rewarded(q: &Quests) {
    assert!(q.qget(0, real::PRISON_OF_ICE, qs::COMPLETED) && q.qget(0, real::PRISON_OF_ICE, qs::STEP10));
    assert!(!q.qget(0, real::PRISON_OF_ICE, qs::REWARD_AWAITS));
}

#[test]
fn fallback_tables_give_class_seven_a_real_item() {
    for (table, (difficulty, level)) in TIERS.into_iter().enumerate() {
        let mut q = awaiting(7, difficulty, level);
        let mut items = Items::with(&FALLBACK_CLASS7_REWARDS);
        ask(&mut q, &mut items);
        ask(&mut q, &mut items);
        assert_eq!(items.grants, [drawn(FALLBACK_CLASS7_REWARDS[table])]);
        assert_rewarded(&q);
        assert!(q.list.iter().any(|quest| quest.sp.a5q3.fallback_reward_logged));
    }
}

#[test]
fn native_tables_keep_the_grimoires() {
    for (table, (difficulty, level)) in TIERS.into_iter().enumerate() {
        let native = class_rewards(table, 7);
        let mut q = awaiting(7, difficulty, level);
        let mut items = Items::with(&[native, FALLBACK_CLASS7_REWARDS[table]]);
        ask(&mut q, &mut items);
        assert_eq!(items.grants, [drawn(native)]);
        assert_rewarded(&q);
        assert!(!q.list.iter().any(|quest| quest.sp.a5q3.fallback_reward_logged));
    }
}

#[test]
fn other_classes_are_unchanged() {
    for class in 0..7 {
        for (table, (difficulty, level)) in TIERS.into_iter().enumerate() {
            let row = class_rewards(table, class);
            let mut q = awaiting(class, difficulty, level);
            let mut expected = q.seed.clone();
            let pick = expected.draw_below(row.len() as i32) as usize;
            let mut items = Items::default();
            ask(&mut q, &mut items);
            assert_eq!(items.grants, [code(row[pick])]);
            assert_eq!(q.seed, expected);
            assert_rewarded(&q);
        }
    }
}

#[test]
fn a_full_inventory_keeps_the_reward() {
    for (table, (difficulty, level)) in TIERS.into_iter().enumerate() {
        let mut q = awaiting(7, difficulty, level);
        let before = q.players[0].record;
        let mut items = Items { full: true, ..Items::with(&FALLBACK_CLASS7_REWARDS) };
        ask(&mut q, &mut items);
        assert_eq!(q.players[0].record, before);
        assert!(q.drain().is_empty());

        items.full = false;
        q.seed = Seed::from_words(2, 666);
        ask(&mut q, &mut items);
        assert_eq!(items.grants, [drawn(FALLBACK_CLASS7_REWARDS[table])]);
        assert_rewarded(&q);
    }
}

#[test]
fn one_missing_code_rejects_the_whole_row() {
    for (table, (difficulty, level)) in TIERS.into_iter().enumerate() {
        let native = class_rewards(table, 7);
        let fallback = FALLBACK_CLASS7_REWARDS[table];
        for slot in 0..5 {
            let mut q = awaiting(7, difficulty, level);
            let mut items = Items::with(&[native, fallback]);
            items.known.retain(|&item| item != code(native[slot]));
            ask(&mut q, &mut items);
            assert_eq!(items.grants, [drawn(fallback)]);

            let mut q = awaiting(7, difficulty, level);
            let before = q.players[0].record;
            let mut items = Items::with(&[fallback]);
            items.known.retain(|&item| item != code(fallback[slot]));
            ask(&mut q, &mut items);
            assert!(items.grants.is_empty());
            assert_eq!(q.players[0].record, before);
        }
    }
}

#[test]
fn tiered_grimoires_preferred_over_caster_fallback_and_below_retail() {
    for (table, (difficulty, level)) in TIERS.into_iter().enumerate() {
        let native = class_rewards(table, 7);
        let tiered = TIERED_CLASS7_REWARDS[table];
        let fallback = FALLBACK_CLASS7_REWARDS[table];

        // Tiered grimoires win when retail wa1..waf are absent.
        let mut q = awaiting(7, difficulty, level);
        let mut items = Items::with(&[tiered, fallback]);
        ask(&mut q, &mut items);
        assert_eq!(items.grants, [drawn(tiered)]);
        assert_rewarded(&q);
        assert!(!q.list.iter().any(|quest| quest.sp.a5q3.fallback_reward_logged));

        // Retail wa1..waf still win when both retail and tiered grimoires exist.
        let mut q = awaiting(7, difficulty, level);
        let mut items = Items::with(&[native, tiered, fallback]);
        ask(&mut q, &mut items);
        assert_eq!(items.grants, [drawn(native)]);
        assert_rewarded(&q);

        // Missing any one tiered code falls back cleanly to caster weapons.
        for slot in 0..5 {
            let mut q = awaiting(7, difficulty, level);
            let mut items = Items::with(&[tiered, fallback]);
            items.known.retain(|&item| item != code(tiered[slot]));
            ask(&mut q, &mut items);
            assert_eq!(items.grants, [drawn(fallback)]);
            assert_rewarded(&q);
        }
    }
}

#[test]
fn no_valid_row_draws_nothing_and_keeps_the_player_eligible() {
    for (table, (difficulty, level)) in TIERS.into_iter().enumerate() {
        let mut q = awaiting(7, difficulty, level);
        let before = q.players[0].record;
        let seed = q.seed.clone();
        let mut items = Items::default();
        ask(&mut q, &mut items);
        assert!(items.grants.is_empty());
        assert_eq!(q.seed, seed);
        assert_eq!(q.players[0].record, before);
        assert!(q.drain().is_empty());

        let mut items = Items::with(&FALLBACK_CLASS7_REWARDS);
        ask(&mut q, &mut items);
        assert_eq!(items.grants, [drawn(FALLBACK_CLASS7_REWARDS[table])]);
        assert_rewarded(&q);
    }
}

/// Rows of a tab-separated table keyed by the `key` column.
fn table(excel: &std::path::Path, file: &str, key: &str) -> HashMap<String, HashMap<String, String>> {
    let text = String::from_utf8_lossy(&std::fs::read(excel.join(file)).expect(file)).into_owned();
    let mut lines = text.lines().map(|line| line.split('\t').map(str::to_owned).collect::<Vec<_>>());
    let header = lines.next().expect("a header row");
    lines
        .map(|cells| header.iter().cloned().zip(cells).collect::<HashMap<_, _>>())
        .filter_map(|row| Some((row.get(key).filter(|value| !value.is_empty())?.clone(), row)))
        .collect()
}

// Skipped unless D2_SERVER_EXTENDED_MOD_DIR names an extended mod package.
#[test]
fn every_fallback_code_exists_is_rare_able_and_class_neutral() {
    let Some(excel) = std::env::var_os("D2_SERVER_EXTENDED_MOD_DIR").map(|dir| PathBuf::from(dir).join("data/global/excel")) else {
        eprintln!("skipped: D2_SERVER_EXTENDED_MOD_DIR is not set");
        return;
    };
    if !excel.join("weapons.txt").is_file() {
        eprintln!("skipped: no weapons.txt in the extended mod package");
        return;
    }
    let weapons = table(&excel, "weapons.txt", "code");
    let types = table(&excel, "itemtypes.txt", "Code");
    for item in FALLBACK_CLASS7_REWARDS.iter().flat_map(|row| row.iter()) {
        let name = std::str::from_utf8(*item).unwrap().trim_end();
        let weapon = weapons.get(name).unwrap_or_else(|| panic!("{name} is missing"));
        assert_eq!(weapon["spawnable"], "1", "{name}");
        let kind = &types[&weapon["type"]];
        assert_eq!(kind["Rare"], "1", "{name}");
        let mut pending = vec![weapon["type"].clone(), weapon["type2"].clone()];
        while let Some(code) = pending.pop() {
            let Some(row) = types.get(&code) else { continue };
            assert_eq!(row["Class"], "", "{name} is limited by {code}");
            pending.extend([row["Equiv1"].clone(), row["Equiv2"].clone()]);
        }
    }
}
