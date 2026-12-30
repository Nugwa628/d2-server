//! Unit states, timed stat lists, expiry handlers and full and incremental state messages.

use std::io;
use std::sync::Arc;

use d2_gs::unit_states::{SendWidth, StateMessage, StateStat};
use d2_tables::DataProfile;

use crate::item::statlist::{StateOps, build_stat_costs};
use crate::preset_resources::table_records;

/// Retail state ids are vanilla only while the active skill table backs them; an empty table keeps them.
pub(crate) mod vanilla {
    use crate::monster::live::combat::SkillRow;

    pub(crate) const ATTACHED: u32 = 143;
    const SRV_DO_IMP_TELEPORT: i32 = 129;

    /// A state the server function `srvdofunc` grants.
    pub(crate) fn granted_by(skills: &[SkillRow], srvdofunc: i32, state: u32) -> bool {
        skills.is_empty()
            || skills.iter().any(|row| row.srvdofunc == srvdofunc && [row.aurastate, row.auratargetstate].contains(&(state as i32)))
    }

    /// A state only the engine writes, which no skill has taken over.
    pub(crate) fn unclaimed(skills: &[SkillRow], state: u32) -> bool {
        !skills.iter().any(|row| [row.aurastate, row.auratargetstate, row.passivestate].contains(&(state as i32)))
    }

    /// The rider state of the attach skill (do 129).
    pub(crate) fn attached(skills: &[SkillRow]) -> Option<u32> {
        if skills.is_empty() {
            return Some(ATTACHED);
        }
        skills.iter().find(|row| row.srvdofunc == SRV_DO_IMP_TELEPORT && row.aurastate > 0).map(|row| row.aurastate as u32)
    }
}

pub(crate) const STATES_MEMBER: &str = r"data\global\excel\states.bin";
pub(crate) const ITEMSTATCOST_MEMBER: &str = r"data\global\excel\itemstatcost.bin";

pub(crate) const DIFFICULTYLEVELS_MEMBER: &str = r"data\global\excel\difficultylevels.bin";

pub(crate) const STATES_STRIDE: usize = 0x3C;
const DIFFICULTYLEVELS_STRIDE: usize = 0x58;
const ITEMSTATCOST_STRIDE: usize = 0x144;
/// Sixteen words hold up to 512 states.
const WORDS: usize = 16;
/// First state id the 0xAA list cannot name: its ids are bytes and 0xFF ends it.
const LIST_STATE_LIMIT: u32 = 0xFF;
pub(crate) type StateMask = [u32; WORDS];
/// Number of indexed state flags.
const FLAG_BITS: u32 = 44;

/// State flags begin at row offset 0x10. Native flags continue into byte 0x15.
pub(crate) mod flag {
    pub(crate) const SUNDER_FULL: u32 = 42;
    pub(crate) const SUNDER_RES_REDUCE: u32 = 43;
    pub(crate) const NOSEND: u32 = 0;
    pub(crate) const AURA: u32 = 1;
    pub(crate) const HIDE: u32 = 2;
    pub(crate) const PGSV: u32 = 4;
    pub(crate) const CURSE: u32 = 11;
    pub(crate) const PLR_STAY_DEATH: u32 = 13;
    pub(crate) const MON_STAY_DEATH: u32 = 14;
    pub(crate) const BOSS_STAY_DEATH: u32 = 15;
    /// Timed lists for this state carry flag 0x800.
    pub(crate) const EXP: u32 = 30;
}

/// The ItemStatCost columns used by unit states and monster properties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StatSend {
    /// Include the stat in a monster assignment.
    pub(crate) send_other: bool,
    pub(crate) val_shift: u8,
    /// `Send Bits` (0x08).
    pub(crate) bits: u8,
    /// `Send Param Bits` (0x09).
    pub(crate) param_bits: u8,
    /// `Signed` (flag bit 1 of the dword at 0x04).
    pub(crate) signed: bool,
}

/// The states.txt and ItemStatCost inputs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StateRules {
    /// Flag bits per state, little endian.
    pub(crate) flags: Vec<u64>,
    pub(crate) stats: Vec<StatSend>,
    /// Stat-ID width and terminator of the state stat lists.
    pub(crate) profile: DataProfile,
    /// ItemStatCost `op` formulas that state lists evaluate.
    pub(crate) ops: Arc<StateOps>,
}

