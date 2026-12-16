//! Classic 1.13c carry1 rule: a player may carry several copies of a carry1 unique, but only one
//! active copy gives its stats. The others behave like items whose requirements are not met.
//! The active copy depends only on where the copies lie (a reload keeps the same copy): a charm
//! rectangle of an extra player page first, then the top row, the left column and the unit id.

use std::collections::BTreeMap;

use crate::item::{
    drop::quality,
    generate::{Item, mode},
    inventory_grid::InventoryGrids,
    pickup::{PAGE_INVENTORY, item_footprint},
    tables::{ItemTables, u16_at},
};

/// Where a stored copy lies for the duplicate rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Not on a counting page (cube, stash, ...): not a copy of the rule.
    Other,
    /// The backpack or a charm rectangle of an extra page: a copy that may be the active one.
    Charm,
    /// An extra page outside its charm rectangles: never active, never gives its bonus.
    OutsideRect,
}

/// The place of the `w` by `h` footprint at `(x, y)` on `page`.
pub(crate) fn place_of(grids: &InventoryGrids, page: u8, x: i32, y: i32, w: i32, h: i32) -> Place {
    if page == PAGE_INVENTORY {
        Place::Charm
    } else if !grids.is_extra_page(page) {
        Place::Other
    } else if grids.in_charm_rect(page, x, y, w, h) {
        Place::Charm
    } else {
        Place::OutsideRect
    }
}

/// One stored copy of a carry1 unique on a page whose charms count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Copy {
    guid: u32,
    page: u8,
    extra: bool,
    x: i32,
    y: i32,
}

impl Copy {
    pub(crate) fn new(grids: &InventoryGrids, guid: u32, page: u8, x: i32, y: i32) -> Self {
        Self { guid, page, extra: grids.is_extra_page(page), x, y }
    }

    /// Extra pages first, then the top row, the left column, and the unit id to break a tie.
    fn order(&self) -> (bool, u8, i32, i32, u32) {
        (!self.extra, self.page, self.y, self.x, self.guid)
    }
}

/// The index of the active copy among `copies` (all of one unique), or `None` when there is none.
pub(crate) fn pick_active(copies: &[Copy]) -> Option<usize> {
    copies.iter().enumerate().min_by_key(|(_, copy)| copy.order()).map(|(at, _)| at)
}

/// The ruleset lets a player carry more than one copy of a carry1 unique.
pub(crate) fn duplicates_allowed(tables: &ItemTables) -> bool {
    tables.game_rules().is_classic_113c_extended()
}

/// The unique row has its carry1 cell set (a restriction group in native tables, a flag bit in legacy ones).
pub(crate) fn is_carry1(tables: &ItemTables, unique_index: i32) -> bool {
    let Some(row) = usize::try_from(unique_index).ok().and_then(|at| tables.uniques.get(at)).map(|unique| &unique.row) else { return false };
    if tables.uses_d2r_schema() {
        row.len() >= 0x34 && u16_at(row, 0x32) > 0
    } else {
        row.get(0x2C).is_some_and(|b| b & 4 != 0)
    }
}

