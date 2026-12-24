//! The limits an item record sets on the stats of an item.

use d2_items::item_codec::grouped;

use super::affix::ModList;
use super::generate::{Item, stat};
use super::tables::{ItemTables, StatSave};

/// Whether the record can store a stat's parameter. A grouped stat stores none.
pub(crate) fn param_fits(save: &StatSave, id: u32, param: u32) -> bool {
    param == 0 || (grouped(id).is_empty() && (1..=32).contains(&save.save_param_bits) && u64::from(param) >> save.save_param_bits == 0)
}

/// Hold every saved stat to the nearest value its field can store, so the game plays with what is sent and saved.
pub(crate) fn limit_item(tables: &ItemTables, item: &mut Item) {
    for list in item.mods.iter_mut().filter(|list| list.flags & 0x40 != 0) {
        limit_list(tables, list);
    }
    for id in [stat::ARMORCLASS, stat::MAXDURABILITY, stat::DURABILITY, stat::ITEM_NUMSOCKETS] {
        if let (Some(value), Some(save)) = (item.stats.get_mut(&id), tables.stat_save.get(id as usize)) {
            *value = save.fit(*value);
        }
    }
}

fn limit_list(tables: &ItemTables, list: &mut ModList) {
    let mut followers: Vec<u32> = Vec::new();
    list.stats.retain_mut(|(key, value)| {
        let (id, param) = (*key >> 16, *key & 0xFFFF);
        let Some(save) = tables.stat_save.get(id as usize).filter(|save| save.save_bits != 0) else { return true };
        // A shortened parameter would name another skill, so the stat goes instead.
        if tables.uses_d2r_schema() && !param_fits(save, id, param) {
            return false;
        }
        let shift = if param == 0 && followers.contains(&id) { 0 } else { save.val_shift & 31 };
        followers.extend(grouped(id));
        let stored = *value >> shift;
        let fitted = save.fit(stored);
        if fitted != stored {
            *value = fitted << shift;
        }
        *value != 0
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: u32 = 16;
    const SHIFTED: u32 = 7;
    const COLD: u32 = 54;
    const COLD_LENGTH: u32 = 56;
    const SKILL: u32 = 107;

    fn save(save_bits: u8, save_add: i32, val_shift: u8, save_param_bits: i32) -> StatSave {
        StatSave { save_bits, save_add, val_shift, save_param_bits, ..Default::default() }
    }

    fn tables() -> ItemTables {
        let mut tables = ItemTables::synthetic(vec![], vec![], vec![]);
        tables.stat_save = vec![StatSave::default(); 200];
        for (id, row) in [(PLAIN, save(9, 161, 0, 0)), (SHIFTED, save(11, 250, 8, 0)), (COLD, save(12, 0, 0, 0)), (55, save(12, 0, 0, 0)), (COLD_LENGTH, save(10, 0, 0, 0)), (SKILL, save(3, 0, 0, 9)), (118, save(1, 0, 0, 0)), (40, save(32, 0, 0, 0))] {
            tables.stat_save[id as usize] = row;
        }
        tables
    }

    fn limited(stats: &[(u32, u32, i32)]) -> Vec<(u32, u32, i32)> {
        let mut list = ModList { flags: 0x40, ..Default::default() };
        for &(id, param, value) in stats {
            list.set(id, param, value);
        }
        limit_list(&tables(), &mut list);
        list.stats.iter().map(|&(key, value)| (key >> 16, key & 0xFFFF, value)).collect()
    }

    #[test]
    fn values_that_fit_never_change() {
        for (id, param, low, high) in [(PLAIN, 0, -161, 350), (COLD_LENGTH, 0, 1, 1023), (SKILL, 511, 1, 7), (118, 0, 1, 1), (40, 0, i32::MIN, i32::MAX)] {
            for value in [low, high] {
                assert_eq!(limited(&[(id, param, value)]), [(id, param, value)]);
            }
        }
        for value in [-250 * 256, 1797 * 256, 1797 * 256 + 255] {
            assert_eq!(limited(&[(SHIFTED, 0, value)]), [(SHIFTED, 0, value)]);
        }
    }

    #[test]
    fn values_that_do_not_fit_take_the_nearest_one() {
        assert_eq!(limited(&[(PLAIN, 0, 400)]), [(PLAIN, 0, 350)]);
        assert_eq!(limited(&[(PLAIN, 0, -200)]), [(PLAIN, 0, -161)]);
        assert_eq!(limited(&[(SHIFTED, 0, -290 * 256)]), [(SHIFTED, 0, -250 * 256)]);
        assert_eq!(limited(&[(COLD, 0, 1), (55, 0, 1), (COLD_LENGTH, 0, 1899)]), [(COLD, 0, 1), (55, 0, 1), (COLD_LENGTH, 0, 1023)]);
        assert_eq!(limited(&[(118, 0, -1)]), []);
    }
}
