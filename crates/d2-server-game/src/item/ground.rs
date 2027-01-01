//! Manage area ground items, treasure rolls and client visibility. Placement uses the room found by
//! the collision search and marks the item's cell with 0x200. After the first frame, clients
//! entering the room see the existing ground item with 0x9C action 3.

use std::sync::Arc;

use super::drop::{self, DropContext, DropHost, VictimKind};
use super::generate::{self, Item, ItemUnits};
use super::serialize::{self, action};
use super::pickup::Inventory;
use super::tables::{self as tbl, ItemTableBytes, ItemTables, item_type};
use super::tc::{NATIVE_TC_MEMBER, TreasureClasses, native};
use super::drop_spot;
use crate::data_source::{DataSource, strings::StringIds};
use crate::path::CollisionMap;
use crate::seed::Seed;
use crate::world::free_coords::{EXPFIELD_MEMBER, ExpField};
use crate::seed::streams::{GameRng, HostClock};

#[cfg(test)]
mod native_treasure_tests;

/// The immutable tables of the loot path, shared between games.
#[derive(Clone)]
pub(crate) struct LootData {
    pub(crate) tables: ItemTables,
    pub(crate) tcs: TreasureClasses,
    /// Compiled item formulas from `itemscode.bin`.
    pub(crate) items_code: Vec<u8>,
    /// Number of state rows.
    pub(crate) states_count: i32,
    /// `charstats.bin` records (stride 0xC4).
    pub(crate) charstats: Vec<u8>,
    /// Group at offset 0x1E of each state row.
    pub(crate) state_groups: Vec<i16>,
    /// The skills.bin / skilldesc.bin columns of the skill selection.
    pub(crate) skill_rules: Vec<super::skill_select::SkillRule>,
    /// `cubemain.bin` (`crate::item::cube`).
    pub(crate) cube_recipes: Vec<super::cube::Recipe>,
    /// Optional `expfield.d2` path data for drop searches.
    pub(crate) field: Option<ExpField>,
    /// Save decoder used to reconstruct trade copies.
    pub(crate) item_save: Option<Arc<d2_save::item_save::ItemSaveTables>>,
}

impl LootData {
    pub(crate) fn new(tables: ItemTables) -> Self {
        let tcs = TreasureClasses::build(&tables);
        Self::with_treasure_classes(tables, tcs)
    }

    fn with_treasure_classes(tables: ItemTables, tcs: TreasureClasses) -> Self {
        Self { tables, tcs, items_code: Vec::new(), states_count: 0, charstats: Vec::new(), state_groups: Vec::new(), skill_rules: Vec::new(), cube_recipes: Vec::new(), field: None, item_save: None }
    }

    /// The tables run with `profile`'s mechanics; the host resolves it once before sharing the data.
    pub(crate) fn with_runtime_profile(mut self, profile: crate::RuntimeProfile) -> Self {
        self.tables.set_runtime_profile(profile);
        self
    }

    /// The movement columns of class `class_id` (`crate::item::walk::ClassMovement`).
    pub(crate) fn class_movement(&self, class_id: i32) -> Option<super::walk::ClassMovement> {
        const ROW: usize = 0xC4;
        let at = usize::try_from(class_id).ok()? * ROW;
        super::walk::ClassMovement::from_row(self.charstats.get(at..at + ROW)?)
    }

    /// The compiled excel members from the installed archives.
    pub(crate) fn load(archives: &mut DataSource) -> std::io::Result<Self> {
        let strings = StringIds::for_game(archives).map_err(std::io::Error::other)?;
        Self::load_with_strings(archives, &strings)
    }

