use super::*;
use crate::egress::frame::relation;
use crate::monster::ai::AiHost;
use crate::monster::ai_scan::can_target_unit;
use crate::monster::live::ai_view::{AiView, ai_id, can_be_attacked, set_unit_flag};
use crate::monster::live_tests::kill_award_area;

const PLAYER: UnitId = 0;
const OTHER_PLAYER: UnitId = 1;
const MONSTER: UnitId = 2;
const PET: UnitId = 3;

const UNITFLAG_TARGETABLE: u32 = 2;
const UNITFLAG_CANBEATTACKED: u32 = 4;
const UNITFLAG_ISVALIDTARGET: u32 = 8;
const UNITFLAG_NOTC: u32 = 0x0002_0000;

fn field_area_with_pet() -> Area {
    let mut area = kill_award_area();
    area.st.map.rooms[0].town = false;
    area.st.map.add_room(RoomGrid::new(90, 90, 24, 24, false));
    area.st.map.room_acts = vec![0, 0];
    area.st.map_rooms = true;
    area.st.rules.class.flags2 |= 1 << (flag::IS_ATT & 31);
    let pet = SpawnSpec { guid: 100, x: 103, y: 100, seed: (3, 4), room: 1, class: None, creation_level: None };
    area.add_spawns(&Game::default(), &[pet], 1);
    area.with_ctx(|ctx| {
        let p0_guid = ctx.u(PLAYER).guid;
        let p1_guid = ctx.u(OTHER_PLAYER).guid;
        let pet_ai = ctx.um(PET).ai.as_mut().expect("pet AI");
        pet_ai.ai.owner_ex_type = UNIT_PLAYER;
        pet_ai.ai.owner_ex_guid = p0_guid;
        ctx.um(PLAYER).set(stat::HITPOINTS, 200 << 8);
        ctx.um(PLAYER).set(stat::MAXHP, 200 << 8);
        ctx.um(MONSTER).set(stat::HITPOINTS, 200 << 8);
        ctx.um(MONSTER).set(stat::MAXHP, 200 << 8);
        ctx.um(PET).set(stat::HITPOINTS, 200 << 8);
        ctx.um(PET).set(stat::MAXHP, 200 << 8);
        ctx.st.combat.player_lists.insert(
            OTHER_PLAYER,
            vec![combat::ListEntry { guid: p0_guid, relationship_flags: relation::HOSTILE, ..Default::default() }],
        );
        ctx.st.combat.player_lists.insert(
            PLAYER,
            vec![combat::ListEntry { guid: p1_guid, relationship_flags: relation::HOSTILE, ..Default::default() }],
        );
    });
    area
}

fn monster_can_target(ctx: &mut Ctx<'_>, target: UnitId) -> bool {
    let mut m = ctx.u(MONSTER).ai.clone().expect("monster AI");
    m.id = ai_id(MONSTER);
    let mut view = AiView { ctx, unit: MONSTER };
    can_target_unit(&mut view, &mut m, ai_id(target))
}

