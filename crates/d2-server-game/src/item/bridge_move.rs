//! Validated moves of carried items for mods: grid pages and the belt; a refusal changes nothing.

use d2_mod::{BeltSlotInfo, BridgeError, BridgeItem, ItemLocation, MoveItemOutcome};

use super::generate::{Item, mode, stat};
use super::ground::Loot;
use super::inv_ops::is_beltable_1x1;
use super::pickup::{Inventory, PAGE_INVENTORY, UPDATE_PUT_IN_CONTAINER, item_footprint, stored_item_applies};
use super::save::PAGE_STASH;
use super::tables::ItemTables;

const PAGE_CUBE: u8 = super::cube::PAGE_CUBE;

/// Where a mod asks to put a carried item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalPlace {
    /// A grid page (backpack, personal stash or extra page) at cell `(x, y)`.
    Grid { page: u8, x: u8, y: u8 },
    /// An empty belt cell.
    Belt { slot: u8 },
}

/// The grid pages whose items a mod may move: the backpack, the personal stash and the configured extra pages.
fn movable_page(tables: &ItemTables, page: u8) -> bool {
    page == PAGE_INVENTORY || page == PAGE_STASH || tables.inventory_grids.is_extra_page(page)
}

/// The bridge location of a carried item, or `None` for pages a mod never sees (trade and store grids).
pub(crate) fn item_location(tables: &ItemTables, item: &Item) -> Option<ItemLocation> {
    match item.mode {
        mode::CONTAINER => match item.page {
            PAGE_INVENTORY => Some(ItemLocation::Inventory),
            PAGE_CUBE => Some(ItemLocation::Cube),
            PAGE_STASH => Some(ItemLocation::Stash),
            page if tables.inventory_grids.is_extra_page(page) => Some(ItemLocation::ExtraPage { page }),
            _ => None,
        },
        mode::EQUIPMENT => Some(ItemLocation::Equipped { slot: item.body_loc }),
        mode::BELT => Some(ItemLocation::Belt { slot: item.pos.0 as u8 }),
        mode::CURSOR => Some(ItemLocation::Cursor),
        _ => None,
    }
}

fn item_code(code: u32) -> String {
    String::from_utf8_lossy(&code.to_le_bytes()).trim_end_matches([' ', '\0']).to_owned()
}

/// Every carried item of `inv` that has a bridge location.
pub(crate) fn bridge_items(tables: &ItemTables, inv: &Inventory) -> Vec<BridgeItem> {
    inv.items
        .iter()
        .filter_map(|item| {
            let location = item_location(tables, item)?;
            let (width, height) = tables.item(item.class_id).map_or((1, 1), |row| (row.inv_width(), row.inv_height()));
            Some(BridgeItem {
                unit_id: item.guid,
                code: item_code(item.code),
                location,
                x: item.pos.0 as u8,
                y: item.pos.1 as u8,
                width,
                height,
                quality: item.quality as u8,
                item_level: item.item_level as u8,
                quantity: item.stat(stat::QUANTITY).max(1) as u32,
            })
        })
        .collect()
}

/// One entry per cell of the equipped belt.
pub(crate) fn belt_slots(tables: &ItemTables, inv: &Inventory) -> Vec<BeltSlotInfo> {
    (0..inv.belt_boxes(tables).unwrap_or(0) as u8)
        .map(|slot| {
            let held = inv.belt_cell(i32::from(slot));
            BeltSlotInfo {
                slot,
                item_unit_id: held.map(|i| i.guid),
                code: held.map(|i| item_code(i.code)),
                quantity: held.map_or(0, |i| i.stat(stat::QUANTITY).max(1) as u32),
            }
        })
        .collect()
}

impl Inventory {
    /// A player-to-player trade or an unpaid transaction is open on this inventory.
    pub(crate) fn player_trade_pending(&self) -> bool {
        self.trade.native_backup.is_some() || self.trade.gate.partner.is_some() || self.trade.gate.settling || !self.trade.requests.is_empty()
    }

    /// A trade, cube or cursor interaction owns the inventory right now.
    pub(crate) fn storage_locked(&self) -> bool {
        self.trade_busy() || self.player_trade_pending()
    }