    pub(crate) fn load_with_strings(archives: &mut DataSource, strings: &StringIds) -> std::io::Result<Self> {
        let native = archives.is_native_d2r();
        let data_profile = archives.data_profile();
        let roster = crate::player_classes::PlayerClasses::for_source(archives);
        let mut read = |member: &str| -> std::io::Result<Vec<u8>> {
            archives
                .read_gameplay(member)
                .map_err(|e| std::io::Error::other(format!("{member}: {e:?}")))?
                .map(|m| m.bytes)
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, member.to_string()))
        };
        let weapons = read(tbl::WEAPONS_MEMBER)?;
        let armor = read(tbl::ARMOR_MEMBER)?;
        let misc = read(tbl::MISC_MEMBER)?;
        let itemtypes = read(tbl::ITEMTYPES_MEMBER)?;
        let itemratio = read(tbl::ITEMRATIO_MEMBER)?;
        let uniqueitems = read(tbl::UNIQUEITEMS_MEMBER)?;
        let setitems = read(tbl::SETITEMS_MEMBER)?;
        let treasureclassex = read(tbl::TREASURECLASSEX_MEMBER)?;
        let itemstatcost = read(tbl::ITEMSTATCOST_MEMBER)?;
        let belts = read(tbl::BELTS_MEMBER)?;
        let inventory = read(tbl::INVENTORY_MEMBER)?;
        let magicsuffix = read(tbl::MAGICSUFFIX_MEMBER)?;
        let magicprefix = read(tbl::MAGICPREFIX_MEMBER)?;
        let automagic = read(tbl::AUTOMAGIC_MEMBER)?;
        let raresuffix = read(tbl::RARESUFFIX_MEMBER)?;
        let rareprefix = read(tbl::RAREPREFIX_MEMBER)?;
        let properties = read(tbl::PROPERTIES_MEMBER)?;
        let qualityitems = read(tbl::QUALITYITEMS_MEMBER)?;
        let lowqualityitems = read(tbl::LOWQUALITYITEMS_MEMBER)?;
        let books = read(tbl::BOOKS_MEMBER)?;
        let skills = read(tbl::SKILLS_MEMBER)?;
        let experience = read(crate::monster::tables::EXPERIENCE_MEMBER)?;
        let tables = ItemTables::parse(&ItemTableBytes {
            weapons: &weapons,
            armor: &armor,
            misc: &misc,
            itemtypes: &itemtypes,
            itemratio: &itemratio,
            uniqueitems: &uniqueitems,
            setitems: &setitems,
            treasureclassex: &treasureclassex,
            itemstatcost: &itemstatcost,
            belts: &belts,
            inventory: &inventory,
            inventory_layout: super::inventory_grid::Layout::for_data(native),
            magicsuffix: &magicsuffix,
            magicprefix: &magicprefix,
            automagic: &automagic,
            raresuffix: &raresuffix,
            rareprefix: &rareprefix,
            properties: &properties,
            qualityitems: &qualityitems,
            lowqualityitems: &lowqualityitems,
            books: &books,
            skills: &skills,
            experience: &experience,
        }, roster)?;
        let mut tables = tables;
        tables.set_runtime_profile(crate::RuntimeProfile::from_data_profile(data_profile));
        tables.runes = super::runeword::parse_runes(&read(super::runeword::RUNES_MEMBER)?, strings)?;
        if native {
            tables.load_native_items(&read(crate::properties::PROPERTY_GROUPS_MEMBER)?)?;
            tables.load_native_stash_flags(&mut read)?;
            super::runeword::load_native_crafting(&mut tables.runes, &read(super::runeword::RUNES_EXT)?)?;
        }
        tbl::parse_gems_and_sets(&mut tables, &read(tbl::GEMS_MEMBER)?, &read(tbl::SETS_MEMBER)?)?;
        let mut data = if native {
            tables.native_drops = Some(super::native_drop::DropRules::load(&tables, &mut read)?);
            let mut tcs = TreasureClasses::build_native(&mut tables, &read(NATIVE_TC_MEMBER)?)?;
            tcs.native_monsters = Some(native::MonsterTreasure::parse(
                &read(native::MONSTATS_EXT)?, &read(native::SUPERUNIQUES_EXT)?,
            )?);
            Self::with_treasure_classes(tables, tcs)
        } else {
            Self::new(tables)
        };
        data.items_code = read(tbl::ITEMSCODE_MEMBER)?;
        let states = read(tbl::STATES_MEMBER)?;
        data.states_count = states.get(..4).map_or(0, |b| i32::from_le_bytes(b.try_into().expect("4 bytes")));
        data.state_groups = crate::preset_resources::table_records(&states, "states.bin", 0x3C)?
            .1
            .chunks_exact(0x3C)
            .map(|r| i16::from_le_bytes([r[0x1E], r[0x1F]]))
            .collect();
        data.skill_rules = super::skill_select::parse_rules(&skills, &read(super::skill_select::SKILLDESC_MEMBER)?)?;
        data.cube_recipes = super::cube::parse_cubemain(&read(super::cube::CUBEMAIN_MEMBER)?)?;
        let charstats = read(tbl::CHARSTATS_MEMBER)?;
        data.charstats = crate::preset_resources::table_records(&charstats, "charstats.bin", 0xC4)?.1.to_vec();
        if native {
            data.tables.load_two_handed_offhand_restrict(&data.charstats);
        }
        data.field = match archives.read(EXPFIELD_MEMBER).map_err(std::io::Error::other)? {
            Some(member) => Some(ExpField::parse(&member.bytes)?),
            None => None,
        };
        data.item_save = Some(Arc::new(crate::character::read_item_save_tables(archives)?));
        Ok(data)
    }
}

/// One item on the ground.
#[derive(Clone, Debug)]
pub(crate) struct GroundItem {
    pub(crate) item: Item,
    pub(crate) room: Option<u32>,
    /// Position in the room's unit list until pickup or retirement. Piles from one
    /// placeholder share its link and follow it in reverse placement order.
    pub(crate) room_link: u64,
    /// Clients that received the item's init packet.
    pub(crate) revealed: Vec<usize>,
    /// Refresh requests send 0x9C action 2 on initialization.
    pub(crate) refresh: bool,
    /// The client that dropped the item, for cross-player move detection.
    pub(crate) dropped_by: Option<usize>,
}

impl GroundItem {
    pub(crate) fn new(item: Item, room: Option<u32>) -> Self {
        let room_link = room.map_or(0, |_| crate::unit_guids::next_room_link());
        Self { item, room, room_link, revealed: Vec::new(), refresh: false, dropped_by: None }
    }

    pub(super) fn cancel_replenishment(&self, timers: &mut std::collections::BTreeMap<u32, u32>) {
        super::replenish::cancel_replenish_in_map(timers, &self.item);
    }
}

/// A fresh clone is picked up by the body at the death location. Recovery may
/// already have emptied the body by the time the queued events are dispatched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BodyPickup {
    pub(crate) guid: u32,
    pub(crate) original: u32,
    pub(crate) room: Option<u32>,
    pub(crate) pos: (i32, i32),
}

/// Pending pickup (4) or drop (5) quest event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct QuestItemEvent {
    pub(crate) client: Option<usize>,
    pub(crate) body: Option<BodyPickup>,
    pub(crate) picked_up: bool,
    pub(crate) guid: u32,
    pub(crate) class_id: i32,
    pub(crate) code: u32,
    /// One-based quest ID. Subtract one for the internal ID.
    pub(crate) quest_id: u8,
    pub(crate) mode: u8,
    pub(crate) room: Option<u32>,
    pub(crate) pos: (i32, i32),
}