#[test]
fn arrival_protection_blocks_targeting_flags_and_damage_including_pets() {
    let mut area = field_area_with_pet();
    area.st.frame = 50;
    area.arm_arrival_protection(0);

    assert!(area.st.is_arrival_protected(PLAYER));
    assert!(!area.st.is_arrival_protected(OTHER_PLAYER));
    assert!(!can_be_attacked(&area.st, PLAYER));
    assert!(!can_be_attacked(&area.st, PET));
    assert!(can_be_attacked(&area.st, OTHER_PLAYER));

    area.with_ctx(|ctx| {
        assert!(!ctx.check_if_can_attack(MONSTER, PLAYER));
        assert!(!ctx.check_if_can_attack(PLAYER, MONSTER));
        assert!(!ctx.check_if_can_attack(MONSTER, PET));
        assert!(!ctx.check_if_can_attack(PET, MONSTER));
        assert!(!ctx.check_if_can_attack(OTHER_PLAYER, PLAYER));
        assert!(!ctx.check_if_can_attack(PLAYER, OTHER_PLAYER));
        assert!(ctx.check_if_can_attack(MONSTER, OTHER_PLAYER));

        let view = AiView { ctx, unit: MONSTER };
        let p_flags = view.unit_flags(ai_id(PLAYER));
        assert_eq!(p_flags & UNITFLAG_CANBEATTACKED, 0);
        assert_ne!(p_flags & UNITFLAG_TARGETABLE, 0);
        assert_ne!(p_flags & UNITFLAG_ISVALIDTARGET, 0);

        let pet_flags = view.unit_flags(ai_id(PET));
        assert_eq!(pet_flags & UNITFLAG_CANBEATTACKED, 0);
        assert_ne!(pet_flags & UNITFLAG_TARGETABLE, 0);
        assert_ne!(pet_flags & UNITFLAG_ISVALIDTARGET, 0);

        // Mutating an unrelated flag while protected must not bake !UNITFLAG_CANBEATTACKED into flag_delta.
        set_unit_flag(ctx, PET, UNITFLAG_NOTC, true);

        assert!(!monster_can_target(ctx, PLAYER));
        assert!(!monster_can_target(ctx, PET));
        assert!(monster_can_target(ctx, OTHER_PLAYER));

        for (attacker, victim, hit_flags) in [
            (MONSTER, PLAYER, 0),
            (MONSTER, PLAYER, 0x1000),
            (PLAYER, MONSTER, 0x1000),
            (MONSTER, PET, 0x1000),
            (PET, MONSTER, 0x1000),
        ] {
            let hp_before = ctx.u(victim).stat(stat::HITPOINTS);
            let mut damage = Damage { result_flags: 3, hit_flags, dmg_total: 256, ..Default::default() };
            ctx.apply_damage_to_unit(attacker, victim, &mut damage, false);
            assert_eq!(damage.result_flags, 0);
            assert_eq!(ctx.u(victim).stat(stat::HITPOINTS), hp_before);
        }
    });

    area.clear_arrival_protection(0);
    assert!(!area.st.is_arrival_protected(PLAYER));
    assert!(can_be_attacked(&area.st, PLAYER));
    assert!(can_be_attacked(&area.st, PET));
}

#[test]
fn arrival_protection_expires_automatically_and_clears_immediately() {
    let mut area = field_area_with_pet();
    area.st.frame = 100;
    area.arm_arrival_protection(0);
    let until = area.st.units[PLAYER as usize].arrival_protect_until.expect("protection armed");
    assert_eq!(until, 100 + ARRIVAL_GRACE_FRAMES);

    area.st.frame = until - 1;
    assert!(area.st.is_arrival_protected(PLAYER));
    assert!(!can_be_attacked(&area.st, PLAYER));

    area.st.frame = until;
    assert!(!area.st.is_arrival_protected(PLAYER));
    assert!(can_be_attacked(&area.st, PLAYER));
    assert!(can_be_attacked(&area.st, PET));

    area.with_ctx(|ctx| {
        assert!(ctx.check_if_can_attack(MONSTER, PLAYER));
        assert!(ctx.check_if_can_attack(PLAYER, MONSTER));
        assert!(ctx.check_if_can_attack(MONSTER, PET));
        assert!(ctx.check_if_can_attack(PET, MONSTER));
        assert!(monster_can_target(ctx, PLAYER));
        assert!(monster_can_target(ctx, PET));

        let hp_before = ctx.u(PLAYER).stat(stat::HITPOINTS);
        let mut damage = Damage { result_flags: 3, dmg_total: 256, ..Default::default() };
        ctx.apply_damage_to_unit(MONSTER, PLAYER, &mut damage, false);
        assert_eq!(ctx.u(PLAYER).stat(stat::HITPOINTS), hp_before - 256);
    });

    area.arm_arrival_protection(0);
    assert!(area.st.is_arrival_protected(PLAYER));
    area.clear_arrival_protection(0);
    assert!(!area.st.is_arrival_protected(PLAYER));
    area.with_ctx(|ctx| {
        assert!(ctx.check_if_can_attack(MONSTER, PLAYER));
        assert!(monster_can_target(ctx, PLAYER));
        let hp_before = ctx.u(PLAYER).stat(stat::HITPOINTS);
        let mut damage = Damage { result_flags: 3, hit_flags: 0x1000, dmg_total: 256, ..Default::default() };
        ctx.apply_damage_to_unit(MONSTER, PLAYER, &mut damage, false);
        assert_eq!(ctx.u(PLAYER).stat(stat::HITPOINTS), hp_before - 256);
    });
}
