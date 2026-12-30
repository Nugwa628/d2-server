use super::*;
use crate::egress::{frame::{Client, Game}, vitals::PlayerVitals};
use crate::monster::live::{Area, PlayerSpec, SpawnSpec};
use crate::monster::live_tests::fixture_rules;
use crate::monster::tables::flag;
use crate::path::COLLIDE_MISSILE_BARRIER;
use crate::seed::Seed;
use d2_gs::d2gs_messages::{FrameLen, s2c_frame_len};
use d2_gs::d2r::{MISSILE_OUTCOMES_CHANNEL, decode_mod_message};
use d2_gs::missile_outcomes::{
    FLAG_EXPLODE, FLAG_LANDED, FLAG_PIERCED, FLAG_STOPPED, MissileOutcome, OWNER_MONSTER,
    OWNER_PLAYER, decode_batch, is_missile_outcomes_frame,
};

const ARCHER_GUID: u32 = 100;
const MONSTER_BASE_GUID: u32 = 0x200;

fn make_client(guid: u32, room: Option<u32>, adjacent_rooms: Vec<u32>, missile_outcomes: bool) -> Client {
    let unit = PlayerVitals {
        hitpoints: 100 << 8,
        max_life: 100 << 8,
        mana: 100 << 8,
        max_mana: 100 << 8,
        stamina: 100 << 8,
        max_stamina: 100 << 8,
        position: (100, 100),
        ..PlayerVitals::default()
    };
    Client {
        client_no: guid as i32,
        guid,
        class: 0,
        char_name: format!("P{guid}").into_bytes(),
        account: b"test".to_vec(),
        level: 30,
        party_id: 0xFFFF,
        room,
        adjacent_rooms,
        missile_outcomes,
        unit: Some(unit),
        ..Client::default()
    }
}

fn archer_spec(dexterity: i32, tohit: i32) -> PlayerSpec {
    PlayerSpec {
        client: 0,
        strength: 20,
        dexterity,
        armor_class: 0,
        tohit,
        tohit_factor: 5,
        seed: (1, 2),
        vitality: 20,
        energy: 20,
        stats: &[],
    }
}

fn arrow_row() -> MissileRow {
    MissileRow {
        flags: 0x05,
        vel: 24,
        max_vel: 24,
        range: 40,
        size: 1,
        collide_type: 3,
        collide_kill: true,
        to_hit: true,
        min_damage: 10,
        max_damage: 12,
        hit_shift: 8,
        ..Default::default()
    }
}

fn setup_range(
    missiles: Vec<MissileRow>,
    monster_xs: &[i32],
    player_tohit: i32,
    monster_ac: i32,
) -> (Game, Area) {
    let client = make_client(ARCHER_GUID, Some(0), vec![0], true);
    let game = Game { clients: vec![client], ..Default::default() };
    let spawns: Vec<SpawnSpec> = monster_xs
        .iter()
        .enumerate()
        .map(|(i, &x)| SpawnSpec {
            guid: MONSTER_BASE_GUID + i as u32,
            x,
            y: 100,
            seed: (1, 2),
            room: 0,
            class: None,
            creation_level: None,
        })
        .collect();
    let mut rules = fixture_rules();
    rules.class.size_x = 1;
    rules.class.flags2 |= 1 << flag::IS_ATT;
    rules.class.min_hp = [500; 3];
    rules.class.max_hp = [500; 3];
    let mut area = Area::new(rules, &game, &[archer_spec(25, player_tohit)], &spawns);
    for unit in area.st.units.iter_mut().filter(|u| u.kind == UNIT_MONSTER) {
        unit.set(stat::ARMORCLASS, monster_ac);
    }
    area.st.combat.rules = Some(CombatRules { missiles, ..Default::default() });
    area.st.combat.game_seed.set(Seed::from_initial(17));
    (game, area)
}

