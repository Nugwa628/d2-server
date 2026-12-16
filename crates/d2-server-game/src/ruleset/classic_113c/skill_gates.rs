//! Classic 1.13c skill gates: which skill rows run under the extended classic rules, and the start slot that never casts.

use crate::monster::live::Rules;
use crate::monster::live::combat::SkillRow;

/// Server start slot 71: a free slot of D2R's start table whose function refuses every cast (no mana, no do function, no hit).
pub(crate) const REFUSING_START: i32 = 71;

/// D2R-added skill rows (start functions 64-70, action functions 153-171, skills 357-428) run wherever D2R data is loaded.
pub(crate) fn runs_added_skill(rules: &Rules, row: &SkillRow) -> bool {
    rules.runs_d2r_added_content() && row.uses_d2r_schema()
}

/// The start function of the row never starts the cast; the slot is part of the D2R table schema.
pub(crate) fn refuses_start(row: &SkillRow) -> bool {
    row.uses_d2r_schema() && row.srvstfunc == REFUSING_START
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_d2r_schema_slot_71_refuses() {
        let row = SkillRow { native: true, srvstfunc: REFUSING_START, ..Default::default() };
        assert!(refuses_start(&row));
        assert!(!refuses_start(&SkillRow { srvstfunc: 70, ..row }));
        assert!(!refuses_start(&SkillRow { native: false, ..row }));
    }
}
