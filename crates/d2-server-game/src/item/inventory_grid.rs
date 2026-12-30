//! Inventory records stay in the order of the selected data bank. Each screen
//! layout has its own class, trade, cube, bank and hireling records.

use std::{fmt, io, ops::RangeInclusive};

use d2_tables::table::Table;

use super::tables::INVENTORY_MEMBER;
use crate::data_source::DataSource;

const STRIDE: usize = 0xf0;

/// Saved item records carry four-bit coordinates, so no page is wider or taller than 16 cells.
pub(crate) const EXTRA_PAGE_MAX_EDGE: u8 = 16;
/// Pages 0 through 4 are the vanilla grids. The saved page field holds `page + 1` in three bits.
pub(crate) const EXTRA_PAGE_IDS: RangeInclusive<u8> = 5..=6;

/// The cells an item covers on a grid page. A client picks the position, so the edges are exact for every `i32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Footprint {
    x: i64,
    y: i64,
    right: i64,
    bottom: i64,
}

impl Footprint {
    pub(crate) fn new((x, y): (i32, i32), (w, h): (i32, i32)) -> Self {
        let (x, y) = (i64::from(x), i64::from(y));
        Self { x, y, right: x + i64::from(w), bottom: y + i64::from(h) }
    }

    fn is_empty(self) -> bool {
        self.right <= self.x || self.bottom <= self.y
    }

    /// Not empty and wholly inside a grid of `cols` by `rows` cells.
    pub(crate) fn fits(self, (cols, rows): (u8, u8)) -> bool {
        self.inside(Self::new((0, 0), (cols.into(), rows.into())))
    }

    /// Not empty and wholly inside `outer`.
    fn inside(self, outer: Self) -> bool {
        !self.is_empty() && self.x >= outer.x && self.y >= outer.y && self.right <= outer.right && self.bottom <= outer.bottom
    }

    /// The two footprints share at least one cell.
    pub(crate) fn overlaps(self, other: Self) -> bool {
        !self.is_empty() && !other.is_empty() && self.x < other.right && other.x < self.right && self.y < other.bottom && other.y < self.bottom
    }

    /// The covered cells that lie on a grid of `width` by `height` cells.
    pub(crate) fn cells(self, width: usize, height: usize) -> impl Iterator<Item = (usize, usize)> {
        let clip = |from: i64, to: i64, len: usize| from.clamp(0, len as i64) as usize..to.clamp(0, len as i64) as usize;
        let columns = clip(self.x, self.right, width);
        clip(self.y, self.bottom, height).flat_map(move |y| columns.clone().map(move |x| (x, y)))
    }
}

/// A cell rectangle on an extra page. A zero width or height is unplaced and contains nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GridRect {
    pub(crate) x: u8,
    pub(crate) y: u8,
    pub(crate) w: u8,
    pub(crate) h: u8,
}

impl GridRect {
    pub(crate) const fn new(x: u8, y: u8, w: u8, h: u8) -> Self {
        Self { x, y, w, h }
    }

    fn footprint(self) -> Footprint {
        Footprint::new((self.x.into(), self.y.into()), (self.w.into(), self.h.into()))
    }

    /// The `w` by `h` footprint at `(x, y)` lies wholly inside the rectangle.
    pub(crate) fn contains(self, x: i32, y: i32, w: i32, h: i32) -> bool {
        Footprint::new((x, y), (w, h)).inside(self.footprint())
    }

    /// The footprint shares at least one cell with the rectangle.
    pub(crate) fn overlaps(self, x: i32, y: i32, w: i32, h: i32) -> bool {
        Footprint::new((x, y), (w, h)).overlaps(self.footprint())
    }

    fn overlaps_rect(self, other: Self) -> bool {
        self.overlaps(i32::from(other.x), i32::from(other.y), i32::from(other.w), i32::from(other.h))
    }
}

/// Why a package's extra page configuration is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtraPageError {
    ReservedPage(u8),
    DuplicatePage(u8),
    BadSize { page: u8 },
    BadCharmRect { page: u8, index: usize },
    OverlappingCharmRects { page: u8 },
}