const MAX_PENDING_AUDIT_DROPS: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditItemDrop {
    pub client: Option<usize>,
    pub item_guid: u32,
    pub code: u32,
    pub class_id: i32,
    pub quality: i32,
    pub file_index: i32,
    pub item_level: i32,
    pub init_seed: u32,
    pub mod_seed: u32,
    pub gold_amount: i32,
}

/// The ground items and the item side of the game stream.
pub(crate) struct Loot {
    pub(crate) data: Arc<LootData>,
    pub(crate) rng: GameRng,
    pub(crate) items: Vec<GroundItem>,
    /// Unsupported generation steps by item ID.
    pub(crate) unported: Vec<(u32, &'static str)>,
    /// The players' carried items.
    pub(crate) inventories: Vec<Inventory>,
    /// Room deletions this frame as `(room, unit type, guid)`.
    pub(crate) deleted: Vec<(Option<u32>, u8, u32)>,
    /// One bit per unique item row, through index 0x1000 inclusive.
    pub(crate) unique_spawn: Vec<u32>,
    /// Walks queued by `Loot::interact` for the area.
    pub(crate) walk_requests: Vec<super::walk::WalkRequest>,
    /// The players' dynamic paths for item, player and NPC approaches.
    pub(crate) walks: Vec<super::walk::PlayerWalk>,
    /// The dead bodies' inventories (`crate::item::corpse`).
    pub(crate) corpses: Vec<super::corpse::CorpseInventory>,
    /// Hireling inventories.
    pub(crate) hirelings: Vec<super::hireling::HirelingInventory>,
    /// Pending pickup and drop events for quest handlers.
    pub(crate) quest_item_events: Vec<QuestItemEvent>,
    /// Ground pickups by a client other than the dropper since the last drain.
    pub(crate) cross_player_pickups: u32,
    /// Durability and quantity regeneration timers keyed by item ID with due frames.
    pub(crate) replenish_timers: std::collections::BTreeMap<u32, u32>,
    /// Current game frame mirrored from the area for arming item timers.
    pub(crate) current_frame: u32,
    /// Ground items saved when idle rooms unload, keyed by room index.
    pub(crate) inactive_items: std::collections::BTreeMap<u32, Vec<super::inactive::InactiveItemRecord>>,
    /// The game's GUID counters shared with the host's other unit creators.
    pub(crate) guids: Option<crate::unit_guids::UnitGuids>,
    /// Items that have survived at least one frame and lost their initial seed flag.
    pub(crate) settled: std::collections::BTreeSet<u32>,
    /// Collision bits (0x200) placed for placeholder room gold.
    pub(crate) stamps: Vec<super::room_gold::ItemStamp>,
    /// Room reveals skip items on the current update lists. The update pass sends them and
    /// [`Self::settle_links`] records recipients at frame end.
    pub(crate) linked: Vec<u32>,
    /// First room update link of each fresh drop this frame, keyed by item GUID.
    treasure_links: std::collections::BTreeMap<u32, TreasureLink>,
    /// Explicit profile of the game's players; `None` derives each inventory's rules from its `native` flag.
    pub(crate) runtime_profile: Option<crate::RuntimeProfile>,
    pub(crate) audit_enabled: bool,
    pub(crate) audit_drop_client: Option<usize>,
    pub(crate) audit_drops: Vec<AuditItemDrop>,
}

/// The link stamp orders drops with other area units. An explicit mark places a drop
/// between player and object updates when those links are already known.
#[derive(Clone, Copy)]
pub(crate) struct TreasureLink {
    pub(crate) stamp: u64,
    pub(crate) mark: Option<(usize, usize)>,
}

/// Victim properties used by treasure rolls and item generation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Victim {
    pub(crate) class_id: i32,
    /// Current stat value.
    pub(crate) level: i32,
    pub(crate) pos: (i32, i32),
    pub(crate) room: Option<u32>,
    pub(crate) monstats_flags: [u8; 4],
    pub(crate) treasure: [[i16; 4]; 3],
    pub(crate) tc_quest_id: i8,
    pub(crate) tc_quest_cp: u8,
    pub(crate) kind: VictimKind,
    /// The victim's `monster_playercount` stat.
    pub(crate) playercount: Option<i32>,
    /// Object victims skip the reload flag reserved for monsters of class 0x187.
    pub(crate) object: bool,
}

impl Victim {
    fn treasure_and_level(&self, tcs: &TreasureClasses, ctx: &DropContext<'_>, killer: Option<&Killer>) -> (u16, i32) {
        let native = tcs.native_monsters.as_ref();
        let quest = self.treasure[usize::from(ctx.difficulty).min(2)][3];
        let has_quest = if native.is_some() { quest > 0 } else { quest != 0 };
        let quest_drop = self.tc_quest_id > 0 && has_quest && killer.and_then(|k| k.quest_record.as_ref()).is_some_and(|record| {
            let q = self.tc_quest_id as usize;
            if native.is_some() && (q >= record.len() || self.tc_quest_cp >= 16) {
                return false;
            }
            !super::pickable::quest_state(record, q, 15)
                && !super::pickable::quest_state(record, q, 1)
                && (native.is_none() || !super::pickable::quest_state(record, q, 0))
                && !super::pickable::quest_state(record, q, u32::from(self.tc_quest_cp))
        });
        let alternate = native.filter(|_| !quest_drop).and_then(|rows| rows.alternate(self.class_id, self.kind, ctx));
        let selected = alternate.unwrap_or_else(|| drop::select_treasure_class(&self.treasure, ctx.difficulty, self.kind, quest_drop));
        // Desecration also upgrades the ordinary fallback class, even in
        // Normal and for bosses that would otherwise keep their base class.
        let upgrade = (native.is_some() && ctx.conditions.desecrated)
            || (ctx.expansion && ctx.difficulty > 0 && self.monstats_flags[0] & ((1 << 2) | (1 << 6)) == 0);
        // The tier adjusts the group lookup only. Quality and item creation
        // continue to use the victim's actual level.
        let mut band = if upgrade { self.level } else { 0 };
        if native.is_some() && ctx.conditions.desecrated && ctx.conditions.herald_tier > 0 {
            band = band.saturating_add(ctx.conditions.herald_treasure_level);
        }
        (selected, band)
    }
}

