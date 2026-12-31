//! Stage both sides of a transfer before publishing any inventory or account changes.
use std::{collections::BTreeSet, io, sync::Arc};

use d2_gs::stash::{Action, Slot, Tab};
use d2_mod::BridgeError;
use d2_save::{
    layout::d2r_item_lists::Record,
    stash::{EXTENDED_GRID_WIDTH, GOLD_LIMIT, MATERIAL_LIMIT, Stash, item_code, set_stack_count, stack_count},
};
use d2_tables::TxtSaveTables;

use super::{LivePlayer, LiveWorld, Peer, STAT_GOLDBANK, UnitType, pmode};
use crate::{
    character::native_items::{read_record, record},
    item::{
        generate::mode,
        ground::{Loot, LootData},
        native,
        pickup::{Inventory, UPDATE_PUT_IN_CONTAINER},
        tables::ItemTables,
    },
    monster::live::stat,
    world::shrines::distance_to_xy,
};

pub(super) struct Source {
    pub(super) tables: Arc<TxtSaveTables>,
    pub(super) save: Arc<d2_save::d2r::D2rSave>,
    pub(super) original: super::LiveSave,
}

fn invalid(reason: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

fn class(tables: &ItemTables, r: &Record) -> io::Result<i32> {
    tables.class_from_code(u32::from_le_bytes(item_code(&r.item)?)).ok_or_else(|| invalid("unknown stash base"))
}

fn shape(tables: &ItemTables, r: &Record) -> io::Result<(u8, u8)> {
    let row = tables.item(class(tables, r)?).ok_or_else(|| invalid("missing stash base"))?;
    match (row.inv_width(), row.inv_height()) {
        size @ (1..=10, 1..=10) => Ok(size),
        _ => Err(invalid("invalid stash footprint")),
    }
}

fn position(r: &Record) -> io::Result<(u8, u8)> {
    let p = r.item.stored.as_ref().ok_or_else(|| invalid("missing stored position"))?;
    Ok((p.x, p.y))
}

fn place(r: &mut Record, tab: Tab, x: u8, y: u8) -> io::Result<()> {
    let p = r.item.stored.as_mut().ok_or_else(|| invalid("missing stored position"))?;
    p.page = if tab == Tab::Backpack { 1 } else { 5 };
    p.x = x;
    p.y = y;
    Ok(())
}

/// Occupancy rows; vanilla pages cap at 10x10, named tabs at the extended 16x16 grid.
struct Grid {
    rows: [u16; 16],
    cap: u8,
}

impl Default for Grid {
    fn default() -> Self {
        Self { rows: [0; 16], cap: 10 }
    }
}

impl Grid {
    fn wide() -> Self {
        Self { cap: EXTENDED_GRID_WIDTH, ..Self::default() }
    }

    fn reserve(&mut self, (x, y): (u8, u8), (w, h): (u8, u8), (width, height): (u8, u8)) -> bool {
        if width > self.cap || height > self.cap || x.saturating_add(w) > width || y.saturating_add(h) > height {
            return false;
        }
        let mask = (((1u32 << w) - 1) << x) as u16;
        let rows = &mut self.rows[usize::from(y)..usize::from(y + h)];
        if rows.iter().any(|row| row & mask != 0) {
            return false;
        }
        for row in rows {
            *row |= mask;
        }
        true
    }

    fn first(&mut self, size: (u8, u8), bounds: (u8, u8)) -> Option<(u8, u8)> {
        (0..bounds.1).flat_map(|y| (0..bounds.0).map(move |x| (x, y))).find(|&at| self.reserve(at, size, bounds))
    }

    fn load(tables: &ItemTables, items: &[Record], tab: Tab, bounds: (u8, u8)) -> io::Result<Self> {
        Self::default().fill(tables, items, if tab == Tab::Backpack { 1 } else { 5 }, bounds)
    }

    fn fill(mut self, tables: &ItemTables, items: &[Record], page: u8, bounds: (u8, u8)) -> io::Result<Self> {
        for r in items {
            if r.item.mode != 0
                || r.item.stored.as_ref().is_none_or(|p| p.page != page)
                || stack_count(&r.item)?.unwrap_or(0) != 0
                || !self.reserve(position(r)?, shape(tables, r)?, bounds)
            {
                return Err(invalid("invalid stash grid placement"));
            }
        }
        Ok(self)
    }
}

fn shared_grid_bounds() -> (u8, u8) {
    (10, 10)
}

fn local_grid_bounds(tables: &ItemTables, inv: &Inventory, class: u8) -> ((u8, u8), (u8, u8)) {
    let backpack = inv.page_grid(tables, i32::from(class), 0).unwrap_or((10, 4));
    let personal = inv.page_grid(tables, i32::from(class), 4).unwrap_or(if inv.expansion { (10, 10) } else { (6, 4) });
    (backpack, personal)
}

fn item_code_str(r: &Record) -> String {
    item_code(&r.item)
        .ok()
        .and_then(|bytes| std::str::from_utf8(&bytes).ok().map(|s| s.trim().to_owned()))
        .unwrap_or_else(|| "?".to_owned())
}

fn material(tables: &ItemTables, r: &Record) -> io::Result<Option<u16>> {
    let id = class(tables, r)?;
    if !tables.advanced_stash_stackable(id) || !r.socketed.is_empty() {
        return Ok(None);
    }
    Ok(Some(u16::try_from(id).map_err(invalid)?))
}

fn validate(tables: &ItemTables, save: &TxtSaveTables, stash: &Stash) -> io::Result<()> {
    let mut ids = BTreeSet::new();
    for tab in stash.pages.iter().chain([&stash.materials]) {
        if tab.season() != 0 {
            return Err(invalid("unexpected stash season"));
        }
        if tab.gold > GOLD_LIMIT {
            return Err(invalid("stash gold exceeds limit"));
        }
        for r in &tab.items {
            read_record(r, false, save)?;
            for child in &r.socketed {
                if stack_count(&child.item)?.unwrap_or(0) != 0 {
                    return Err(invalid("counted socket filler"));
                }
            }
        }
    }
    for (i, tab) in stash.pages.iter().enumerate() {
        Grid::load(tables, &tab.items, Tab::Shared(i as u8), shared_grid_bounds())?;
    }
    for r in &stash.materials.items {
        let id = material(tables, r)?.ok_or_else(|| invalid("ineligible material"))?;
        if r.item.mode != 0 || r.item.stored.as_ref().is_none_or(|p| p.page != 5) || !matches!(stack_count(&r.item)?, Some(1..=MATERIAL_LIMIT)) || !ids.insert(id) {
            return Err(invalid("invalid or duplicate material stack"));
        }
    }
    stash.encode_native(save)?;
    Ok(())
}

/// Named extra stash tabs of the extended profile, for the wiring lanes that expose them.
#[allow(dead_code)]
pub mod named_tabs {
    use std::io;

    use d2_save::{
        layout::d2r_item_lists::Record,
        stash::{
            EXTENDED_GRID_HEIGHT, EXTENDED_GRID_WIDTH, ExtendedSection, ExtendedStash, GOLD_LIMIT, TAB_KIND_EXTENDED_GRID,
            Tab as SavedTab, stack_count,
        },
    };

    use super::{Grid, class, invalid, position, shape};
    use crate::item::tables::ItemTables;

    /// Allow and deny lists of `itemtypes.txt` codes. An empty allow list admits every type. Membership follows
    /// the type hierarchy, so a parent code such as `weap` covers its children.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct ItemFilter {
        allow: Vec<[u8; 4]>,
        deny: Vec<[u8; 4]>,
    }

    fn type_code(text: &str) -> io::Result<[u8; 4]> {
        let text = text.trim();
        if text.is_empty() || text.len() > 4 || !text.is_ascii() {
            return Err(invalid("invalid item type code in stash tab filter"));
        }
        let mut code = [b' '; 4];
        code[..text.len()].copy_from_slice(text.as_bytes());
        Ok(code)
    }

    fn type_codes(list: &str) -> io::Result<Vec<[u8; 4]>> {
        list.split(',').map(str::trim).filter(|code| !code.is_empty()).map(type_code).collect()
    }

    /// Type rows pad short codes with spaces or zero bytes depending on the table source.
    fn normal_type_code(code: [u8; 4]) -> [u8; 4] {
        code.map(|b| if b == 0 { b' ' } else { b })
    }

    impl ItemFilter {
        /// Codes as written in config, comma separated (for example `"rune, gem"`).
        pub fn parse(allow: &str, deny: &str) -> io::Result<Self> {
            Ok(Self { allow: type_codes(allow)?, deny: type_codes(deny)? })
        }

        pub fn allow(&self) -> &[[u8; 4]] {
            &self.allow
        }

        pub fn deny(&self) -> &[[u8; 4]] {
            &self.deny
        }

        pub fn is_open(&self) -> bool {
            self.allow.is_empty() && self.deny.is_empty()
        }

        fn type_index(tables: &ItemTables, code: [u8; 4]) -> io::Result<i32> {
            // Row 0 is the catch-all `none` type that every class descends from, so it never names a filter.
            (1..)
                .map_while(|i| Some((i, tables.item_type_row(i)?)))
                .find_map(|(i, row)| (normal_type_code(row.code()) == code).then_some(i))
                .ok_or_else(|| invalid("unknown item type in stash tab filter"))
        }

        fn any(tables: &ItemTables, class: i32, codes: &[[u8; 4]]) -> io::Result<bool> {
            for &code in codes {
                if tables.is_a(class, Self::type_index(tables, code)?) {
                    return Ok(true);
                }
            }
            Ok(false)
        }

        /// Whether the base item class may be stored. An unknown type code is a configuration error.
        pub fn permits_class(&self, tables: &ItemTables, class: i32) -> io::Result<bool> {
            Ok((self.allow.is_empty() || Self::any(tables, class, &self.allow)?) && !Self::any(tables, class, &self.deny)?)
        }
    }

    /// One configured extra stash tab: a unique name, its own grid size (at most 16x16) and an item filter.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct CustomTab {
        name: String,
        width: u8,
        height: u8,
        filter: ItemFilter,
    }

    impl CustomTab {
        pub fn new(name: &str, width: u8, height: u8, filter: ItemFilter) -> io::Result<Self> {
            let name = name.trim();
            if name.is_empty() || name.len() > 32 || name.chars().any(char::is_control) {
                return Err(invalid("invalid stash tab name"));
            }
            if !(1..=EXTENDED_GRID_WIDTH).contains(&width) || !(1..=EXTENDED_GRID_HEIGHT).contains(&height) {
                return Err(invalid("stash tab grid must be within 16x16"));
            }
            Ok(Self { name: name.to_owned(), width, height, filter })
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        pub fn size(&self) -> (u8, u8) {
            (self.width, self.height)
        }

        pub fn filter(&self) -> &ItemFilter {
            &self.filter
        }
    }

    /// A cell of an extra tab, addressed by its index in the layout rather than by the wire tab numbers.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CustomSlot {
        pub tab: u8,
        pub x: u8,
        pub y: u8,
    }

    /// The ordered extra tabs. Tab `i` is stored as the `i`-th extended grid section of an [`ExtendedStash`], so
    /// the order is part of the save and only the names, filters and trailing additions may change in config.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct TabLayout {
        tabs: Vec<CustomTab>,
    }

    fn grid_tabs(stash: &mut ExtendedStash) -> impl Iterator<Item = &mut SavedTab> {
        stash.sections.iter_mut().filter_map(|s| match s {
            ExtendedSection::ExtendedGrid(tab) => Some(tab),
            _ => None,
        })
    }

    impl TabLayout {
        pub fn new(tabs: Vec<CustomTab>) -> io::Result<Self> {
            if tabs.len() > usize::from(u8::MAX) {
                return Err(invalid("too many stash tabs"));
            }
            for (i, tab) in tabs.iter().enumerate() {
                if tabs[..i].iter().any(|other| other.name.eq_ignore_ascii_case(&tab.name)) {
                    return Err(invalid("duplicate stash tab name"));
                }
            }
            Ok(Self { tabs })
        }

        pub fn tabs(&self) -> &[CustomTab] {
            &self.tabs
        }

        pub fn is_empty(&self) -> bool {
            self.tabs.is_empty()
        }

        pub fn tab(&self, index: u8) -> Option<&CustomTab> {
            self.tabs.get(usize::from(index))
        }

        pub fn find(&self, name: &str) -> Option<u8> {
            let at = self.tabs.iter().position(|tab| tab.name.eq_ignore_ascii_case(name.trim()))?;
            u8::try_from(at).ok()
        }

        /// A tab filter check for a candidate base item class, without touching any stash.
        pub fn permits(&self, tables: &ItemTables, tab: u8, class: i32) -> io::Result<bool> {
            match self.tab(tab) {
                Some(tab) => tab.filter.permits_class(tables, class),
                None => Ok(false),
            }
        }

        /// The records of one tab, in storage order.
        pub fn items<'a>(&self, stash: &'a ExtendedStash, tab: u8) -> Option<&'a [Record]> {
            self.tab(tab)?;
            stash.extended_grid_tabs().nth(usize::from(tab)).map(|t| t.items.as_slice())
        }

        /// An empty extended stash holding this layout's tabs after the given vanilla-style pages.
        pub fn empty_stash(&self, regular_pages: usize, extra_advanced_tabs: usize) -> ExtendedStash {
            ExtendedStash::empty(regular_pages, extra_advanced_tabs, self.tabs.len())
        }

        /// Append empty grid sections for tabs newly added to the config, ahead of the Chronicle. Never removes.
        pub fn ensure(&self, stash: &mut ExtendedStash) {
            let have = stash.extended_grid_tabs().count();
            let at = stash.sections.iter().position(|s| matches!(s, ExtendedSection::Chronicle(_))).unwrap_or(stash.sections.len());
            for _ in have..self.tabs.len() {
                stash.sections.insert(at, ExtendedSection::ExtendedGrid(SavedTab::empty_extended(TAB_KIND_EXTENDED_GRID)));
            }
        }

        /// Check every extra tab of an admitted stash against the layout: the tab count, each grid placement and
        /// the filters. A stash saved under a different layout is refused rather than reshaped.
        pub fn validate(&self, tables: &ItemTables, stash: &ExtendedStash) -> io::Result<()> {
            if stash.extended_grid_tabs().count() != self.tabs.len() {
                return Err(invalid("stash tab count does not match the configured tabs"));
            }
            for (config, tab) in self.tabs.iter().zip(stash.extended_grid_tabs()) {
                if tab.season() != 0 || tab.gold > GOLD_LIMIT {
                    return Err(invalid("invalid stash tab header"));
                }
                Grid::wide().fill(tables, &tab.items, 5, config.size())?;
                for r in &tab.items {
                    if !config.filter.permits_class(tables, class(tables, r)?)? {
                        return Err(invalid("stash item violates its tab filter"));
                    }
                }
            }
            Ok(())
        }

        fn occupied(&self, tables: &ItemTables, tab: &CustomTab, items: &[Record]) -> io::Result<Grid> {
            Grid::wide().fill(tables, items, 5, tab.size())
        }

        /// Store `record` in an extra tab at `at`, or at the first free cell. `Ok(None)` is a refused request
        /// (unknown or withdraw-only tab, filtered type, stacked unit, no room); the stash is then unchanged.
        pub fn add(
            &self,
            tables: &ItemTables,
            stash: &mut ExtendedStash,
            tab: u8,
            at: Option<(u8, u8)>,
            mut record: Record,
        ) -> io::Result<Option<(u8, u8)>> {
            let Some(config) = self.tab(tab) else { return Ok(None) };
            let Some(target) = grid_tabs(stash).nth(usize::from(tab)) else {
                return Err(invalid("stash tab count does not match the configured tabs"));
            };
            if target.withdraw_only()
                || record.item.mode != 0
                || stack_count(&record.item)?.unwrap_or(0) != 0
                || !config.filter.permits_class(tables, class(tables, &record)?)?
            {
                return Ok(None);
            }
            let mut grid = self.occupied(tables, config, &target.items)?;
            let size = shape(tables, &record)?;
            let cell = match at {
                Some(cell) => grid.reserve(cell, size, config.size()).then_some(cell),
                None => grid.first(size, config.size()),
            };
            let Some((x, y)) = cell else { return Ok(None) };
            let p = record.item.stored.as_mut().ok_or_else(|| invalid("missing stored position"))?;
            (p.page, p.x, p.y) = (5, x, y);
            target.items.push(record);
            Ok(Some((x, y)))
        }

        /// Remove and return the item anchored at `from`. Withdrawing is allowed from a withdraw-only tab.
        pub fn take(&self, stash: &mut ExtendedStash, from: CustomSlot) -> io::Result<Option<Record>> {
            if self.tab(from.tab).is_none() {
                return Ok(None);
            }
            let Some(source) = grid_tabs(stash).nth(usize::from(from.tab)) else {
                return Err(invalid("stash tab count does not match the configured tabs"));
            };
            let Some(index) = source.items.iter().position(|r| position(r).ok() == Some((from.x, from.y))) else {
                return Ok(None);
            };
            Ok(Some(source.items.remove(index)))
        }

        /// Move one item between cells of the extra tabs, within a tab or across tabs. The destination tab's
        /// filter and withdraw-only state are enforced; a refused move leaves the stash unchanged.
        pub fn move_item(&self, tables: &ItemTables, stash: &mut ExtendedStash, from: CustomSlot, to: CustomSlot) -> io::Result<bool> {
            let Some(dest) = self.tab(to.tab) else { return Ok(false) };
            if from == to || self.tab(from.tab).is_none() {
                return Ok(false);
            }
            let Some(record) = self.items(stash, from.tab).and_then(|items| items.iter().find(|r| position(r).ok() == Some((from.x, from.y)))) else {
                return Ok(false);
            };
            // Stage the destination without the moving item, so a move within a tab may overlap its old cells.
            let moving = record.clone();
            let mut staged = self.items(stash, to.tab).map(<[Record]>::to_vec).ok_or_else(|| invalid("stash tab count does not match the configured tabs"))?;
            if from.tab == to.tab {
                staged.retain(|r| r != record);
            }
            let writable = stash.extended_grid_tabs().nth(usize::from(to.tab)).is_some_and(|t| !t.withdraw_only());
            if !writable || !dest.filter.permits_class(tables, class(tables, &moving)?)? {
                return Ok(false);
            }
            if !self.occupied(tables, dest, &staged)?.reserve((to.x, to.y), shape(tables, &moving)?, dest.size()) {
                return Ok(false);
            }
            let Some(taken) = self.take(stash, from)? else { return Ok(false) };
            let mut moved = taken;
            let p = moved.item.stored.as_mut().ok_or_else(|| invalid("missing stored position"))?;
            (p.page, p.x, p.y) = (5, to.x, to.y);
            grid_tabs(stash).nth(usize::from(to.tab)).expect("checked tab").items.push(moved);
            Ok(true)
        }
    }
}

