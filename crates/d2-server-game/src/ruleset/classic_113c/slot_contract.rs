//! Load-time check that the combat tables only name server function slots the classic 1.13c lanes have ported.

use std::io::{Error, ErrorKind, Result};
use std::ops::RangeInclusive;

use crate::monster::live::combat::CombatRules;

/// Server function ids no classic 1.13c lane has ported.
const UNPORTED: RangeInclusive<i32> = 172..=190;

fn check(table: &str, row: usize, column: &str, id: i32) -> Result<()> {
    if UNPORTED.contains(&id) {
        return Err(Error::new(ErrorKind::InvalidData, format!("{table} row {row}: {column} {id} has no classic 1.13c handler")));
    }
    Ok(())
}

/// Refuse tables that use an unported function id under the classic 1.13c rules. Other profiles are not checked.
pub(crate) fn validate(rules: &CombatRules) -> Result<()> {
    if !rules.runtime_profile.uses_classic_113c_rules() {
        return Ok(());
    }
    for (row, skill) in rules.skills.iter().enumerate() {
        check("skills", row, "srvdofunc", skill.srvdofunc)?;
        check("skills", row, "srvstfunc", skill.srvstfunc)?;
    }
    for (row, missile) in rules.missiles.iter().enumerate() {
        check("missiles", row, "srv_do_func", missile.srv_do_func)?;
        check("missiles", row, "srv_hit_func", missile.srv_hit_func)?;
        check("missiles", row, "srv_dmg_func", missile.srv_dmg_func)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::RuntimeProfile;
    use crate::monster::live::combat::{MissileRow, SkillRow};

    fn rules(profile: RuntimeProfile, skill: SkillRow, missile: MissileRow) -> CombatRules {
        CombatRules { runtime_profile: profile, skills: vec![skill].into(), missiles: vec![missile], ..Default::default() }
    }

    fn skills_with(id: i32) -> [SkillRow; 2] {
        [SkillRow { srvdofunc: id, ..Default::default() }, SkillRow { srvstfunc: id, ..Default::default() }]
    }

    fn missiles_with(id: i32) -> [MissileRow; 3] {
        [
            MissileRow { srv_do_func: id, ..Default::default() },
            MissileRow { srv_hit_func: id, ..Default::default() },
            MissileRow { srv_dmg_func: id, ..Default::default() },
        ]
    }

    #[test]
    fn unported_ids_fail_only_under_the_classic_profile() {
        let classic = RuntimeProfile::d2r34_classic_113c();
        for id in [172, 175, 190] {
            for skill in skills_with(id) {
                let error = validate(&rules(classic, skill, MissileRow::default())).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::InvalidData);
                assert!(error.to_string().contains(&id.to_string()));
                for other in [RuntimeProfile::d2r34_vanilla(), RuntimeProfile::legacy_114d()] {
                    assert!(validate(&rules(other, skill, MissileRow::default())).is_ok());
                }
            }
            for missile in missiles_with(id) {
                assert!(validate(&rules(classic, SkillRow::default(), missile)).is_err());
                assert!(validate(&rules(RuntimeProfile::d2r34_vanilla(), SkillRow::default(), missile)).is_ok());
            }
        }
        for id in [-1, 0, 71, 171, 191] {
            for (skill, missile) in skills_with(id).into_iter().zip(missiles_with(id)) {
                assert!(validate(&rules(classic, skill, missile)).is_ok(), "{id}");
            }
        }
    }

    fn column(header: &[&str], name: &str) -> usize {
        header.iter().position(|h| *h == name).unwrap_or_else(|| panic!("no column {name}"))
    }

    fn rows(path: &Path, columns: &[&str]) -> Vec<Vec<i32>> {
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().unwrap().split('\t').collect();
        let at: Vec<usize> = columns.iter().map(|c| column(&header, c)).collect();
        lines
            .map(|line| {
                let cells: Vec<&str> = line.split('\t').collect();
                at.iter().map(|&i| cells.get(i).and_then(|c| c.trim().parse().ok()).unwrap_or(-1)).collect()
            })
            .collect()
    }

    // Skipped unless D2_SERVER_EXTENDED_MOD_DIR names an extended mod package.
    #[test]
    fn extended_mod_tables_name_only_ported_function_ids() {
        let Some(dir) = std::env::var_os("D2_SERVER_EXTENDED_MOD_DIR").map(PathBuf::from) else { return };
        let excel = dir.join("data/global/excel");
        let skills = rows(&excel.join("skills.txt"), &["srvdofunc", "srvstfunc"]);
        let missiles = rows(&excel.join("missiles.txt"), &["pSrvDoFunc", "pSrvHitFunc", "pSrvDmgFunc"]);
        assert!(skills.len() > 100 && missiles.len() > 100);
        let skills = skills.iter().map(|r| SkillRow { srvdofunc: r[0], srvstfunc: r[1], ..Default::default() }).collect::<Vec<_>>();
        let missiles = missiles.iter().map(|r| MissileRow { srv_do_func: r[0], srv_hit_func: r[1], srv_dmg_func: r[2], ..Default::default() }).collect();
        let rules = CombatRules { runtime_profile: RuntimeProfile::d2r34_classic_113c(), skills: skills.into(), missiles, ..Default::default() };
        validate(&rules).unwrap();
    }
}