impl fmt::Display for ExtraPageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::ReservedPage(page) => write!(f, "page {page} is not an extra page id ({EXTRA_PAGE_IDS:?})"),
            Self::DuplicatePage(page) => write!(f, "page {page} is configured twice"),
            Self::BadSize { page } => write!(f, "page {page} must be 1..={EXTRA_PAGE_MAX_EDGE} cells in each direction"),
            Self::BadCharmRect { page, index } => write!(f, "page {page} charm rect {index} is empty or leaves the page"),
            Self::OverlappingCharmRects { page } => write!(f, "page {page} has overlapping charm rects"),
        }
    }
}

impl std::error::Error for ExtraPageError {}

/// One extra player page: its grid size and the rectangles reserved for charms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExtraPage {
    page_id: u8,
    cols: u8,
    rows: u8,
    charm_rects: Vec<GridRect>,
}

impl ExtraPage {
    pub(crate) fn new(page_id: u8, cols: u8, rows: u8, charm_rects: Vec<GridRect>) -> Result<Self, ExtraPageError> {
        if !EXTRA_PAGE_IDS.contains(&page_id) {
            return Err(ExtraPageError::ReservedPage(page_id));
        }
        if !(1..=EXTRA_PAGE_MAX_EDGE).contains(&cols) || !(1..=EXTRA_PAGE_MAX_EDGE).contains(&rows) {
            return Err(ExtraPageError::BadSize { page: page_id });
        }
        let page = Self { page_id, cols, rows, charm_rects };
        for (index, rect) in page.charm_rects.iter().enumerate() {
            if !rect.footprint().fits((cols, rows)) {
                return Err(ExtraPageError::BadCharmRect { page: page_id, index });
            }
            if page.charm_rects[..index].iter().any(|earlier| earlier.overlaps_rect(*rect)) {
                return Err(ExtraPageError::OverlappingCharmRects { page: page_id });
            }
        }
        Ok(page)
    }

    pub(crate) fn page_id(&self) -> u8 {
        self.page_id
    }

    pub(crate) fn dimensions(&self) -> (u8, u8) {
        (self.cols, self.rows)
    }

    pub(crate) fn charm_rects(&self) -> &[GridRect] {
        &self.charm_rects
    }

    /// The part of the page the client shows: the bounding box of the charm rects, or the whole page without any.
    pub(crate) fn visible(&self) -> GridRect {
        self.charm_rects
            .iter()
            .copied()
            .reduce(|a, b| {
                let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                GridRect::new(x, y, (a.x + a.w).max(b.x + b.w) - x, (a.y + a.h).max(b.y + b.h) - y)
            })
            .unwrap_or(GridRect::new(0, 0, self.cols, self.rows))
    }

    /// The index of the charm rect holding the whole `w` by `h` footprint at `(x, y)`.
    pub(crate) fn charm_rect_containing(&self, x: i32, y: i32, w: i32, h: i32) -> Option<usize> {
        self.charm_rects.iter().position(|rect| rect.contains(x, y, w, h))
    }