/// The shared tab edge a mod move addresses.
const SHARED_EDGE: u8 = 10;

/// Unit ids of shared stash items start here: they are records, so the id encodes `(page, x, y)`.
const SHARED_UNIT_BASE: u32 = 0xFF00_0000;

/// The id a mod sees for the shared stash item anchored at `(x, y)` of `page`.
pub(crate) const fn shared_unit_id(page: u8, x: u8, y: u8) -> u32 {
    SHARED_UNIT_BASE | (page as u32) << 16 | (y as u32) << 8 | x as u32
}

/// The `(page, x, y)` a shared stash unit id names.
pub(crate) const fn shared_unit_cell(id: u32) -> Option<(u8, u8, u8)> {
    if id & 0xFF00_0000 != SHARED_UNIT_BASE {
        return None;
    }
    Some(((id >> 16) as u8, (id & 0xFF) as u8, (id >> 8) as u8))
}

/// One item of a shared tab as a mod sees it.
pub(crate) struct SharedItem {
    pub(crate) page: u8,
    pub(crate) x: u8,
    pub(crate) y: u8,
    pub(crate) size: (u8, u8),
    pub(crate) code: [u8; 4],
}

/// Every item of the shared tabs, tab by tab; stacked materials have no cell and stay out.
pub(crate) fn shared_items(tables: &ItemTables, stash: &Stash) -> io::Result<Vec<SharedItem>> {
    let mut out = Vec::new();
    for (page, tab) in stash.pages.iter().enumerate() {
        for r in &tab.items {
            let (x, y) = position(r)?;
            out.push(SharedItem { page: page as u8, x, y, size: shape(tables, r)?, code: item_code(&r.item)? });
        }
    }
    Ok(out)
}

fn refusal(error: io::Error) -> BridgeError {
    BridgeError::Denied(error.to_string())
}

/// The footprint of base `class_id` as a stash grid takes it.
fn footprint(tables: &ItemTables, class_id: i32) -> Result<(u8, u8), BridgeError> {
    match tables.item(class_id).map(|row| (row.inv_width(), row.inv_height())) {
        Some(size @ (1..=SHARED_EDGE, 1..=SHARED_EDGE)) => Ok(size),
        _ => Err(BridgeError::InvalidRequest("the item does not fit a stash grid".to_owned())),
    }
}

/// Sentinel shared page id used by `stash-send` to deposit into the stackable materials pool.
pub(crate) const MOD_MATERIALS_PAGE: u8 = u8::MAX;

/// Plan moving the carried `from` item of base `class_id` into shared tab `page` at `(x, y)`. The stash is not changed.
pub(crate) fn plan_deposit(
    tables: &ItemTables,
    stash: &Stash,
    filters: &[named_tabs::ItemFilter],
    from: Slot,
    class_id: i32,
    (page, x, y): (u8, u8, u8),
) -> Result<Action, BridgeError> {
    let tab = stash.pages.get(usize::from(page)).ok_or_else(|| BridgeError::InvalidRequest(format!("shared stash tab {page} does not exist")))?;
    if tab.withdraw_only() {
        return Err(BridgeError::Denied("the tab only allows withdrawals".to_owned()));
    }
    if let Some(filter) = filters.get(usize::from(page)) {
        if !filter.permits_class(tables, class_id).map_err(refusal)? {
            return Err(BridgeError::Denied("the tab's item filter refuses this item".to_owned()));
        }
    }
    let size = footprint(tables, class_id)?;
    let bounds = shared_grid_bounds();
    if x.saturating_add(size.0) > bounds.0 || y.saturating_add(size.1) > bounds.1 {
        return Err(BridgeError::InvalidRequest("destination leaves the tab grid".to_owned()));
    }
    let mut grid = Grid::load(tables, &tab.items, Tab::Shared(page), bounds).map_err(refusal)?;
    if !grid.reserve((x, y), size, bounds) {
        return Err(BridgeError::Denied("destination cells are occupied".to_owned()));
    }
    Ok(Action::Move { from, to: Slot { tab: Tab::Shared(page), x, y }, count: 0 })
}

/// Plan depositing the carried `from` item of base `class_id` into the stackable materials tab.
pub(crate) fn plan_material_deposit(
    tables: &ItemTables,
    stash: &Stash,
    from: Slot,
    class_id: i32,
    socketed_empty: bool,
) -> Result<Action, BridgeError> {
    if stash.materials.withdraw_only() {
        return Err(BridgeError::Denied("the materials tab only allows withdrawals".to_owned()));
    }
    if !tables.advanced_stash_stackable(class_id) || !socketed_empty {
        return Err(BridgeError::Denied("the item cannot be deposited into the materials tab".to_owned()));
    }
    let held = stash
        .materials
        .items
        .iter()
        .find(|r| class(tables, r).ok() == Some(class_id))
        .and_then(|r| stack_count(&r.item).ok().flatten())
        .unwrap_or(0);
    if held >= MATERIAL_LIMIT {
        return Err(BridgeError::Denied("the materials stack is full".to_owned()));
    }
    Ok(Action::Deposit { from })
}

/// Plan taking the shared item anchored at `(page, x, y)` to the carried `to` slot. Only the stash side is checked here.
pub(crate) fn plan_withdrawal(tables: &ItemTables, stash: &Stash, (page, x, y): (u8, u8, u8), to: Slot) -> Result<(Action, i32), BridgeError> {
    let tab = stash.pages.get(usize::from(page)).ok_or_else(|| BridgeError::InvalidRequest(format!("shared stash tab {page} does not exist")))?;
    let record = tab.items.iter().find(|r| position(r).ok() == Some((x, y))).ok_or(BridgeError::UnknownUnit(shared_unit_id(page, x, y)))?;
    let class_id = class(tables, record).map_err(refusal)?;
    Ok((Action::Move { from: Slot { tab: Tab::Shared(page), x, y }, to, count: 0 }, class_id))
}

/// The account storage a mod frame may edit for the player that sent its message.
pub trait AccountStash {
    /// The stash while it takes local edits; `Err` says why it cannot (a realm persists it elsewhere).
    fn stash_mut(&mut self) -> io::Result<&mut Stash>;
    /// Record an accepted edit so the next snapshot carries it.
    fn edited(&mut self) -> io::Result<()>;
}

/// The footprint of a local item without a record.
struct Blocked {
    tab: Tab,
    at: (u8, u8),
    size: (u8, u8),
}

struct Draft {
    backpack: Vec<Record>,
    personal: Vec<Record>,
    backpack_bounds: (u8, u8),
    personal_bounds: (u8, u8),
    stash: Stash,
    /// Cells of local items that no save can hold: they stay where they are.
    blocked: Vec<Blocked>,
    // Preserve the source of each local move even when identical items trade cells in a sort.
    local_moves: Vec<(Slot, Slot)>,
}

impl Draft {
    fn tab_bounds(&self, tab: Tab) -> (u8, u8) {
        match tab {
            Tab::Backpack => self.backpack_bounds,
            Tab::Personal => self.personal_bounds,
            Tab::Shared(_) => shared_grid_bounds(),
            Tab::Materials => (0, 0),
        }
    }

    fn items(&mut self, tab: Tab) -> Option<&mut Vec<Record>> {
        match tab {
            Tab::Backpack => Some(&mut self.backpack),
            Tab::Personal => Some(&mut self.personal),
            Tab::Shared(i) => Some(&mut self.stash.pages.get_mut(usize::from(i))?.items),
            Tab::Materials => Some(&mut self.stash.materials.items),
        }
    }

    fn writable(&self, tab: Tab) -> bool {
        match tab {
            Tab::Shared(i) => self.stash.pages.get(usize::from(i)).is_some_and(|p| !p.withdraw_only()),
            Tab::Materials => !self.stash.materials.withdraw_only(),
            _ => true,
        }
    }

    fn block(&self, tab: Tab, mut grid: Grid) -> io::Result<Grid> {
        let bounds = self.tab_bounds(tab);
        if self.blocked.iter().filter(|item| item.tab == tab).all(|item| grid.reserve(item.at, item.size, bounds)) {
            return Ok(grid);
        }
        Err(invalid("overlapping local items"))
    }