/// Attacker and owner magic and gold bonuses and the current difficulty's quest record for quest
/// drops.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Killer {
    pub(crate) is_player: bool,
    pub(crate) magic_find: i32,
    pub(crate) gold_bonus: i32,
    /// Quest record for the player killer or the player who owns the killing pet or hireling.
    pub(crate) quest_record: Option<[u16; 48]>,
}

/// The game inputs of one drop.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DropGame {
    pub(crate) expansion: bool,
    pub(crate) difficulty: u8,
    /// Players in the game.
    pub(crate) player_count: i32,
    /// Living members of the killer's party in this level.
    pub(crate) party_in_level: i32,
    /// Whether this game is a closed non-ladder realm game.
    pub(crate) closed_non_ladder: bool,
}

impl Loot {
    /// Use the clock when the forced seed is the sentinel.
    pub(crate) fn new(data: Arc<LootData>, forced_seed: u32) -> Self {
        Self {
            data,
            rng: GameRng::create(forced_seed, &mut HostClock),
            items: Vec::new(),
            unported: Vec::new(),
            inventories: Vec::new(),
            deleted: Vec::new(),
            unique_spawn: vec![0; 0x81],
            walk_requests: Vec::new(),
            walks: Vec::new(),
            corpses: Vec::new(),
            hirelings: Vec::new(),
            quest_item_events: Vec::new(),
            cross_player_pickups: 0,
            replenish_timers: std::collections::BTreeMap::new(),
            current_frame: 0,
            inactive_items: std::collections::BTreeMap::new(),
            guids: None,
            settled: std::collections::BTreeSet::new(),
            stamps: Vec::new(),
            linked: Vec::new(),
            treasure_links: Default::default(),
            runtime_profile: None,
            audit_enabled: false,
            audit_drop_client: None,
            audit_drops: Vec::new(),
        }
    }

    pub(crate) fn record_audit_drop(&mut self, client: Option<usize>, item: &Item) {
        if !self.audit_enabled || self.audit_drops.len() >= MAX_PENDING_AUDIT_DROPS {
            return;
        }
        let gold_amount = if self.data.tables.is_a(item.class_id, item_type::GOLD) {
            item.stat(generate::stat::GOLD)
        } else {
            0
        };
        self.audit_drops.push(AuditItemDrop {
            client,
            item_guid: item.guid,
            code: item.code,
            class_id: item.class_id,
            quality: item.quality,
            file_index: item.file_index,
            item_level: item.item_level,
            init_seed: item.init_seed,
            mod_seed: item.mod_seed,
            gold_amount,
        });
    }

    pub(crate) fn take_audit_drops(&mut self) -> Vec<AuditItemDrop> {
        if !self.audit_enabled {
            return Vec::new();
        }
        std::mem::take(&mut self.audit_drops)
    }

    /// Draw both seeds from the loot stream and allocate the item ID from the shared counter when
    /// available.
    pub(crate) fn create_item_unit(&mut self) -> (u32, Seed, Seed) {
        use crate::seed::streams::UnitType;
        if let Some(guids) = &self.guids {
            self.rng.set_guid_counter(UnitType::Item, guids.last(UnitType::Item));
        }
        let created = self.rng.create_item_unit();
        if let Some(guids) = &self.guids {
            guids.set(UnitType::Item, created.0);
        }
        created
    }

    /// Direct drops and treasure rolls share the game's unique history, item IDs and seeds.
    pub(crate) fn generate_ground_item(&mut self, ctx: &generate::GenContext) -> Option<Item> {
        let data = Arc::clone(&self.data);
        let item = generate::create_item_instance(&data.tables, self, ctx)?;
        self.refresh_item_replenish(&item, self.current_frame);
        Some(item)
    }

    /// Return the room and cell found near `at`. Without a recorded room, start in the room
    /// containing the unit's cell.
    pub(crate) fn find_best_spot(&self, map: &CollisionMap, room: Option<u32>, at: (i32, i32)) -> Option<(u32, (i32, i32))> {
        let unit = unit_room(map, room, at);
        drop_spot::find_best_spot_to_spawn_item(map, self.data.field.as_ref(), unit, at).map(|(found, pos)| (spot_room_id(map, room, at, found), pos))
    }

    /// Mark the item's cell with 0x200 before adding it to the area's ground items.
    pub(crate) fn put_on_ground(&mut self, map: &mut CollisionMap, ground: GroundItem) {
        drop_spot::block_item(map, ground.room.map(|r| r as usize), ground.item.pos);
        self.items.push(ground);
    }