fn drain_outcomes(client: &mut Client) -> (Vec<Vec<u8>>, Vec<MissileOutcome>) {
    let bytes = std::mem::take(&mut client.queue).chain().concat();
    let mut rest = bytes.as_slice();
    let mut frames = Vec::new();
    let mut events = Vec::new();
    while !rest.is_empty() {
        let size = if rest[0] == d2_gs::d2r::MOD_MESSAGE {
            assert!(rest.len() >= 5, "truncated 0xEC header");
            5 + usize::from(u16::from_le_bytes([rest[3], rest[4]]))
        } else {
            let FrameLen::Complete(size) = s2c_frame_len(rest) else {
                panic!("unframed packet in client queue: {:02x?}", &rest[..rest.len().min(16)]);
            };
            size
        };
        assert!(rest.len() >= size, "truncated 0xEC payload");
        let pkt = &rest[..size];
        if is_missile_outcomes_frame(pkt) {
            frames.push(pkt.to_vec());
            let (channel, payload) = decode_mod_message(pkt).expect("valid 0xEC mod message");
            assert_eq!(channel, MISSILE_OUTCOMES_CHANNEL);
            events.extend(decode_batch(&payload).expect("valid missile outcomes batch"));
        }
        rest = &rest[size..];
    }
    (frames, events)
}

fn launch_arrow(area: &mut Area, owner: UnitId, missile_id: usize, skill: i32, aim: (i32, i32)) -> u32 {
    let args = skill_sor::missile_args(missile_id as i32, skill, 1, None, aim);
    area.with_ctx(|ctx| ctx.creating_missile(owner, &args)).expect("missile launched")
}

fn step_until_gone(area: &mut Area, game: &mut Game, guid: u32, max_steps: usize) -> Vec<MissileOutcome> {
    let mut all = Vec::new();
    flush_direct(&mut area.st, game);
    all.extend(drain_outcomes(&mut game.clients[0]).1);
    for _ in 0..max_steps {
        if !area.st.combat.flights.contains_key(&guid) {
            break;
        }
        area.with_ctx(|ctx| ctx.missile_step(guid));
        flush_direct(&mut area.st, game);
        all.extend(drain_outcomes(&mut game.clients[0]).1);
    }
    assert!(!area.st.combat.flights.contains_key(&guid), "missile {guid} did not retire");
    all
}

fn find_pierce_seed(chance: i32, want: i32) -> i32 {
    for idx in 1..10_000i32 {
        let mut s = Seed::from_words(idx as u32, 666);
        let mut count = 0;
        while count < 4 && ((s.draw() % 100) as i32) < chance {
            count += 1;
        }
        if count == want {
            return idx;
        }
    }
    panic!("no PIERCE_IDX seed found for chance={chance} want={want}");
}

#[test]
fn zero_percent_pierce_emits_launch_and_stopped_landed_contact() {
    let (mut game, mut area) = setup_range(vec![arrow_row()], &[104, 108], 5000, 1);
    area.st.units[0].seed = Seed::from_initial(1);
    let guid = launch_arrow(&mut area, 0, 0, 0, (120, 100));
    let events = step_until_gone(&mut area, &mut game, guid, 30);

    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        MissileOutcome::Launch {
            guid: g,
            owner_kind: OWNER_PLAYER,
            owner_guid: ARCHER_GUID,
            skill_id: 0,
            missile_id: 0,
            origin: (100, 100),
            pierce_budget: 0,
            ..
        } if g == guid
    ));
    assert_eq!(
        events[1],
        MissileOutcome::Contact {
            guid,
            target_kind: OWNER_MONSTER,
            target_guid: MONSTER_BASE_GUID,
            cell: (104, 100),
            flags: FLAG_STOPPED | FLAG_LANDED,
        }
    );
    assert!(!area.st.combat.tracked_outcomes.contains(&guid));
}