impl StateRules {
    pub(crate) fn parse(states: &[u8], itemstatcost: &[u8]) -> io::Result<Self> {
        let (_, rows) = table_records(states, "states.bin", STATES_STRIDE)?;
        let flags: Vec<u64> = rows
            .chunks_exact(STATES_STRIDE)
            .map(|row| row[0x10..0x16].iter().rev().fold(0u64, |acc, &b| acc << 8 | u64::from(b)))
            .collect();
        if flags.len() > WORDS * 32 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "states.bin holds more than 512 states"));
        }
        let (_, rows) = table_records(itemstatcost, "itemstatcost.bin", ITEMSTATCOST_STRIDE)?;
        let costs: Vec<Vec<u8>> = rows.chunks_exact(ITEMSTATCOST_STRIDE).map(<[u8]>::to_vec).collect();
        let stats = rows
            .chunks_exact(ITEMSTATCOST_STRIDE)
            .map(|row| StatSend {
                send_other: row[0x04] & 1 != 0,
                signed: row[0x04] & 2 != 0,
                bits: row[0x08],
                param_bits: row[0x09],
                val_shift: row[0x18],
            })
            .collect();
        let ops = Arc::new(StateOps::new(&build_stat_costs(&costs)));
        Ok(Self { flags, stats, profile: DataProfile::default(), ops })
    }

    /// The same rules with the stat lists encoded under `profile`.
    pub(crate) fn with_profile(self, profile: DataProfile) -> Self {
        Self { profile, ..self }
    }

    /// Look up a flag in byte `0x10 + bit / 8`. Unknown states and bits outside the indexed
    /// flags return false.
    pub(crate) fn flag(&self, state: u32, bit: u32) -> bool {
        bit < FLAG_BITS && self.flags.get(state as usize).is_some_and(|f| f >> bit & 1 != 0)
    }

    pub(crate) fn valid(&self, state: u32) -> bool {
        (state as usize) < self.flags.len()
    }

    /// Number of 32-bit words needed for the state count.
    fn words(&self) -> usize {
        self.flags.len().div_ceil(32)
    }
}

/// Resistance penalty at difficulty offset 0x00, from zero through -40 to -100.
pub(crate) fn resist_penalty(difficultylevels: &[u8], difficulty: u8) -> io::Result<i32> {
    let (_, rows) = table_records(difficultylevels, "difficultylevels.bin", DIFFICULTYLEVELS_STRIDE)?;
    let row = rows
        .chunks_exact(DIFFICULTYLEVELS_STRIDE)
        .nth(usize::from(difficulty))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "difficultylevels.bin has no row for the difficulty"))?;
    Ok(i32::from_le_bytes(row[0x00..0x04].try_into().unwrap()))
}

/// Monster cold divisor at difficulty offset 0x18.
pub(crate) fn monster_cold_divisor(difficultylevels: &[u8], difficulty: u8) -> io::Result<i32> {
    let (_, rows) = table_records(difficultylevels, "difficultylevels.bin", DIFFICULTYLEVELS_STRIDE)?;
    let row = rows
        .chunks_exact(DIFFICULTYLEVELS_STRIDE)
        .nth(usize::from(difficulty))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "difficultylevels.bin has no row for the difficulty"))?;
    Ok(i32::from_le_bytes(row[0x18..0x1C].try_into().unwrap()))
}

/// Action to take when a stat list expires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Expire {
    /// Detach the list without running a state removal callback.
    NoCallback,
    /// Default state removal.
    Default,
    /// End cold effects.
    Cold,
    /// Resume AI after freezing.
    ResumeAi,
    /// Remove the caster's aura.
    Aura,
    /// End the caster's Holy Freeze aura.
    Freeze,
    /// Restore a converted monster.
    Conversion,
    /// End Werewolf or Werebear form.
    Shapeshift,
    /// Clear a charge or just-hit state.
    ClearState,
    /// Clear Impregnate and spawn the skill's monster if the host died.
    DeathSpawn,
    /// Clear the state and mark the skill effect complete.
    ClearStateSetFlag,
    /// Stop pending actions only if the channel is still the active skill.
    BindChannel,
    /// End Mind Blast conversion.
    AssConversion,
    /// Remove a curse, Taunt or Cloak of Shadows.
    NecCurse,
    /// End Confuse.
    NecConvert,
    /// Restore alignment after Attract.
    NecShred,
    /// Run normal expiry and restore maximum stamina after a stamina shrine.
    ShrineStamina,
}

/// Stat list attached to a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatList {
    pub(crate) state: u32,
    pub(crate) skill: u32,
    pub(crate) skill_level: i32,
    pub(crate) flags: u32,
    /// Expiration frame for a timed list.
    pub(crate) timeout: i32,
    pub(crate) owner_type: u32,
    pub(crate) owner_guid: u32,
    /// Base stats sorted by `stat << 16 | layer`.
    pub(crate) stats: Vec<(u32, i32)>,
    pub(crate) expire: Expire,
}

impl StatList {
    pub(crate) fn is_active_property(&self) -> bool {
        self.flags & 0x40 != 0 && self.flags & crate::item::statlist::lflag::INACTIVE == 0
    }

    /// Create a stat list with ownership, flags and timeout.
    pub(crate) fn new(flags: u32, timeout: i32, owner_type: u32, owner_guid: u32) -> Self {
        Self { state: 0, skill: 0, skill_level: 0, flags, timeout, owner_type, owner_guid, stats: Vec::new(), expire: Expire::Default }
    }

