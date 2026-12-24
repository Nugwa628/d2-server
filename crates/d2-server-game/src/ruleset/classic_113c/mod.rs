//! Classic 1.13c ruleset: one module per Phase 2 lane.

pub mod golden;
pub(crate) mod whirlwind;
pub(crate) mod stun_len;
pub(crate) mod charm_length;
pub(crate) mod lob_aim;
mod state_trails;
mod dodge;
mod block_rate;
mod fire_enchanted;
pub(crate) mod death_penalty;
mod cube;
mod merc_equip;
mod runeword;
pub(crate) mod carry1;
mod apple_use;
mod item_guards;
pub(crate) mod skill_gates;
#[cfg(test)]
pub(crate) mod uber_tests;
pub(crate) mod slot_contract;
pub(crate) mod pet_spread;
pub(crate) mod owner_leash;

/// The config-driven pet mechanics of a mod package; both are empty, so vanilla pets are untouched, until `[config]` names pettypes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PetMechanics {
    pub(crate) spread: pet_spread::PetSpread,
    pub(crate) leash: owner_leash::OwnerLeash,
}

impl PetMechanics {
    pub(crate) fn from_mod_config(config: &d2_mod::ModConfig) -> std::io::Result<Self> {
        Ok(Self { spread: pet_spread::PetSpread::from_mod_config(config)?, leash: owner_leash::OwnerLeash::from_mod_config(config)? })
    }
}