#[test]
fn partial_pierce_emits_matching_budget_pierced_and_final_stop() {
    for want_pierces in [0i32, 1, 2] {
        let (mut game, mut area) = setup_range(vec![arrow_row()], &[104, 108, 112, 116], 5000, 1);
        area.st.units[0].set(cstat::ITEM_PIERCE, 50);
        area.st.units[0].set(cstat::PIERCE_IDX, find_pierce_seed(50, want_pierces));
        area.st.units[0].seed = Seed::from_initial(1);

        let guid = launch_arrow(&mut area, 0, 0, 0, (130, 100));
        let events = step_until_gone(&mut area, &mut game, guid, 40);

        let expected_contacts = (want_pierces + 1) as usize;
        assert_eq!(events.len(), 1 + expected_contacts, "want_pierces={want_pierces}");
        assert!(matches!(
            events[0],
            MissileOutcome::Launch { guid: g, pierce_budget, .. }
                if g == guid && pierce_budget == want_pierces as u8
        ));
        for i in 0..expected_contacts {
            let expected_flags = if i < want_pierces as usize {
                FLAG_LANDED | FLAG_PIERCED
            } else {
                FLAG_STOPPED | FLAG_LANDED
            };
            let MissileOutcome::Contact { guid: cg, target_kind, target_guid, flags, .. } = events[1 + i] else {
                panic!("expected Contact at index {i}, got {:?}", events[1 + i]);
            };
            assert_eq!(cg, guid);
            assert_eq!(target_kind, OWNER_MONSTER);
            assert_eq!(target_guid, MONSTER_BASE_GUID + i as u32);
            assert_eq!(flags, expected_flags, "want_pierces={want_pierces} contact={i}");
        }
    }
}

#[test]
fn hundred_percent_pierce_pierces_four_and_stops_on_fifth() {
    let (mut game, mut area) = setup_range(vec![arrow_row()], &[104, 108, 112, 116, 120, 124], 5000, 1);
    area.st.units[0].set(cstat::ITEM_PIERCE, 100);
    area.st.units[0].set(cstat::PIERCE_IDX, 1);
    area.st.units[0].seed = Seed::from_initial(1);

    let guid = launch_arrow(&mut area, 0, 0, 0, (140, 100));
    let events = step_until_gone(&mut area, &mut game, guid, 50);

    assert_eq!(events.len(), 6);
    assert!(matches!(events[0], MissileOutcome::Launch { pierce_budget: 4, .. }));
    for i in 0..4usize {
        let MissileOutcome::Contact { target_guid, flags, .. } = events[1 + i] else {
            panic!("expected pierced Contact at {i}");
        };
        assert_eq!(target_guid, MONSTER_BASE_GUID + i as u32);
        assert_eq!(flags, FLAG_LANDED | FLAG_PIERCED);
    }
    let MissileOutcome::Contact { target_guid, flags, .. } = events[5] else {
        panic!("expected final stopping Contact");
    };
    assert_eq!(target_guid, MONSTER_BASE_GUID + 4);
    assert_eq!(flags, FLAG_STOPPED | FLAG_LANDED);
}

#[test]
fn to_hit_miss_on_piercing_arrow_emits_stopped_without_landed_or_pierced() {
    let (mut game, mut area) = setup_range(vec![arrow_row()], &[104, 108], 1, 50_000);
    area.st.units[0].set(cstat::ITEM_PIERCE, 100);
    area.st.units[0].set(cstat::PIERCE_IDX, 1);
    // Seed 5 rolls 99 on the first attack draw, guaranteeing a ToHit miss.
    area.st.units[0].seed = Seed::from_initial(5);

    let guid = launch_arrow(&mut area, 0, 0, 0, (130, 100));
    let events = step_until_gone(&mut area, &mut game, guid, 30);

    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], MissileOutcome::Launch { pierce_budget: 4, .. }));
    assert_eq!(
        events[1],
        MissileOutcome::Contact {
            guid,
            target_kind: OWNER_MONSTER,
            target_guid: MONSTER_BASE_GUID,
            cell: (104, 100),
            flags: FLAG_STOPPED,
        }
    );
}