    /// The footprint of `class_id` if it fits grid `page` at `(x, y)`, ignoring item `ignoring`.
    pub(crate) fn check_grid_placement(
        &self,
        tables: &ItemTables,
        page: u8,
        class_id: i32,
        ignoring: Option<u32>,
        (x, y): (i32, i32),
    ) -> Result<(i32, i32), BridgeError> {
        let class = self.class_id.ok_or_else(|| BridgeError::Denied("the owner has no class yet".to_owned()))?;
        let (cols, rows) = self.page_grid(tables, class, page).ok_or_else(|| BridgeError::InvalidRequest(format!("page {page} has no grid")))?;
        let (w, h) = item_footprint(tables, class_id).ok_or_else(|| BridgeError::InvalidRequest("the item has no footprint".to_owned()))?;
        if w <= 0 || h <= 0 || x < 0 || y < 0 || x + w > i32::from(cols) || y + h > i32::from(rows) {
            return Err(BridgeError::InvalidRequest("destination leaves the page grid".to_owned()));
        }
        let occupied = self.items.iter().filter(|o| o.mode == mode::CONTAINER && o.page == page && Some(o.guid) != ignoring).any(|other| {
            let (ow, oh) = item_footprint(tables, other.class_id).unwrap_or((1, 1));
            x < other.pos.0 + ow && other.pos.0 < x + w && y < other.pos.1 + oh && other.pos.1 < y + h
        });
        if occupied {
            return Err(BridgeError::Denied("destination cells are occupied".to_owned()));
        }
        if !tables.inventory_grids.extra_placement_allowed(page, x, y, w, h, tables.is_charm(class_id)) {
            return Err(BridgeError::Denied("destination breaks the page's charm rect rules".to_owned()));
        }
        Ok((w, h))
    }
}

impl Loot {
    /// Move the carried item `guid` of `client` to `to`. The inventory changes only when every rule passes.
    pub(crate) fn bridge_move(&mut self, client: usize, player_guid: u32, guid: u32, to: LocalPlace) -> Result<MoveItemOutcome, BridgeError> {
        let data = std::sync::Arc::clone(&self.data);
        let tables = &data.tables;
        let inv = self.inventory(client);
        if inv.storage_locked() {
            return Err(BridgeError::Denied("a trade or interaction is in progress".to_owned()));
        }
        let idx = inv.position(guid).ok_or(BridgeError::UnknownUnit(guid))?;
        let from = item_location(tables, &inv.items[idx]).ok_or(BridgeError::UnknownUnit(guid))?;
        match to {
            LocalPlace::Grid { page, x, y } => {
                let item = &inv.items[idx];
                if item.mode != mode::CONTAINER || !movable_page(tables, item.page) {
                    return Err(BridgeError::Unsupported);
                }
                if !movable_page(tables, page) {
                    return Err(BridgeError::InvalidRequest(format!("page {page} is not a player page of this game")));
                }
                let (w, h) = inv.check_grid_placement(tables, page, item.class_id, Some(guid), (i32::from(x), i32::from(y)))?;
                let (x, y) = (i32::from(x), i32::from(y));
                let applied = stored_item_applies(tables, item.page, item.pos, (w, h));
                let applies = stored_item_applies(tables, page, (x, y), (w, h));
                let d2r = inv.uses_d2r_data();
                let item = &mut inv.items[idx];
                item.previous_page = item.page;
                item.page = page;
                item.pos = (x, y);
                if d2r {
                    item.body_loc = 0;
                }
                let placed = item.clone();
                let mut unported = Vec::new();
                if applied != applies {
                    inv.update_item_skill(tables, &data.skill_rules, player_guid, applies, &placed, &mut unported);
                }
                inv.upsert(guid, UPDATE_PUT_IN_CONTAINER);
                self.unported.extend(unported);
                Ok(MoveItemOutcome::Moved { from, to: item_location(tables, &placed).expect("a grid item has a location") })
            }
            LocalPlace::Belt { slot } => {
                let item = &inv.items[idx];
                if item.mode != mode::CONTAINER || !(item.page == PAGE_INVENTORY || tables.inventory_grids.is_extra_page(item.page)) {
                    return Err(BridgeError::Unsupported);
                }
                if !is_beltable_1x1(tables, item) {
                    return Err(BridgeError::Denied("the item does not fit a belt cell".to_owned()));
                }
                if i32::from(slot) >= inv.belt_boxes(tables).unwrap_or(0) {
                    return Err(BridgeError::InvalidRequest("belt cell is outside the equipped belt".to_owned()));
                }
                if inv.belt_cell(i32::from(slot)).is_some() {
                    return Err(BridgeError::Denied("belt cell is occupied".to_owned()));
                }
                self.put_container_item_in_belt(client, player_guid, guid, i32::from(slot));
                Ok(MoveItemOutcome::Moved { from, to: ItemLocation::Belt { slot } })
            }
        }
    }
}
