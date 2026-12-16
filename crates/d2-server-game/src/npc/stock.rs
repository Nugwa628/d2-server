//! Shared vendor stock generated from explicit world parts, so the live world and the mod bridge roll alike.

use crate::item::{ground::Loot, tables::ItemTables};
use crate::npc::{NpcTables, rolls, store::{self, GameNpc}};
use crate::seed::Seed;
use crate::item::generate::stat;

/// The world parts a vendor fill draws from.
pub(crate) struct StockWorld<'a> {
    /// The NPC control seed.
    pub(crate) seed: &'a mut Seed,
    pub(crate) loot: &'a mut Loot,
    pub(crate) tables: &'a NpcTables,
    pub(crate) difficulty: u8,
    pub(crate) expansion: bool,
    pub(crate) closed_non_ladder: bool,
}

struct StoreFill<'a, 'w> {
    world: &'a mut StockWorld<'w>,
    npc: &'a mut GameNpc,
}

impl rolls::StoreHost for StoreFill<'_, '_> {
    fn control(&mut self) -> &mut Seed {
        self.world.seed
    }

    /// Generate a vendor item using the selected quality and item and player levels.
    fn generate(&mut self, code: u32, quality: i32, item_level: i32, player_level: i32) -> Option<u32> {
        let w = &mut *self.world;
        let data = std::sync::Arc::clone(&w.loot.data);
        let t = &data.tables;
        let target = rolls::store_upgrade(w.seed, t, code, w.difficulty, w.expansion, item_level, player_level);
        let class = t.class_from_code(target)?;
        let mut quality = quality;
        let mut created = None;
        let mut retry = 0;
        while retry < 2 {
            let mut accepted = None;
            for _ in 0..5 {
                let mut ctx = store::template_context(class, quality, item_level, w.expansion, w.difficulty, self.npc.class);
                ctx.closed_non_ladder = w.closed_non_ladder;
                let item = store::create_from_template(w.loot, t, &ctx)?;
                if !store::cracked(w.tables, &item) {
                    accepted = Some(item);
                    break;
                }
            }
            let item = accepted?;
            if t.item(item.class_id).map(|r| r.code()) != Some(target) {
                quality = store::RETRY_QUALITY;
                retry += 1;
                continue;
            }
            created = Some(item);
            break;
        }
        store::stock_item(t, self.npc, created?)
    }

    fn fill_quantity(&mut self, guid: u32) {
        let t: &ItemTables = &self.world.loot.data.tables;
        if let Some(item) = self.npc.items.iter_mut().find(|i| i.guid == guid)
            && let Some(row) = t.item(item.class_id)
        {
            item.set(stat::QUANTITY, row.max_stack());
        }
    }
}

/// Roll the store's shared stock into `npc` for a player of `player_level` at store level `store_level`.
pub(crate) fn fill_shared_stock(world: &mut StockWorld<'_>, npc: &mut GameNpc, store_level: i32, player_level: i32) {
    let Some(store) = npc.store else { return };
    let Some(vendor) = world.tables.vendors.get(store.vendor) else { return };
    let items = std::sync::Arc::clone(&world.loot.data);
    let item_format = if world.expansion { 0x65 } else { 2 };
    let mut host = StoreFill { world, npc };
    rolls::fill_store(&mut host, &items.tables, vendor, store_level, player_level, item_format);
}