#[test]
fn to_hit_without_collide_kill_continues_on_hit_and_miss() {
    let row = MissileRow { collide_kill: false, flags: 0x01, ..arrow_row() };
    let (mut game, mut area) = setup_range(vec![row], &[104, 108], 5000, 1);
    area.st.units[0].seed = Seed::from_initial(1);

    let guid = launch_arrow(&mut area, 0, 0, 0, (130, 100));
    let events = step_until_gone(&mut area, &mut game, guid, 45);
    assert_eq!(events.len(), 3);
    assert!(matches!(
        events[1],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID && flags == FLAG_LANDED
    ));
    assert!(matches!(
        events[2],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID + 1 && flags == FLAG_LANDED
    ));

    // Seed 5 draws 99 on the first attack roll (guaranteed miss), then hits monster 2.
    let (mut miss_game, mut miss_area) = setup_range(vec![row], &[104, 108], 5000, 1);
    miss_area.st.units[0].seed = Seed::from_initial(5);
    let miss_guid = launch_arrow(&mut miss_area, 0, 0, 0, (130, 100));
    let miss_events = step_until_gone(&mut miss_area, &mut miss_game, miss_guid, 45);
    assert_eq!(miss_events.len(), 3);
    assert!(matches!(
        miss_events[1],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID && flags == 0
    ));
    assert!(matches!(
        miss_events[2],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID + 1 && flags == FLAG_LANDED
    ));
    assert!(!miss_area.st.combat.events.iter().any(|e| matches!(
        e,
        MissileEvent::Retire { guid, why: Retire::Hit { .. }, .. } if *guid == miss_guid
    )));
}

#[test]
fn to_hit_miss_without_collide_kill_preserves_flight_for_non_killing_and_unported_hit_funcs() {
    let sub = MissileRow { vel: 0, range: 2, size: 1, ..Default::default() };
    let piercing_explode = MissileRow {
        collide_kill: false,
        flags: 0x01,
        always_explode: true,
        srv_hit_func: 15,
        hit_sub_missile: [0, -1, -1, -1],
        ..arrow_row()
    };
    let unported_piercing = MissileRow {
        collide_kill: false,
        flags: 0x01,
        always_explode: true,
        srv_hit_func: 999,
        ..arrow_row()
    };
    let (mut game, mut area) = setup_range(vec![sub, piercing_explode, unported_piercing], &[104, 108], 5000, 1);

    area.st.units[0].seed = Seed::from_initial(5);
    let g_pierce = launch_arrow(&mut area, 0, 1, 0, (130, 100));
    let pierce_events = step_until_gone(&mut area, &mut game, g_pierce, 45);
    assert_eq!(pierce_events.len(), 3);
    assert!(matches!(
        pierce_events[1],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID && flags == FLAG_EXPLODE
    ));
    assert!(matches!(
        pierce_events[2],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID + 1 && flags == FLAG_LANDED
    ));

    area.st.units[0].seed = Seed::from_initial(5);
    let g_unported = launch_arrow(&mut area, 0, 2, 0, (130, 100));
    let unported_events = step_until_gone(&mut area, &mut game, g_unported, 45);
    assert_eq!(unported_events.len(), 3);
    assert!(matches!(
        unported_events[1],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID && flags == 0
    ));
    assert!(matches!(
        unported_events[2],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID + 1 && flags == FLAG_LANDED
    ));
}

#[test]
fn always_explode_miss_sets_explode_flag_only_when_hit_func_detonates() {
    let detonating = MissileRow { always_explode: true, srv_hit_func: 1, hit_par1: 2, ..arrow_row() };
    let unported = MissileRow { always_explode: true, srv_hit_func: 999, ..arrow_row() };
    let passthrough = MissileRow { always_explode: true, srv_do_func: 7, srv_hit_func: 10, ..arrow_row() };

    let (mut game, mut area) = setup_range(vec![detonating, unported, passthrough], &[104, 108], 1, 50_000);

    area.st.units[0].seed = Seed::from_initial(5);
    let g_det = launch_arrow(&mut area, 0, 0, 0, (130, 100));
    let det_events = step_until_gone(&mut area, &mut game, g_det, 30);
    assert_eq!(det_events.len(), 2);
    assert!(matches!(
        det_events[1],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID && flags == (FLAG_STOPPED | FLAG_EXPLODE)
    ));

    area.st.units[0].seed = Seed::from_initial(5);
    let g_unported = launch_arrow(&mut area, 0, 1, 0, (130, 100));
    let unported_events = step_until_gone(&mut area, &mut game, g_unported, 30);
    assert_eq!(unported_events.len(), 2);
    assert!(matches!(
        unported_events[1],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID && flags == FLAG_STOPPED
    ));

    area.st.units[0].seed = Seed::from_initial(5);
    let g_pass = launch_arrow(&mut area, 0, 2, 22, (108, 100));
    if let Some(f) = area.st.combat.flights.get_mut(&g_pass) {
        f.target = Some(2);
        f.target_xy = (1, 0);
    }
    flush_direct(&mut area.st, &mut game);
    let _ = drain_outcomes(&mut game.clients[0]);
    assert_eq!(area.with_ctx(|ctx| ctx.hits_at(g_pass, Some(1), false, Some((104, 100)))), (1, false));
    flush_direct(&mut area.st, &mut game);
    let (_, pass_events) = drain_outcomes(&mut game.clients[0]);
    assert_eq!(
        pass_events,
        vec![MissileOutcome::Contact {
            guid: g_pass,
            target_kind: OWNER_MONSTER,
            target_guid: MONSTER_BASE_GUID,
            cell: (104, 100),
            flags: 0,
        }]
    );
}