    /// Setting a stat to zero removes it. Zero entries are never stored.
    pub(crate) fn set_stat(&mut self, stat: u32, value: i32, layer: u16) {
        let key = (stat << 16) | u32::from(layer);
        match self.stats.binary_search_by_key(&key, |(k, _)| *k) {
            Ok(index) if value == 0 => {
                self.stats.remove(index);
            }
            Ok(index) => self.stats[index].1 = value,
            Err(_) if value == 0 => {}
            Err(index) => self.stats.insert(index, (key, value)),
        }
    }

    pub(crate) fn stat_ids(&self) -> impl Iterator<Item = i32> + '_ {
        self.stats.iter().map(|&(key, _)| (key >> 16) as i32)
    }

    /// Read the list's own layer-zero value.
    pub(crate) fn base(&self, stat: u32) -> i32 {
        let key = stat << 16;
        self.stats.binary_search_by_key(&key, |(k, _)| *k).map_or(0, |i| self.stats[i].1)
    }

    /// Set the timeout and mark the list timed.
    pub(crate) fn set_timeout(&mut self, frame: i32) {
        self.flags |= 2;
        self.timeout = frame;
    }
}

/// The state part of a unit's root stat list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UnitStates {
    active: StateMask,
    changed: StateMask,
    /// The `op` formulas of the rules these states were set under.
    pub(crate) ops: Option<Arc<StateOps>>,
    /// Attached lists, oldest first: the active head is the last entry.
    pub(crate) lists: Vec<StatList>,
}

impl UnitStates {
    /// Potions tick in player vitals, but share the unit's state order on the wire.
    /// Project their lists without applying the regeneration bonus a second time.
    pub(crate) fn for_player_update(&self, rules: &StateRules, guid: u32, vitals: Option<&crate::egress::vitals::PlayerVitals>) -> std::borrow::Cow<'_, Self> {
        use crate::egress::vitals::{GFX_HEALTHPOT, GFX_MANAPOT, STATE_HEALTHPOT, STATE_MANAPOT};

        let mut states = std::borrow::Cow::Borrowed(self);
        if let Some(vitals) = vitals {
            for (bit, state, potion) in [(GFX_HEALTHPOT, STATE_HEALTHPOT, vitals.health_pot), (GFX_MANAPOT, STATE_MANAPOT, vitals.mana_pot)] {
                let state = u32::from(state);
                if let Some(potion) = potion {
                    let mut list = StatList::new(2, potion.expire_frame, crate::monster::ai::UNIT_PLAYER, guid);
                    list.state = state;
                    list.set_stat(u32::from(potion.send.stat), potion.regen, 0);
                    states.to_mut().attach(list);
                    states.to_mut().set_from_creation(rules, state);
                }
                // A removal has a pending graphics bit even after the list is gone.
                if vitals.state_gfx & bit != 0 {
                    states.to_mut().toggle_gfx(rules, state);
                }
            }
        }
        states
    }

    /// Keep the rules' `op` formulas so that derived stats follow every later list change.
    pub(crate) fn bind(&mut self, rules: &StateRules) {
        if self.ops.is_none() {
            self.ops = Some(Arc::clone(&rules.ops));
        }
    }

    /// Snapshot active bits without copying timed stat lists or pending updates.
    pub(crate) fn active_mask(&self) -> StateMask {
        self.active
    }

    /// Test the active state bit.
    pub(crate) fn get(&self, state: u32) -> bool {
        (state as usize) < WORDS * 32 && self.active[state as usize >> 5] & (1 << (state & 31)) != 0
    }

    /// Changing a state also marks it for the next update.
    pub(crate) fn set(&mut self, rules: &StateRules, state: u32, on: bool) {
        if !rules.valid(state) {
            return;
        }
        self.bind(rules);
        let (word, bit) = (state as usize >> 5, 1u32 << (state & 31));
        let was = self.active[word] & bit != 0;
        if on {
            self.active[word] |= bit;
        } else {
            self.active[word] &= !bit;
        }
        if was != on {
            self.changed[word] |= bit;
        }
    }

    /// Initialize a state without marking a change. The first full update includes it.
    pub(crate) fn set_from_creation(&mut self, rules: &StateRules, state: u32) {
        if rules.valid(state) {
            self.bind(rules);
            self.active[state as usize >> 5] |= 1 << (state & 31);
        }
    }

    /// Mark an unchanged state for retransmission in the next delta.
    pub(crate) fn toggle_gfx(&mut self, rules: &StateRules, state: u32) {
        if rules.valid(state) {
            self.changed[state as usize >> 5] |= 1 << (state & 31);
        }
    }

    /// Whether any state needs an update.
    pub(crate) fn has_changes(&self) -> bool {
        self.changed.iter().any(|w| *w != 0)
    }

    /// Clear pending state updates.
    pub(crate) fn clear_changes(&mut self) {
        self.changed = [0; WORDS];
    }

    /// Keep states with the requested flag and mark the others as ended for the next delta.
    pub(crate) fn filter_by_context(&mut self, rules: &StateRules, keep: u32) {
        for word in 0..rules.words() {
            let mask = (0..32u32)
                .filter(|bit| rules.flag(word as u32 * 32 + bit, keep))
                .fold(0u32, |m, bit| m | (1 << bit));
            self.changed[word] |= !mask & self.active[word];
            self.active[word] &= mask;
        }
    }

    /// Find the newest list for this state.
    pub(crate) fn by_state(&self, state: u32) -> Option<usize> {
        self.lists.iter().rposition(|l| l.state == state)
    }

    /// Find an attached list by flags.
    pub(crate) fn by_flags(&self, flags: u32) -> Option<usize> {
        self.lists.iter().rposition(|l| l.flags & flags != 0)
    }

    /// Only the first active, direct property list contributes to a monster assignment.
    pub(crate) fn monster_properties(&self) -> Option<&StatList> {
        self.lists.iter().rev().find(|list| list.state == 0 && list.is_active_property())
    }

    /// Prepend the list so lookups see it first.
    pub(crate) fn attach(&mut self, list: StatList) {
        self.lists.push(list);
    }

    /// Sum base values across attached lists. Convert layered IDs from `layer << 16 | stat` to
    /// the list key `stat << 16 | layer`.
    pub(crate) fn stat(&self, stat: u32) -> i32 {
        let key = ((stat & 0xFFFF) << 16) | (stat >> 16);
        self.lists
            .iter()
            .filter_map(|l| l.stats.binary_search_by_key(&key, |(k, _)| *k).ok().map(|i| l.stats[i].1))
            .fold(0i32, i32::wrapping_add)
    }

    /// Recover resistance before curses and hostile auras, retaining positive bonuses.
    pub(crate) fn resistance_before_penalties(&self, stat: u32, current: i32) -> i32 {
        self.lists.iter().fold(current, |resist, list| resist.wrapping_sub(list.base(stat).min(0)))
    }

    /// The layers of stat `stat` the attached lists hold.
    pub(crate) fn stat_layers(&self, stat: u16) -> impl Iterator<Item = u16> + '_ {
        self.lists.iter().flat_map(|l| l.stats.iter()).filter(move |(k, _)| k >> 16 == u32::from(stat)).map(|(k, _)| *k as u16)
    }

    /// Detach the first expired list, starting from the newest. Restart at the head after each
    /// removal because callbacks can change the list.
    pub(crate) fn take_expired(&mut self, frame: i32) -> Option<StatList> {
        let index = self.lists.iter().rposition(|l| l.flags & 2 != 0 && l.timeout <= frame)?;
        Some(self.lists.remove(index))
    }
}