    /// In the grid, never straddling a charm rect, and only a charm inside one.
    pub(crate) fn placement_allowed(&self, x: i32, y: i32, w: i32, h: i32, charm: bool) -> bool {
        if !Footprint::new((x, y), (w, h)).fits(self.dimensions()) {
            return false;
        }
        if self.charm_rects.iter().all(|rect| !rect.overlaps(x, y, w, h)) {
            return true;
        }
        charm && self.charm_rect_containing(x, y, w, h).is_some()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Layout {
    #[default]
    Legacy,
    Native,
}

impl Layout {
    pub(crate) fn for_data(d2r_schema: bool) -> Self {
        if d2r_schema { Self::Native } else { Self::Legacy }
    }

    fn screen_rows(self) -> usize {
        match self {
            Self::Legacy => 16,
            Self::Native => 15,
        }
    }

    fn bin_bytes(self) -> usize {
        4 + 2 * self.screen_rows() * STRIDE
    }

    pub(crate) fn class_row(self, class: i32, rotw: bool, second_screen: bool) -> Option<usize> {
        let rows: &[usize] = match self {
            Self::Legacy => &[0, 1, 2, 3, 4, 14, 15],
            Self::Native => &[0, 1, 2, 3, 4, 12, 13, 14],
        };
        if class == 7 && !rotw {
            return None;
        }
        let row = *rows.get(usize::try_from(class).ok()?)?;
        Some(row + usize::from(second_screen) * self.screen_rows())
    }

    fn expansion_stash(self) -> usize {
        match self {
            Self::Legacy => 12,
            Self::Native => 10,
        }
    }

    pub(crate) fn hireling_row(self, second_screen: bool) -> usize {
        self.expansion_stash() + 1 + usize::from(second_screen) * self.screen_rows()
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct InventoryGrids {
    layout: Layout,
    rows: Vec<(u8, u8)>,
    extra_pages: Vec<ExtraPage>,
}

impl InventoryGrids {
    /// Character preparation also supports installations with only the text table.
    pub(crate) fn read(archives: &mut DataSource) -> io::Result<Self> {
        let layout = Layout::for_data(archives.is_native_d2r());
        let binary = archives
            .read_gameplay_bounded(INVENTORY_MEMBER, layout.bin_bytes() as u32)
            .map_err(io::Error::other)?;
        if let Some(member) = binary {
            return Self::from_bin(&member.bytes, layout);
        }
        let text = archives.read(r"data\global\excel\inventory.txt").map_err(io::Error::other)?;
        Ok(text.map_or_else(Self::default, |member| {
            Self::from_table(&Table::parse("inventory.txt", &member.bytes), layout)
        }))
    }

    pub(crate) fn from_bin(bytes: &[u8], layout: Layout) -> io::Result<Self> {
        let count = 2 * layout.screen_rows();
        if bytes.len() != layout.bin_bytes() || bytes[..4] != (count as u32).to_le_bytes() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid inventory.bin count or stride"));
        }
        let rows = bytes[4..].chunks_exact(STRIDE).map(|row| (row[0x10], row[0x11])).collect();
        Ok(Self { layout, rows, extra_pages: Vec::new() })
    }

    pub(crate) fn from_table(table: &Table, layout: Layout) -> Self {
        let records = table.records();
        if records.len() != 2 * layout.screen_rows() {
            return Self::default();
        }
        let rows = records.into_iter().map(|row| {
            let dimension = |name| table.get(row, name).trim().parse::<u8>().unwrap_or(0);
            (dimension("gridX"), dimension("gridY"))
        }).collect();
        Self { layout, rows, extra_pages: Vec::new() }
    }

    /// Replace the extra player pages with a mod package's configuration. No page id repeats.
    pub(crate) fn with_extra_pages(mut self, pages: Vec<ExtraPage>) -> Result<Self, ExtraPageError> {
        if let Some(duplicate) = pages.iter().enumerate().find_map(|(i, page)| pages[..i].iter().any(|p| p.page_id == page.page_id).then_some(page.page_id)) {
            return Err(ExtraPageError::DuplicatePage(duplicate));
        }
        self.extra_pages = pages;
        Ok(self)
    }

    /// Configured extra pages in configuration order, which is also the auto-place order.
    pub(crate) fn extra_pages(&self) -> &[ExtraPage] {
        &self.extra_pages
    }

    pub(crate) fn extra_page(&self, page: u8) -> Option<&ExtraPage> {
        self.extra_pages.iter().find(|extra| extra.page_id == page)
    }

    /// Whether `page` is a configured extra page. A vanilla profile has none.
    pub(crate) fn is_extra_page(&self, page: u8) -> bool {
        self.extra_page(page).is_some()
    }

    /// A footprint on `page` lies wholly inside one of its charm rects.
    pub(crate) fn in_charm_rect(&self, page: u8, x: i32, y: i32, w: i32, h: i32) -> bool {
        self.extra_page(page).is_some_and(|extra| extra.charm_rect_containing(x, y, w, h).is_some())
    }

    /// Vanilla pages accept every in-bounds footprint. Extra pages add the charm rect rules.
    pub(crate) fn extra_placement_allowed(&self, page: u8, x: i32, y: i32, w: i32, h: i32, charm: bool) -> bool {
        self.extra_page(page).is_none_or(|extra| extra.placement_allowed(x, y, w, h, charm))
    }

    /// The D2R 10x10 stash and eight-class grid layout.
    pub(crate) fn uses_d2r_layout(&self) -> bool {
        self.layout == Layout::Native
    }

    pub(crate) fn dimensions(&self, record: usize) -> Option<(u8, u8)> {
        // The second hireling record uses -1 for both dimensions.
        if record % self.layout.screen_rows() == self.layout.hireling_row(false) {
            return None;
        }
        let &(w, h) = self.rows.get(record)?;
        (w != 0 && h != 0).then_some((w, h))
    }

    /// The v96 loader admits only its seven classes, even with native tables.
    pub(crate) fn for_class(&self, class: u8) -> Option<[u8; 2]> {
        let row = self.layout.class_row(i32::from(class), false, false)?;
        self.dimensions(row).map(|(w, h)| [w, h])
    }

    /// Use the edition of the admitted native character. Both table banks
    /// contain a Warlock row, but only edition 3 may use it.
    pub(crate) fn native_backpack(&self, class: u8, edition: u8) -> Option<[u8; 2]> {
        if !self.uses_d2r_layout() || !matches!(edition, 1..=3) {
            return None;
        }
        self.page(i32::from(class), 0, edition != 1, edition == 3).map(|(w, h)| [w, h])
    }

    pub(crate) fn page(&self, class: i32, page: u8, expansion: bool, rotw: bool) -> Option<(u8, u8)> {
        if let Some(extra) = self.extra_page(page) {
            return Some(extra.dimensions());
        }
        let backpack = self.layout.class_row(class, expansion && rotw, false);
        // Legacy cube operations may run before the owner class is assigned.
        if backpack.is_none() && (self.uses_d2r_layout() || class != -1) {
            return None;
        }
        if self.uses_d2r_layout() && !expansion && class > 4 {
            return None;
        }
        let row = match page {
            1 => 6,
            2 => 7,
            3 => 9,
            4 if expansion => self.layout.expansion_stash(),
            4 => 8,
            _ => backpack?,
        };
        // A zero-size legacy page rejects every placement. An absent legacy
        // record has different semantics when restoring an unbound inventory.
        if self.uses_d2r_layout() {
            self.dimensions(row)
        } else {
            self.rows.get(row).copied()
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) mod extra_page_tests {
    use std::sync::Arc;

    use d2_items::item_codec::MODE_STORED;

    use super::*;
    use crate::item::{
        generate::{PAGE_NONE, mode},
        ground::{GroundItem, Loot, LootData},
        item_save_replenish_tests::make_item,
        itemtail_tests::compact,
        pickup::Status,
        tables::{ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTables, ItemTypeRow},
    };

    pub(crate) const PLAIN: &[u8; 4] = b"qpt ";
    pub(crate) const BIG: &[u8; 4] = b"big ";
    pub(crate) const CHARM: &[u8; 4] = b"cm1 ";
    const CHARM_TYPE: i16 = 13;

    pub(crate) fn extra_config() -> Vec<ExtraPage> {
        vec![
            ExtraPage::new(5, 8, 4, Vec::new()).unwrap(),
            ExtraPage::new(6, 16, 16, vec![GridRect::new(0, 0, 10, 6)]).unwrap(),
        ]
    }

    fn binary(count: u8) -> Vec<u8> {
        let mut bytes = vec![0; 4 + usize::from(count) * 0xf0];
        bytes[..4].copy_from_slice(&u32::from(count).to_le_bytes());
        for row in 0..count {
            let start = 0x14 + usize::from(row) * 0xf0;
            bytes[start..start + 2].copy_from_slice(&[row + 1, 4]);
        }
        bytes
    }

    pub(crate) fn extra_grids(pages: Vec<ExtraPage>) -> InventoryGrids {
        let mut grids = InventoryGrids::from_bin(&binary(30), Layout::Native).unwrap();
        grids.rows[14] = (10, 4);
        grids.with_extra_pages(pages).unwrap()
    }

    pub(crate) fn extra_loot(pages: Vec<ExtraPage>) -> Loot {
        let item = |code: &[u8; 4], w: u8, h: u8, kind: i16| {
            let mut row = vec![0; ITEMS_STRIDE];
            row[0x80..0x84].copy_from_slice(code);
            row[0x10f..=0x110].copy_from_slice(&[w, h]);
            row[0x11e..0x120].copy_from_slice(&kind.to_le_bytes());
            ItemRow(row)
        };
        let rows = vec![item(PLAIN, 1, 1, 0), item(BIG, 2, 2, 0), item(CHARM, 1, 1, CHARM_TYPE)];
        let types = vec![ItemTypeRow(vec![0; ITEMTYPES_STRIDE]); usize::try_from(CHARM_TYPE).unwrap() + 1];
        let mut tables = ItemTables::synthetic(rows, types, vec![]);
        tables.inventory_grids = extra_grids(pages);
        let mut loot = Loot::new(Arc::new(LootData::new(tables)), 42);
        loot.set_native_inventory_owner(0, 7, 3).unwrap();
        loot
    }

    fn store(loot: &mut Loot, guid: u32, code: &[u8; 4], page: u8, pos: (i32, i32)) {
        let mut item = make_item(&loot.data.tables, guid, code, mode::CONTAINER, page, 0);
        item.pos = pos;
        loot.inventory(0).items.push(item);
    }

    fn fill_page(loot: &mut Loot, first_guid: u32, page: u8, cols: i32, rows: i32) {
        for n in 0..cols * rows {
            store(loot, first_guid + n as u32, PLAIN, page, (n % cols, n / cols));
        }
    }

    fn pick(loot: &mut Loot, guid: u32, code: &[u8; 4]) -> (u8, (i32, i32)) {
        let mut map = crate::item::drop_spot::open_area(1, (0, 0), 8);
        let mut item = make_item(&loot.data.tables, guid, code, mode::GROUND, PAGE_NONE, 0);
        item.pos = (2, 2);
        loot.items.push(GroundItem::new(item, Some(1)));
        let mut picker = crate::item::pickup_tests::picker();
        picker.class_id = 7;
        assert!(!loot.pick_to_inventory(&mut map, 0, &picker, guid));
        let placed = loot.inventory(0).items.iter().find(|i| i.guid == guid).expect("picked item");
        (placed.page, placed.pos)
    }

    fn swap(loot: &mut Loot, cursor: u32, grid: u32, at: (i32, i32)) -> Status {
        let mut packet = vec![0x1F];
        for word in [cursor, grid, at.0 as u32, at.1 as u32] {
            packet.extend_from_slice(&word.to_le_bytes());
        }
        loot.swap_cursor_and_grid_item(0, 1, 7, &packet)
    }

    #[test]
    fn extra_page_configuration_is_validated() {
        let rect = |x, y, w, h| GridRect::new(x, y, w, h);
        for id in [0, 1, 2, 3, 4, 7, 255] {
            assert_eq!(ExtraPage::new(id, 4, 4, vec![]), Err(ExtraPageError::ReservedPage(id)));
        }
        for (cols, rows) in [(0, 4), (4, 0), (17, 4), (4, 17)] {
            assert_eq!(ExtraPage::new(6, cols, rows, vec![]), Err(ExtraPageError::BadSize { page: 6 }));
        }
        assert!(ExtraPage::new(6, 16, 16, vec![rect(0, 0, 16, 16)]).is_ok());
        for bad in [rect(0, 0, 0, 3), rect(0, 0, 3, 0), rect(14, 0, 3, 3), rect(0, 15, 3, 2)] {
            assert_eq!(ExtraPage::new(6, 16, 16, vec![rect(8, 8, 1, 1), bad]), Err(ExtraPageError::BadCharmRect { page: 6, index: 1 }));
        }
        assert_eq!(
            ExtraPage::new(6, 16, 16, vec![rect(0, 0, 4, 4), rect(3, 3, 4, 4)]),
            Err(ExtraPageError::OverlappingCharmRects { page: 6 })
        );
        assert!(ExtraPage::new(6, 16, 16, vec![rect(0, 0, 4, 4), rect(4, 0, 4, 4)]).is_ok());
        let twice = vec![ExtraPage::new(6, 4, 4, vec![]).unwrap(), ExtraPage::new(6, 8, 8, vec![]).unwrap()];
        assert_eq!(InventoryGrids::default().with_extra_pages(twice).unwrap_err(), ExtraPageError::DuplicatePage(6));
    }

    #[test]
    fn rects_follow_the_container_oracle() {
        let rect = GridRect::new(2, 1, 4, 3);
        assert!(rect.contains(2, 1, 4, 3) && rect.contains(5, 3, 1, 1));
        assert!(!rect.contains(1, 1, 1, 1) && !rect.contains(5, 3, 2, 1) && !rect.contains(2, 3, 1, 2));
        assert!(rect.overlaps(5, 3, 3, 3) && rect.overlaps(0, 0, 3, 2));
        assert!(!rect.overlaps(6, 1, 2, 2) && !rect.overlaps(2, 4, 4, 1) && !rect.overlaps(0, 0, 2, 5));
        assert!(!GridRect::default().contains(0, 0, 1, 1) && !GridRect::default().overlaps(0, 0, 1, 1));
    }

    #[test]
    fn charm_rects_hold_only_charms_and_nothing_straddles_them() {
        let grids = extra_grids(extra_config());
        let page = grids.extra_page(6).unwrap();
        assert_eq!(page.charm_rect_containing(0, 0, 1, 1), Some(0));
        assert_eq!(page.charm_rect_containing(9, 5, 1, 1), Some(0));
        assert_eq!(page.charm_rect_containing(9, 5, 2, 1), None);
        assert!(page.placement_allowed(3, 3, 1, 1, true) && !page.placement_allowed(3, 3, 1, 1, false));
        assert!(page.placement_allowed(10, 0, 2, 2, false) && page.placement_allowed(10, 0, 1, 1, true));
        assert!(!page.placement_allowed(9, 0, 2, 2, false) && !page.placement_allowed(9, 0, 2, 2, true));
        assert!(!page.placement_allowed(15, 15, 2, 1, false) && !page.placement_allowed(-1, 0, 1, 1, true));
        assert!(grids.in_charm_rect(6, 0, 0, 1, 1) && !grids.in_charm_rect(6, 10, 0, 1, 1) && !grids.in_charm_rect(5, 0, 0, 1, 1));
        assert!(grids.extra_placement_allowed(5, 7, 3, 1, 1, false) && grids.extra_placement_allowed(4, 0, 0, 1, 1, false));
    }

    #[test]
    fn vanilla_profiles_have_no_extra_pages() {
        let plain = extra_grids(Vec::new());
        assert!(plain.extra_pages().is_empty() && !plain.is_extra_page(6));
        assert!(plain.extra_placement_allowed(6, 0, 0, 1, 1, false) && !plain.in_charm_rect(6, 0, 0, 1, 1));
        let extra = extra_grids(extra_config());
        assert_eq!(extra.extra_pages().iter().map(ExtraPage::page_id).collect::<Vec<_>>(), [5, 6]);
        for page in 0..=4 {
            assert_eq!(extra.page(7, page, true, true), plain.page(7, page, true, true), "page {page}");
        }
        assert_eq!((extra.page(7, 5, true, true), extra.page(7, 6, true, true)), (Some((8, 4)), Some((16, 16))));
        assert_eq!(plain.page(7, 6, true, true), plain.page(7, 0, true, true));
        assert_eq!(extra.extra_page(6).unwrap().charm_rects(), [GridRect::new(0, 0, 10, 6)]);
    }

    #[test]
    fn pickup_overflows_to_extra_pages_in_configured_order() {
        let mut loot = extra_loot(vec![ExtraPage::new(5, 8, 4, Vec::new()).unwrap(), ExtraPage::new(6, 16, 16, Vec::new()).unwrap()]);
        fill_page(&mut loot, 1000, 0, 10, 4);
        assert_eq!(pick(&mut loot, 1, PLAIN), (5, (0, 0)));
        fill_page(&mut loot, 2000, 5, 8, 3);
        assert_eq!(pick(&mut loot, 2, BIG), (6, (0, 0)));
        assert_eq!(pick(&mut loot, 3, PLAIN), (5, (0, 3)));
        assert_eq!(pick(&mut loot, 4, BIG), (6, (2, 0)));
        assert!(loot.unported.is_empty(), "{:?}", loot.unported);
    }

    /// The client draws only the charm rect of a page that has one: a pickup elsewhere on it would be out of reach.
    #[test]
    fn a_pickup_never_lands_outside_the_charm_rect_of_a_page() {
        let refused = |loot: &mut Loot, guid, code: &[u8; 4]| {
            let before = loot.inventory(0).items.len();
            let mut map = crate::item::drop_spot::open_area(1, (0, 0), 8);
            let mut item = make_item(&loot.data.tables, guid, code, mode::GROUND, PAGE_NONE, 0);
            item.pos = (2, 2);
            loot.items.push(GroundItem::new(item, Some(1)));
            let mut picker = crate::item::pickup_tests::picker();
            picker.class_id = 7;
            loot.pick_to_inventory(&mut map, 0, &picker, guid);
            loot.items.iter().any(|ground| ground.item.guid == guid && ground.item.mode == mode::GROUND)
                && loot.inventory(0).items.len() == before
        };
        let mut loot = extra_loot(vec![ExtraPage::new(6, 16, 16, vec![GridRect::new(0, 0, 10, 6)]).unwrap()]);
        // An item stored outside the rect earlier stays where it is.
        store(&mut loot, 1, PLAIN, 6, (12, 9));
        fill_page(&mut loot, 1000, 0, 10, 4);
        for (guid, code) in [(2, PLAIN), (3, BIG)] {
            assert!(refused(&mut loot, guid, code), "item {guid} left the ground");
        }
        assert_eq!(pick(&mut loot, 4, CHARM), (6, (0, 0)));
        loot.inventory(0).items.retain(|item| item.guid != 4);
        for n in 0..60 {
            store(&mut loot, 3000 + n, CHARM, 6, (n as i32 % 10, n as i32 / 10));
        }
        assert!(refused(&mut loot, 5, CHARM), "a charm left the ground with the charm rect full");
        let kept = loot.inventory(0).items.iter().find(|item| item.guid == 1).unwrap();
        assert_eq!((kept.page, kept.pos), (6, (12, 9)));

        // Between two rects the client shows the page too.
        let rects = vec![GridRect::new(0, 0, 2, 2), GridRect::new(4, 0, 2, 2)];
        let mut loot = extra_loot(vec![ExtraPage::new(6, 16, 16, rects).unwrap()]);
        fill_page(&mut loot, 1000, 0, 10, 4);
        assert_eq!(pick(&mut loot, 2, BIG), (6, (2, 0)));
        assert!(refused(&mut loot, 3, BIG));
    }

    #[test]
    fn a_charm_prefers_a_charm_rect_before_any_other_cell() {
        let mut loot = extra_loot(extra_config());
        fill_page(&mut loot, 1000, 0, 10, 4);
        assert_eq!(pick(&mut loot, 1, CHARM), (6, (0, 0)));
        assert_eq!(pick(&mut loot, 2, CHARM), (6, (1, 0)));
    }

    #[test]
    fn a_full_backpack_without_extra_pages_leaves_the_item_on_the_ground() {
        let mut loot = extra_loot(Vec::new());
        fill_page(&mut loot, 1000, 0, 10, 4);
        let mut map = crate::item::drop_spot::open_area(1, (0, 0), 8);
        let item = make_item(&loot.data.tables, 5, PLAIN, mode::GROUND, PAGE_NONE, 0);
        loot.items.push(GroundItem::new(item, Some(1)));
        let mut picker = crate::item::pickup_tests::picker();
        picker.class_id = 7;
        loot.pick_to_inventory(&mut map, 0, &picker, 5);
        assert_eq!(loot.items.len(), 1);
        assert!(loot.inventory(0).items.iter().all(|i| i.page == 0));
    }

    #[test]
    fn swaps_follow_the_charm_rect_rules_and_keep_pages() {
        let mut loot = extra_loot(extra_config());
        store(&mut loot, 10, CHARM, 6, (2, 2));
        store(&mut loot, 11, PLAIN, 6, (12, 2));
        store(&mut loot, 12, PLAIN, 0, (0, 0));
        let cursor = |loot: &mut Loot, guid, code: &[u8; 4]| {
            loot.inventory(0).items.retain(|i| i.mode != mode::CURSOR);
            let item = make_item(&loot.data.tables, guid, code, mode::CURSOR, PAGE_NONE, 0);
            loot.inventory(0).items.push(item);
        };
        cursor(&mut loot, 20, PLAIN);
        assert_eq!(swap(&mut loot, 20, 10, (2, 2)), Status::BadParams);
        cursor(&mut loot, 21, BIG);
        assert_eq!(swap(&mut loot, 21, 11, (9, 0)), Status::BadParams);
        assert_eq!(swap(&mut loot, 21, 11, (16, 0)), Status::BadParams);
        cursor(&mut loot, 22, CHARM);
        assert_eq!(swap(&mut loot, 22, 10, (2, 2)), Status::Ok);
        let placed = loot.inventory(0).items.iter().find(|i| i.guid == 22).unwrap().clone();
        assert_eq!((placed.mode, placed.page, placed.pos), (mode::CONTAINER, 6, (2, 2)));
        assert_eq!(loot.inventory(0).items.iter().find(|i| i.guid == 10).unwrap().mode, mode::CURSOR);
        assert_eq!(swap(&mut loot, 10, 11, (12, 2)), Status::Ok);
        let moved = loot.inventory(0).items.iter().find(|i| i.guid == 10).unwrap();
        assert_eq!((moved.page, moved.pos), (6, (12, 2)));
        cursor(&mut loot, 23, BIG);
        assert_eq!(swap(&mut loot, 23, 12, (0, 0)), Status::Ok);
        assert!(loot.unported.is_empty(), "{:?}", loot.unported);
    }

    const FAR_CELLS: [(i32, i32); 6] =
        [(i32::MAX, 0), (0, i32::MAX), (i32::MAX, i32::MAX), (i32::MAX - 1, 0), (0, i32::MAX - 1), (i32::MAX - 1, i32::MAX - 1)];

    fn far_loot() -> Loot {
        let mut loot = extra_loot(extra_config());
        store(&mut loot, 10, PLAIN, 0, (3, 3));
        store(&mut loot, 11, CHARM, 6, (2, 2));
        let item = make_item(&loot.data.tables, 20, BIG, mode::CURSOR, PAGE_NONE, 0);
        loot.inventory(0).items.push(item);
        loot
    }

    fn places(loot: &mut Loot) -> Vec<(u32, u8, u8, (i32, i32))> {
        loot.inventory(0).items.iter().map(|i| (i.guid, i.mode, i.page, i.pos)).collect()
    }

    #[test]
    fn a_far_cell_never_fits_a_grid() {
        let mut loot = far_loot();
        let data = Arc::clone(&loot.data);
        let item = loot.inventory(0).items.last().unwrap().clone();
        for at in FAR_CELLS {
            assert!(!loot.inventory(0).grid_fits(&data.tables, (10, 4), &item, at), "{at:?}");
        }
    }

    #[test]
    fn a_far_cell_is_outside_every_rect_and_page() {
        let grids = extra_grids(extra_config());
        for (x, y) in FAR_CELLS {
            assert!(!GridRect::new(0, 0, 10, 6).contains(x, y, 2, 2), "{x} {y}");
            assert!(!GridRect::new(0, 0, 10, 6).overlaps(x, y, 2, 2), "{x} {y}");
            assert!(!grids.extra_placement_allowed(6, x, y, 2, 2, true), "{x} {y}");
        }
    }

    #[test]
    fn a_far_cell_is_refused_by_the_bridge() {
        let mut loot = far_loot();
        let data = Arc::clone(&loot.data);
        let class_id = loot.inventory(0).items.last().unwrap().class_id;
        for at in FAR_CELLS {
            assert!(loot.inventory(0).check_grid_placement(&data.tables, 0, class_id, None, at).is_err(), "{at:?}");
        }
    }

    #[test]
    fn a_store_command_with_a_far_cell_leaves_the_item_on_the_cursor() {
        for (x, y) in FAR_CELLS {
            let mut loot = far_loot();
            let before = places(&mut loot);
            let mut packet = vec![0x18];
            for word in [20, x as u32, y as u32, 0] {
                packet.extend_from_slice(&word.to_le_bytes());
            }
            assert_eq!(loot.item_to_inventory(0, 1, 7, &packet, true), Status::BadParams, "{x} {y}");
            assert_eq!(places(&mut loot), before, "{x} {y}");
        }
    }

    #[test]
    fn a_swap_command_with_a_far_cell_moves_neither_item() {
        for at in FAR_CELLS {
            for grid in [10, 11] {
                let mut loot = far_loot();
                let before = places(&mut loot);
                assert_eq!(swap(&mut loot, 20, grid, at), Status::BadParams, "{at:?}");
                assert_eq!(places(&mut loot), before, "{at:?}");
            }
        }
    }

    #[test]
    fn saved_extra_page_records_restore_inside_the_configured_grid_only() {
        let stored = |x, y, page| {
            let mut item = compact(PLAIN, MODE_STORED, x, y);
            item.page = page;
            item
        };
        let records = [stored(15, 15, 7), stored(16, 0, 7), stored(0, 16, 7), stored(7, 3, 6), stored(8, 3, 6), stored(15, 15, 7)];
        let mut loot = extra_loot(extra_config());
        let restored = loot.restore_carried(0, &records, 0);
        assert_eq!(restored.iter().map(|r| r.record).collect::<Vec<_>>(), [0, 3]);
        let pages: Vec<_> = loot.inventory(0).items.iter().map(|i| (i.page, i.pos)).collect();
        assert_eq!(pages, [(6, (15, 15)), (5, (7, 3))]);
        let charm = {
            let mut item = compact(CHARM, MODE_STORED, 4, 4);
            item.page = 7;
            item
        };
        assert_eq!(extra_loot(extra_config()).restore_carried(0, &[charm], 0).len(), 1);
    }
}