#[test]
fn always_explode_with_srv_hit_func_sets_explode_flag_on_to_hit_miss() {
    let row = MissileRow { always_explode: true, srv_hit_func: 1, hit_par1: 2, ..arrow_row() };
    let (mut game, mut area) = setup_range(vec![row], &[104], 1, 50_000);
    area.st.units[0].seed = Seed::from_initial(5);

    let guid = launch_arrow(&mut area, 0, 0, 0, (130, 100));
    let events = step_until_gone(&mut area, &mut game, guid, 30);

    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[1],
        MissileOutcome::Contact { target_guid, flags, .. }
            if target_guid == MONSTER_BASE_GUID && flags == (FLAG_STOPPED | FLAG_EXPLODE)
    ));
}

#[test]
fn tracked_missile_hitting_wall_emits_retire_wall() {
    let (mut game, mut area) = setup_range(vec![arrow_row()], &[], 5000, 1);
    area.st.map.add_width(Some(0), 105, 100, 1, COLLIDE_MISSILE_BARRIER);

    let guid = launch_arrow(&mut area, 0, 0, 0, (120, 100));
    let events = step_until_gone(&mut area, &mut game, guid, 30);

    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], MissileOutcome::Launch { guid: g, .. } if g == guid));
    let MissileOutcome::RetireWall { guid: rg, cell } = events[1] else {
        panic!("expected RetireWall, got {:?}", events[1]);
    };
    assert_eq!(rg, guid);
    assert_eq!(cell.1, 100);
    assert!((103..=105).contains(&cell.0), "unexpected wall cell {cell:?}");
    assert!(!area.st.combat.tracked_outcomes.contains(&guid));
}

#[test]
fn tracking_filter_excludes_stationary_passthrough_and_hostile_and_includes_friendly_monster() {
    let stationary = MissileRow { vel: 0, max_vel: 0, ..arrow_row() };
    let passthrough = MissileRow { collide_kill: false, to_hit: false, srv_hit_func: 0, ..arrow_row() };
    let moving = arrow_row();
    let (mut game, mut area) = setup_range(vec![stationary, passthrough, moving], &[106, 110], 5000, 1);

    let g_stat = launch_arrow(&mut area, 0, 0, 0, (120, 100));
    let g_pass = launch_arrow(&mut area, 0, 1, 0, (120, 100));
    // Unit 1 is a hostile monster (alignment != 2).
    let g_hostile = launch_arrow(&mut area, 1, 2, 0, (100, 100));
    for g in [g_stat, g_pass, g_hostile] {
        assert!(!area.st.combat.tracked_outcomes.contains(&g));
    }
    flush_direct(&mut area.st, &mut game);
    let (frames, events) = drain_outcomes(&mut game.clients[0]);
    assert!(frames.is_empty());
    assert!(events.is_empty());

    // Unit 2 becomes a player-aligned minion (alignment == 2) and should be tracked.
    area.st.combat.summon.alignment.insert(2, 2);
    assert_eq!(area.with_ctx(|ctx| crate::monster::ai::AiHost::alignment(ctx, 2)), 2);
    let g_pet = launch_arrow(&mut area, 2, 2, 7, (125, 100));
    assert!(area.st.combat.tracked_outcomes.contains(&g_pet));
    flush_direct(&mut area.st, &mut game);
    let (pet_frames, pet_events) = drain_outcomes(&mut game.clients[0]);
    assert_eq!(pet_frames.len(), 1);
    assert_eq!(pet_events.len(), 1);
    assert!(matches!(
        pet_events[0],
        MissileOutcome::Launch {
            guid,
            owner_kind: OWNER_MONSTER,
            owner_guid,
            skill_id: 7,
            missile_id: 2,
            ..
        } if guid == g_pet && owner_guid == MONSTER_BASE_GUID + 1
    ));
}