/// The ItemStatCost send clamp of the state writers.
fn send_value(send: StatSend, value: i32) -> u32 {
    let bits = u32::from(send.bits);
    if bits >= 32 {
        return value as u32;
    }
    if send.signed {
        let min = (-1i32).wrapping_shl(bits - 1);
        let max = (1i32 << (bits - 1)) - 1;
        let clamped = value.max(min);
        (if clamped < max { clamped } else { max }) as u32
    } else {
        let max = ((1u32 << bits) - 1) as i32;
        value.max(0).min(max) as u32
    }
}

/// The wire width of `stat`: `Send Bits`, `Send Param Bits` and `Signed`.
pub(crate) fn send_width(rules: &StateRules, stat: u16) -> Option<SendWidth> {
    rules.stats.get(usize::from(stat)).map(|s| SendWidth { bits: s.bits, param_bits: s.param_bits, signed: s.signed })
}

fn id_bits(rules: &StateRules) -> usize {
    usize::from(rules.profile.stat_id_bits())
}

/// The bits one stat takes on the wire (id, parameter, value).
fn stat_bits(stat: &StateStat, rules: &StateRules) -> usize {
    send_width(rules, stat.stat).map_or(0, |w| id_bits(rules) + usize::from(w.param_bits) + usize::from(w.bits))
}

/// Consider the first 16 stats. Skip unsent or oversized fields, truncate parameters and clamp
/// values to their declared widths.
fn wire_stats(rules: &StateRules, list: &StatList) -> Vec<StateStat> {
    list.stats
        .iter()
        .take(16)
        .filter_map(|&(key, value)| {
            let stat = key >> 16;
            if stat > u32::from(rules.profile.max_stat_id()) {
                return None;
            }
            let send = rules.stats.get(stat as usize).copied()?;
            if send.bits == 0 || send.bits > 32 || send.param_bits > 32 {
                return None;
            }
            let param = (key & 0xffff) & 1u32.checked_shl(u32::from(send.param_bits)).map_or(u32::MAX, |m| m - 1);
            Some(StateStat { stat: stat as u16, param, value: send_value(send, value) as i32 })
        })
        .collect()
}

