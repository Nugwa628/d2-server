//! Checkpoint a retail D2R character while retaining the rest of the parsed save.

use std::{collections::BTreeSet, io};

use d2_save::{
    d2r::{D2rSave, EXTENDED_VERSION, game_version},
    layout::{char_stats::CharStat, d2r_item_lists::DemonSection},
};
use d2_tables::SaveTables;

use super::{live_world::LiveSave, native_items, persistence::advance_title};
use crate::{item::generate::mode as item_mode, monster::live::stat, save_transfer::valid_d2r_save_size};

fn invalid(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Write a D2R save under the tables' profile: extended tables write only extended saves.
pub(super) fn encode_save(save: &D2rSave, tables: &dyn SaveTables) -> Result<Vec<u8>, d2_save::d2r::D2rError> {
    if tables.data_profile().is_extended() { save.encode_extended(tables) } else { save.encode_native(tables) }
}

/// Write a checkpoint against the native save and live snapshot from admission.
/// Gold belongs in the stat list. Only native item snapshots can describe changes
/// to the carried, corpse and companion trees.
pub fn write_native(
    baseline: &D2rSave,
    original: &LiveSave,
    live: &LiveSave,
    difficulty: u8,
    tables: &dyn SaveTables,
) -> io::Result<Vec<u8>> {
    if difficulty >= 3 {
        return Err(invalid("invalid native save difficulty"));
    }
    if live.carried.is_some() || live.corpse.is_some() || live.pets.is_some() {
        return Err(invalid("legacy item snapshots in native save"));
    }
    let mut save = baseline.clone();
    patch_stats(&mut save, &live.stats, tables)?;
    if let Some(ranks) = &live.skills {
        if ranks.len() != usize::from(save.head.header.skills) || ranks.len() != save.skills.ranks.len() {
            return Err(invalid("native class skill count mismatch"));
        }
        save.skills.ranks.copy_from_slice(ranks);
    }
    if save.version() == EXTENDED_VERSION
        && let Some(spends) = &live.skill_spends
    {
        save.set_skill_spends(spends).map_err(invalid)?;
    }
    patch_progress(&mut save, live, difficulty)?;
    native_items::apply(&mut save, original, live, tables)?;
    patch_demon(&mut save, original, live, tables)?;
    patch_bindings(&mut save, live)?;

    // The native codec also checks that the encoded fields (including padding
    // after any newly inserted stats) read back exactly.
    let bytes = encode_save(&save, tables).map_err(invalid)?;
    if !valid_d2r_save_size(bytes.len()) {
        return Err(invalid(format!("native save of {} bytes exceeds the negotiated limit", bytes.len())));
    }
    Ok(bytes)
}

fn patch_stats(save: &mut D2rSave, changes: &[(u32, i32)], tables: &dyn SaveTables) -> io::Result<()> {
    let rows = &mut save.stats.stats;
    let Some((end, records)) = rows.split_last() else {
        return Err(invalid("missing native stat list"));
    };
    let stat_end = tables.data_profile().stat_id_terminator();
    if end.id != stat_end || end.param.is_some() || end.value.is_some() {
        return Err(invalid("missing native stat terminator"));
    }
    let mut seen = BTreeSet::new();
    for row in records {
        if row.id >= stat_end || row.param.is_none() || row.value.is_none() || !seen.insert((row.id, row.param)) {
            return Err(invalid("invalid or duplicate native stat record"));
        }
    }

    let mut updated = BTreeSet::new();
    for &(id, raw) in changes {
        if id >= u32::from(stat_end) || !updated.insert(id) {
            return Err(invalid(format!("invalid or duplicate live stat {id}")));
        }
        // The simulation carries the unsigned experience word in an i32.
        // Vitals already contain their fractional bits, including the low byte.
        let value = if id == stat::EXPERIENCE {
            raw as u32
        } else {
            u32::try_from(raw).map_err(|_| invalid(format!("negative native stat {id}")))?
        };
        if id == stat::LEVEL {
            save.head.header.level =
                u8::try_from(value).ok().filter(|&level| level != 0).ok_or_else(|| invalid("invalid native level"))?;
        }
        let id = id as u16;
        let columns = tables.stat(id).ok_or_else(|| invalid(format!("unknown native stat {id}")))?;
        if !(1..=32).contains(&columns.csv_bits)
            || columns.csv_param > 32
            || u64::from(value) >= 1u64 << columns.csv_bits
        {
            return Err(invalid(format!("stat {id} value {value} does not fit its native save fields")));
        }
        if let Some(row) = rows.iter_mut().find(|row| row.id == id && row.param == Some(0)) {
            row.value = Some(u64::from(value));
        } else if value != 0 {
            // An absent zero already has the requested value. Keep existing
            // zeros in place and append new records just before the terminator.
            rows.insert(rows.len() - 1, CharStat { id, param: Some(0), value: Some(u64::from(value)) });
        }
    }
    Ok(())
}

fn patch_progress(save: &mut D2rSave, live: &LiveSave, difficulty: u8) -> io::Result<()> {
    let index = usize::from(difficulty);
    let expansion = save.expansion();
    let head = &mut save.head;
    let header = &mut head.header;
    if live.progression > 0x1f {
        return Err(invalid("native title exceeds five bits"));
    }
    header.progression = advance_title(header.progression, live.progression);
    if live.died {
        header.status |= 0x08;
    }
    if let Some(seed) = live.init_seed {
        header.map_seed = seed;
    }
    if let Some(act) = live.act {
        if act >= 5 || (act == 4 && !expansion) || header.town.len() != 3 {
            return Err(invalid("invalid native town or act"));
        }
        for town in &mut header.town {
            *town &= 0x7f;
        }
        header.town[index] = act | 0x80;
    }
    if let Some((bank, words)) = &live.quests {
        let record = head
            .quests
            .records
            .get_mut(index)
            .filter(|r| *bank == difficulty && r.words.len() == words.len())
            .ok_or_else(|| invalid("invalid native quest bank"))?;
        record.words.copy_from_slice(words);
    }
    if live.unlock_act_tabs_all_difficulties {
        let mask = crate::builtins::dev_menu::ACT_TAB_QUEST_BITS.iter().fold(0u16, |acc, &bit| acc | (1u16 << bit));
        for record in head.quests.records.iter_mut().take(3) {
            for &word in &crate::builtins::dev_menu::ACT_TAB_QUEST_WORDS {
                if let Some(slot) = record.words.get_mut(usize::from(word)) {
                    *slot |= mask;
                }
            }
        }
    }
    if let Some((bank, words)) = &live.waypoints {
        let record = head
            .waypoints
            .records
            .get_mut(index)
            .filter(|r| *bank == difficulty && words[0] == 0x102 && r.history.len() == words.len())
            .ok_or_else(|| invalid("invalid native waypoint bank"))?;
        record.history.copy_from_slice(words);
    }
    if let Some(words) = &live.waypoints_all_difficulties {
        if words[0] != 0x102 {
            return Err(invalid("invalid native waypoint bank"));
        }
        for record in head.waypoints.records.iter_mut().take(3) {
            if record.history.len() != words.len() {
                return Err(invalid("invalid native waypoint bank"));
            }
            record.history[0] = 0x102;
            for (dst, src) in record.history[1..].iter_mut().zip(&words[1..]) {
                *dst |= *src;
            }
        }
    }
    if let Some(banks) = live.intro {
        let intro = &mut head.intro;
        let (Some(first), Some(second)) = (intro.quest_intro.get_mut(index), intro.npc_intro.get_mut(index)) else {
            return Err(invalid("missing native introduction bank"));
        };
        if banks.difficulty != difficulty || first.len() != 8 || second.len() != 8 {
            return Err(invalid("invalid native introduction bank"));
        }
        first.copy_from_slice(&banks.spoken.to_le_bytes());
        second.copy_from_slice(&banks.intro2.to_le_bytes());
    }
    Ok(())
}

fn patch_demon(save: &mut D2rSave, original: &LiveSave, live: &LiveSave, tables: &dyn SaveTables) -> io::Result<()> {
    let Some(bound) = &live.bound_demon else {
        return Ok(());
    };
    if save.game_version() != game_version::WARLOCK || save.class() != 7 {
        if bound.is_some() {
            return Err(invalid("bound demon requires an edition 3 Warlock save"));
        }
        return Ok(());
    }
    let tail = save.items.tail.as_mut().ok_or_else(|| invalid("missing native expansion tail"))?;
    match bound {
        Some(demon) => {
            if original.bound_demon.as_ref() == Some(bound)
                && tail.demon.as_ref().is_some_and(|section| section.present == 1 && section.demon.is_some())
            {
                return Ok(());
            }
            tail.demon = Some(DemonSection {
                section_version: 1,
                present: 1,
                padding: 0,
                demon: Some(demon.to_d2s(tables)?),
            });
        }
        None => {
            // Preserve an unrecognized imported demon section unless a restored pet was cleared.
            if original.bound_demon == Some(None) {
                return Ok(());
            }
            if tail.demon.as_ref().is_none_or(|section| section.present != 0 || section.demon.is_some()) {
                tail.demon = Some(DemonSection { section_version: 1, present: 0, padding: 0, demon: None });
            }
        }
    }
    Ok(())
}

fn patch_bindings(save: &mut D2rSave, live: &LiveSave) -> io::Result<()> {
    use crate::item::equip::body;

    let header = &mut save.head.header;
    // The snapshot puts the primary arm first. An unchanged player list retains
    // the upload's order instead. Only the two active arms can trade indices.
    let carried = save.items.player.items.iter().filter(|root| root.item.mode != item_mode::CURSOR);
    let count = u16::try_from(carried.clone().count()).map_err(invalid)?;
    let mut arms = (1..=count).zip(carried).filter_map(|(index, root)| {
        let loc = root.item.stored.as_ref()?.body_loc;
        (root.item.mode == item_mode::EQUIPMENT && matches!(loc, body::RIGHT_ARM | body::LEFT_ARM))
            .then_some((index, loc))
    });
    let reversed = match (arms.next(), arms.next()) {
        (Some((a, _)), Some((b, loc))) if live.native_first_arm == Some(loc) => Some((a, b)),
        _ => None,
    };
    let owner = |index| match reversed {
        Some((a, b)) if index == a => b,
        Some((a, b)) if index == b => a,
        _ => index,
    };
    if let Some(hands) = live.hands {
        if header.selected_skills.len() != hands.selections.len() {
            return Err(invalid("invalid native hand count"));
        }
        header.weapon_switch = (header.weapon_switch & !1) | u32::from(hands.swapped);
        for (slot, hand) in header.selected_skills.iter_mut().zip(hands.selections) {
            slot.skill = match hand.skill {
                -1 if hand.item.is_none() => u16::MAX,
                0..=65534 => hand.skill as u16,
                _ => return Err(invalid("invalid native hand skill")),
            };
            slot.item_index = owner(hand.item.unwrap_or(0));
            if hand.item == Some(0) || slot.item_index > count {
                return Err(invalid("invalid native hand item index"));
            }
        }
    }
    if let Some(image) = &live.hotkeys {
        let (keys, remainder) = image.as_chunks::<4>();
        if !remainder.is_empty() || header.skill_keys.len() != keys.len() {
            return Err(invalid("invalid native hotkey count"));
        }
        for (slot, &[lo, hi, item_lo, item_hi]) in header.skill_keys.iter_mut().zip(keys) {
            slot.skill = u16::from_le_bytes([lo, hi]);
            slot.key = owner(u16::from_le_bytes([item_lo, item_hi]));
            if slot.key > count || (slot.skill == u16::MAX && slot.key != 0) {
                return Err(invalid("invalid native hotkey item index"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod dev_persistence_tests {
    use super::*;
    use crate::builtins::dev_menu::{ACT_TAB_QUEST_BITS, ACT_TAB_QUEST_WORDS};
    use d2_save::layout::d2r_head::{HeaderLadder, LadderV104, QuestRecord, WaypointRecord};
    use d2_tables::{BaseColumns, StatColumns};

    struct MinimalTables;

    impl SaveTables for MinimalTables {
        fn base(&self, code: [u8; 4]) -> Option<BaseColumns> {
            (code == *b"hp1 ").then_some(BaseColumns::default())
        }

        fn stat(&self, id: u16) -> Option<StatColumns> {
            let (csv_bits, csv_param, val_shift) = match id {
                4 => (11, 0, 0),
                6 => (21, 0, 8),
                12 => (7, 0, 0),
                13 => (32, 0, 0),
                14 => (23, 0, 0),
                _ => return None,
            };
            Some(StatColumns { csv_bits, csv_param, val_shift, ..Default::default() })
        }
    }

    fn sample_save() -> D2rSave {
        let mut save = D2rSave::default();
        let h = &mut save.head.header;
        h.version = 105;
        h.class = 0;
        h.level = 10;
        h.stats = 16;
        h.skills = 30;
        h.status = 0x20;
        h.progression = 0x00;
        h.skill_keys.resize(16, Default::default());
        h.selected_skills.resize(4, Default::default());
        h.component = vec![0x21; 16];
        h.comp_color = vec![0x42; 16];
        h.town = vec![0x80, 0, 0];
        h.ladder = HeaderLadder::LadderV104(LadderV104 {
            save_times: vec![0; 6],
            experiences: vec![0; 6],
            game_version: 3,
            ..Default::default()
        });
        h.preview_items.resize(4, Default::default());
        h.preview_name = vec![0; 96];
        h.preview_name[..4].copy_from_slice(b"Hero");
        save.head.quests.version = 6;
        save.head.quests.size = 298;
        let mut normal_q = vec![0u16; 48];
        let mut nm_q = vec![0u16; 48];
        let mut hell_q = vec![0u16; 48];
        normal_q[1] = 0x0001;
        nm_q[2] = 0x0040;
        nm_q[7] = 0x0004;
        hell_q[9] = 0x0200;
        save.head.quests.records = vec![
            QuestRecord { words: normal_q },
            QuestRecord { words: nm_q },
            QuestRecord { words: hell_q },
        ];
        save.head.waypoints.unk_02 = 1;
        save.head.waypoints.size = 80;
        save.head.waypoints.records = vec![
            WaypointRecord { history: vec![0x102, 0x0001, 0, 0, 0, 0, 0, 0], unk_18: 0, unk_1c: 0 },
            WaypointRecord { history: vec![0x102, 0x0005, 0, 0, 0, 0, 0, 0], unk_18: 0, unk_1c: 0 },
            WaypointRecord { history: vec![0x102, 0x0001, 0x0080, 0, 0, 0, 0, 0], unk_18: 0, unk_1c: 0 },
        ];
        save.head.intro.size = 52;
        save.head.intro.quest_intro = vec![vec![0; 8]; 3];
        save.head.intro.npc_intro = vec![vec![0; 8]; 3];
        save.stats.stats = vec![
            CharStat { id: 12, param: Some(0), value: Some(10) },
            CharStat { id: 0x1ff, ..Default::default() },
        ];
        save.skills.ranks = vec![0; 30];
        save.items.tail = Some(d2_save::layout::d2r_item_lists::ExpansionTail {
            demon: Some(d2_save::layout::d2r_item_lists::DemonSection {
                section_version: 1,
                present: 0,
                ..Default::default()
            }),
            ..Default::default()
        });
        let encoded = save.encode_native(&MinimalTables).unwrap();
        D2rSave::parse_native(&encoded, &MinimalTables).unwrap()
    }

    #[test]
    fn unlock_waypoints_persists_all_three_difficulties_and_preserves_other_quest_bits() {
        let save = sample_save();
        let mask = [0x102, 0xffff, 0xffff, 0x007f, 0, 0, 0, 0];
        let live = LiveSave {
            waypoints: Some((0, mask)),
            waypoints_all_difficulties: Some(mask),
            unlock_act_tabs_all_difficulties: true,
            ..Default::default()
        };
        let bytes = write_native(&save, &LiveSave::default(), &live, 0, &MinimalTables).unwrap();
        let parsed = D2rSave::parse_native(&bytes, &MinimalTables).unwrap();
        let tab_mask = ACT_TAB_QUEST_BITS.iter().fold(0u16, |acc, &b| acc | (1u16 << b));
        for diff in 0..3 {
            let wp = &parsed.head.waypoints.records[diff].history;
            assert_eq!(wp[0], 0x102);
            assert_eq!(wp[1], 0xffff);
            assert_eq!(wp[2], 0xffff);
            assert_eq!(wp[3], 0x007f);
            for &word in &ACT_TAB_QUEST_WORDS {
                assert_eq!(parsed.head.quests.records[diff].words[usize::from(word)] & tab_mask, tab_mask);
            }
        }
        // Preserve unrelated bits on Nightmare and Hell.
        assert_eq!(parsed.head.quests.records[1].words[2], 0x0040);
        assert_eq!(parsed.head.quests.records[1].words[7], 0x0004 | tab_mask);
        assert_eq!(parsed.head.quests.records[2].words[9], 0x0200);
        assert_eq!(parsed.head.waypoints.records[2].history[2] & 0x0080, 0x0080);
    }

    #[test]
    fn complete_quests_updates_only_current_difficulty_and_advances_progression() {
        let save = sample_save();
        let mut active = [0u16; 48];
        active[1] = 0x1001;
        active[40] = 0x1001;
        let live = LiveSave {
            quests: Some((1, active)),
            progression: 10,
            ..Default::default()
        };
        let bytes = write_native(&save, &LiveSave::default(), &live, 1, &MinimalTables).unwrap();
        let parsed = D2rSave::parse_native(&bytes, &MinimalTables).unwrap();
        assert_eq!(parsed.head.header.progression, 10);
        assert_eq!(parsed.head.quests.records[1].words[1], 0x1001);
        assert_eq!(parsed.head.quests.records[1].words[40], 0x1001);
        // Normal and Hell remain untouched.
        assert_eq!(parsed.head.quests.records[0].words, save.head.quests.records[0].words);
        assert_eq!(parsed.head.quests.records[2].words, save.head.quests.records[2].words);
    }
}
