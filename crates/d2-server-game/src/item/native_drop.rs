//! Native drop conditions are parallel to the compiled rows. Keep disabled rows
//! in place so the same index addresses the recipe, treasure entry and save.

use std::io;

use super::affix::CTX_FORCE_NAMED_ROW;
use super::generate::GenContext;
use super::tables::{ItemTables, c_str, i32_at};
use crate::preset_resources::table_records;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod forced_condition_tests {
    use super::*;
    use crate::item::{drop::quality, generate::drop_context};

    #[test]
    fn forced_named_flag_bypasses_hell_and_spawnable_but_preserves_normal_drops() {
        let normal_hell = drop_context(0, quality::UNIQUE, 2, 0, 0, 75, (0, 0), true, 0);
        assert!(!Condition::Hell.allows_named(&normal_hell, 1, true));
        assert!(Condition::Always.allows_named(&normal_hell, 1, false));
        assert!(!Condition::Disabled.allows_named(&normal_hell, 1, true));

        let mut forced = normal_hell;
        forced.flags |= CTX_FORCE_NAMED_ROW;
        assert!(Condition::Hell.allows_named(&forced, 1, false));
        assert!(Condition::Always.allows_named(&forced, 1, false));
        assert!(!Condition::Hell.allows_named(&forced, 0, true));
        assert!(!Condition::Disabled.allows_named(&forced, 1, true));

        let mut unforced_random = drop_context(0, quality::UNIQUE, 0, CTX_FORCE_NAMED_ROW as i32, 0, 75, (0, 0), true, 0);
        assert!(!Condition::Hell.allows_named(&unforced_random, 1, true));
        assert!(!Condition::Always.allows_named(&unforced_random, 1, false));
        unforced_random.difficulty = 2;
        assert!(Condition::Hell.allows_named(&unforced_random, 1, true));
    }
}

#[derive(Clone, Debug)]
pub(super) struct DropRules {
    pub(super) bases: Vec<Condition>,
    pub(super) uniques: Vec<Condition>,
    pub(super) sets: Vec<Condition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Condition {
    Always,
    Hell,
    Disabled,
}

impl Condition {
    pub(super) fn allows_named(self, ctx: &GenContext, index: usize, spawnable: bool) -> bool {
        if ctx.file_index > 0 {
            let selected = (ctx.file_index - 1) as usize == index;
            if ctx.flags & CTX_FORCE_NAMED_ROW != 0 {
                return selected && !matches!(self, Self::Disabled);
            }
            return selected && self.allows(ctx.difficulty);
        }
        spawnable && self.allows(ctx.difficulty)
    }

    pub(super) fn allows(self, difficulty: u8) -> bool {
        match self {
            Self::Always => true,
            Self::Hell => difficulty == 2,
            Self::Disabled => false,
        }
    }
}

impl DropRules {
    pub(super) fn load(tables: &ItemTables, read: &mut impl FnMut(&str) -> io::Result<Vec<u8>>) -> io::Result<Self> {
        let mut load = |name, count, named| conditions(&read(name)?, name, count, named);
        let mut bases = load(r"data\global\excel\weapons_ext.bin", tables.weapons, false)?;
        bases.extend(load(r"data\global\excel\armor_ext.bin", tables.armor, false)?);
        bases.extend(load(r"data\global\excel\misc_ext.bin", tables.items.len() - bases.len(), false)?);
        let uniques = load(r"data\global\excel\uniqueitems_ext.bin", tables.uniques.len(), true)?;
        let sets = load(r"data\global\excel\setitems_ext.bin", tables.sets.len(), true)?;
        Ok(Self { bases, uniques, sets })
    }
}

fn conditions(bytes: &[u8], name: &str, count: usize, named: bool) -> io::Result<Vec<Condition>> {
    let stride = if named { 0x118 } else { 0x210 };
    let (rows, records) = table_records(bytes, name, stride)?;
    if rows as usize != count {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name} has {rows} rows for {count} items")));
    }
    records.chunks_exact(stride).enumerate().map(|(index, row)| {
        // Local games admit all ladder seasons. A disabled item remains
        // unavailable even when a recipe explicitly names it.
        if named && i32_at(row, 0x108) != 0 {
            return Ok(Condition::Disabled);
        }
        let text = c_str(row, 0, 256).trim_ascii();
        let expr = text.strip_prefix(b"\"").and_then(|v| v.strip_suffix(b"\"")).unwrap_or(text);
        let expr: Vec<_> = expr.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
        if expr.is_empty() {
            Ok(Condition::Always)
        } else if expr.eq_ignore_ascii_case(b"cond('Difficulty',hell)") {
            Ok(Condition::Hell)
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name} row {index} has unsupported DropConditionCalc: {}", String::from_utf8_lossy(text))))
        }
    }).collect()
}