/// The message as its bytes. The widths come from the same table as the projected stats, so
/// the encoder accepts every message the writers build.
fn encode(message: &StateMessage, rules: &StateRules) -> Vec<u8> {
    message
        .encode_for_profile(rules.profile, |stat| send_width(rules, stat))
        .expect("projected state stats fit their widths")
}

/// The set message of an active state: 0xA8 with stats, 0xA7 without.
fn set_message(unit_type: u8, unit_id: u32, state: u32, states: &UnitStates, rules: &StateRules) -> StateMessage {
    let list = states.by_state(state).map(|i| &states.lists[i]).filter(|l| !l.stats.is_empty());
    let state = state as u16;
    match list {
        Some(list) => StateMessage::Set { unit_type, unit_id, state, stats: wire_stats(rules, list) },
        None => StateMessage::On { unit_type, unit_id, state },
    }
}

/// Send changed states in ID order, skipping hidden states: set messages and 0xA9 for removal. States from
/// 255 up take the wide form, which only the clients that accepted it receive (`Client::queue_packet`).
pub(crate) fn delta_packets(unit_type: u8, guid: u32, states: &UnitStates, rules: &StateRules) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    for word in 0..rules.words() {
        let mut bits = states.changed[word];
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let state = (word as u32) * 32 + bit;
            if !rules.valid(state) || rules.flag(state, flag::NOSEND) {
                continue;
            }
            let message = if states.get(state) {
                set_message(unit_type, guid, state, states, rules)
            } else {
                StateMessage::Off { unit_type, unit_id: guid, state: state as u16 }
            };
            packets.push(encode(&message, rules));
        }
    }
    packets
}