    fn transfer(
        &mut self,
        tables: &ItemTables,
        filters: &[named_tabs::ItemFilter],
        from: Slot,
        to: Option<Slot>,
        count: u32,
    ) -> io::Result<Result<(), String>> {
        if Some(from) == to {
            return Ok(Err("source and destination slots are identical".into()));
        }
        if from.tab != Tab::Materials && count != 0 {
            return Ok(Err(format!("split count {count} is only valid from materials tab")));
        }
        if to.is_none() && !matches!(from.tab, Tab::Backpack | Tab::Personal) {
            return Ok(Err(format!("deposit source {:?} must be backpack or personal", from.tab)));
        }
        let Some(items) = self.items(from.tab) else {
            return Ok(Err(format!("unknown source tab {:?}", from.tab)));
        };
        let Some(index) = items.iter().position(|r| match from.material_class() {
            Some(id) => class(tables, r).ok() == Some(i32::from(id)),
            None => position(r).ok() == Some((from.x, from.y)),
        }) else {
            return Ok(Err(format!("no item at source slot {from:?}")));
        };
        let mut r = items[index].clone();
        let code = item_code_str(&r);
        let available = u32::from(stack_count(&r.item)?.unwrap_or(1).max(1));
        let take = if count == 0 { available } else { count };
        if take > available {
            return Ok(Err(format!("requested count {take} exceeds available {available} for '{code}'")));
        }
        if take == available {
            items.remove(index);
        } else {
            set_stack_count(&mut items[index].item, Some((available - take) as u8))?;
        }
        let id = material(tables, &r)?;
        if from.tab == Tab::Materials {
            // An unstacked material still carries the count field.
            set_stack_count(&mut r.item, Some(0))?;
        }
        let Some(to) = to.or_else(|| id.map(Slot::material)) else {
            let why = if !r.socketed.is_empty() {
                format!("item '{code}' has socketed fillers")
            } else {
                format!("item '{code}' is not advanced-stash stackable in active tables")
            };
            return Ok(Err(why));
        };
        if !self.writable(to.tab) {
            return Ok(Err(format!("destination tab {:?} is withdraw-only", to.tab)));
        }
        if let Tab::Shared(page) = to.tab {
            if let Some(filter) = filters.get(usize::from(page)) {
                if !filter.permits_class(tables, class(tables, &r)?)? {
                    return Ok(Err(format!("shared page {page} filter refuses item '{code}'")));
                }
            }
        }
        let dest_bounds = self.tab_bounds(to.tab);
        let Some(dest) = self.items(to.tab) else {
            return Ok(Err(format!("unknown destination tab {:?}", to.tab)));
        };
        if let Some(key) = to.material_class() {
            if Some(key) != id || from.tab == Tab::Materials {
                return Ok(Err(format!("material destination class {key} does not match '{code}'")));
            }
            place(&mut r, to.tab, 0, 0)?;
            if let Some(existing) = dest.iter_mut().find(|e| class(tables, e).ok() == Some(i32::from(key))) {
                let held = stack_count(&existing.item)?;
                let Some(next) = held.filter(|&n| n < MATERIAL_LIMIT).map(|n| n + 1) else {
                    return Ok(Err(format!(
                        "material stack '{code}' is full ({}/{MATERIAL_LIMIT})",
                        held.unwrap_or(0)
                    )));
                };
                // A counted stack has only one copy of the metadata. Never discard a differing unit.
                let mut sample = existing.clone();
                place(&mut sample, to.tab, 0, 0)?;
                set_stack_count(&mut sample.item, stack_count(&r.item)?)?;
                if sample != r {
                    return Ok(Err(format!("material '{code}' metadata differs from existing stack")));
                }
                set_stack_count(&mut existing.item, Some(next))?;
            } else {
                set_stack_count(&mut r.item, Some(1))?;
                dest.push(r);
            }
        } else {
            let grid = Grid::load(tables, dest, to.tab, dest_bounds)?;
            let mut grid = self.block(to.tab, grid)?;
            let Some(dest) = self.items(to.tab) else {
                return Ok(Err(format!("unknown destination tab {:?}", to.tab)));
            };
            let size = shape(tables, &r)?;
            if !grid.reserve((to.x, to.y), size, dest_bounds) {
                return Ok(Err(format!(
                    "destination {:?} ({},{}) occupied or outside {}x{} for '{}' ({}x{})",
                    to.tab, to.x, to.y, dest_bounds.0, dest_bounds.1, code, size.0, size.1
                )));
            }
            // Ordinary grids store individual units. Anchor the first at the requested cell.
            place(&mut r, to.tab, to.x, to.y)?;
            dest.push(r.clone());
            for _ in 1..take {
                let Some((x, y)) = grid.first(size, dest_bounds) else {
                    return Ok(Err(format!("destination {:?} has no room for split stack of '{code}'", to.tab)));
                };
                place(&mut r, to.tab, x, y)?;
                dest.push(r.clone());
            }
        }
        Ok(Ok(()))
    }

    fn edit(&mut self, tables: &ItemTables, filters: &[named_tabs::ItemFilter], action: Action) -> io::Result<Result<(), String>> {
        self.local_moves.clear();
        match action {
            Action::Move { from, to, count } => {
                let result = self.transfer(tables, filters, from, Some(to), count)?;
                if result.is_ok() && [from.tab, to.tab].into_iter().all(|tab| matches!(tab, Tab::Backpack | Tab::Personal)) {
                    self.local_moves.push((from, to));
                }
                Ok(result)
            }
            Action::Deposit { from } => self.transfer(tables, filters, from, None, 0),
            Action::DepositAll => {
                let mut sources = Vec::new();
                for r in &self.backpack {
                    if material(tables, r)?.is_some() {
                        let (x, y) = position(r)?;
                        sources.push(Slot { tab: Tab::Backpack, x, y });
                    }
                }
                if sources.is_empty() {
                    return Ok(Err("no advanced-stash stackable items in backpack".into()));
                }
                for &from in &sources {
                    if let Err(reason) = self.transfer(tables, filters, from, None, 0)? {
                        return Ok(Err(reason));
                    }
                }
                Ok(Ok(()))
            }
            Action::Sort { tab } => {
                if !self.writable(tab) {
                    return Ok(Err(format!("tab {tab:?} is withdraw-only")));
                }
                let tab_bounds = self.tab_bounds(tab);
                let mut grid = self.block(tab, Grid::default())?;
                let Some(items) = self.items(tab) else {
                    return Ok(Err(format!("unknown tab {tab:?}")));
                };
                let mut order = Vec::new();
                for r in items.drain(..) {
                    let size = shape(tables, &r)?;
                    let area = if tab == Tab::Materials { 0 } else { size.0 * size.1 };
                    order.push((std::cmp::Reverse(area), class(tables, &r)?, size, r));
                }
                order.sort_by_key(|entry| (entry.0, entry.1));
                let mut moves = Vec::new();
                for (_, _, size, mut r) in order {
                    if tab != Tab::Materials {
                        let Some((x, y)) = grid.first(size, tab_bounds) else {
                            return Ok(Err(format!("tab {tab:?} could not fit sorted items")));
                        };
                        let (old_x, old_y) = position(&r)?;
                        if matches!(tab, Tab::Backpack | Tab::Personal) && (old_x, old_y) != (x, y) {
                            moves.push((Slot { tab, x: old_x, y: old_y }, Slot { tab, x, y }));
                        }
                        place(&mut r, tab, x, y)?;
                    }
                    items.push(r);
                }
                self.local_moves = moves;
                Ok(Ok(()))
            }
            Action::Gold { .. } | Action::Reward { .. } => Ok(Err("unsupported stash draft action".into())),
        }
    }

    /// Reposition each root once, by its original cell. The live GUID owns its bindings,
    /// socket tree and replenishment timers. Only changing pages affects book quantities.
    fn reposition(&self, inventory: &mut Inventory, data: &LootData) -> io::Result<()> {
        let mut unported = Vec::new();
        let mut moved = 0;
        for i in 0..inventory.items.len() {
            let item = &mut inventory.items[i];
            if item.mode != mode::CONTAINER || !matches!(item.page, 0 | 4) {
                continue;
            }
            let tab = if item.page == 0 { Tab::Backpack } else { Tab::Personal };
            let Some(&(_, to)) = self.local_moves.iter().find(|(from, _)| {
                from.tab == tab && (i32::from(from.x), i32::from(from.y)) == item.pos
            }) else {
                continue;
            };
            let guid = item.guid;
            item.previous_page = item.page;
            item.page = if to.tab == Tab::Backpack { 0 } else { 4 };
            item.pos = (i32::from(to.x), i32::from(to.y));
            if to.tab != tab {
                let placed = item.clone();
                inventory.update_item_skill(
                    &data.tables, &data.skill_rules, inventory.player_guid, to.tab == Tab::Backpack, &placed, &mut unported,
                );
            }
            inventory.upsert(guid, UPDATE_PUT_IN_CONTAINER);
            moved += 1;
        }
        if moved != self.local_moves.len() || !unported.is_empty() {
            return Err(invalid("could not relocate native inventory items"));
        }
        inventory.refresh = true;
        Ok(())
    }
}

fn balances(gold: i32, bank: i32, amount: i32, level: i32) -> Option<(i32, i32)> {
    let cap = level.checked_mul(10_000)?;
    let carried = gold.checked_sub(amount)?;
    let stored = bank.checked_add(amount)?;
    (amount != 0
        && (0..=cap).contains(&gold)
        && (0..=cap).contains(&carried)
        && (0..=GOLD_LIMIT as i32).contains(&bank)
        && (0..=GOLD_LIMIT as i32).contains(&stored))
    .then_some((carried, stored))
}

fn local_items(inv: &Inventory, tables: &ItemTables, save: &TxtSaveTables) -> io::Result<(Vec<(u32, Record)>, Vec<Blocked>)> {
    let (mut items, mut blocked) = (Vec::new(), Vec::new());
    for item in inv.items.iter().filter(|item| item.mode == mode::CONTAINER && matches!(item.page, 0 | 4)) {
        match native::snapshot(tables, item).map_err(invalid).and_then(|saved| record(&saved, save)) {
            Ok(record) => items.push((item.guid, record)),
            Err(_) => blocked.push(Blocked {
                tab: if item.page == 0 { Tab::Backpack } else { Tab::Personal },
                at: (u8::try_from(item.pos.0).map_err(invalid)?, u8::try_from(item.pos.1).map_err(invalid)?),
                size: footprint(tables, item.class_id).map_err(|_| invalid("invalid stash footprint"))?,
            }),
        }
    }
    Ok((items, blocked))
}

impl LiveWorld {
    pub(super) fn stash_owner(&self, peer: Peer) -> io::Result<(usize, &Inventory, &TxtSaveTables)> {
        let index = self.index(peer).ok_or_else(|| invalid("unknown stash owner"))?;
        let slot = self.slots[index].as_ref().ok_or_else(|| invalid("missing stash owner"))?;
        let source = slot.stash_source.as_deref().ok_or_else(|| invalid("stash requires native build 95032"))?;
        let inv = self
            .area
            .st
            .loot
            .as_ref()
            .and_then(|loot| loot.inventories.iter().find(|inv| inv.client == index))
            .ok_or_else(|| invalid("missing stash inventory"))?;
        if !slot.native_items || !slot.items_live || !inv.native || inv.trade.native_restore_failed {
            return Err(invalid("invalid native stash owner"));
        }
        Ok((index, inv, &source.tables))
    }

    /// Check the account storage of a player before the admission, from the saved items alone.
    pub fn validate_shared_stash(&self, player: &LivePlayer, stash: &Stash) -> io::Result<()> {
        let source = player.native_items.as_ref().and_then(|native| native.stash_source.as_ref().map(|(tables, _)| (native, tables)));
        let (native, save) = source.ok_or_else(|| invalid("stash requires native build 95032"))?;
        let data = &self.area.st.loot.as_ref().ok_or_else(|| invalid("missing native loot tables"))?.data;
        let mut probe = Loot::new(Arc::clone(data), 1);
        native.restore_player(&mut probe, 0, player.gold, 1)?;
        let inv = probe.inventory(0);
        let (backpack_bounds, personal_bounds) = local_grid_bounds(&data.tables, inv, player.client.class);
        let (items, blocked) = local_items(inv, &data.tables, save)?;
        if !blocked.is_empty() {
            return Err(invalid("a loaded item cannot be saved again"));
        }
        let (backpack, personal): (Vec<_>, Vec<_>) =
            items.into_iter().map(|(_, r)| r).partition(|r| r.item.stored.as_ref().is_some_and(|p| p.page == 1));
        Grid::load(&data.tables, &backpack, Tab::Backpack, backpack_bounds)?;
        Grid::load(&data.tables, &personal, Tab::Personal, personal_bounds)?;
        validate(&data.tables, save, stash)
    }