#[test]
fn guard_rejections_emit_no_contact_outcomes() {
    let row = MissileRow { collide_type: 2, next_hit: true, next_delay: 10, ..arrow_row() };
    let (mut game, mut area) = setup_range(vec![row], &[104], 5000, 1);
    let guid = launch_arrow(&mut area, 0, 0, 0, (120, 100));
    flush_direct(&mut area.st, &mut game);
    let _ = drain_outcomes(&mut game.clients[0]);

    // Wrong collide_type (player unit 0 with collide_type == 2) and repeat contact on owner.
    assert_eq!(area.with_ctx(|ctx| ctx.hits(guid, Some(0), false)), (1, false));
    // Friendly monster rejected by !can_attack.
    area.with_ctx(|ctx| ctx.assign_minion_owner(1, Some(0), false, false));
    area.st.combat.summon.alignment.insert(1, 2);
    assert_eq!(area.with_ctx(|ctx| ctx.hits(guid, Some(1), false)), (1, false));

    flush_direct(&mut area.st, &mut game);
    let (frames, events) = drain_outcomes(&mut game.clients[0]);
    assert!(frames.is_empty());
    assert!(events.is_empty());
}

#[test]
fn guided_arrow_passing_non_target_emits_no_landed_or_stopped() {
    let guided = MissileRow {
        flags: 0x01,
        srv_do_func: 7,
        srv_hit_func: 10,
        to_hit: false,
        collide_kill: true,
        ..arrow_row()
    };
    let (mut game, mut area) = setup_range(vec![guided], &[104, 108], 5000, 1);
    let guid = launch_arrow(&mut area, 0, 0, 22, (108, 100));
    if let Some(f) = area.st.combat.flights.get_mut(&guid) {
        f.target = Some(2);
        f.target_xy = (1, 0);
    }
    flush_direct(&mut area.st, &mut game);
    let _ = drain_outcomes(&mut game.clients[0]);

    // Passing unit 1 (non-target) returns r & 4 != 0 and applies no damage.
    assert_eq!(area.with_ctx(|ctx| ctx.hits_at(guid, Some(1), false, Some((104, 100)))), (1, true));
    // Hitting actual target unit 2 stops and lands damage.
    assert_eq!(area.with_ctx(|ctx| ctx.hits_at(guid, Some(2), false, Some((108, 100)))), (2, true));

    flush_direct(&mut area.st, &mut game);
    let (_, events) = drain_outcomes(&mut game.clients[0]);
    assert_eq!(
        events,
        vec![
            MissileOutcome::Contact {
                guid,
                target_kind: OWNER_MONSTER,
                target_guid: MONSTER_BASE_GUID,
                cell: (104, 100),
                flags: 0,
            },
            MissileOutcome::Contact {
                guid,
                target_kind: OWNER_MONSTER,
                target_guid: MONSTER_BASE_GUID + 1,
                cell: (108, 100),
                flags: FLAG_STOPPED | FLAG_LANDED,
            },
        ]
    );
}