/// Encode active sendable states and stats in 0xAA, terminated by 0xFF. At byte position `0xDB -
/// 7` skip the rest of the current state word. Each state from 255 up follows in its own wide message.
pub(crate) fn list_packets(unit_type: u8, guid: u32, states: &UnitStates, rules: &StateRules) -> Vec<Vec<u8>> {
    let mut entries = Vec::new();
    let mut wide = Vec::new();
    let mut position = 0usize;
    'words: for word in 0..rules.words() {
        let mut bits = states.active[word];
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let state = (word as u32) * 32 + bit;
            if !rules.valid(state) || rules.flag(state, flag::NOSEND) {
                continue;
            }
            if state >= LIST_STATE_LIMIT {
                wide.push(encode(&set_message(unit_type, guid, state, states, rules), rules));
                continue;
            }
            if position.div_ceil(8) + 7 >= 0xDB {
                // Only the inner loop stops. Continue with the next word.
                continue 'words;
            }
            let stats = states.by_state(state).map(|i| &states.lists[i]).filter(|l| !l.stats.is_empty()).map(|list| wire_stats(rules, list));
            position +=
                9 + stats.as_ref().map_or(0, |s| s.iter().map(|stat| stat_bits(stat, rules)).sum::<usize>() + id_bits(rules));
            entries.push((state as u16, stats));
        }
    }
    let mut packets = vec![encode(&StateMessage::All { unit_type, unit_id: guid, states: entries }, rules)];
    packets.append(&mut wide);
    packets
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A least-significant-bit-first writer for the expected message bodies.
    struct Bits {
        bytes: Vec<u8>,
        bit: usize,
    }

    impl Bits {
        fn new(capacity: usize) -> Self {
            Self { bytes: vec![0; capacity], bit: 0 }
        }

        fn write(&mut self, value: u32, bits: u32) {
            for i in 0..bits as usize {
                if value.checked_shr(i as u32).unwrap_or(0) & 1 != 0 {
                    self.bytes[(self.bit + i) / 8] |= 1 << ((self.bit + i) % 8);
                }
            }
            self.bit += bits as usize;
        }

        fn finish(mut self) -> Vec<u8> {
            self.bytes.truncate(self.bit.div_ceil(8));
            self.bytes
        }
    }

    fn rules() -> StateRules {
        let mut flags = vec![0u64; 40];
        flags[3] = 1 << flag::NOSEND;
        let mut stats = vec![StatSend::default(); 80];
        // velocitypercent-like: 8 bits signed; a 3-bit unsigned stat with a 2-bit parameter.
        stats[67] = StatSend { bits: 8, signed: true, ..Default::default() };
        stats[70] = StatSend { bits: 3, param_bits: 2, ..Default::default() };
        StateRules { flags, stats, profile: DataProfile::D2r34Vanilla, ..Default::default() }
    }

    #[test]
    fn set_raises_the_change_bit_only_on_a_flip() {
        let rules = rules();
        let mut s = UnitStates::default();
        s.set(&rules, 11, false);
        assert!(!s.has_changes());
        s.set(&rules, 11, true);
        assert!(s.get(11) && s.has_changes());
        s.clear_changes();
        s.set(&rules, 11, true);
        assert!(!s.has_changes());
        s.set(&rules, 200, true);
        assert!(!s.get(200), "out-of-range states are ignored");
    }

    #[test]
    fn clamps_follow_the_writer() {
        let signed = StatSend { bits: 8, signed: true, ..Default::default() };
        assert_eq!([-200, -128, -50, 127, 300].map(|v| send_value(signed, v) as i32), [-128, -128, -50, 127, 127]);
        let unsigned = StatSend { bits: 3, ..Default::default() };
        assert_eq!([-1, 0, 5, 7, 9].map(|v| send_value(unsigned, v)), [0, 0, 5, 7, 7]);
        let wide = StatSend { bits: 32, ..Default::default() };
        assert_eq!(send_value(wide, -1), u32::MAX);
    }

    // Packet 0xA8 stores type, GUID, total size and state before the least-significant-bit-first
    // stats. Stat 67 carries the signed eight-bit value -50.
    #[test]
    fn delta_orders_states_and_picks_the_opcode() {
        let rules = rules();
        let mut s = UnitStates::default();
        let mut cold = StatList::new(2, 100, 0, 1);
        cold.state = 11;
        cold.set_stat(67, -50, 0);
        s.attach(cold);
        s.set(&rules, 11, true);
        s.set(&rules, 3, true);
        s.set(&rules, 21, true);
        s.set(&rules, 30, true);
        s.clear_changes();
        s.set(&rules, 30, false);
        s.set(&rules, 21, false);
        s.set(&rules, 21, true);
        s.set(&rules, 11, false);
        s.set(&rules, 11, true);
        let packets = delta_packets(1, 0x44332211, &s, &rules);
        let mut bits = Bits::new(8);
        bits.write(67, 9);
        bits.write((-50i32) as u32 & 0xff, 8);
        bits.write(0x1ff, 9);
        let body = bits.finish();
        let mut a8 = vec![0xA8, 1, 0x11, 0x22, 0x33, 0x44, (body.len() + 8) as u8, 11];
        a8.extend_from_slice(&body);
        assert_eq!(packets, vec![a8, vec![0xA7, 1, 0x11, 0x22, 0x33, 0x44, 21], vec![0xA9, 1, 0x11, 0x22, 0x33, 0x44, 30]]);
    }

    #[test]
    fn list_packets_skip_nosend_and_ends_with_ff() {
        let rules = rules();
        let mut s = UnitStates::default();
        s.set(&rules, 3, true);
        s.set(&rules, 21, true);
        let [p] = <[_; 1]>::try_from(list_packets(1, 7, &s, &rules)).unwrap();
        // state 21 (8 bits), no stats (1 bit), 0xff (8 bits): 17 bits, 3 bytes.
        let mut bits = Bits::new(4);
        bits.write(21, 8);
        bits.write(0, 1);
        bits.write(0xff, 8);
        let mut expected = vec![0xAA, 1, 7, 0, 0, 0, 10];
        expected.extend_from_slice(&bits.finish());
        assert_eq!(p, expected);
    }

    // The extended profile writes ten-bit stat ids (stat 511 and up) and ends each list with 0x3FF.
    #[test]
    fn extended_profile_lists_use_ten_bit_ids_and_the_wide_terminator() {
        let mut rules = rules().with_profile(DataProfile::D2r34Extended);
        rules.stats.resize(1023, StatSend::default());
        rules.stats[511] = StatSend { bits: 8, signed: true, ..Default::default() };
        rules.stats[1022] = StatSend { bits: 3, ..Default::default() };
        let mut s = UnitStates::default();
        let mut cold = StatList::new(2, 100, 0, 1);
        cold.state = 11;
        cold.set_stat(511, -50, 0);
        cold.set_stat(1022, 5, 0);
        s.attach(cold);
        s.set(&rules, 11, true);
        s.set(&rules, 21, true);
        let packets = delta_packets(1, 0x44332211, &s, &rules);
        let mut bits = Bits::new(16);
        for (stat, value, width) in [(511, (-50i32) as u32 & 0xff, 8), (1022, 5, 3)] {
            bits.write(stat, 10);
            bits.write(value, width);
        }
        bits.write(0x3ff, 10);
        let body = bits.finish();
        let mut a8 = vec![0xA8, 1, 0x11, 0x22, 0x33, 0x44, (body.len() + 8) as u8, 11];
        a8.extend_from_slice(&body);
        assert_eq!(packets[0], a8);

        let [p] = <[_; 1]>::try_from(list_packets(1, 7, &s, &rules)).unwrap();
        let mut bits = Bits::new(16);
        bits.write(11, 8);
        bits.write(1, 1);
        for (stat, value, width) in [(511, (-50i32) as u32 & 0xff, 8), (1022, 5, 3)] {
            bits.write(stat, 10);
            bits.write(value, width);
        }
        bits.write(0x3ff, 10);
        bits.write(21, 8);
        bits.write(0, 1);
        bits.write(0xff, 8);
        let body = bits.finish();
        let mut expected = vec![0xAA, 1, 7, 0, 0, 0, (body.len() + 7) as u8];
        expected.extend_from_slice(&body);
        assert_eq!(p, expected);
    }

    #[test]
    fn nine_bit_profiles_drop_wide_stats_from_state_lists() {
        let mut rules = rules();
        rules.stats.resize(1023, StatSend::default());
        rules.stats[538] = StatSend { bits: 8, ..Default::default() };
        let mut s = UnitStates::default();
        let mut list = StatList::new(2, 100, 0, 1);
        list.state = 11;
        list.set_stat(538, 7, 0);
        s.attach(list);
        s.set(&rules, 11, true);
        let mut bits = Bits::new(8);
        bits.write(0x1ff, 9);
        let body = bits.finish();
        let mut empty = vec![0xA8, 1, 0x11, 0x22, 0x33, 0x44, (body.len() + 8) as u8, 11];
        empty.extend_from_slice(&body);
        assert_eq!(delta_packets(1, 0x44332211, &s, &rules), vec![empty]);
    }

    #[test]
    fn death_filter_keeps_flagged_states() {
        let mut rules = rules();
        rules.flags[21] |= 1 << flag::MON_STAY_DEATH;
        let mut s = UnitStates::default();
        s.set(&rules, 11, true);
        s.set(&rules, 21, true);
        s.clear_changes();
        s.filter_by_context(&rules, flag::MON_STAY_DEATH);
        assert!(!s.get(11) && s.get(21));
        assert_eq!(delta_packets(1, 7, &s, &rules), vec![vec![0xA9, 1, 7, 0, 0, 0, 11]]);
    }

    #[test]
    fn expiry_walks_from_the_head() {
        let mut s = UnitStates::default();
        for (state, timeout) in [(1, 5), (2, 9), (3, 4)] {
            let mut l = StatList::new(2, timeout, 0, 0);
            l.state = state;
            s.attach(l);
        }
        assert_eq!(s.take_expired(5).map(|l| l.state), Some(3));
        assert_eq!(s.take_expired(5).map(|l| l.state), Some(1));
        assert_eq!(s.take_expired(5), None);
        let mut list = StatList::new(0, 0, 0, 0);
        list.set_stat(70, 3, 1);
        list.set_stat(67, -5, 0);
        list.set_stat(70, 0, 1);
        assert_eq!(list.stats, vec![(67 << 16, -5)]);
        s.attach(list);
        assert_eq!(s.stat(67), -5);
    }

    fn wide_rules(count: usize) -> StateRules {
        StateRules { flags: vec![0; count], ..rules() }
    }

    fn tables(state_count: usize) -> (Vec<u8>, Vec<u8>) {
        let mut bin = Vec::new();
        bin.extend_from_slice(&(state_count as u32).to_le_bytes());
        bin.resize(4 + state_count * STATES_STRIDE, 0);
        let mut isc = Vec::new();
        isc.extend_from_slice(&1u32.to_le_bytes());
        isc.resize(4 + ITEMSTATCOST_STRIDE, 0);
        (bin, isc)
    }

    #[test]
    fn parse_accepts_314_states_and_rejects_past_capacity() {
        let (bin, isc) = tables(314);
        assert_eq!(StateRules::parse(&bin, &isc).unwrap().flags.len(), 314);
        let (bin, isc) = tables(WORDS * 32);
        assert_eq!(StateRules::parse(&bin, &isc).unwrap().flags.len(), WORDS * 32);
        let (bin, isc) = tables(WORDS * 32 + 1);
        assert!(StateRules::parse(&bin, &isc).is_err());
    }

    #[test]
    fn states_above_255_set_get_filter_and_expire() {
        let mut rules = wide_rules(314);
        rules.flags[300] |= 1 << flag::MON_STAY_DEATH;
        rules.flags[299] |= 1 << flag::MON_STAY_DEATH;
        let mut s = UnitStates::default();
        let mut list = StatList::new(2, 10, 0, 1);
        list.state = 300;
        s.attach(list);
        s.set(&rules, 300, true);
        s.set(&rules, 299, true);
        s.set(&rules, 313, true);
        s.set(&rules, 314, true);
        assert!(s.get(300) && s.get(313) && !s.get(314));
        assert_eq!(s.by_state(300), Some(0));
        assert_eq!(s.active_mask()[300 / 32] >> (300 % 32) & 1, 1);
        s.clear_changes();
        s.filter_by_context(&rules, flag::MON_STAY_DEATH);
        assert!(s.get(300) && s.get(299) && !s.get(313));
        assert!(s.has_changes());
        assert_eq!(s.take_expired(10).map(|l| l.state), Some(300));
    }

    #[test]
    fn states_from_255_up_take_the_wide_message() {
        let rules = wide_rules(314);
        let mut s = UnitStates::default();
        for state in [44, 254, 255, 256, 300] {
            s.set(&rules, state, true);
        }
        let wide = |op: u8, state: u16| {
            let [low, high] = state.to_le_bytes();
            vec![0xEC, 0xFF, 0xFF, 8, 0, op, 1, 7, 0, 0, 0, low, high]
        };
        let delta = delta_packets(1, 7, &s, &rules);
        assert_eq!(delta[..2], [vec![0xA7, 1, 7, 0, 0, 0, 44], vec![0xA7, 1, 7, 0, 0, 0, 254]]);
        assert_eq!(delta[2..], [wide(0xA7, 255), wide(0xA7, 256), wide(0xA7, 300)]);
        s.clear_changes();
        for state in [255, 256, 300] {
            s.set(&rules, state, false);
        }
        assert_eq!(delta_packets(1, 7, &s, &rules), [wide(0xA9, 255), wide(0xA9, 256), wide(0xA9, 300)]);
        for state in [255, 256, 300] {
            s.set(&rules, state, true);
        }
        let mut bits = Bits::new(8);
        for state in [44, 254] {
            bits.write(state, 8);
            bits.write(0, 1);
        }
        bits.write(0xff, 8);
        let body = bits.finish();
        let mut expected = vec![0xAA, 1, 7, 0, 0, 0, (body.len() + 7) as u8];
        expected.extend_from_slice(&body);
        assert_eq!(list_packets(1, 7, &s, &rules), [expected, wide(0xA7, 255), wide(0xA7, 256), wide(0xA7, 300)]);

        let mut list = StatList::new(2, 100, 0, 1);
        list.state = 300;
        list.set_stat(67, -50, 0);
        s.attach(list);
        let sent = list_packets(1, 7, &s, &rules);
        let decoded = d2_gs::unit_states::decode_state_message(&sent[3], |stat| send_width(&rules, stat)).unwrap().0;
        let stats = vec![StateStat { stat: 67, param: 0, value: -50 }];
        assert_eq!(decoded, StateMessage::Set { unit_type: 1, unit_id: 7, state: 300, stats }, "with its stats");
    }

    /// Flags above 31 include both legacy and native states.
    #[test]
    fn flag_bits_above_31_read_byte_0x14() {
        let mut row = vec![0u8; STATES_STRIDE];
        row[0x10] = 5; // nosend, hide (2)
        row[0x14] = 0x22; // udead (0x21), bossinv (0x25)
        row[0x15] = 0x0C;
        let mut bin = Vec::new();
        bin.extend_from_slice(&1u32.to_le_bytes());
        bin.extend_from_slice(&row);
        let mut isc = Vec::new();
        isc.extend_from_slice(&1u32.to_le_bytes());
        isc.resize(4 + ITEMSTATCOST_STRIDE, 0);
        let rules = StateRules::parse(&bin, &isc).unwrap();
        assert_eq!(rules.flags, vec![0x0C22_0000_0005]);
        assert!(rules.flag(0, flag::SUNDER_FULL));
        assert!(rules.flag(0, flag::SUNDER_RES_REDUCE));
        assert!(rules.flag(0, flag::NOSEND));
        assert!(!rules.flag(0, 0x20));
        assert!(rules.flag(0, 0x21));
        assert!(rules.flag(0, 0x25));
        assert!(!rules.flag(0, 0x27));
        assert!(rules.flag(0, 2) && !rules.flag(0, 2 + 32), "no x86 count masking: bit 34 is not bit 2");
        assert!(!rules.flag(0, 40) && !rules.flag(0, 0x41) && !rules.flag(0, u32::MAX));
        assert!(!rules.flag(1, 0x21), "out-of-range state");
    }
}