    /// Place freshly generated treasure. Each viewer resolves the live item in its
    /// landing room at dispatch, so a pickup can still remove it before the send.
    pub(crate) fn put_treasure(&mut self, map: &mut CollisionMap, item: Item, room: u32) {
        if self.audit_enabled {
            self.record_audit_drop(self.audit_drop_client, &item);
        }
        for step in &item.unported {
            self.unported.push((item.guid, step));
        }
        self.link_treasure(item.guid, None);
        self.put_on_ground(map, GroundItem::new(item, Some(room)));
    }

    pub(crate) fn link_treasure(&mut self, guid: u32, mark: Option<(usize, usize)>) {
        self.treasure_links.entry(guid).or_insert_with(|| TreasureLink {
            stamp: crate::unit_guids::next_room_link(),
            mark,
        });
    }

    /// Collision is restored before the population pass links its objects. Once their
    /// update counts are known, move each surviving link to its original placement.
    pub(crate) fn mark_restored_item(&mut self, guid: u32, stamp: u64, mark: (usize, usize)) {
        if let Some(link) = self.treasure_links.get_mut(&guid) {
            *link = TreasureLink { stamp, mark: Some(mark) };
        }
    }

    /// Keep the first known position even if a later effect also visits the drop.
    pub(crate) fn mark_treasure_since(&mut self, first: usize, mark: (usize, usize)) {
        for ground in self.items.iter().skip(first) {
            if let Some(link) = self.treasure_links.get_mut(&ground.item.guid) {
                link.mark.get_or_insert(mark);
            }
        }
    }

    pub(super) fn unlink_treasure(&mut self, guid: u32) {
        self.treasure_links.remove(&guid);
    }

    /// Active items expire at their deadline. Inactive records survive through it.
    pub(crate) fn free_unused_items(&mut self, map: &mut CollisionMap, frame: u32) {
        let start = self.deleted.len();
        self.items.retain(|ground| {
            let item = &ground.item;
            let stamp = item.action_stamp as i32;
            if ground.room.is_none() || item.mode != generate::mode::GROUND || stamp == 0 || stamp > frame as i32 {
                return true;
            }
            drop_spot::unblock_item(map, ground.room.map(|r| r as usize), item.pos);
            self.deleted.push((ground.room, super::pickup::UNIT_ITEM, item.guid));
            ground.cancel_replenishment(&mut self.replenish_timers);
            self.settled.remove(&item.guid);
            false
        });
        // The room scan visits newest items first, opposite to storage order.
        self.deleted[start..].reverse();
        self.free_unused_inactive_items(frame);
    }

    /// Roll monster treasure and return the new ground item indices.
    pub(crate) fn decide_drops(&mut self, map: &mut CollisionMap, game: &DropGame, victim: &Victim, killer: Option<&Killer>, seed: &mut Seed) -> Vec<usize> {
        self.decide_drops_with(map, game, victim, killer, seed, Default::default())
    }

    /// Find Item and native monster rolls bypass the victim cell check.
    pub(crate) fn decide_drops_with(
        &mut self,
        map: &mut CollisionMap,
        game: &DropGame,
        victim: &Victim,
        killer: Option<&Killer>,
        seed: &mut Seed,
        conditions: drop::DropConditions<'_>,
    ) -> Vec<usize> {
        if !conditions.item_find && self.data.tcs.native_monsters.is_none()
            && drop_spot::treasure_cell_blocked(map, unit_room(map, victim.room, victim.pos), victim.pos)
        {
            return Vec::new();
        }
        let ctx = DropContext {
            expansion: game.expansion,
            difficulty: game.difficulty,
            nearby_players: match killer {
                Some(k) if k.is_player => game.party_in_level.clamp(1, 8),
                _ => 1,
            },
            player_count: game.player_count,
            monster_playercount: victim.playercount,
            magic_find: killer.map_or(0, |k| k.magic_find),
            gold_bonus: killer.map(|k| k.gold_bonus),
            victim_level: victim.level.max(1),
            conditions,
        };
        let data = Arc::clone(&self.data);
        let (selected, level_band) = victim.treasure_and_level(&data.tcs, &ctx, killer);
        let first = self.items.len();
        let mut host = Host { loot: self, map, seed, victim, game };
        let created = drop::roll_item_and_get_treasure_class(&data.tables, &data.tcs, &mut host, &ctx, selected, level_band);
        debug_assert!(created.iter().all(|&i| i >= first));
        created
    }

    /// Roll chest treasure on the object's seed. Use the chest tier as the victim level for quality
    /// rolls.
    pub(crate) fn roll_object_drops(
        &mut self,
        map: &mut CollisionMap,
        game: &DropGame,
        object: &Victim,
        attacker: Option<&Killer>,
        seed: &mut Seed,
        treasure: usize,
        quality: i32,
        tier: i32,
    ) -> Vec<usize> {
        let ctx = DropContext {
            expansion: game.expansion,
            difficulty: game.difficulty,
            nearby_players: match attacker {
                Some(k) if k.is_player => game.party_in_level.clamp(1, 8),
                _ => 1,
            },
            player_count: game.player_count,
            monster_playercount: None,
            magic_find: attacker.map_or(0, |k| k.magic_find),
            gold_bonus: attacker.map(|k| k.gold_bonus),
            victim_level: tier,
            conditions: Default::default(),
        };
        let data = Arc::clone(&self.data);
        let mut host = Host { loot: self, map, seed, victim: object, game };
        drop::roll_item_to_drop(&data.tables, &data.tcs, &mut host, &ctx, treasure, quality, 6)
    }