#[test]
fn per_frame_cap_prioritizes_contacts_and_retire_wall_and_keeps_frames_within_512_bytes() {
    let (mut game, mut area) = setup_range(vec![arrow_row()], &[], 5000, 1);
    for i in 0..20u32 {
        area.st.combat.pending_outcomes.push((
            0,
            MissileOutcome::Launch {
                guid: 1000 + i,
                owner_kind: OWNER_PLAYER,
                owner_guid: ARCHER_GUID,
                skill_id: 12,
                missile_id: 0,
                origin: (100, 100),
                dir_q12: (4096, 0),
                pierce_budget: 0,
            },
        ));
    }
    for i in 0..10u32 {
        area.st.combat.pending_outcomes.push((
            0,
            MissileOutcome::Contact {
                guid: 1000 + i,
                target_kind: OWNER_MONSTER,
                target_guid: MONSTER_BASE_GUID + i,
                cell: (104, 100),
                flags: FLAG_STOPPED | FLAG_LANDED,
            },
        ));
    }
    for i in 0..10u32 {
        area.st.combat.pending_outcomes.push((
            0,
            MissileOutcome::RetireWall { guid: 1010 + i, cell: (110, 100) },
        ));
    }
    for i in 20..50u32 {
        area.st.combat.pending_outcomes.push((
            0,
            MissileOutcome::Launch {
                guid: 1000 + i,
                owner_kind: OWNER_PLAYER,
                owner_guid: ARCHER_GUID,
                skill_id: 12,
                missile_id: 0,
                origin: (100, 100),
                dir_q12: (4096, 0),
                pierce_budget: 0,
            },
        ));
    }
    for i in 0..10u32 {
        area.st.combat.pending_outcomes.push((
            0,
            MissileOutcome::Contact {
                guid: 2000 + i,
                target_kind: OWNER_MONSTER,
                target_guid: MONSTER_BASE_GUID + 10 + i,
                cell: (104, 100),
                flags: FLAG_STOPPED | FLAG_LANDED,
            },
        ));
    }

    flush_direct(&mut area.st, &mut game);
    assert!(area.st.combat.pending_outcomes.is_empty());
    let (frames, events) = drain_outcomes(&mut game.clients[0]);
    assert!(frames.len() >= 2);
    for frame in &frames {
        assert!(frame.len() <= 512, "frame len {} exceeded 512", frame.len());
    }
    assert_eq!(events.len(), 64);

    // All 30 Contacts/RetireWalls are kept alongside the first 34 Launches in original emission order.
    for i in 0..20usize {
        assert!(matches!(events[i], MissileOutcome::Launch { guid, .. } if guid == 1000 + i as u32));
    }
    for i in 0..10usize {
        assert!(matches!(events[20 + i], MissileOutcome::Contact { guid, .. } if guid == 1000 + i as u32));
    }
    for i in 0..10usize {
        assert!(matches!(events[30 + i], MissileOutcome::RetireWall { guid, .. } if guid == 1010 + i as u32));
    }
    for i in 0..14usize {
        assert!(matches!(events[40 + i], MissileOutcome::Launch { guid, .. } if guid == 1020 + i as u32));
    }
    for i in 0..10usize {
        assert!(matches!(events[54 + i], MissileOutcome::Contact { guid, .. } if guid == 2000 + i as u32));
    }
}

#[test]
fn room_visibility_and_opt_in_gate_delivery_per_client() {
    let same_opt_in = make_client(ARCHER_GUID, Some(0), vec![0], true);
    let same_opt_out = make_client(ARCHER_GUID + 1, Some(0), vec![0], false);
    let adj_opt_in = make_client(ARCHER_GUID + 2, Some(1), vec![1, 0], true);
    let far_opt_in = make_client(ARCHER_GUID + 3, Some(2), vec![2], true);

    let mut game = Game {
        clients: vec![same_opt_in, same_opt_out, adj_opt_in, far_opt_in],
        ..Default::default()
    };
    let mut area = Area::new(fixture_rules(), &game, &[archer_spec(25, 5000)], &[]);
    area.st.combat.rules = Some(CombatRules { missiles: vec![arrow_row()], ..Default::default() });

    let guid = launch_arrow(&mut area, 0, 0, 0, (120, 100));
    flush_direct(&mut area.st, &mut game);

    let (f0, e0) = drain_outcomes(&mut game.clients[0]);
    let (f1, e1) = drain_outcomes(&mut game.clients[1]);
    let (f2, e2) = drain_outcomes(&mut game.clients[2]);
    let (f3, e3) = drain_outcomes(&mut game.clients[3]);

    assert_eq!(f0.len(), 1);
    assert_eq!(e0.len(), 1);
    assert!(matches!(e0[0], MissileOutcome::Launch { guid: g, .. } if g == guid));

    assert!(f1.is_empty() && e1.is_empty());

    assert_eq!(f2.len(), 1);
    assert_eq!(e2, e0);

    assert!(f3.is_empty() && e3.is_empty());
}