#[cfg(test)]
mod vanilla_state_tests {
    use super::vanilla::{ATTACHED, attached, granted_by, unclaimed};
    use crate::monster::live::combat::SkillRow;

    #[test]
    fn retail_states_stay_vanilla_only_while_the_skill_table_backs_them() {
        let aura = |srvdofunc, aurastate| SkillRow { srvdofunc, aurastate, auratargetstate: -1, passivestate: -1, ..Default::default() };
        // SpiderLay, FingerMageSpider, fenris rage and Imp Teleport against a skill that reuses the id.
        for (func, state) in [(23, 22), (101, 84), (137, 138), (129, 143)] {
            assert!(granted_by(&[], func, state));
            assert!(granted_by(&[aura(func, state as i32)], func, state), "state {state}");
            assert!(!granted_by(&[aura(30, state as i32)], func, state), "state {state} repurposed");
        }
        let finger = SkillRow { auratargetstate: 84, ..aura(101, -1) };
        assert!(granted_by(&[finger], 101, 84));
        for state in [25, 184] {
            assert!(unclaimed(&[], state) && unclaimed(&[aura(111, -1)], state));
            assert!(!unclaimed(&[aura(68, state as i32)], state), "state {state}");
            assert!(!unclaimed(&[SkillRow { auratargetstate: state as i32, ..aura(30, -1) }], state), "state {state}");
        }
        assert_eq!(attached(&[]), Some(ATTACHED));
        assert_eq!(attached(&[aura(129, 143)]), Some(143));
        assert_eq!(attached(&[aura(22, 143), aura(129, -1)]), None);
    }
}
