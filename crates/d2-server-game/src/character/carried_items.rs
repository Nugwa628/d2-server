//! Restore the realm owner's inventory into `item::Loot`. Send updates head first after 0x0B, 0x5F
//! and changed stats, before hotkeys (0x7B) and both selected skills (0x23). Clear the update list
//! before load returns.
//!
//! Stored and belt items use 0x9C actions 4 and 0x0E. Equipped items use 0x9D action 6 with the
//! player as owner.
//!
//! Verify every retained record before applying newly eligible runewords.
//! Otherwise keep the saved bytes and skip the inventory messages.

use std::sync::{Arc, Mutex};

use d2_save::{item_save::{ItemSaveTables, read_validated_player_items}, save_sections::CountedCharacterSections};
use d2_gs::d2gs_messages::ServerMessage;

use super::save_file::STAT_GOLD;
use crate::{
    item::ground::{Loot, LootData},
    ruleset::classic_113c::carry1,
    seed::streams::FORCED_SEED_SENTINEL,
};

/// The owner's client on the item area; a realm admission hosts one player.
const CLIENT: usize = 0;

pub(crate) struct CarriedItems {
    data: Arc<LootData>,
    /// The checkpoint save reads the list through a shared admission.
    live: Mutex<Option<LiveList>>,
}

struct LiveList {
    loot: Loot,
    saved_list: Vec<u8>,
    saved_gold: i32,
}

impl CarriedItems {
    pub(crate) fn new(data: Arc<LootData>) -> Self {
        Self {
            data,
            live: Mutex::new(None),
        }
    }

    /// Restore the save's player list on a new item area and return the load's item
    /// messages. An empty result keeps the list on the saved bytes.
    pub(super) fn restore(
        &mut self,
        save: &[u8],
        sections: &CountedCharacterSections<'_>,
        tables: &ItemSaveTables,
        unit_id: u32,
        ladder: bool,
    ) -> Vec<ServerMessage> {
        *self.live.get_mut().unwrap_or_else(|poison| poison.into_inner()) = None;
        let Ok(items) = read_validated_player_items(save, sections.items_offset, tables) else {
            return Vec::new();
        };
        let saved_list = save[items.inventory.clone()].to_vec();
        let records: Vec<_> = items.records.into_iter().map(|record| record.item).collect();
        let saved_gold = sections
            .stats
            .iter()
            .rfind(|stat| stat.id == STAT_GOLD && stat.param as u16 == 0)
            .map_or(0, |stat| stat.value as i32);
        // Seed the item stream from the clock like the hosted game.
        let mut loot = Loot::new(Arc::clone(&self.data), FORCED_SEED_SENTINEL);
        let mut restored = loot.restore_carried(CLIENT, &records, saved_gold);
        let verified = loot.unported.is_empty() && loot.prepare_restored_player(CLIENT, &mut restored, &records, &saved_list, ladder, None);
        let messages = loot.updated_item_messages(CLIENT, unit_id);
        // Finishing the load clears transient inventory flags, including RELOAD.
        loot.end_frame();
        if !verified || !loot.unported.is_empty() {
            eprintln!(
                "realm item list kept as saved: {} records, {:?}",
                records.len(),
                loot.unported
            );
            return Vec::new();
        }
        *self.live.get_mut().unwrap_or_else(|poison| poison.into_inner()) = Some(LiveList {
            loot,
            saved_list,
            saved_gold,
        });
        let inactive = self.inactive_carry1();
        if !inactive.is_empty() {
            eprintln!("realm carry1 duplicates give no stats: items {inactive:?}");
        }
        messages
    }

    /// The guids of the live carry1 copies that give no stats (the extended ruleset's duplicates).
    pub(crate) fn inactive_carry1(&self) -> Vec<u32> {
        let live = self.live.lock().unwrap_or_else(|poison| poison.into_inner());
        live.as_ref().map_or_else(Vec::new, |live| {
            let inventory = live.loot.inventories.iter().find(|inventory| inventory.client == CLIENT);
            inventory.map_or_else(Vec::new, |inventory| carry1::inactive_copies(&live.loot.data.tables, &inventory.items))
        })
    }

    /// Return live items and gold for saving when they differ from the loaded save.
    pub(super) fn changed_list(&self) -> Option<(Vec<u8>, i32)> {
        let mut live = self.live.lock().unwrap_or_else(|poison| poison.into_inner());
        let live = live.as_mut()?;
        let list = live.loot.carried_item_list(CLIENT);
        let gold = live.loot.inventory(CLIENT).gold;
        (list != live.saved_list || gold != live.saved_gold).then_some((list, gold))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        RuntimeProfile,
        item::{
            drop::quality,
            generate::mode,
            inventory_grid::extra_page_tests::{CHARM, extra_config, extra_grids},
            item_save_replenish_tests::make_item,
            pickup::PAGE_INVENTORY,
            tables::{ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTables, ItemTypeRow, NamedItem},
        },
    };

    fn carried(rules: RuntimeProfile) -> CarriedItems {
        let mut row = vec![0; ITEMS_STRIDE];
        row[0x80..0x84].copy_from_slice(CHARM);
        row[0x10f..=0x110].copy_from_slice(&[1, 1]);
        row[0x11e..0x120].copy_from_slice(&13i16.to_le_bytes());
        let mut tables = ItemTables::synthetic(vec![ItemRow(row)], vec![ItemTypeRow(vec![0; ITEMTYPES_STRIDE]); 14], vec![]);
        tables.inventory_grids = extra_grids(extra_config());
        tables.uniques = vec![NamedItem { name: b"carry1".to_vec(), code: 0, row: { let mut r = vec![0; 0x40]; r[0x2C] = 4; r } }];
        tables.set_runtime_profile(rules);
        let data = Arc::new(LootData::new(tables));
        let mut loot = Loot::new(Arc::clone(&data), FORCED_SEED_SENTINEL);
        for (guid, page, pos) in [(1, PAGE_INVENTORY, (0, 0)), (2, 6, (5, 3)), (3, PAGE_INVENTORY, (4, 1))] {
            let mut item = make_item(&data.tables, guid, CHARM, mode::CONTAINER, page, 0);
            (item.quality, item.file_index, item.pos) = (quality::UNIQUE, 0, pos);
            loot.inventory(CLIENT).items.push(item);
        }
        let carried = CarriedItems::new(data);
        *carried.live.lock().unwrap() = Some(LiveList { loot, saved_list: Vec::new(), saved_gold: 0 });
        carried
    }

    #[test]
    fn live_duplicates_follow_the_carried_items() {
        let carried = carried(RuntimeProfile::d2r34_classic_113c());
        assert_eq!(carried.inactive_carry1(), [1, 3], "the charm rect copy is the active one");
        let mut live = carried.live.lock().unwrap();
        live.as_mut().unwrap().loot.inventory(CLIENT).items.retain(|item| item.guid != 2);
        drop(live);
        assert_eq!(carried.inactive_carry1(), [3], "the backpack's top row copy takes over");
    }

    #[test]
    fn vanilla_rules_and_unloaded_lists_flag_nothing() {
        assert!(carried(RuntimeProfile::legacy_114d()).inactive_carry1().is_empty());
        let unloaded = CarriedItems::new(Arc::new(LootData::new(ItemTables::synthetic(Vec::new(), Vec::new(), Vec::new()))));
        assert!(unloaded.inactive_carry1().is_empty());
    }
}
