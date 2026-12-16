//! Load-time check that the combat tables match the slot layout the classic 1.13c lanes expect.

use crate::monster::live::combat::CombatRules;

/// Validate `rules` against the slot contract. Seam stub: accepts every table until the missile lane fills it.
pub(crate) fn validate(_rules: &CombatRules) -> std::io::Result<()> {
    Ok(())
}
