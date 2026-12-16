//! Formula cells compile through `d2_tables::calc`; `Links` resolves their names.

use d2_tables::calc::CalcSymbolResolver;

pub(crate) use d2_tables::calc::CalcKind;

use super::link::{LinkId, Links, pad_code};

fn found(index: i32) -> Option<i32> {
    (index >= 0).then_some(index)
}

impl CalcSymbolResolver for Links {
    fn skill_index(&self, name: &[u8]) -> Option<i32> {
        found(self.name_index(LinkId::Skills, name))
    }

    fn missile_index(&self, name: &[u8]) -> Option<i32> {
        found(self.name_index(LinkId::Missiles, name))
    }

    fn stat_index(&self, name: &[u8]) -> Option<i32> {
        found(self.name_index(LinkId::ItemStatCost, name))
    }

    fn skill_calc_code(&self, name: &[u8]) -> Option<i32> {
        found(self.code_index(LinkId::SkillCalc, pad_code(name)))
    }

    fn missile_calc_code(&self, name: &[u8]) -> Option<i32> {
        found(self.code_index(LinkId::MissCalc, pad_code(name)))
    }

    fn has_skills_columns(&self) -> bool {
        self.get(LinkId::SkillsHeader).is_some()
    }

    fn skills_column_index(&self, name: &[u8]) -> Option<i32> {
        found(self.name_index(LinkId::SkillsHeader, name))
    }

    fn uses_d2r_schema(&self) -> bool {
        Links::uses_d2r_schema(self)
    }
}

/// Compiles a formula cell; an empty result means it does not compile.
pub(crate) fn compile(text: &[u8], kind: CalcKind, links: &Links) -> Vec<u8> {
    d2_tables::calc::compile(text, kind, links).unwrap_or_default()
}