    fn stash_session_ready(&self, index: usize, inv: &Inventory) -> Result<(i32, i32), &'static str> {
        let slot = self.slots[index].as_ref().ok_or("missing player slot")?;
        if self.game.clients[index].connection_state != super::STATE_IN_GAME {
            return Err("player not in game");
        }
        if self.travel_pending(index) || slot.cutscene_pending {
            return Err("travel or cutscene pending");
        }
        if self.disconnects.iter().any(|&(peer, _)| peer == slot.peer) || slot.terminal_save_taken {
            return Err("player leaving game");
        }
        if slot.pending_sale.is_some()
            || inv.trade_busy()
            || inv.trade.native_backup.is_some()
            || inv.trade.gate.partner.is_some()
            || inv.trade.gate.settling
            || !inv.trade.requests.is_empty()
            || self.trade.interaction(index).is_some()
        {
            return Err("trade or interaction in progress");
        }
        if !self.area.player_packet_gate(index, 0x19) {
            return Err("player action gated");
        }
        let unit = self.area.st.units.iter().find(|u| u.client == Some(index)).ok_or("missing player unit")?;
        if unit.guid != self.game.clients[index].guid || matches!(unit.mode, pmode::DEATH | pmode::DEAD) {
            return Err("player is dead");
        }
        Ok((unit.stat(stat::LEVEL), unit.base_stats().get(&STAT_GOLDBANK).copied().unwrap_or(0)))
    }

    pub(super) fn stash_access(&self, index: usize, inv: &Inventory) -> Option<(i32, i32)> {
        self.stash_access_checked(index, inv).ok()
    }

    fn stash_access_checked(&self, index: usize, inv: &Inventory) -> Result<(i32, i32), &'static str> {
        let ready = self.stash_session_ready(index, inv)?;
        let world = &self.act_slot(self.client_act(index)).world;
        let object = world
            .interact_info(index)
            .and_then(|guid| world.object(guid))
            .ok_or("stash chest not open")?;
        let unit = self.area.st.units.iter().find(|u| u.client == Some(index)).ok_or("missing player unit")?;
        let map = &self.area.st.map;
        let room = map
            .room_at_near(Some(unit.room.ok_or("player room unknown")? as usize), unit.pos.0, unit.pos.1)
            .ok_or("player room unknown")?;
        let local = world.local_room(room).ok_or("player room unknown")?;
        if object.class != 0x10b {
            return Err("active interaction is not a stash chest");
        }
        if world.rooms.get(object.room).is_none_or(|r| r.level != world.town_level) || !map.room_in_town(Some(room)) {
            return Err("stash chest is not in town");
        }
        if (local != object.room && !world.near(local).contains(&object.room))
            || distance_to_xy(unit.pos, object.position[0], object.position[1]) >= 0x33
        {
            return Err("too far from town stash");
        }
        Ok(ready)
    }

    fn stash_checkpoint(&mut self, index: usize, peer: Peer, inventory: &Inventory, bank: i32) -> io::Result<()> {
        let mut live = self.save_state_with_inventory(peer, Some(inventory));
        for (id, value) in &mut live.stats {
            if *id == STAT_GOLDBANK {
                *value = bank;
            }
        }
        let source = self.slots[index].as_ref().and_then(|slot| slot.stash_source.as_ref()).expect("validated native owner");
        crate::character::native_write::write_native(&source.save, &source.original, &live, self.difficulty, source.tables.as_ref())?;
        Ok(())
    }

    /// A refused command consumes neither a live item ID nor a loot seed.
    pub fn apply_shared_stash(&mut self, peer: Peer, stash: &mut Stash, action: Action) -> io::Result<bool> {
        self.apply_shared_stash_inner(peer, stash, action, true)
    }

    /// Allows one-way backpack deposits over the mod channel even when the stash chest is closed.
    pub(crate) fn apply_shared_stash_remote(&mut self, peer: Peer, stash: &mut Stash, action: Action) -> io::Result<bool> {
        let remote_deposit = matches!(
            action,
            Action::Deposit { from: Slot { tab: Tab::Backpack, .. } }
                | Action::Move { from: Slot { tab: Tab::Backpack, .. }, to: Slot { tab: Tab::Shared(_), .. }, count: 0 }
        );
        self.apply_shared_stash_inner(peer, stash, action, !remote_deposit)
    }

    fn apply_shared_stash_inner(&mut self, peer: Peer, stash: &mut Stash, action: Action, require_open: bool) -> io::Result<bool> {
        let (index, inv, save) = self.stash_owner(peer)?;
        let access = if require_open { self.stash_access_checked(index, inv) } else { self.stash_session_ready(index, inv) };
        let (level, personal) = match access {
            Ok(ready) => ready,
            Err(reason) => {
                eprintln!("shared stash: client {index} refused {action:?}: {reason}");
                return Ok(false);
            }
        };
        let loot = self.area.st.loot.as_ref().expect("checked stash inventory");
        let tables = &loot.data.tables;
        validate(tables, save, stash)?;
        if let Action::Gold { tab, amount } = action {
            let mut page = match tab {
                Tab::Shared(i) => {
                    let Some(page) = stash.pages.get_mut(usize::from(i)) else {
                        eprintln!("shared stash: client {index} refused {action:?}: unknown shared page {i}");
                        return Ok(false);
                    };
                    if amount > 0 && page.withdraw_only() {
                        eprintln!("shared stash: client {index} refused {action:?}: shared page {i} is withdraw-only");
                        return Ok(false);
                    }
                    Some(page)
                }
                Tab::Personal => None,
                _ => {
                    eprintln!("shared stash: client {index} refused {action:?}: invalid gold tab {tab:?}");
                    return Ok(false);
                }
            };
            let bank = page.as_ref().map_or(personal, |p| p.gold as i32);
            let Some((gold, stored)) = balances(inv.gold, bank, amount, level) else {
                eprintln!("shared stash: client {index} refused {action:?}: gold balance out of bounds (carried={}, bank={bank})", inv.gold);
                return Ok(false);
            };
            let mut staged = inv.clone();
            staged.gold = gold;
            self.stash_checkpoint(index, peer, &staged, if page.is_some() { personal } else { stored })?;
            if let Some(page) = page.take() {
                page.gold = stored as u32;
            } else {
                self.game.clients[index].changed_stats.retain(|&(id, _)| u32::from(id) != STAT_GOLDBANK);
                self.add_unit_stat(index, STAT_GOLDBANK, amount);
            }
            self.area.st.loot.as_mut().expect("checked stash inventory").inventory(index).gold = gold;
            self.area.sync_vitals_gold(&mut self.game);
            return Ok(true);
        }

        let (backpack_bounds, personal_bounds) =
            local_grid_bounds(tables, inv, self.game.clients[index].class);
        let (old, blocked) = local_items(inv, tables, save)?;
        let unsaved = blocked.len();
        let (backpack, personal_items) = old.iter().map(|(_, r)| r.clone()).partition(|r| r.item.stored.as_ref().is_some_and(|p| p.page == 1));
        let mut draft = Draft {
            backpack,
            personal: personal_items,
            backpack_bounds,
            personal_bounds,
            stash: stash.clone(),
            blocked,
            local_moves: Vec::new(),
        };
        draft.block(Tab::Backpack, Grid::load(tables, &draft.backpack, Tab::Backpack, backpack_bounds)?)?;
        draft.block(Tab::Personal, Grid::load(tables, &draft.personal, Tab::Personal, personal_bounds)?)?;
        if let Err(reason) = draft.edit(tables, &self.stash_filters, action)? {
            eprintln!("shared stash: client {index} refused {action:?}: {reason}");
            return Ok(false);
        }
        validate(tables, save, &draft.stash)?;
        let next: Vec<_> = draft.backpack.iter().chain(&draft.personal).collect();
        let mut staged = inv.clone();
        let mut removed = Vec::new();
        let mut added = Vec::new();
        if draft.local_moves.is_empty() {
            removed.extend(old.iter().filter(|(_, r)| !next.contains(&r)).map(|(guid, _)| *guid));
            for &r in &next {
                if !old.iter().any(|(_, prev)| prev == r) {
                    added.push(read_record(r, false, save)?);
                }
            }
        } else {
            draft.reposition(&mut staged, &loot.data)?;
        }
        if draft.local_moves.is_empty() && removed.is_empty() && added.is_empty() {
            if *stash == draft.stash {
                eprintln!("shared stash: client {index} refused {action:?}: no-op stash edit");
                return Ok(false);
            }
            self.stash_checkpoint(index, peer, &staged, personal)?;
            *stash = draft.stash;
            return Ok(true);
        }

        // Reuse normal removal, placement, socket, skill and packet paths on a detached inventory.
        let owner = self.game.clients[index].guid;
        let mut probe = Loot::new(Arc::clone(&loot.data), 1);
        probe.rng = loot.rng.clone();
        probe.rng.set_guid_counter(UnitType::Item, self.shared_guids.last(UnitType::Item));
        probe.current_frame = loot.current_frame;
        probe.inventories.push(staged);
        probe.inventory(index).player_guid = owner;
        for &guid in &removed {
            // Stashed books and scrolls do not contribute to the carried skill count.
            let staged = probe.inventory(index);
            let personal = staged.items.iter().any(|i| i.guid == guid && i.page == 4);
            let previous = personal.then(|| std::mem::take(&mut staged.skills));
            if probe.take_item_to_cursor(index, guid, true, true, false).is_err() {
                eprintln!("shared stash: client {index} refused {action:?}: could not remove item {guid} from inventory");
                return Ok(false);
            }
            if let Some(skills) = previous {
                probe.inventory(index).skills = skills;
            }
            if let Some(displaced) = crate::item::save::release_hand_item(probe.inventory(index)) {
                probe.cancel_item_replenish(&displaced);
            }
        }
        let start = probe.inventory(index).items.len();
        let trees: Vec<_> = added.iter().map(|r| r.tree()).collect();
        if probe.restore_loaded(index, &trees, inv.gold, owner).len() != added.len() {
            eprintln!("shared stash: client {index} refused {action:?}: could not restore transferred item into inventory");
            return Ok(false);
        }
        let result = probe.inventory(index);
        result.gold_synced = inv.gold_synced;
        native::bind(tables, &mut result.items[start..], &added).map_err(invalid)?;
        let (actual, blocked) = local_items(result, tables, save)?;
        if blocked.len() != unsaved {
            eprintln!("live world: client {index} stash transfer refused, no save can hold the transferred item");
            self.send_system_chat(Some(index), b"1 item could not be moved to shared stash because it cannot be saved.");
            return Ok(false);
        }
        if actual.len() != next.len() || actual.iter().any(|(_, r)| !next.contains(&r)) {
            return Err(invalid("stash transfer changed native item data"));
        }
        let _ = probe.updated_item_messages(index, owner);
        if !probe.unported.is_empty() {
            return Err(invalid("unsupported native stash update"));
        }
        let mut inventory = probe.inventories.pop().expect("staged inventory");
        self.stash_checkpoint(index, peer, &inventory, personal)?;
        let direct = std::mem::take(&mut inventory.direct);
        let loot = self.area.st.loot.as_mut().expect("checked stash inventory");
        let removed_items: Vec<_> = {
            let current = loot.inventory(index);
            removed.iter().filter_map(|&guid| current.items.iter().find(|i| i.guid == guid).cloned()).collect()
        };
        for item in &removed_items {
            loot.cancel_item_replenish(item);
        }
        for guid in removed {
            loot.replenish_timers.remove(&guid);
        }
        loot.replenish_timers.extend(probe.replenish_timers);
        self.shared_guids.set(UnitType::Item, probe.rng.guid_counter(UnitType::Item));
        loot.rng = probe.rng;
        *loot.inventory(index) = inventory;
        self.game.clients[index].refresh_inventory = true;
        *stash = draft.stash;
        for packet in direct {
            self.game.clients[index].queue_packet(&packet);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::tables::{ITEMS_STRIDE, ItemRow};

    #[test]
    fn stash_gold_transfers_are_whole_and_checked() {
        assert_eq!(balances(0, 10000, -10000, 1), Some((10000, 0)));
        assert_eq!(balances(1, 10000, -10000, 1), None);
        assert_eq!(balances(100, 2499900, 100, 1), Some((0, 2500000)));
        assert_eq!(balances(100, 2499901, 100, 1), None);
        for amount in [0, i32::MIN, i32::MAX, -101, 101] {
            assert_eq!(balances(100, 100, amount, 1), None);
        }
    }

    #[test]
    fn stash_grid_checks_every_cell_and_keeps_failed_reservations_empty() {
        let mut grid = Grid::default();
        assert!(grid.reserve((8, 8), (2, 2), (10, 10)));
        assert!(!grid.reserve((7, 7), (2, 2), (10, 10)));
        assert!(grid.reserve((7, 7), (2, 1), (10, 10)));
        assert!(!grid.reserve((9, 0), (2, 1), (10, 10)));
        assert!(!grid.reserve((0, 3), (2, 2), (10, 4)));
        assert!(grid.reserve((0, 2), (2, 2), (10, 4)));
        // Classic personal stash is 6x4.
        let mut classic = Grid::default();
        assert!(!classic.reserve((5, 0), (2, 1), (6, 4)));
        assert!(!classic.reserve((0, 3), (1, 2), (6, 4)));
        assert!(classic.reserve((4, 2), (2, 2), (6, 4)));
    }

    fn fixtures() -> ItemTables {
        let row = |code: &[u8; 4], w, h| {
            let mut bytes = vec![0; ITEMS_STRIDE];
            bytes[0x80..0x84].copy_from_slice(code);
            bytes[0x10f..=0x110].copy_from_slice(&[w, h]);
            ItemRow(bytes)
        };
        let mut tables = ItemTables::synthetic(vec![row(b"axe ", 2, 3), row(b"cap ", 2, 2), row(b"r01 ", 1, 1)], vec![], vec![]);
        tables.weapons = 1;
        tables.armor = 1;
        tables.load_native_items(&[0; 4]).unwrap();
        let mut source = |file: &str| {
            let rows = match file {
                "weapons.txt" => "code\tAdvancedStashStackable\r\naxe\t0\r\n",
                "armor.txt" => "code\tAdvancedStashStackable\r\ncap\t0\r\n",
                "misc.txt" => "code\tAdvancedStashStackable\r\nr01\t1\r\n",
                _ => "*comment\r\nrow\r\n",
            };
            Some(rows.as_bytes().to_vec())
        };
        let compiled = crate::data_tables::compile_native(&mut source, &|_| 0);
        tables.load_native_stash_flags(&mut |name| Ok(compiled.bins[name.rsplit('\\').next().unwrap()].clone())).unwrap();
        tables
    }

    pub(super) fn stored(code: &[u8; 4], page: u8, x: u8) -> Record {
        use d2_items::layout::d2r_item::{CompactBody, CompactCoded, StoredPos};
        let mut r = Record::default();
        r.item.flags = 0x200010;
        r.item.stored = Some(StoredPos { body_loc: 0, page, x, y: 0 });
        r.item.compact =
            Some(CompactBody { coded: Some(CompactCoded { code: u32::from_le_bytes(*code), ..Default::default() }), ..Default::default() });
        set_stack_count(&mut r.item, (code == b"r01 ").then_some(0)).unwrap();
        r
    }

    #[test]
    fn stash_deposit_split_whole_and_sort() {
        let tables = fixtures();
        let mut draft = Draft {
            backpack: vec![stored(b"r01 ", 1, 0), stored(b"r01 ", 1, 1), stored(b"cap ", 1, 2)],
            personal: vec![stored(b"r01 ", 5, 0)],
            backpack_bounds: (10, 4),
            personal_bounds: (10, 10),
            stash: Stash::empty(),
            blocked: Vec::new(),
            local_moves: Vec::new(),
        };
        assert!(draft.edit(&tables, &[], Action::DepositAll).unwrap().is_ok());
        assert_eq!(draft.backpack, [stored(b"cap ", 1, 2)]);
        assert_eq!(draft.personal.len(), 1);
        let personal = Slot { tab: Tab::Personal, x: 0, y: 0 };
        assert!(draft.edit(&tables, &[], Action::Deposit { from: personal }).unwrap().is_ok());
        let from = Slot::material(2);
        let to = Slot { tab: Tab::Shared(4), x: 9, y: 9 };
        assert!(draft.edit(&tables, &[], Action::Move { from: Slot::material(258), to, count: 1 }).unwrap().is_err());
        assert!(draft.edit(&tables, &[], Action::Move { from, to, count: 4 }).unwrap().is_err());
        assert!(draft.edit(&tables, &[], Action::Move { from, to, count: 2 }).unwrap().is_ok());
        assert_eq!(draft.stash.pages[4].items.len(), 2);
        assert_eq!(draft.stash.materials.projection().unwrap()[0].count, 1);
        assert!(draft.edit(&tables, &[], Action::Move { from, to: personal, count: 0 }).unwrap().is_ok());
        assert!(draft.stash.materials.items.is_empty());
        assert_eq!(draft.personal, [stored(b"r01 ", 5, 0)]);
        draft.personal.push(stored(b"axe ", 5, 3));
        assert!(draft.edit(&tables, &[], Action::Sort { tab: Tab::Personal }).unwrap().is_ok());
        assert_eq!(draft.personal, [stored(b"axe ", 5, 0), stored(b"r01 ", 5, 2)]);
    }

    #[test]
    fn stash_refusals_report_reasons_and_stackable_materials_deposit_across_tall_bags() {
        let row = |code: &[u8; 4], w, h| {
            let mut bytes = vec![0; ITEMS_STRIDE];
            bytes[0x80..0x84].copy_from_slice(code);
            bytes[0x10f..=0x110].copy_from_slice(&[w, h]);
            ItemRow(bytes)
        };
        let codes: [([u8; 4], &str, u8, u8); 6] = [
            (*b"r01 ", "r01", 1, 1),
            (*b"gcv ", "gcv", 1, 1),
            (*b"!@B ", "!@B", 1, 1),
            (*b"q@q ", "q@q", 1, 1),
            (*b"A0+ ", "A0+", 1, 2),
            (*b"&01 ", "&01", 1, 1),
        ];
        let make_tables = |stackable: bool| {
            let mut items = vec![row(b"axe ", 2, 3), row(b"cap ", 2, 2)];
            items.extend(codes.iter().map(|(c, _, w, h)| row(c, *w, *h)));
            let mut tables = ItemTables::synthetic(items, vec![], vec![]);
            tables.weapons = 1;
            tables.armor = 1;
            tables.load_native_items(&[0; 4]).unwrap();
            let flag = if stackable { "1" } else { "0" };
            let misc = format!(
                "code\tAdvancedStashStackable\r\n{}",
                codes.iter().map(|(_, s, _, _)| format!("{s}\t{flag}\r\n")).collect::<String>()
            );
            let mut source = |file: &str| {
                let rows = match file {
                    "weapons.txt" => "code\tAdvancedStashStackable\r\naxe\t0\r\n".to_owned(),
                    "armor.txt" => "code\tAdvancedStashStackable\r\ncap\t0\r\n".to_owned(),
                    "misc.txt" => misc.clone(),
                    _ => "*comment\r\nrow\r\n".to_owned(),
                };
                Some(rows.into_bytes())
            };
            let compiled = crate::data_tables::compile_native(&mut source, &|_| 0);
            tables.load_native_stash_flags(&mut |name| Ok(compiled.bins[name.rsplit('\\').next().unwrap()].clone())).unwrap();
            tables
        };
        let at = |code: &[u8; 4], x: u8, y: u8| {
            let mut r = stored(code, 1, x);
            r.item.stored.as_mut().unwrap().y = y;
            set_stack_count(&mut r.item, None).unwrap();
            r
        };

        // Base-bank tables (editions 1 & 2) have no AdvancedStashStackable items: deposit refuses with reason, grid move works.
        let base_tables = make_tables(false);
        let mut base_draft = Draft {
            backpack: vec![at(b"r01 ", 1, 5)],
            personal: vec![],
            backpack_bounds: (10, 6),
            personal_bounds: (10, 10),
            stash: Stash::empty(),
            blocked: Vec::new(),
            local_moves: Vec::new(),
        };
        let bag_slot = Slot { tab: Tab::Backpack, x: 1, y: 5 };
        let why = base_draft.edit(&base_tables, &[], Action::Deposit { from: bag_slot }).unwrap().unwrap_err();
        assert!(why.contains("not advanced-stash stackable"), "unexpected refusal: {why}");
        let mut grid_draft = Draft {
            backpack: vec![at(b"r01 ", 1, 5)],
            personal: vec![],
            backpack_bounds: (10, 6),
            personal_bounds: (10, 10),
            stash: Stash::empty(),
            blocked: Vec::new(),
            local_moves: Vec::new(),
        };
        let shared = Slot { tab: Tab::Shared(0), x: 0, y: 0 };
        assert!(grid_draft.edit(&base_tables, &[], Action::Move { from: bag_slot, to: shared, count: 0 }).unwrap().is_ok());
        assert!(grid_draft.backpack.is_empty() && grid_draft.stash.pages[0].items.len() == 1);

        // Edition-3 tables accept runes, gems and custom-code materials from tall bag rows up to 99, then refuse cleanly.
        let rotw_tables = make_tables(true);
        let mut rotw = Draft {
            backpack: codes
                .iter()
                .enumerate()
                .map(|(i, (c, _, _, h))| at(c, i as u8, if *h == 2 { 4 } else { 5 }))
                .collect(),
            personal: vec![],
            backpack_bounds: (10, 6),
            personal_bounds: (10, 10),
            stash: Stash::empty(),
            blocked: Vec::new(),
            local_moves: Vec::new(),
        };
        for (i, (_, _, _, h)) in codes.iter().enumerate() {
            let from = Slot { tab: Tab::Backpack, x: i as u8, y: if *h == 2 { 4 } else { 5 } };
            assert!(rotw.edit(&rotw_tables, &[], Action::Deposit { from }).unwrap().is_ok());
        }
        assert!(rotw.backpack.is_empty());
        assert_eq!(rotw.stash.materials.items.len(), codes.len());

        // Deposit at 99 is refused with a clear stack-full reason; withdraw back to row 5 succeeds.
        set_stack_count(&mut rotw.stash.materials.items[0].item, Some(MATERIAL_LIMIT)).unwrap();
        rotw.backpack.push(at(b"r01 ", 3, 5));
        let full_err = rotw
            .edit(&rotw_tables, &[], Action::Deposit { from: Slot { tab: Tab::Backpack, x: 3, y: 5 } })
            .unwrap()
            .unwrap_err();
        assert!(full_err.contains("is full (99/99)"), "unexpected full-stack refusal: {full_err}");
        let withdraw_to = Slot { tab: Tab::Backpack, x: 4, y: 5 };
        assert!(rotw.edit(&rotw_tables, &[], Action::Move { from: Slot::material(2), to: withdraw_to, count: 1 }).unwrap().is_ok());
        assert_eq!(rotw.stash.materials.projection().unwrap()[0].count, 98);
        assert_eq!(position(&rotw.backpack[0]).unwrap(), (4, 5));
    }

    #[test]
    fn stash_moves_follow_the_bag_height_of_the_tables() {
        let tables = fixtures();
        for (rows, y) in [4u8, 6].into_iter().flat_map(|rows| [3u8, 4, 5, 6, 9].map(|y| (rows, y))) {
            for tab in [Tab::Personal, Tab::Shared(1)] {
                let mut draft = Draft {
                    backpack: vec![],
                    personal: vec![],
                    backpack_bounds: (10, rows),
                    personal_bounds: (10, 10),
                    stash: Stash::empty(),
                    blocked: Vec::new(),
                    local_moves: Vec::new(),
                };
                let (bag, cell) = (Slot { tab: Tab::Backpack, x: 0, y }, Slot { tab, x: 7, y: 0 });
                assert!(draft.edit(&tables, &[], Action::Move { from: bag, to: cell, count: 0 }).unwrap().is_err(), "empty cell in row {y} of {rows}");
                draft.items(tab).unwrap().push(stored(b"r01 ", 5, 7));
                assert_eq!(draft.edit(&tables, &[], Action::Move { from: cell, to: bag, count: 0 }).unwrap().is_ok(), y < rows, "to row {y} of {rows}");
                if y < rows {
                    assert_eq!(position(&draft.backpack[0]).unwrap(), (0, y));
                    draft.local_moves.clear();
                    assert!(draft.edit(&tables, &[], Action::Move { from: bag, to: cell, count: 0 }).unwrap().is_ok(), "from row {y} of {rows}");
                    assert_eq!(position(&draft.items(tab).unwrap()[0]).unwrap(), (7, 0));
                }
            }
        }
    }

    #[test]
    fn stash_withdraw_only_page_rejects_writes_and_allows_removal() {
        use d2_save::{layout::d2r_stash::D2rStash, stash::sections};
        let tables = fixtures();
        let empty = Stash::empty_bytes();
        let parts = sections(&empty).unwrap();
        let mut tab = D2rStash::decode(parts[0]).unwrap();
        tab.header.withdraw_only = 1;
        let mut bytes = tab.encode();
        for part in &parts[1..] {
            bytes.extend_from_slice(part);
        }
        let stash = Stash::parse_native(&bytes, &TxtSaveTables::default()).unwrap();
        let mut draft = Draft {
            backpack: vec![],
            personal: vec![],
            backpack_bounds: (10, 4),
            personal_bounds: (10, 10),
            stash,
            blocked: Vec::new(),
            local_moves: Vec::new(),
        };
        let tab = Tab::Shared(0);
        assert!(!draft.writable(tab));
        assert!(draft.edit(&tables, &[], Action::Sort { tab }).unwrap().is_err());
        draft.stash.pages[0].items.push(stored(b"cap ", 5, 0));
        let from = Slot { tab, x: 0, y: 0 };
        let to = Slot { tab: Tab::Personal, x: 8, y: 8 };
        assert!(draft.edit(&tables, &[], Action::Move { from, to, count: 0 }).unwrap().is_ok());
        assert!(draft.stash.pages[0].items.is_empty());
        assert_eq!(position(&draft.personal[0]).unwrap(), (8, 8));
    }

    #[test]
    fn stash_live_admission_rejection_and_checkpoint() {
        use crate::{
            character::{
                native_load::{
                    NativeAdmission, NativeTables,
                    tests::{initialized_warlock, native_paths},
                },
                native_write::write_native,
            },
            data_source::DataRoot,
            item::{affix::ModList, item_save_replenish_tests::make_item, skill_select::Hand},
            multi_peer::{ConnectionId, PeerIdentity},
            save_transfer::UploadGameSpec,
            session::{ApplicationLoad, egress_frames::queue_load_into},
        };
        use super::super::live_world_cmds::LiveHotkeys;
        use std::num::NonZeroU32;
        for path in native_paths() {
            let root = DataRoot::native_d2r(path);
            root.share_reads();
            let mut source = root.open(true).unwrap();
            if source.data_build().unwrap() != Some(95032) {
                continue;
            }
            let tables = NativeTables::read(&mut source).unwrap();
            let save = initialized_warlock();
            let name = save.name();
            let game = UploadGameSpec { char_name: &name, expansion: true, hardcore: true, difficulty: 0, ladder: false, is_bnet: false };
            let bytes = save.encode_native(tables.save_tables()).unwrap();
            let mut admission = NativeAdmission::from_network_save(&bytes, &game, 3, &tables).unwrap().unwrap();
            admission.enable_shared_stash(&tables).unwrap();
            let ApplicationLoad::ReadyGrouped(load) = admission.load_for_peer(NonZeroU32::MIN).unwrap() else { panic!("native load") };
            let player = admission.live_player(NonZeroU32::MIN).unwrap();
            let mut world = LiveWorld::create(&root, &player, 1).unwrap();
            let peer = Peer { identity: PeerIdentity(1), connection: ConnectionId(1) };
            world.admit(peer, player.client.clone(), &player, &load, admission.load_priming_at(), &queue_load_into).unwrap();
            world.game.clients[0].connection_state = super::super::STATE_IN_GAME;
            world.frame(1, Default::default()).unwrap();
            let original = world.save_state(peer);
            let data = Arc::clone(&world.area.st.loot.as_ref().unwrap().data);
            let rune = make_item(&data.tables, 100, b"r01 ", mode::CONTAINER, 4, 0);
            let mut r = record(&native::snapshot(&data.tables, &rune).unwrap(), tables.save_tables()).unwrap();
            set_stack_count(&mut r.item, Some(2)).unwrap();
            let mut stash = Stash::empty();
            stash.materials.items.push(r.clone());
            world.validate_shared_stash(&player, &stash).unwrap();
            stash.materials.items.push(r);
            assert!(world.validate_shared_stash(&player, &stash).is_err());
            stash.materials.items.pop();
            let from = Slot::material(rune.class_id as u16);
            let to = Slot { tab: Tab::Personal, x: 9, y: 9 };
            let take = Action::Move { from, to, count: 1 };
            assert!(!world.apply_shared_stash(peer, &mut stash, take).unwrap());
            let act = &mut world.act_slot_mut(0).world;
            let object = act.objects.iter().find(|o| o.class == 0x10b).expect("town stash");
            let (guid, pos) = (object.guid, object.position);
            act.interact.resize(1, None);
            act.interact[0] = Some(guid);
            let unit = world.area.st.units.iter_mut().find(|u| u.client == Some(0)).unwrap();
            unit.pos = (pos[0], pos[1]);
            let original_mode = unit.mode;
            unit.mode = pmode::DEAD;
            assert!(!world.apply_shared_stash(peer, &mut stash, take).unwrap());
            world.area.st.units.iter_mut().find(|u| u.client == Some(0)).unwrap().mode = original_mode;
            assert!(world.apply_shared_stash(peer, &mut stash, take).unwrap());
            let before = stash.clone();
            let counter = world.shared_guids.last(UnitType::Item);
            assert!(!world.apply_shared_stash(peer, &mut stash, take).unwrap());
            assert_eq!(stash, before);
            assert_eq!(world.shared_guids.last(UnitType::Item), counter);
            assert!(world.apply_shared_stash(peer, &mut stash, Action::Gold { tab: Tab::Personal, amount: -100 }).unwrap());
            assert!(world.apply_shared_stash(peer, &mut stash, Action::Gold { tab: Tab::Shared(4), amount: 100 }).unwrap());
            assert_eq!(stash.pages[4].gold, 100);
            let bytes = write_native(admission.save(), &original, &world.save_state(peer), 0, tables.save_tables()).unwrap();
            let next = NativeAdmission::from_network_save(&bytes, &game, 3, &tables).unwrap().unwrap();
            assert_eq!(position(&next.save().items.player.items[0]).unwrap(), (9, 9));
            let mut full = stash.clone();
            set_stack_count(&mut full.materials.items[0].item, Some(100)).unwrap();
            assert!(world.validate_shared_stash(&player, &full).is_err());
            set_stack_count(&mut full.materials.items[0].item, Some(99)).unwrap();
            let before = full.clone();
            assert!(!world.apply_shared_stash(peer, &mut full, Action::Deposit { from: to }).unwrap());
            assert_eq!(full, before);
            assert!(world.apply_shared_stash(peer, &mut stash, Action::Deposit { from: to }).unwrap());
            assert_eq!(stash.materials.projection().unwrap()[0].count, 2);

            let mut claw = crate::character::native_items::tests::mosaic::equipped_claws(&data, tables.save_tables(), 2).items.remove(0);
            claw.item.mode = 0;
            claw.item.stored.as_mut().unwrap().body_loc = 0;
            place(&mut claw, Tab::Shared(2), 0, 0).unwrap();
            stash.pages[2].items.push(claw.clone());
            let shared = Slot { tab: Tab::Shared(2), x: 0, y: 0 };
            let pack = Slot { tab: Tab::Backpack, x: 0, y: 0 };
            let owner = world.game.clients[0].guid;
            use crate::item::{pickup::{UNIT_ITEM, UNIT_PLAYER}, serialize::action};
            use d2_gs::d2gs_messages::ServerMessage;
            let updates = |loot: &mut Loot| {
                loot.updated_item_messages(0, owner).into_iter().map(|message| match message {
                    ServerMessage::ItemWorld(p) => (p.action, p.item_id, None),
                    ServerMessage::ItemOwned(p) => (p.action, p.item_id, Some((p.owner_type, p.owner_id))),
                    _ => panic!("expected an item update"),
                }).collect::<Vec<_>>()
            };
            world.area.st.loot.as_mut().unwrap().finish_item_updates();
            assert!(world.apply_shared_stash(peer, &mut stash, Action::Move { from: shared, to: pack, count: 0 }).unwrap());
            let loot = world.area.st.loot.as_mut().unwrap();
            let weapon = loot.inventory(0).items.iter().find(|i| !i.socketed.is_empty()).unwrap();
            let parent = weapon.guid;
            let mut messages = vec![(action::PUT_IN_CONTAINER, parent, None)];
            messages.extend(weapon.socketed.iter().map(|child| (action::ITEM_IN_SOCKET, child.guid, Some((UNIT_ITEM, parent)))));
            assert_eq!(messages.len(), 4);
            assert_eq!(updates(loot), messages);
            loot.finish_item_updates();

            // A plain lift keeps the socket tree with the cursor item.
            let mut lift = Loot::new(Arc::clone(&data), 1);
            lift.inventories.push(loot.inventory(0).clone());
            lift.take_item_to_cursor(0, parent, true, false, false).unwrap();
            messages[0] = (action::REMOVE_FROM_CONTAINER, parent, Some((UNIT_PLAYER, owner)));
            assert_eq!(updates(&mut lift), messages);

            // A configured filter on a shared tab blocks native deposits of prohibited items.
            world.set_shared_stash_filters(&[("", ""), ("rune", ""), ("", "")]).unwrap();
            let restricted = Slot { tab: Tab::Shared(1), x: 0, y: 0 };
            let before = stash.clone();
            assert!(!world.apply_shared_stash(peer, &mut stash, Action::Move { from: pack, to: restricted, count: 0 }).unwrap());
            assert_eq!(stash, before);
            world.set_shared_stash_filters(&[]).unwrap();

            // A deposit removes the parent and all three children from play.
            assert!(world.apply_shared_stash(peer, &mut stash, Action::Move { from: pack, to: shared, count: 0 }).unwrap());
            assert_eq!(updates(world.area.st.loot.as_mut().unwrap()), [messages[0]]);
            assert_eq!(stash.pages[2].items, [claw]);

            // Rearranging a carried scroll does not deplete its selected skill.
            let mut inv = world.area.st.loot.as_mut().unwrap().inventory(0).clone();
            let mut scroll = make_item(&data.tables, 400, b"tsc ", mode::CONTAINER, 0, 0);
            scroll.suffixes[0] = data.tables.affix.book_skills.iter().position(|&(id, _)| id == 219).unwrap() as u16;
            inv.skills = vec![(219, 1)];
            inv.hands.right = Hand { skill: 219, owner: u32::MAX };
            inv.items.push(scroll);
            let across = Slot { x: 8, ..pack };
            let mut moved = Draft {
                backpack: vec![],
                personal: vec![],
                backpack_bounds: (10, 4),
                personal_bounds: (10, 10),
                stash: Stash::empty(),
                blocked: Vec::new(),
                local_moves: vec![(pack, across)],
            };
            moved.reposition(&mut inv, &data).unwrap();
            assert_eq!(inv.skills, [(219, 1)]);
            assert_eq!(inv.hands.right.skill, 219);
            moved.local_moves = vec![(across, to)];
            moved.reposition(&mut inv, &data).unwrap();
            assert_eq!(inv.skills, [(219, 0)]);
            assert_eq!(inv.hands.right.skill, 0);
            moved.local_moves = vec![(to, pack)];
            moved.reposition(&mut inv, &data).unwrap();
            assert_eq!(inv.skills, [(219, 1)]);

            // Two stored rings grant the same charged skill. A sort can move an item
            // into a cell another moved item still occupies in the original inventory.
            for (id, x) in [(300, 7), (301, 0)] {
                let mut ring = make_item(&data.tables, id, b"rin ", mode::CONTAINER, 4, 0);
                let mut stats = ModList { flags: 0x40, ..Default::default() };
                stats.set(204, (54 << 6) | 1, 0x1403);
                ring.mods.push(stats);
                let saved = native::snapshot(&data.tables, &ring).unwrap();
                stash.pages[0].items.push(record(&saved, tables.save_tables()).unwrap());
                let from = Slot { tab: Tab::Shared(0), x: 0, y: 0 };
                assert!(world.apply_shared_stash(peer, &mut stash, Action::Move { from, to: Slot { x, ..pack }, count: 0 }).unwrap());
            }
            let inv = world.area.st.loot.as_mut().unwrap().inventory(0);
            let owners = [inv.items[0].guid, inv.items[1].guid];
            let mut keys = [0; 64];
            keys[..8].copy_from_slice(&[54, 0, 2, 0, 54, 0x80, 1, 0]);
            world.slots[0].as_mut().unwrap().hotkeys = LiveHotkeys::from_saved_image(&keys, Some(&inv.items));
            inv.hands.right = Hand { skill: 54, owner: owners[1] };
            inv.hands.switch_left = Hand { skill: 54, owner: owners[0] };
            let counter = world.shared_guids.last(UnitType::Item);
            let second = Slot { x: 1, ..pack };
            for action in [
                Action::Sort { tab: Tab::Backpack },
                Action::Move { from: second, to, count: 0 },
                Action::Move { from: pack, to: Slot { x: 8, ..to }, count: 0 },
                Action::Sort { tab: Tab::Personal },
                Action::Move { from: Slot { tab: Tab::Personal, ..pack }, to: second, count: 0 },
            ] {
                assert!(world.apply_shared_stash(peer, &mut stash, action).unwrap());
                assert_eq!(world.shared_guids.last(UnitType::Item), counter);
                let inv = world.area.st.loot.as_mut().unwrap().inventory(0);
                assert_eq!([inv.items[0].guid, inv.items[1].guid], owners);
                assert_eq!([inv.hands.right.owner, inv.hands.switch_left.owner], [owners[1], owners[0]]);
                assert_eq!(world.save_state(peer).hotkeys, Some(keys));
            }
            let bytes = write_native(admission.save(), &original, &world.save_state(peer), 0, tables.save_tables()).unwrap();
            let mut rejoin = NativeAdmission::from_network_save(&bytes, &game, 3, &tables).unwrap().unwrap();
            rejoin.enable_shared_stash(&tables).unwrap();
            let h = &rejoin.save().head.header;
            assert_eq!([h.skill_keys[0].key, h.skill_keys[1].key], [2, 1]);
            assert_eq!([h.selected_skills[1].item_index, h.selected_skills[2].item_index], [2, 1]);
            let ApplicationLoad::ReadyGrouped(load) = rejoin.load_for_peer(NonZeroU32::MIN).unwrap() else { panic!("native reload") };
            let player = rejoin.live_player(NonZeroU32::MIN).unwrap();
            let mut fresh = LiveWorld::create(&root, &player, 1).unwrap();
            fresh.admit(peer, player.client.clone(), &player, &load, rejoin.load_priming_at(), &queue_load_into).unwrap();
            let items = &fresh.area.st.loot.as_mut().unwrap().inventory(0).items;
            let keys = &fresh.slots[0].as_ref().unwrap().hotkeys.slots;
            assert_eq!([keys[0].item_guid, keys[1].item_guid], [items[1].guid, items[0].guid]);
            assert_eq!((items[0].page, items[0].pos, items[0].init_seed), (0, (1, 0), 0x1234_5678 ^ 300));
            assert_eq!((items[1].page, items[1].pos, items[1].init_seed), (4, (1, 0), 0x1234_5678 ^ 301));
        }
    }

    #[test]
    fn stash_supports_classic_and_expansion_editions_with_edition_grid_bounds() {
        use crate::{
            character::native_load::{
                NativeAdmission, NativeTables,
                tests::{initialized_warlock, native_paths},
            },
            data_source::DataRoot,
            item::item_save_replenish_tests::make_item,
            multi_peer::{ConnectionId, PeerIdentity},
            save_transfer::UploadGameSpec,
            session::{ApplicationLoad, egress_frames::queue_load_into},
        };
        use d2_save::layout::d2r_head::HeaderLadder;
        use std::num::NonZeroU32;
        for path in native_paths() {
            let probe = DataRoot::native_d2r(path.clone());
            if !probe.open(true).is_ok_and(|mut s| s.data_build().ok().flatten() == Some(95032)) {
                continue;
            }
            for (edition, expansion) in [(1u8, false), (2, true)] {
                let root = DataRoot::native_d2r(path.clone()).for_native_edition(edition);
                root.share_reads();
                let mut source = root.open(expansion).unwrap();
                let tables = NativeTables::read(&mut source).unwrap();
                let mut save = initialized_warlock();
                save.head.header.class = 0; // Amazon (valid in Classic and Expansion)
                if let HeaderLadder::LadderV104(ladder) = &mut save.head.header.ladder {
                    ladder.game_version = edition;
                }
                if !expansion {
                    save.head.header.status &= !0x20;
                    save.items.tail = None;
                } else if let Some(tail) = &mut save.items.tail {
                    tail.demon = None;
                }
                let name = save.name();
                let game = UploadGameSpec {
                    char_name: &name,
                    expansion,
                    hardcore: true,
                    difficulty: 0,
                    ladder: false,
                    is_bnet: false,
                };
                let bytes = save.encode_native(tables.save_tables()).unwrap();
                let mut admission = NativeAdmission::from_network_save(&bytes, &game, edition, &tables).unwrap().unwrap();
                admission.enable_shared_stash(&tables).unwrap();
                let ApplicationLoad::ReadyGrouped(load) = admission.load_for_peer(NonZeroU32::MIN).unwrap() else {
                    panic!("native load")
                };
                let player = admission.live_player(NonZeroU32::MIN).unwrap();
                let mut world = LiveWorld::create(&root, &player, 1).unwrap();
                let peer = Peer { identity: PeerIdentity(1), connection: ConnectionId(1) };
                world.admit(peer, player.client.clone(), &player, &load, admission.load_priming_at(), &queue_load_into).unwrap();
                world.game.clients[0].connection_state = super::super::STATE_IN_GAME;
                world.frame(1, Default::default()).unwrap();
                let act = &mut world.act_slot_mut(0).world;
                let object = act.objects.iter().find(|o| o.class == 0x10b).expect("town stash");
                let (guid, pos) = (object.guid, object.position);
                act.interact.resize(1, None);
                act.interact[0] = Some(guid);
                world.area.st.units.iter_mut().find(|u| u.client == Some(0)).unwrap().pos = (pos[0], pos[1]);

                let data = Arc::clone(&world.area.st.loot.as_ref().unwrap().data);
                let ring = make_item(&data.tables, 200, b"rin ", mode::CONTAINER, 4, 0);
                let mut rec = record(&native::snapshot(&data.tables, &ring).unwrap(), tables.save_tables()).unwrap();
                place(&mut rec, Tab::Shared(0), 9, 9).unwrap();
                let mut stash = Stash::empty();
                stash.pages[0].items.push(rec);
                world.validate_shared_stash(&player, &stash).unwrap();

                let shared_corner = Slot { tab: Tab::Shared(0), x: 9, y: 9 };
                let big_corner = Slot { tab: Tab::Personal, x: 9, y: 9 };
                let classic_corner = Slot { tab: Tab::Personal, x: 5, y: 3 };
                if !expansion {
                    // Classic personal stash is 6x4: (9, 9) must be rejected while (5, 3) succeeds.
                    assert!(!world.apply_shared_stash(peer, &mut stash, Action::Move { from: shared_corner, to: big_corner, count: 0 }).unwrap());
                    assert!(world.apply_shared_stash(peer, &mut stash, Action::Move { from: shared_corner, to: classic_corner, count: 0 }).unwrap());
                } else {
                    // Expansion personal stash is 10x10: (9, 9) succeeds.
                    assert!(world.apply_shared_stash(peer, &mut stash, Action::Move { from: shared_corner, to: big_corner, count: 0 }).unwrap());
                }
                // Shared stash gold transfer works in both Classic and Expansion.
                assert!(world.apply_shared_stash(peer, &mut stash, Action::Gold { tab: Tab::Personal, amount: -100 }).unwrap());
                assert!(world.apply_shared_stash(peer, &mut stash, Action::Gold { tab: Tab::Shared(0), amount: 100 }).unwrap());
                assert_eq!(stash.pages[0].gold, 100);
                // Base tables have no AdvancedStashStackable items, so DepositAll is refused.
                assert!(!world.apply_shared_stash(peer, &mut stash, Action::DepositAll).unwrap());
            }
        }
    }

    #[test]
    fn stash_handles_all_323_median_stackable_codes_and_material_limit_without_loss_or_dup() {
        const GEMS: [&str; 60] = [
            "gcv", "gfv", "gsv", "gzv", "gpv", "gcy", "gfy", "gsy", "gly", "gpy", "gcb", "gfb", "gsb", "glb", "gpb",
            "gcg", "gfg", "gsg", "glg", "gpg", "gcr", "gfr", "gsr", "glr", "gpr", "gcw", "gfw", "gsw", "glw", "gpw",
            "skc", "skf", "sku", "skl", "skz", "yo1", "yo2", "yo3", "yo4", "yo5", "g$a", "g$b", "g$c", "g$d", "g$e",
            "9$a", "9$b", "9$c", "9$d", "9$e", "7$a", "7$b", "7$c", "7$d", "7$e", "5$a", "5$b", "5$c", "5$d", "5$e",
        ];
        const RUNES: [&str; 56] = [
            "r01", "r02", "r03", "r04", "r05", "r06", "r07", "r08", "r09", "r10", "r11", "r12", "r13", "r14", "r15",
            "r16", "r17", "r18", "r19", "r20", "r21", "r22", "r23", "r24", "r25", "r26", "r27", "r28", "r29", "r30",
            "r31", "r32", "r33", "r34", "r35", "r36", "r37", "r38", "r39", "r40", "r41", "r42", "r43", "r44", "r45",
            "r46", "r47", "r48", "r49", "r50", "r51", "r52", "r53", "r54", "r55", "r56",
        ];
        const OTHERS: [&str; 207] = [
            "rvs", "rvl", "eo7", "eo8", "eo9", "ey1", "ey2", "ey3", "ey4", "ey5", "ey6", "ey7", "ey8", "ey9", "et1",
            "0g7", "0g8", "0g0", "0g1", "0g2", "0g3", "0g4", "0g5", "0g6", "vic", "mec", "2x5", "2x6", "2x7", "2x8",
            "2x9", "qus", "qut", "qux", "quy", "A0+", "B0+", "C0+", "D0+", "E0+", "F0+", "G0+", "H0+", "I0+", "J0+",
            "K0+", "L0+", "M0+", "N0+", "O0+", "P0+", "Q0+", "R0+", "S0+", "T0+", "&01", "&02", "&03", "&04", "&45",
            "&11", "&17", "&18", "&19", "&20", "&05", "&06", "&07", "&08", "&09", "&10", "&12", "&13", "&14", "&15",
            "&16", "&41", "&42", "&43", "&44", "&21", "&22", "&23", "&24", "&25", "&26", "&27", "&28", "&29", "&30",
            "&46", "&47", "&48", "&49", "&50", "&51", "&52", "&53", "&54", "&55", "&31", "&32", "&33", "&34", "&35",
            "&36", "&37", "&38", "&39", "&40", "&56", "&57", "&58", "&59", "&60", "&61", "&62", "&63", "&64", "&65",
            "zkw", "zku", "zkq", "zkx", "zky", "zkr", "zka", "zkb", "zkc", "zkd", "zke", "zkf", "qul", "quz", "&66",
            "&67", "&68", "&69", "&70", "&71", "&72", "&73", "&74", "&75", "&76", "&77", "&78", "&79", "&80", "&81",
            "&82", "&83", "&84", "&85", "&a1", "&a2", "&a3", "&a4", "&a5", "qum", "l@l", "m@m", "o@o", "p@p", "q@q",
            "u@v", "b@b", "^01", "^02", "^03", "^04", "^05", "^06", "^07", "^08", "^09", "^10", "^11", "^12", "^13",
            "^14", "zog", "zoh", "c@c", "toa", "!@B", "6o^", "2o^", "4o^", "5o^", "1o^", "7o^", "8o^", "0o^", "3o^",
            "9o^", "dog", "&86", "&87", "&88", "&89", "&90", "&91", "&92", "&93", "&94", "&95",
        ];
        let all_codes: Vec<&str> = GEMS.into_iter().chain(RUNES).chain(OTHERS).collect();
        assert_eq!(all_codes.len(), 323);
        assert_eq!(all_codes.iter().filter(|c| c.contains('^')).count(), 24);

        let four = |s: &str| -> [u8; 4] {
            let b = s.as_bytes();
            [b[0], b[1], b[2], b' ']
        };
        let height = |s: &str| if s.ends_with("0+") { 2u8 } else { 1u8 };
        let row = |code: &[u8; 4], w, h| {
            let mut bytes = vec![0; ITEMS_STRIDE];
            bytes[0x80..0x84].copy_from_slice(code);
            bytes[0x10f..=0x110].copy_from_slice(&[w, h]);
            ItemRow(bytes)
        };
        let mut items = vec![row(b"axe ", 2, 3), row(b"cap ", 2, 2)];
        items.extend(all_codes.iter().map(|s| row(&four(s), 1, height(s))));
        let mut tables = ItemTables::synthetic(items, vec![], vec![]);
        tables.weapons = 1;
        tables.armor = 1;
        tables.load_native_items(&[0; 4]).unwrap();
        let misc = format!(
            "code\tAdvancedStashStackable\r\n{}",
            all_codes.iter().map(|s| format!("{s}\t1\r\n")).collect::<String>()
        );
        let mut source = |file: &str| {
            let rows = match file {
                "weapons.txt" => "code\tAdvancedStashStackable\r\naxe\t0\r\n".to_owned(),
                "armor.txt" => "code\tAdvancedStashStackable\r\ncap\t0\r\n".to_owned(),
                "misc.txt" => misc.clone(),
                _ => "*comment\r\nrow\r\n".to_owned(),
            };
            Some(rows.into_bytes())
        };
        let compiled = crate::data_tables::compile_native(&mut source, &|_| 0);
        tables.load_native_stash_flags(&mut |name| Ok(compiled.bins[name.rsplit('\\').next().unwrap()].clone())).unwrap();

        let make_rec = |code: &[u8; 4], x: u8, y: u8| {
            let mut r = stored(code, 1, x);
            r.item.stored.as_mut().unwrap().y = y;
            set_stack_count(&mut r.item, None).unwrap();
            r
        };

        // Every single one of the 323 codes deposits, splits, withdraws, and enforces MATERIAL_LIMIT = 99.
        let mut draft = Draft {
            backpack: Vec::new(),
            personal: Vec::new(),
            backpack_bounds: (10, 6),
            personal_bounds: (10, 10),
            stash: Stash::empty(),
            blocked: Vec::new(),
            local_moves: Vec::new(),
        };
        for (idx, code_str) in all_codes.iter().enumerate() {
            let class_id = (idx + 2) as i32;
            let code = four(code_str);
            assert!(tables.advanced_stash_stackable(class_id), "{code_str} must be stackable");
            draft.backpack.push(make_rec(&code, 0, 0));
            draft.backpack.push(make_rec(&code, 1, 0));
            draft.backpack.push(make_rec(&code, 2, 0));
            assert!(draft.edit(&tables, &[], Action::DepositAll).unwrap().is_ok(), "deposit all {code_str}");
            assert!(draft.backpack.is_empty());
            let entry = draft.stash.materials.items.iter().find(|r| item_code(&r.item).unwrap() == code).unwrap();
            assert_eq!(stack_count(&entry.item).unwrap(), Some(3), "{code_str}");

            // Split 2 to backpack, leave 1 in materials, then withdraw the last 1 to personal.
            let mat_slot = Slot::material(class_id as u16);
            assert!(
                draft.edit(&tables, &[], Action::Move { from: mat_slot, to: Slot { tab: Tab::Backpack, x: 0, y: 0 }, count: 2 }).unwrap().is_ok(),
                "split {code_str}"
            );
            assert_eq!(draft.backpack.len(), 2);
            let entry = draft.stash.materials.items.iter().find(|r| item_code(&r.item).unwrap() == code).unwrap();
            assert_eq!(stack_count(&entry.item).unwrap(), Some(1));
            assert!(
                draft.edit(&tables, &[], Action::Move { from: mat_slot, to: Slot { tab: Tab::Personal, x: 0, y: 0 }, count: 0 }).unwrap().is_ok(),
                "whole withdraw {code_str}"
            );
            assert!(draft.stash.materials.items.iter().all(|r| item_code(&r.item).unwrap() != code));
            assert_eq!(draft.backpack.len() + draft.personal.len(), 3);

            // Re-deposit all 3, push stack to MATERIAL_LIMIT (99), and verify the 100th is refused without mutation.
            assert!(draft.edit(&tables, &[], Action::DepositAll).unwrap().is_ok());
            assert!(draft.edit(&tables, &[], Action::Deposit { from: Slot { tab: Tab::Personal, x: 0, y: 0 } }).unwrap().is_ok());
            let entry = draft.stash.materials.items.iter_mut().find(|r| item_code(&r.item).unwrap() == code).unwrap();
            set_stack_count(&mut entry.item, Some(MATERIAL_LIMIT)).unwrap();
            draft.backpack.push(make_rec(&code, 5, 0));
            let before_stash = draft.stash.clone();
            let err = draft.edit(&tables, &[], Action::Deposit { from: Slot { tab: Tab::Backpack, x: 5, y: 0 } }).unwrap().unwrap_err();
            assert!(err.contains("99/99"), "{code_str}: {err}");
            assert_eq!(draft.stash, before_stash);
            assert!(plan_material_deposit(&tables, &draft.stash, Slot { tab: Tab::Backpack, x: 5, y: 0 }, class_id, true).is_err());
            draft.backpack.clear();
        }
        assert_eq!(draft.stash.materials.items.len(), 323);
        assert!(draft.stash.materials.projection().unwrap().iter().all(|p| p.count == u32::from(MATERIAL_LIMIT)));
    }
}

#[cfg(test)]
mod named_tab_tests {
    use super::{named_tabs::*, *};
    use crate::item::tables::{ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTypeRow};
    use d2_save::{
        layout::d2r_stash::D2rStash,
        stash::{ExtendedSection, ExtendedStash, TAB_KIND_EXTENDED_GRID},
    };
    use d2_tables::{DataProfile, table::Table, txt_tables::TxtSaveTables};

    const ISC: &str = "Stat\tID\tSave Bits\tSave Add\tSave Param Bits\tCSvBits\tCSvParam\tValShift\n\
        strength\t0\t11\t32\t0\t12\t0\t0\nenergy\t1\t10\t32\t0\t12\t0\t0\n";
    const TYPES: &str = "ItemType\tCode\tEquiv1\tEquiv2\nWeapon\tweap\t\t\nAxe\taxe\tweap\t\nMisc\tmisc\t\t\n\
        Potion\tpoti\tmisc\t\nRune\trune\tmisc\t\n";
    const WEAPONS: &str = "name\tcode\ttype\ttype2\tstackable\nHand Axe\thax\taxe\t\t0\n";
    const ARMOR: &str = "name\tcode\ttype\ttype2\n";
    const MISC: &str = "name\tcode\ttype\ttype2\tstackable\tquest\tquestdiffcheck\tAdvancedStashStackable\n\
        Potion\thp1\tpoti\t\t0\t0\t0\t0\nEl Rune\tr01\trune\t\t0\t0\t0\t1\n";

    fn save_tables() -> TxtSaveTables {
        let t = |name: &str, text: &str| Table::parse(name, text.as_bytes());
        TxtSaveTables::from_tables_with_profile(
            &t("itemstatcost.txt", ISC),
            &t("itemtypes.txt", TYPES),
            [&t("weapons.txt", WEAPONS), &t("armor.txt", ARMOR), &t("misc.txt", MISC)],
            DataProfile::D2r34Extended,
        )
    }

    fn item_tables() -> ItemTables {
        let item = |code: &[u8; 4], w, h, kind: i16| {
            let mut bytes = vec![0; ITEMS_STRIDE];
            bytes[0x80..0x84].copy_from_slice(code);
            bytes[0x10f..=0x110].copy_from_slice(&[w, h]);
            bytes[0x11e..0x120].copy_from_slice(&kind.to_le_bytes());
            ItemRow(bytes)
        };
        let kind = |code: &[u8; 4], parent: i16| {
            let mut bytes = vec![0; ITEMTYPES_STRIDE];
            bytes[..4].copy_from_slice(code);
            bytes[4..6].copy_from_slice(&parent.to_le_bytes());
            ItemTypeRow(bytes)
        };
        let types = vec![kind(b"none", 0), kind(b"weap", 0), kind(b"axe\0", 1), kind(b"misc", 0), kind(b"poti", 3), kind(b"rune", 3)];
        ItemTables::synthetic(vec![item(b"hax ", 2, 3, 2), item(b"hp1 ", 1, 1, 4), item(b"r01 ", 1, 1, 5)], types, vec![])
    }

    #[test]
    fn native_moves_into_restricted_shared_tab_enforce_item_filters() {
        let tables = item_tables();
        let filters = vec![ItemFilter::default(), ItemFilter::parse("rune", "").unwrap()];
        let make_draft = || Draft {
            backpack: vec![super::tests::stored(b"hp1 ", 1, 0), super::tests::stored(b"r01 ", 1, 2)],
            personal: vec![super::tests::stored(b"hax ", 5, 0)],
            backpack_bounds: (10, 4),
            personal_bounds: (10, 10),
            stash: Stash::empty(),
            blocked: Vec::new(),
            local_moves: Vec::new(),
        };
        let potion_in_pack = Slot { tab: Tab::Backpack, x: 0, y: 0 };
        let rune_in_pack = Slot { tab: Tab::Backpack, x: 2, y: 0 };
        let axe_in_personal = Slot { tab: Tab::Personal, x: 0, y: 0 };
        let restricted = Slot { tab: Tab::Shared(1), x: 0, y: 0 };
        let open = Slot { tab: Tab::Shared(0), x: 0, y: 0 };

        // Prohibited items from backpack or personal stash are refused without mutating destination.
        let mut draft = make_draft();
        assert!(draft.edit(&tables, &filters, Action::Move { from: potion_in_pack, to: restricted, count: 0 }).unwrap().is_err());
        assert!(draft.stash.pages[1].items.is_empty());
        let mut draft = make_draft();
        assert!(draft.edit(&tables, &filters, Action::Move { from: axe_in_personal, to: restricted, count: 0 }).unwrap().is_err());
        assert!(draft.stash.pages[1].items.is_empty());

        // Moving a prohibited item from an open shared tab into a restricted tab is also refused.
        let mut draft = make_draft();
        assert!(draft.edit(&tables, &filters, Action::Move { from: potion_in_pack, to: open, count: 0 }).unwrap().is_ok());
        assert!(draft.edit(&tables, &filters, Action::Move { from: open, to: restricted, count: 0 }).unwrap().is_err());
        assert!(draft.stash.pages[1].items.is_empty());

        // Permitted item succeeds into the restricted tab and can still be withdrawn out of it.
        let mut draft = make_draft();
        assert!(draft.edit(&tables, &filters, Action::Move { from: rune_in_pack, to: restricted, count: 0 }).unwrap().is_ok());
        assert_eq!(draft.stash.pages[1].items.len(), 1);
        assert!(draft.edit(&tables, &filters, Action::Move { from: restricted, to: open, count: 0 }).unwrap().is_ok());
        assert!(draft.stash.pages[1].items.is_empty());
        assert_eq!(draft.stash.pages[0].items.len(), 1);
    }

    fn unit(code: &[u8; 4], x: u8, y: u8) -> Record {
        let mut r = super::tests::stored(code, 5, x);
        r.item.stored.as_mut().unwrap().y = y;
        r.item.format_high = true;
        r.item.format = 2;
        r
    }

    fn layout() -> TabLayout {
        TabLayout::new(vec![
            CustomTab::new("Weapons", 4, 3, ItemFilter::parse("weap", "").unwrap()).unwrap(),
            CustomTab::new("Odds", 16, 16, ItemFilter::parse("", "rune").unwrap()).unwrap(),
        ])
        .unwrap()
    }

    fn slot(tab: u8, x: u8, y: u8) -> CustomSlot {
        CustomSlot { tab, x, y }
    }

    fn cells(layout: &TabLayout, stash: &ExtendedStash, tab: u8) -> Vec<(u8, u8)> {
        layout.items(stash, tab).unwrap().iter().map(|r| position(r).unwrap()).collect()
    }

    fn withdraw_only(stash: &ExtendedStash, tab: usize, tables: &TxtSaveTables) -> ExtendedStash {
        let bytes = stash.encode(tables).unwrap();
        let mut out = Vec::new();
        let mut grid = 0;
        for part in ExtendedStash::sections(&bytes).unwrap() {
            let mut section = D2rStash::decode(part).unwrap();
            if section.header.kind == TAB_KIND_EXTENDED_GRID {
                section.header.withdraw_only = u32::from(grid == tab);
                grid += 1;
            }
            out.extend(section.encode());
        }
        ExtendedStash::parse(&out, tables).unwrap()
    }

    #[test]
    fn named_tab_config_is_validated() {
        let open = ItemFilter::default;
        assert!(CustomTab::new("", 4, 4, open()).is_err());
        assert!(CustomTab::new("a\tb", 4, 4, open()).is_err());
        assert!(CustomTab::new("Wide", 17, 4, open()).is_err());
        assert!(CustomTab::new("Flat", 4, 0, open()).is_err());
        assert!(ItemFilter::parse("toolong", "").is_err());
        assert!(ItemFilter::parse("rune,,gem", "").is_ok_and(|f| f.allow() == [*b"rune", *b"gem "]));
        let a = CustomTab::new("Gems", 4, 4, open()).unwrap();
        let b = CustomTab::new("gems", 5, 5, open()).unwrap();
        assert!(TabLayout::new(vec![a, b]).is_err());
        let layout = layout();
        assert_eq!((layout.find("odds"), layout.find("none")), (Some(1), None));
        assert_eq!(layout.tab(0).map(CustomTab::size), Some((4, 3)));
        assert!(TabLayout::default().is_empty());
    }

    #[test]
    fn named_tab_filter_follows_the_type_hierarchy() {
        let tables = item_tables();
        let (hax, hp1, r01) = (0, 1, 2);
        let layout = layout();
        assert!(layout.permits(&tables, 0, hax).unwrap());
        assert!(!layout.permits(&tables, 0, hp1).unwrap() && !layout.permits(&tables, 0, r01).unwrap());
        assert!(layout.permits(&tables, 1, hax).unwrap() && layout.permits(&tables, 1, hp1).unwrap());
        assert!(!layout.permits(&tables, 1, r01).unwrap());
        assert!(!layout.permits(&tables, 9, hax).unwrap());
        assert!(ItemFilter::default().is_open());
        for unknown in ["none", "gem"] {
            let filter = ItemFilter::parse(unknown, "").unwrap();
            assert!(filter.permits_class(&tables, hax).is_err());
        }
    }

    #[test]
    fn named_tab_add_take_and_move_are_filtered_and_staged() {
        let tables = item_tables();
        let layout = layout();
        let mut stash = layout.empty_stash(1, 0);
        assert_eq!(layout.add(&tables, &mut stash, 0, Some((0, 0)), unit(b"hax ", 9, 9)).unwrap(), Some((0, 0)));
        let before = stash.clone();
        assert_eq!(layout.add(&tables, &mut stash, 0, None, unit(b"hp1 ", 0, 0)).unwrap(), None);
        assert_eq!(layout.add(&tables, &mut stash, 0, Some((1, 1)), unit(b"hax ", 0, 0)).unwrap(), None);
        assert_eq!(layout.add(&tables, &mut stash, 0, Some((3, 0)), unit(b"hax ", 0, 0)).unwrap(), None);
        assert_eq!(layout.add(&tables, &mut stash, 7, None, unit(b"hax ", 0, 0)).unwrap(), None);
        let mut stacked = unit(b"hp1 ", 0, 0);
        set_stack_count(&mut stacked.item, Some(3)).unwrap();
        assert_eq!(layout.add(&tables, &mut stash, 1, None, stacked).unwrap(), None);
        assert_eq!(stash, before);
        assert_eq!(layout.add(&tables, &mut stash, 0, None, unit(b"hax ", 0, 0)).unwrap(), Some((2, 0)));
        assert_eq!(layout.add(&tables, &mut stash, 0, None, unit(b"hax ", 0, 0)).unwrap(), None);
        assert_eq!(cells(&layout, &stash, 0), [(0, 0), (2, 0)]);
        assert_eq!(layout.add(&tables, &mut stash, 1, None, unit(b"r01 ", 0, 0)).unwrap(), None);
        assert_eq!(layout.add(&tables, &mut stash, 1, Some((15, 15)), unit(b"hp1 ", 0, 0)).unwrap(), Some((15, 15)));

        let before = stash.clone();
        assert!(!layout.move_item(&tables, &mut stash, slot(1, 15, 15), slot(0, 0, 1)).unwrap());
        assert!(!layout.move_item(&tables, &mut stash, slot(0, 0, 0), slot(0, 2, 0)).unwrap());
        assert!(!layout.move_item(&tables, &mut stash, slot(0, 0, 0), slot(0, 0, 0)).unwrap());
        assert!(!layout.move_item(&tables, &mut stash, slot(0, 1, 1), slot(1, 0, 0)).unwrap());
        assert!(!layout.move_item(&tables, &mut stash, slot(0, 0, 0), slot(5, 0, 0)).unwrap());
        assert_eq!(stash, before);
        // The moving item may overlap its own old cells, and may cross to a tab whose filter admits it.
        assert!(!layout.move_item(&tables, &mut stash, slot(0, 2, 0), slot(0, 3, 0)).unwrap());
        assert!(!layout.move_item(&tables, &mut stash, slot(0, 0, 0), slot(0, 1, 0)).unwrap());
        assert!(layout.move_item(&tables, &mut stash, slot(0, 2, 0), slot(1, 4, 4)).unwrap());
        assert!(layout.move_item(&tables, &mut stash, slot(0, 0, 0), slot(0, 1, 0)).unwrap());
        assert_eq!(cells(&layout, &stash, 0), [(1, 0)]);
        assert_eq!(cells(&layout, &stash, 1), [(15, 15), (4, 4)]);
        assert!(layout.take(&mut stash, slot(1, 0, 0)).unwrap().is_none());
        let taken = layout.take(&mut stash, slot(1, 15, 15)).unwrap().unwrap();
        assert_eq!(item_code(&taken.item).unwrap(), *b"hp1 ");
        assert_eq!(cells(&layout, &stash, 1), [(4, 4)]);
    }

    #[test]
    fn named_tab_withdraw_only_rejects_deposits_but_allows_removal() {
        let (tables, saves, layout) = (item_tables(), save_tables(), layout());
        let mut stash = layout.empty_stash(1, 0);
        assert!(layout.add(&tables, &mut stash, 0, None, unit(b"hax ", 0, 0)).unwrap().is_some());
        let mut stash = withdraw_only(&stash, 0, &saves);
        assert_eq!(layout.add(&tables, &mut stash, 0, None, unit(b"hax ", 0, 0)).unwrap(), None);
        assert_eq!(layout.add(&tables, &mut stash, 1, None, unit(b"hp1 ", 0, 0)).unwrap(), Some((0, 0)));
        assert!(!layout.move_item(&tables, &mut stash, slot(1, 0, 0), slot(0, 2, 0)).unwrap());
        assert!(layout.move_item(&tables, &mut stash, slot(0, 0, 0), slot(1, 8, 8)).unwrap());
        assert!(layout.items(&stash, 0).unwrap().is_empty());
    }

    #[test]
    fn named_tab_stash_round_trips_through_the_extended_codec() {
        let (tables, saves, layout) = (item_tables(), save_tables(), layout());
        let mut stash = layout.empty_stash(2, 1);
        let mut rune = unit(b"r01 ", 0, 0);
        set_stack_count(&mut rune.item, Some(42)).unwrap();
        for section in &mut stash.sections {
            if let ExtendedSection::Advanced(tab) = section {
                tab.items.push(rune.clone());
            }
        }
        let others = |stash: &ExtendedStash| {
            stash.sections.iter().filter(|s| !matches!(s, ExtendedSection::ExtendedGrid(_))).cloned().collect::<Vec<_>>()
        };
        let untouched = others(&stash);
        assert!(layout.add(&tables, &mut stash, 0, None, unit(b"hax ", 0, 0)).unwrap().is_some());
        assert!(layout.add(&tables, &mut stash, 1, Some((15, 15)), unit(b"hp1 ", 0, 0)).unwrap().is_some());
        assert!(layout.add(&tables, &mut stash, 1, Some((0, 0)), unit(b"hax ", 0, 0)).unwrap().is_some());
        layout.validate(&tables, &stash).unwrap();
        let bytes = stash.encode(&saves).unwrap();
        let parsed = ExtendedStash::parse(&bytes, &saves).unwrap();
        assert_eq!(parsed, stash);
        layout.validate(&tables, &parsed).unwrap();
        assert_eq!(parsed.encode(&saves).unwrap(), bytes);
        // Vanilla, stackable and Chronicle sections are untouched by the named-tab operations.
        assert_eq!(others(&parsed), untouched);
        assert!(matches!(parsed.sections.last(), Some(ExtendedSection::Chronicle(_))));
        assert_eq!(layout.items(&parsed, 1).map(<[Record]>::len), Some(2));

        let mut grown = parsed.clone();
        let more = CustomTab::new("More", 6, 6, ItemFilter::default()).unwrap();
        let wider = TabLayout::new(layout.tabs().iter().cloned().chain([more]).collect()).unwrap();
        assert!(wider.validate(&tables, &grown).is_err());
        wider.ensure(&mut grown);
        wider.validate(&tables, &grown).unwrap();
        assert!(matches!(grown.sections.last(), Some(ExtendedSection::Chronicle(_))));
        assert_eq!(ExtendedStash::parse(&grown.encode(&saves).unwrap(), &saves).unwrap(), grown);
        assert!(layout.validate(&tables, &grown).is_err());
    }

    #[test]
    fn named_tab_validation_rejects_stored_violations() {
        let (tables, layout) = (item_tables(), layout());
        let fresh = || layout.empty_stash(1, 0);
        let put = |tab: usize, records: Vec<Record>, gold: u32| {
            let mut stash = fresh();
            let mut grids = stash.sections.iter_mut().filter_map(ExtendedSection::tab_mut).filter(|t| t.kind() == TAB_KIND_EXTENDED_GRID);
            let target = grids.nth(tab).unwrap();
            target.items = records;
            target.gold = gold;
            stash
        };
        assert!(layout.validate(&tables, &put(0, vec![unit(b"hp1 ", 0, 0)], 0)).is_err());
        assert!(layout.validate(&tables, &put(0, vec![unit(b"hax ", 3, 0)], 0)).is_err());
        assert!(layout.validate(&tables, &put(1, vec![unit(b"hp1 ", 2, 2), unit(b"hp1 ", 2, 2)], 0)).is_err());
        assert!(layout.validate(&tables, &put(1, vec![], GOLD_LIMIT + 1)).is_err());
        layout.validate(&tables, &put(1, vec![unit(b"hp1 ", 15, 15)], 5)).unwrap();
        layout.validate(&tables, &fresh()).unwrap();
    }

    #[test]
    fn vanilla_grids_stay_ten_wide_without_named_tabs() {
        assert!(!Grid::default().reserve((0, 0), (1, 1), (11, 10)));
        assert!(!Grid::default().reserve((0, 0), (1, 1), (16, 16)));
        let mut wide = Grid::wide();
        assert!(wide.reserve((10, 10), (6, 6), (16, 16)));
        assert!(!wide.reserve((15, 15), (1, 1), (16, 16)));
        let empty = TabLayout::default();
        let mut stash = ExtendedStash::empty(5, 0, 0);
        let before = stash.clone();
        empty.ensure(&mut stash);
        assert_eq!(stash, before);
        empty.validate(&item_tables(), &stash).unwrap();
        assert_eq!(empty.empty_stash(5, 0).extended_grid_tabs().count(), 0);
    }
}
