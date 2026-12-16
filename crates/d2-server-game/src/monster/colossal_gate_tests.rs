use super::*;
use crate::RuntimeProfile;
use crate::monster::live_tests::kill_award_area;

#[test]
fn colossal_gates_follow_added_content_not_the_d2r34_mechanics() {
    for (profile, runs) in [
        (RuntimeProfile::d2r34_vanilla(), true),
        (RuntimeProfile::d2r34_classic_113c(), true),
        (RuntimeProfile::legacy_114d(), false),
    ] {
        let mut area = kill_award_area();
        area.st.rules.runtime_profile = profile;
        area.st.units[2].class_id = TALIC;
        area.st.units[2].kind = UNIT_MONSTER;
        assert_eq!(area.st.rules.runs_d2r_added_content(), runs);
        assert_eq!(area.with_ctx(|ctx| ctx.colossal_index(2)), runs.then_some(0));
        if !runs {
            assert!(!area.with_ctx(|ctx| ctx.colossal_cast(2, 0, 0)));
        }
    }
}