    /// Drop the requested class beside the object without a file index or flags.
    pub(crate) fn spawn_object_drop(&mut self, map: &mut CollisionMap, game: &DropGame, object: &Victim, seed: &mut Seed, class_id: i32, quality: i32) -> Option<usize> {
        let mut host = Host { loot: self, map, seed, victim: object, game };
        host.create_item(class_id, quality, 0, 0)
    }

    /// Room membership survives the frame's update links. A pending placeholder update
    /// still owns its reveal, and each client sees an item only once per visit.
    pub(crate) fn room_item_links(&self, room: u32, entering_client: Option<usize>) -> impl Iterator<Item = (u64, usize)> {
        self.items.iter().enumerate().rev().filter_map(move |(index, ground)| {
            if ground.room_link == 0 || ground.room != Some(room) || ground.item.mode != generate::mode::GROUND {
                return None;
            }
            if entering_client.is_some_and(|client| !self.needs_reveal(ground, client)) {
                return None;
            }
            Some((ground.room_link, index))
        })
    }

    fn needs_reveal(&self, ground: &GroundItem, client: usize) -> bool {
        !ground.revealed.contains(&client) && !self.linked.contains(&ground.item.guid)
    }

    /// Send unseen ground items in visible rooms newest first.
    pub(crate) fn init_packets(&mut self, client: usize, rooms: &[u32]) -> Vec<Vec<u8>> {
        self.init_packets_with(client, rooms, |_, _, _| false)
    }

    /// Return true from `defer_treasure(room, item_index, link)` to leave a drop unseen
    /// until its room update. A new room reveal sends it immediately instead.
    pub(crate) fn init_packets_with(
        &mut self,
        client: usize,
        rooms: &[u32],
        mut defer_treasure: impl FnMut(u32, usize, TreasureLink) -> bool,
    ) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        for index in (0..self.items.len()).rev() {
            let ground = &self.items[index];
            if ground.item.mode != generate::mode::GROUND || !self.needs_reveal(ground, client) {
                continue;
            }
            let Some(room) = ground.room.filter(|room| rooms.contains(room)) else { continue };
            if let Some(&link) = self.treasure_links.get(&ground.item.guid)
                && defer_treasure(room, index, link)
            {
                continue;
            }
            packets.extend(self.item_init_packets(index, client));
        }
        packets
    }

    /// Mark the item seen and send 0x9C. Refresh uses action 2. Otherwise new items use action 0
    /// and older items use action 3.
    pub(crate) fn item_init_packets(&mut self, index: usize, client: usize) -> Vec<Vec<u8>> {
        let packets = self.item_packets(index);
        self.items[index].revealed.push(client);
        packets
    }

    /// Build initialization messages for a ground item.
    pub(crate) fn item_packets(&mut self, index: usize) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        let ground = &self.items[index];
        let item_action = if ground.refresh {
            action::DROPPED_TO_GROUND
        } else if self.settled.contains(&ground.item.guid) {
            action::ON_GROUND
        } else {
            action::ADD_TO_GROUND
        };
        match serialize::item_packet(&self.data.tables, &ground.item, item_action, 0) {
            Some(packet) => packets.push(packet),
            None => self.unported.push((ground.item.guid, "item serialization (ear, personalized or runeword)")),
        }
        // Send socket fillers after the parent's 0x9C.
        match serialize::socketed_item_packets(&self.data.tables, &ground.item, 0) {
            Some(children) => packets.extend(children),
            None => self.unported.push((ground.item.guid, "item serialization (socket filler)")),
        }
        packets
    }

    /// Clear the new and initial seed flags after the first update pass.
    pub(crate) fn clear_update_data(&mut self) {
        self.treasure_links.clear();
        for ground in &mut self.items {
            ground.item.flags &= !generate::flag::NEW;
        }
        self.settled = self.items.iter().filter(|g| g.item.mode == generate::mode::GROUND).map(|g| g.item.guid).collect();
    }

    /// Place a normal level-1 item directly at `pos`, marking its cell with 0x200. Use `gold` for
    /// pile size.
    pub(crate) fn place(&mut self, map: &mut CollisionMap, code: [u8; 4], pos: (i32, i32), room: u32, expansion: bool, gold: Option<i32>) -> Option<u32> {
        let class_id = self.data.tables.class_from_code(u32::from_le_bytes(code))?;
        let ctx = generate::drop_context(class_id, drop::quality::NORMAL, -1, 0, -1, 1, pos, expansion, 0);
        let mut item = self.generate_ground_item(&ctx)?;
        if let Some(gold) = gold {
            item.set(generate::stat::GOLD, gold);
        }
        for step in &item.unported {
            self.unported.push((item.guid, step));
        }
        if self.audit_enabled {
            self.record_audit_drop(None, &item);
        }
        let guid = item.guid;
        self.put_on_ground(map, GroundItem::new(item, Some(room)));
        Some(guid)
    }

    /// Discard an item that has no room yet, so no client has to forget it.
    pub(crate) fn discard_unplaced_item(&mut self, guid: u32) {
        if let Some(index) = self.find(guid).filter(|&index| self.items[index].room.is_none()) {
            self.items.remove(index).cancel_replenishment(&mut self.replenish_timers);
        }
    }

    /// Drop everything restored for `client`: inventory, bodies and hireling equipment.
    pub(crate) fn forget_owner(&mut self, client: usize) {
        self.remove_hireling_inventories(|hireling| hireling.owner_client == client);
        let bodies = self.corpses.extract_if(.., |body| body.owner_client == client).map(|body| body.inventory);
        let carried = self.inventories.extract_if(.., |inventory| inventory.client == client);
        for item in bodies.chain(carried).flat_map(|inventory| inventory.items) {
            super::replenish::cancel_replenish_in_map(&mut self.replenish_timers, &item);
        }
    }

    pub(crate) fn find(&self, guid: u32) -> Option<usize> {
        self.items.iter().position(|g| g.item.guid == guid)
    }

    /// A pickup can replenish a worn stack even when the remainder stays on the ground.
    /// Check the type before merging consumes the original item.
    pub(crate) fn can_refill_arms(&self, guid: u32) -> bool {
        self.find(guid).and_then(|i| self.data.tables.item_type_row(self.items[i].item.item_type))
            .is_some_and(|kind| kind.quiver() != 0 || kind.throwable())
    }
}

