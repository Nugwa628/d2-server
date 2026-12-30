//! Blood Oath shares damage when resistance is resolved, before the hit is applied.

use super::*;
use crate::monster::defense::UNIT_EVENT_ABSORB_RESISTED_DAMAGE;

impl Ctx<'_> {
    pub(in crate::monster::live) fn blood_oath_transfer(&mut self, attacker: UnitId, owner: UnitId, hit: &mut Damage) {
        if self.mode_zero_death(owner) {
            return;
        }
        let row = self.skill_row(BLOOD_OATH);
        if !(self.st.rules.runs_d2r_added_content() && row.uses_d2r_schema()) || row.srvstfunc != 66 || row.passivestate <= 0 || row.pettype <= 0
            || row.auraevent[0] != UNIT_EVENT_ABSORB_RESISTED_DAMAGE as i32 || row.auraeventfunc[0] != 35
        {
            return;
        }
        // The passive state owns the event registration. Re-read bonuses at impact.
        let states = &self.u(owner).states;
        if !states.get(row.passivestate as u32) {
            return;
        }
        let Some(index) = states.by_state(row.passivestate as u32) else { return };
        let passive = &states.lists[index];
        let level = own_skill_level(self.st, self.u(owner), BLOOD_OATH)
            .unwrap_or_else(|| passive.base(aura::MODIFIERLIST_LEVEL));
        if passive.base(aura::MODIFIERLIST_SKILL) != BLOOD_OATH || level <= 0 {
            return;
        }
        let percent = self.skill_calc_value(owner, row.calc[0], BLOOD_OATH, level).clamp(0, 100);
        let amount = apply_percent(hit.dmg_total, percent, 100);
        let limit = self.skill_calc_value(owner, row.calc[1], BLOOD_OATH, level);
        if limit <= 0 || percent == 0 {
            return;
        }
        // Summoned demons occupy the first list in the pool, followed by bound monsters.
        let mut pets = self.demons(owner, &row);
        let bind = self.skill_row(skill_bind::BIND);
        if bind.uses_d2r_schema() && bind.pettype > 0 && bind.pettype != row.pettype {
            if let Some(list) = self.st.combat.summon.pets.get(&owner).and_then(|lists| lists.get(bind.pettype as usize)) {
                pets.extend(list.pets.iter().filter_map(|&guid| self.find_monster(guid)).filter(|&pet| {
                    !self.mode_zero_death(pet) && self.u(pet).room.is_some()
                        && self.u(pet).stat(stat::HITPOINTS) > 0 && self.ai_owner(pet) == Some(owner)
                }));
            }
        }
        pets.truncate(limit as usize);
        if pets.is_empty() {
            return;
        }
        // Subtract the entire transfer before splitting it. Integer division discards
        // fractional remainders and a lethal share never refunds overkill to the owner.
        hit.dmg_total -= amount;
        let share = amount / pets.len() as i32;
        for pet in pets {
            let mut loss = Damage {
                dmg_total: share, hit_flags: 0x1000, result_flags: 0x4021, hit_class: hit.hit_class, ..Damage::default()
            };
            self.apply_damage_to_unit(attacker, pet, &mut loss, false);
            self.get_hit_calculation(attacker, pet, &mut loss);
            if loss.result_flags & 2 == 0 {
                self.send_pet_ally_info(owner, pet);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RuntimeProfile, monster::live_tests::kill_award_area};

    const PET: UnitId = 2;

    fn transferred(profile: RuntimeProfile) -> bool {
        let mut area = kill_award_area();
        area.st.rules.runtime_profile = profile;
        area.st.rules.states.flags.resize(196, 0);
        let mut rows = vec![SkillRow::default(); skill_bind::BIND as usize + 1];
        let row = &mut rows[BLOOD_OATH as usize];
        row.native = true;
        row.srvstfunc = 66;
        row.passivestate = 195;
        row.passivestat = [-1; 14];
        row.pettype = 1;
        row.auraevent[0] = UNIT_EVENT_ABSORB_RESISTED_DAMAGE as i32;
        row.auraeventfunc[0] = 35;
        row.calc[..2].copy_from_slice(&[1, 4]);
        area.st.combat.rules = Some(CombatRules {
            skills: rows.into(), skill_code: vec![0, 7, 25, 0, 7, 2, 0].into(), ..Default::default()
        });
        area.with_ctx(|ctx| {
            ctx.um(0).class_id = 7;
            ctx.um(0).class = 7;
            for unit in [0, PET] {
                ctx.um(unit).set(stat::HITPOINTS, 100 << 8);
                ctx.um(unit).set(stat::MAXHP, 100 << 8);
            }
            ctx.st.combat.set_player_skill(0, BLOOD_OATH, 1);
            skill_cast::apply_passive_skills(ctx.st, 0);
            ctx.um(PET).class_id = 742;
            ctx.assign_minion_owner(PET, Some(0), false, false);
            let list = summon::PetList { max: 1, pets: vec![ctx.u(PET).guid] };
            ctx.st.combat.summon.pets.insert(0, vec![Default::default(), list]);
            let mut hit = Damage { phys: 400, dmg_total: 400, result_flags: 1, ..Damage::default() };
            ctx.blood_oath_transfer(1, 0, &mut hit);
            hit.dmg_total < 400
        })
    }

    #[test]
    fn blood_oath_runs_wherever_added_content_runs() {
        assert!(transferred(RuntimeProfile::d2r34_vanilla()));
        assert!(transferred(RuntimeProfile::d2r34_classic_113c()));
        assert!(!transferred(RuntimeProfile::legacy_114d()));
    }
}