/// The guids of the carried carry1 copies that give no stats: every counting copy but the active
/// one of its unique. Empty unless the ruleset allows duplicates.
pub(crate) fn inactive_copies(tables: &ItemTables, items: &[Item]) -> Vec<u32> {
    if !duplicates_allowed(tables) {
        return Vec::new();
    }
    let mut groups: BTreeMap<i32, Vec<Copy>> = BTreeMap::new();
    for item in items {
        if item.mode != mode::CONTAINER || item.quality != quality::UNIQUE || !is_carry1(tables, item.file_index) {
            continue;
        }
        let (w, h) = item_footprint(tables, item.class_id).unwrap_or((1, 1));
        if place_of(&tables.inventory_grids, item.page, item.pos.0, item.pos.1, w, h) == Place::Charm {
            groups.entry(item.file_index).or_default().push(Copy::new(&tables.inventory_grids, item.guid, item.page, item.pos.0, item.pos.1));
        }
    }
    let mut inactive = Vec::new();
    for copies in groups.values().filter(|copies| copies.len() > 1) {
        let active = pick_active(copies);
        inactive.extend(copies.iter().enumerate().filter(|(at, _)| Some(*at) != active).map(|(_, copy)| copy.guid));
    }
    inactive
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        item::inventory_grid::{ExtraPage, GridRect},
        ruleset::classic_113c::golden::Golden,
    };

    const GOLDEN: &str = include_str!("golden/charm_dup.tsv");
    const CHARM_PAGE: u8 = 6;

    fn extra_grids(rect: GridRect) -> InventoryGrids {
        InventoryGrids::default().with_extra_pages(vec![ExtraPage::new(CHARM_PAGE, 16, 16, vec![rect]).unwrap()]).unwrap()
    }

    #[test]
    fn golden_pair_order_matches_the_oracle() {
        let golden = Golden::parse(GOLDEN).unwrap();
        let grids = extra_grids(GridRect::new(0, 0, 10, 6));
        let mut rows = 0;
        for r in golden.records().filter(|r| r["op"] == 0) {
            let copy = |p: &str| Copy::new(&grids, r[format!("{p}_id").as_str()] as u32, r[format!("{p}_page").as_str()] as u8, r[format!("{p}_x").as_str()] as i32, r[format!("{p}_y").as_str()] as i32);
            let (a, b) = (copy("a"), copy("b"));
            assert_eq!(a.order() < b.order(), r["result"] == 1, "{a:?} before {b:?}");
            assert_eq!(pick_active(&[a, b]), Some(usize::from(b.order() < a.order())));
            rows += 1;
        }
        assert!(rows > 600);
    }

    #[test]
    fn golden_places_match_the_oracle() {
        let golden = Golden::parse(GOLDEN).unwrap();
        let mut rows = 0;
        for r in golden.records().filter(|r| r["op"] == 1) {
            let whole = r["tab_found"] == 0;
            let rect = if whole { GridRect::new(0, 0, 16, 16) } else { GridRect::new(r["tab_x"] as u8, r["tab_y"] as u8, r["tab_w"] as u8, r["tab_h"] as u8) };
            let got = match place_of(&extra_grids(rect), r["a_page"] as u8, r["a_x"] as i32, r["a_y"] as i32, 1, 1) {
                Place::Other => 0,
                Place::Charm => 1,
                Place::OutsideRect => 2,
            };
            assert_eq!(got, r["result"], "{r:?}");
            rows += 1;
        }
        assert!(rows > 300);
    }

    #[test]
    fn picks_the_active_copy_like_the_oracle_vectors() {
        let grids = extra_grids(GridRect::new(0, 0, 10, 6));
        let c = |guid, page, x, y| Copy::new(&grids, guid, page, x, y);
        assert_eq!(pick_active(&[]), None);
        assert_eq!(pick_active(&[c(10, 0, 3, 1)]), Some(0));
        assert_eq!(pick_active(&[c(20, 0, 0, 0), c(21, CHARM_PAGE, 5, 3)]), Some(1), "the charm page beats the backpack");
        assert_eq!(pick_active(&[c(31, 0, 4, 1), c(30, 0, 6, 0)]), Some(1), "top row first");
        assert_eq!(pick_active(&[c(41, 0, 4, 2), c(40, 0, 1, 2)]), Some(1), "then the left column");
        assert_eq!(pick_active(&[c(60, 0, 0, 0), c(61, CHARM_PAGE, 9, 3), c(62, CHARM_PAGE, 2, 3)]), Some(2));
        assert_eq!(pick_active(&[c(71, 0, 0, 0), c(70, 0, 0, 0)]), Some(1), "the unit id breaks a tie");
    }
}