/// The room id the ground item at a found spot records: the found map room, except that a
/// synthetic unit room id (one that is not the map room holding the unit's cell: the encounter
/// fixtures', see [`drop_spot::map_room`]) stays the item's room while the spot lies in the map
/// room that id resolves to, so the clients keyed by that id still receive the item.
pub(crate) fn spot_room_id(map: &CollisionMap, unit: Option<u32>, at: (i32, i32), found: usize) -> u32 {
    let resolved = unit_room(map, unit, at);
    match unit {
        Some(r) if resolved != Some(r as usize) && resolved == Some(found) => r,
        _ => found as u32,
    }
}

/// Use the global room when available or locate the room by position.
pub(crate) fn unit_room(map: &CollisionMap, room: Option<u32>, at: (i32, i32)) -> Option<usize> {
    drop_spot::map_room(map, room.map(|r| r as usize), at)
}

/// The game side of one drop.
struct Host<'a> {
    loot: &'a mut Loot,
    map: &'a mut CollisionMap,
    seed: &'a mut Seed,
    victim: &'a Victim,
    game: &'a DropGame,
}

impl ItemUnits for Loot {
    fn create_item_unit(&mut self) -> (u32, Seed, Seed) {
        Loot::create_item_unit(self)
    }

    fn unique_spawn(&mut self) -> Option<&mut [u32]> {
        Some(&mut self.unique_spawn)
    }
}

impl DropHost for Host<'_> {
    fn seed(&mut self) -> &mut Seed {
        self.seed
    }

    /// Create an item of the requested class and quality.
    fn create_item(&mut self, class_id: i32, quality: i32, file_index: i32, drop_flags: i32) -> Option<usize> {
        if class_id < 0 {
            return None;
        }
        // Skip creation if the drop search finds no room.
        let (room, pos) = self.loot.find_best_spot(self.map, self.victim.room, self.victim.pos)?;
        let mut ctx = generate::drop_context(
            class_id,
            quality,
            file_index,
            drop_flags,
            self.victim.class_id,
            self.victim.level,
            pos,
            self.game.expansion,
            self.game.difficulty,
        );
        ctx.closed_non_ladder = self.game.closed_non_ladder;
        if self.victim.object {
            ctx.flags = drop_flags as u32;
        }
        let item = self.loot.generate_ground_item(&ctx)?;
        self.loot.put_treasure(self.map, item, room);
        Some(self.loot.items.len() - 1)
    }

    fn item_is_gold(&self, item: usize) -> bool {
        self.loot.data.tables.is_a(self.loot.items[item].item.class_id, item_type::GOLD)
    }

    fn item_type(&self, item: usize) -> i32 {
        self.loot.items[item].item.item_type
    }

    fn item_gold(&self, item: usize) -> i32 {
        self.loot.items[item].item.stat(generate::stat::GOLD)
    }

    fn set_item_gold(&mut self, item: usize, gold: i32) {
        let guid = self.loot.items[item].item.guid;
        self.loot.items[item].item.set(generate::stat::GOLD, gold);
        if self.loot.audit_enabled
            && let Some(ev) = self.loot.audit_drops.iter_mut().rev().find(|e| e.item_guid == guid)
        {
            ev.gold_amount = gold;
        }
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;
    use crate::item::drop_spot::open_area;
    use crate::item::generate::flag;
    use crate::item::tables::{ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRatio, ItemRow, ItemTypeRow};
    use crate::preset_resources::act1_town::moor_border::room_population::PlaceholderGold;

    fn synthetic_loot() -> Loot {
        let types = (0..=item_type::GOLD + 1).map(|_| ItemTypeRow(vec![0; ITEMTYPES_STRIDE])).collect();
        let make_row = |code: &[u8; 4], kind: i32| {
            let mut row = vec![0; ITEMS_STRIDE];
            row[0x80..0x84].copy_from_slice(code);
            row[0x10F] = 1;
            row[0x110] = 1;
            row[0x11E..0x120].copy_from_slice(&(kind as i16).to_le_bytes());
            ItemRow(row)
        };
        let ratios = [0u8, 1]
            .into_iter()
            .flat_map(|uber| {
                [0u8, 1].into_iter().map(move |class_specific| ItemRatio {
                    unique: [1, 1, 1],
                    rare: [1, 1, 1],
                    set: [1, 1, 1],
                    magic: [1, 1, 1],
                    hi_quality: [1, 1],
                    normal: [1, 1],
                    version: 100,
                    uber,
                    class_specific,
                })
            })
            .collect();
        let tables = ItemTables::synthetic(
            vec![make_row(b"gld ", item_type::GOLD), make_row(b"gem ", item_type::GOLD + 1)],
            types,
            ratios,
        );
        Loot::new(Arc::new(LootData::new(tables)), 0x1234)
    }

    fn sample_item(tables: &ItemTables, guid: u32, code: &[u8; 4], gold: Option<i32>) -> Item {
        let class_id = tables.class_from_code(u32::from_le_bytes(*code)).unwrap();
        let mut item = Item {
            guid,
            class_id,
            code: u32::from_le_bytes(*code),
            item_type: tables.item(class_id).unwrap().item_type(),
            quality: 4,
            file_index: 7,
            item_level: 33,
            version: 0x65,
            flags: flag::IDENTIFIED,
            mode: generate::mode::GROUND,
            page: generate::PAGE_NONE,
            previous_page: generate::PAGE_NONE,
            body_loc: 0,
            pos: (100, 100),
            seed: Seed::from_words(11, 22),
            item_seed: Seed::from_words(33, 44),
            init_seed: 11,
            mod_seed: 33,
            stats: Default::default(),
            variant: 0,
            prefixes: [0; 3],
            suffixes: [0; 3],
            rare_prefix: 0,
            rare_suffix: 0,
            auto_magic: 0,
            mods: Vec::new(),
            action_stamp: 0,
            unported: Vec::new(),
            socketed: Vec::new(),
            native: None,
            named: Default::default(),
        };
        if let Some(amount) = gold {
            item.set(generate::stat::GOLD, amount);
        }
        item
    }

    #[test]
    fn disabled_loot_emits_no_audit_drops_and_enabled_captures_each_drop_path() {
        let mut loot = synthetic_loot();
        let mut map = open_area(1, (80, 80), 40);
        let tables = loot.data.tables.clone();

        // Disabled by default: nothing captured across all drop paths.
        loot.put_treasure(&mut map, sample_item(&tables, 1, b"gem ", None), 1);
        loot.drop_item_at(&mut map, Some(0), sample_item(&tables, 2, b"gem ", None), (1, (101, 100)), 10);
        assert!(loot.place(&mut map, *b"gld ", (102, 100), 1, true, Some(500)).is_some());
        assert!(loot.take_audit_drops().is_empty());

        loot.audit_enabled = true;
        loot.audit_drop_client = Some(3);
        loot.put_treasure(&mut map, sample_item(&tables, 10, b"gem ", None), 1);
        loot.audit_drop_client = None;

        loot.drop_item_at(&mut map, Some(2), sample_item(&tables, 11, b"gem ", None), (1, (103, 100)), 20);
        let gold_guid = loot.place(&mut map, *b"gld ", (104, 100), 1, true, Some(1234)).unwrap();

        // Inactive restore (`put_on_ground`) and room preset gold (`adopt_placeholder_gold`) stay excluded.
        loot.put_on_ground(&mut map, GroundItem::new(sample_item(&tables, 12, b"gem ", None), Some(1)));
        let placeholder = PlaceholderGold {
            guid: 13,
            object: 1,
            room: 1,
            position: [105, 100],
            item_level: 1,
            seed: (5, 6),
            item_seed: (7, 8),
            gold: 50,
        };
        let _ = loot.adopt_placeholder_gold(&placeholder, 1, 1, true, 0);

        let drops = loot.take_audit_drops();
        assert_eq!(drops.len(), 3);
        assert_eq!(
            drops[0],
            AuditItemDrop {
                client: Some(3),
                item_guid: 10,
                code: u32::from_le_bytes(*b"gem "),
                class_id: 1,
                quality: 4,
                file_index: 7,
                item_level: 33,
                init_seed: 11,
                mod_seed: 33,
                gold_amount: 0,
            }
        );
        assert_eq!(drops[1].client, Some(2));
        assert_eq!(drops[1].item_guid, 11);
        assert_eq!(drops[1].gold_amount, 0);
        assert_eq!(drops[2].client, None);
        assert_eq!(drops[2].item_guid, gold_guid);
        assert_eq!(drops[2].gold_amount, 1234);
        assert!(loot.take_audit_drops().is_empty());
    }

    #[test]
    fn host_set_item_gold_updates_pending_audit_drop_and_cap_is_enforced() {
        let mut loot = synthetic_loot();
        loot.audit_enabled = true;
        let mut map = open_area(1, (80, 80), 40);
        let tables = loot.data.tables.clone();
        loot.put_treasure(&mut map, sample_item(&tables, 50, b"gld ", Some(100)), 1);
        let idx = loot.items.len() - 1;
        let mut seed = Seed::from_words(1, 2);
        let victim = Victim {
            class_id: 1,
            level: 10,
            pos: (100, 100),
            room: Some(1),
            monstats_flags: [0; 4],
            treasure: [[0; 4]; 3],
            tc_quest_id: 0,
            tc_quest_cp: 0,
            kind: VictimKind::Normal,
            playercount: None,
            object: false,
        };
        let game = DropGame { expansion: true, difficulty: 0, player_count: 1, party_in_level: 1, closed_non_ladder: false };
        {
            let mut host = Host { loot: &mut loot, map: &mut map, seed: &mut seed, victim: &victim, game: &game };
            host.set_item_gold(idx, 777);
        }
        let drops = loot.take_audit_drops();
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].gold_amount, 777);

        let template = sample_item(&tables, 99, b"gem ", None);
        for _ in 0..MAX_PENDING_AUDIT_DROPS + 10 {
            loot.record_audit_drop(None, &template);
        }
        assert_eq!(loot.take_audit_drops().len(), MAX_PENDING_AUDIT_DROPS);
    }
}
