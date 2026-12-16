// Each attacker, target and weapon combination specifies ordered host calls, final damage and
// seeds.
use super::damage::Damage;
use super::damage_tests::DmgCall::*;
use super::damage_tests::{DmgUnit, DmgVector, DmgWeapon};

pub(super) const DAMAGE_VECTORS: &[DmgVector] = &[
    DmgVector {
        name: "zombie_melee_seed0",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1111, 0x2222), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 311, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x9b884571, 0x1d87ba54),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit30_seed0",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1111, 0x2222), stats: &[(21, 2), (22, 5), (48, 1), (49, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 30, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1134, en_dmg_pct: 0, fire: 1250, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 16, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x3f6f7a47, 0x65b5b635),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_melee_seed1",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0xdeadbeef, 0x77), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 354, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x7ed06ac7, 0x4d8f6b3e),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit30_seed1",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0xdeadbeef, 0x77), stats: &[(21, 2), (22, 5), (48, 1), (49, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 30, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 866, en_dmg_pct: 0, fire: 455, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x45bfa1c5, 0xba52d98),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_melee_seed2",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0xbadf00d, 0x1), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 258, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x5efee811, 0x5d66aba9),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit30_seed2",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0xbadf00d, 0x1), stats: &[(21, 2), (22, 5), (48, 1), (49, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 30, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 770, en_dmg_pct: 0, fire: 273, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x7154bd2d, 0x288f7002),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_melee_seed3",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x13579bdf, 0x2468), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 515, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x5516dc8c, 0x613f979),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit30_seed3",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x13579bdf, 0x2468), stats: &[(21, 2), (22, 5), (48, 1), (49, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 30, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1542, en_dmg_pct: 0, fire: 792, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 16, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x530a64e7, 0x612fbe88),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_melee_seed4",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x80000001, 0xffff), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 452, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x41fbef36, 0x61ecbd10),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit30_seed4",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x80000001, 0xffff), stats: &[(21, 2), (22, 5), (48, 1), (49, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 30, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 964, en_dmg_pct: 0, fire: 566, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x75de8dce, 0x1a537597),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_melee_seed5",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x7fffffff, 0x0), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 571, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x4ec910c9, 0x8da3e7b),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit30_seed5",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x7fffffff, 0x0), stats: &[(21, 2), (22, 5), (48, 1), (49, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 30, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1142, en_dmg_pct: 0, fire: 914, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 16, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x6cc5d8cb, 0x67a3c17d),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_melee_seed6",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x42424242, 0x99), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 611, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xe9d92155, 0x58f7cb35),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit30_seed6",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x42424242, 0x99), stats: &[(21, 2), (22, 5), (48, 1), (49, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 30, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 2246, en_dmg_pct: 0, fire: 1194, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 16, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xab94a891, 0x2c05f156),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_melee_seed7",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x0, 0x31337), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 567, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x5fb6b953, 0x14857),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit30_seed7",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x0, 0x31337), stats: &[(21, 2), (22, 5), (48, 1), (49, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 30, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1646, en_dmg_pct: 0, fire: 1190, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 16, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xded718be, 0xf0a0173),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_scale_0_defaults",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 0,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_scale_half",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 4), (22, 9), (48, 2), (49, 6), (60, 1), (61, 4), (66, 10)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 64,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 540, en_dmg_pct: 0, fire: 600, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 354, mana_leech: 0, stam_leech: 0, stun_len: 5, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xc9811d9f, 0x1ff4f84c),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_scale_150",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 4), (22, 9), (50, 1), (51, 8), (54, 3), (55, 5), (56, 50)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 192,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1620, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 2568, mag: 0, cold: 1831, pois: 0, pois_len: 0, cold_len: 75, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xc9811d9f, 0x1ff4f84c),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_min_clamps",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 0), (22, 1)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_strength_and_pct",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(0, 40), (17, 30), (18, 10), (21, 3), (22, 7), (25, 25)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 3110, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_pct_floor",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 3), (22, 7), (25, -500)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 167, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_normal_damage",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 3), (22, 7)], unchecked: &[(111, 5)], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 2104, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_skip_phys",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 1, result_flags: 0, extra: 0, phys: 77, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 33, result_flags: 0, extra: 0, phys: 77, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x7c106438, 0x798),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_preset_phys_and_pct",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 768, en_dmg_pct: 50, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1208, en_dmg_pct: 50, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_all_elements",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 2), (22, 4), (48, 1), (49, 5), (50, 1), (51, 9), (52, 4), (53, 6), (54, 2), (55, 3), (56, 25), (329, 20), (330, 30), (331, 40), (357, 50)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 568, en_dmg_pct: 0, fire: 973, burn: 2, burn_len: 0, ltng: 1569, mag: 1703, cold: 1040, pois: 0, pois_len: 0, cold_len: 25, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x912f7197, 0x3c0ac5ab),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_element_below_threshold",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(48, 0), (49, 0), (50, 5), (51, 0)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: -5, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_drains",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(60, 1), (61, 3), (62, 2), (63, 4), (64, 1), (65, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 432, mana_leech: 965, stam_leech: 415, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x8ff433a7, 0x540bc214),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_drain_masks",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(60, 1), (61, 3), (62, 2), (63, 4), (64, 1), (65, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 28, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 5, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 60, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 5, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_poison",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(57, 10), (58, 30), (59, 75), (332, 15)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 21, pois_len: 75, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x4c9e49c5, 0x29d58906),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_poison_count",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(57, 10), (58, 30), (59, 75), (326, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 20, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 18, pois_len: 31, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x4c9e49c5, 0x29d58906),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_poison_override",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(57, 10), (58, 30), (59, 75), (101, 40)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 18, pois_len: 40, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x4c9e49c5, 0x29d58906),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_poison_min_only",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(57, 10), (58, 0)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 3, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 3, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_stun_preset",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(66, 9)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 4, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 4, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_burn",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(315, 30)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 12, burn_len: 7, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 26, burn_len: 37, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_burn_negative",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: -9, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: -9, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_merc_leech",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 2), (22, 4), (60, 6), (62, 7), (103, 1), (104, 1), (106, 1)], unchecked: &[], alignment: 0, merc: 2, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 1824, result_flags: 0, extra: 0, phys: 568, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 6, mana_leech: 7, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 2 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_pet_alignment_vs_monster",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 1), (22, 3)], unchecked: &[(121, 40), (122, 15)], alignment: 2, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: true, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 644, en_dmg_pct: 55, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit_hitclass_set",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 100, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 32, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 624, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 32, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x4c9e49c5, 0x29d58906),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, Overlay { unit: 1, overlay: 54, arg: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit_hitclass_low",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 100, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 5, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 624, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 21, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x4c9e49c5, 0x29d58906),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_crit_on_null_class",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 99, seed: (0x1236, 0xaa), stats: &[(21, 1), (22, 3)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 100, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 312, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_1",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 1, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 1046, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 1, conv_pct: 40, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_2",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 2, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 1046, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 2, conv_pct: 40, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_3",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 3, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 1046, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 3, conv_pct: 40, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_4",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 4, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 1046, pois: 0, pois_len: 60, cold_len: 50, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 4, conv_pct: 40, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_5",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 5, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 130, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 5, conv_pct: 40, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_10",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 130, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 40, overlay: 0 },
        seed: (0x4c9e49c5, 0x29d58906),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_11",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 11, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 1046, burn: 2, burn_len: 50, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 11, conv_pct: 40, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_12",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 12, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 1046, pois: 0, pois_len: 60, cold_len: 10, frz_len: 50, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 12, conv_pct: 40, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_6",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 6, conv_pct: 40, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 1570, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 60, cold_len: 10, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 6, conv_pct: 40, overlay: 0 },
        seed: (0x644ca6b0, 0x33bf0455),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_random_seed0",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1111, 0x2222), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 100, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 4151, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 100, overlay: 0 },
        seed: (0xf3daba49, 0x40df101a),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_random_seed1",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0xdeadbeef, 0x77), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 100, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 4706, pois: 0, pois_len: 0, cold_len: 50, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 100, overlay: 0 },
        seed: (0x1beb8661, 0x34e4a920),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_random_seed2",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0xbadf00d, 0x1), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 100, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 3074, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 100, overlay: 0 },
        seed: (0x613ed0be, 0x279f3af7),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "zombie_convert_random_seed3",
        attacker: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x13579bdf, 0x2468), stats: &[(21, 10), (22, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 100, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 3843, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 10, conv_pct: 100, overlay: 0 },
        seed: (0xe9027135, 0x237d771e),
        target_seed: (0x1235, 0x55),
        calls: &[RecalcWeapons { unit: 2, reset: 0 }, ApplyWeapons { unit: 2, reset: 0 }],
    },
    DmgVector {
        name: "hero_bare_hands",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 606, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_weapon",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 30), (2, 20), (21, 3), (22, 9)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 100, dex_bonus: 50, item_dmg: 15, item_crit: 0 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 3378, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_two_handed",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 30), (21, 3), (22, 9), (23, 8), (24, 20)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 2, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 0 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 3870, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_negative_str_bonus",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 30), (21, 3), (22, 9)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: -50, dex_bonus: 0, item_dmg: 0, item_crit: 0 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 653, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_target_ac",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[(120, -30)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[(31, 20)], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 606, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, SetStat { unit: 3, stat: 31, value: 0, layer: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_target_ac_raise",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[(120, 15)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[(31, 20)], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 606, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, SetStat { unit: 3, stat: 31, value: 35, layer: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_demon_pct",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[(121, 60)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 765, en_dmg_pct: 60, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_undead_blunt",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[(122, 20)], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: true, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 0 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 676, en_dmg_pct: 70, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1236, 0xaa),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, IsA { item_type: 57 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 2, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_undead_no_blunt",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[(122, 20)], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 0 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 2, class_id: 6, seed: (0x1236, 0xaa), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: true, weapon: None, mon_type: 12, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 316, en_dmg_pct: 20, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1236, 0xaa),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, IsA { item_type: 57 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 2, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_montype_bonus",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[(7, 30), (9, 70), (0, 5)] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[(7, 7), (9, 7)],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 862, en_dmg_pct: 100, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_vs_player_no_bonus",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[(121, 60)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 0, tag: 4, class_id: 0, seed: (0x1238, 0x154), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 606, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1238, 0x154),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 4, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_bypass_and_leech",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 0), (21, 1), (22, 2), (60, 6), (62, 7), (103, 1), (106, 1)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 1312, result_flags: 0, extra: 0, phys: 286, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 6, mana_leech: 7, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_event_suppressed",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 32, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 32, extra: 0, phys: 606, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_weapon_crit_seed0",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1111, 0x2222), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 40 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 311, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xf3daba49, 0x40df101a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_passive_crit_seed0",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1111, 0x2222), stats: &[(0, 0), (21, 1), (22, 2), (337, 35)], unchecked: &[(141, 30)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 622, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x3f6f7a47, 0x65b5b635),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_weapon_crit_seed1",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0xdeadbeef, 0x77), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 40 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 708, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x1beb8661, 0x34e4a920),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_passive_crit_seed1",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0xdeadbeef, 0x77), stats: &[(0, 0), (21, 1), (22, 2), (337, 35)], unchecked: &[(141, 30)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 354, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x45bfa1c5, 0xba52d98),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_weapon_crit_seed2",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0xbadf00d, 0x1), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 40 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 258, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x613ed0be, 0x279f3af7),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_passive_crit_seed2",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0xbadf00d, 0x1), stats: &[(0, 0), (21, 1), (22, 2), (337, 35)], unchecked: &[(141, 30)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 516, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x7154bd2d, 0x288f7002),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_weapon_crit_seed3",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x13579bdf, 0x2468), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 40 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 518, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xe9027135, 0x237d771e),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_passive_crit_seed3",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x13579bdf, 0x2468), stats: &[(0, 0), (21, 1), (22, 2), (337, 35)], unchecked: &[(141, 30)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 518, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xe9027135, 0x237d771e),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_weapon_crit_seed4",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x80000001, 0xffff), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 40 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 904, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x3f1e319e, 0x1b857f38),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_passive_crit_seed4",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x80000001, 0xffff), stats: &[(0, 0), (21, 1), (22, 2), (337, 35)], unchecked: &[(141, 30)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 904, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x3f1e319e, 0x1b857f38),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_weapon_crit_seed5",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x7fffffff, 0x0), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 40 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 315, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0xf87b3928, 0x20dc5d03),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_passive_crit_seed5",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x7fffffff, 0x0), stats: &[(0, 0), (21, 1), (22, 2), (337, 35)], unchecked: &[(141, 30)], alignment: 0, merc: 0, demon: false, undead: false, weapon: None, mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 630, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x6cc5d8cb, 0x67a3c17d),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
    DmgVector {
        name: "hero_weapon_crit_reset_skips",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 25), (2, 20), (21, 1), (22, 2)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 100 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 1,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 0, extra: 0, phys: 286, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x89c45dae, 0x735fa4a),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 1 }, ItemBonus { kind: 1 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 1 }],
    },
    DmgVector {
        name: "hero_weapon_crit_zero_falls_through",
        attacker: DmgUnit { kind: 0, tag: 1, class_id: 0, seed: (0x1235, 0x55), stats: &[(0, 0), (21, 1), (22, 2), (337, 100)], unchecked: &[], alignment: 0, merc: 0, demon: false, undead: false, weapon: Some(DmgWeapon { blunt: false, handedness: 1, str_bonus: 0, dex_bonus: 0, item_dmg: 0, item_crit: 0 }), mon_type: 0, crit: 0, montype_bonus: &[] },
        target: DmgUnit { kind: 1, tag: 3, class_id: 5, seed: (0x1237, 0xff), stats: &[], unchecked: &[], alignment: 0, merc: 0, demon: true, undead: false, weapon: None, mon_type: 7, crit: 0, montype_bonus: &[] },
        input: Damage { hit_flags: 0, result_flags: 0, extra: 0, phys: 0, en_dmg_pct: 0, fire: 0, burn: 0, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        reset: 0,
        scale: 128,
        montype_equiv: &[],
        output: Damage { hit_flags: 32, result_flags: 8192, extra: 0, phys: 572, en_dmg_pct: 0, fire: 0, burn: 2, burn_len: 0, ltng: 0, mag: 0, cold: 0, pois: 0, pois_len: 0, cold_len: 0, frz_len: 0, life_leech: 0, mana_leech: 0, stam_leech: 0, stun_len: 0, abs_life: 0, dmg_total: 0, aura2: 0, pierce_pct: 0, damage_rate: 0, aura5: 0, hit_class: 0, conv: 0, conv_pct: 0, overlay: 0 },
        seed: (0x97f130, 0x39762a93),
        target_seed: (0x1237, 0xff),
        calls: &[RecalcWeapons { unit: 1, reset: 0 }, ItemBonus { kind: 1 }, ItemBonus { kind: 2 }, UnitEvent { kind: 3, target: 3, unit: 1 }, ApplyWeapons { unit: 1, reset: 0 }],
    },
];

#[cfg(test)]
mod classic_113c_vectors {
    use super::super::ai::{UnitId, UNIT_MONSTER, UNIT_PLAYER};
    use super::super::damage::{calculate_offensive_damage, calculate_physical_damage, Damage, DamageHost, ItemId};
    use crate::seed::Seed;

    const ATTACKER: UnitId = 0;
    const TARGET: UnitId = 1;
    const MIN_DAMAGE: u32 = 21;
    const MAX_DAMAGE: u32 = 22;
    const DAMAGE_PERCENT: u32 = 25;
    const FIRE_MIN: u32 = 48;
    const FIRE_MAX: u32 = 49;
    const DEADLY_STRIKE: u32 = 141;

    struct Mini {
        wide: bool,
        attacker_kind: u32,
        stats: &'static [(u32, i32)],
        unchecked: &'static [(u32, i32)],
        crit: u8,
        seed: Seed,
    }

    fn lookup(table: &[(u32, i32)], stat: u32) -> i32 {
        table.iter().find(|(s, _)| *s == stat).map_or(0, |(_, v)| *v)
    }

    impl DamageHost for Mini {
        fn unit_type(&self, unit: UnitId) -> u32 {
            if unit == ATTACKER { self.attacker_kind } else { UNIT_PLAYER }
        }
        fn seed_mut(&mut self, _: UnitId) -> &mut Seed {
            &mut self.seed
        }
        fn recalc_dual_wield_weapon_stats(&mut self, _: UnitId, _: i32) {}
        fn apply_equipped_weapon_stats(&mut self, _: UnitId, _: i32) {}
        fn alignment(&self, _: UnitId) -> i32 {
            0
        }
        fn current_stat(&self, unit: UnitId, stat: u32) -> i32 {
            if unit == ATTACKER { lookup(self.stats, stat) } else { 0 }
        }
        fn stat_unchecked(&self, unit: UnitId, stat: u32) -> i32 {
            if unit == ATTACKER { lookup(self.unchecked, stat) } else { 0 }
        }
        fn set_unit_stat(&mut self, _: UnitId, _: u32, _: i32, _: u16) {}
        fn is_demon(&self, _: UnitId) -> bool {
            false
        }
        fn is_undead(&self, _: UnitId) -> bool {
            false
        }
        fn merc_type(&self, _: UnitId) -> i32 {
            0
        }
        fn active_weapon(&self, _: UnitId) -> Option<ItemId> {
            None
        }
        fn item_is_a(&mut self, _: UnitId, _: ItemId, _: u32) -> bool {
            false
        }
        fn item_stat_bonus_values(&self, _: UnitId, _: u16) -> Vec<(i16, i32)> {
            Vec::new()
        }
        fn mon_type_equiv(&self, _: i32, _: i32) -> bool {
            false
        }
        fn monstats_mon_type(&self, _: UnitId) -> Option<i32> {
            None
        }
        fn monstats_crit(&self, unit: UnitId) -> Option<u8> {
            (unit == ATTACKER && self.attacker_kind == UNIT_MONSTER).then_some(self.crit)
        }
        fn weapon_handedness(&self, _: UnitId) -> i32 {
            1
        }
        fn weapon_damage_bonuses(&mut self, _: UnitId, _: ItemId) -> (i32, i32, i32) {
            (0, 0, 0)
        }
        fn item_bonus_damage(&mut self, _: UnitId, _: ItemId, _: i32) -> i32 {
            0
        }
        fn dispatch_unit_events(&mut self, _: u32, _: UnitId, _: UnitId, _: &mut Damage) {}
        fn set_overlay(&mut self, _: UnitId, _: u32, _: i32) {}
        fn uses_classic_113c_rules(&self) -> bool {
            self.wide
        }
    }

    fn host(wide: bool, attacker_kind: u32, stats: &'static [(u32, i32)], unchecked: &'static [(u32, i32)], crit: u8) -> Mini {
        Mini { wide, attacker_kind, stats, unchecked, crit, seed: Seed::from_words(0x1111, 0x2222) }
    }

    fn offensive(wide: bool, kind: u32, stats: &'static [(u32, i32)], unchecked: &'static [(u32, i32)], crit: u8, input: Damage) -> Damage {
        let mut damage = input;
        calculate_offensive_damage(&mut host(wide, kind, stats, unchecked, crit), ATTACKER, TARGET, &mut damage, 0, 0x80);
        damage
    }

    #[test]
    fn ordinary_values_match_across_rule_sets() {
        const STATS: &[(u32, i32)] = &[(MIN_DAMAGE, 5), (MAX_DAMAGE, 12), (DAMAGE_PERCENT, 150), (FIRE_MIN, 3), (FIRE_MAX, 9)];
        let narrow = offensive(false, UNIT_PLAYER, STATS, &[], 0, Damage::default());
        let wide = offensive(true, UNIT_PLAYER, STATS, &[], 0, Damage::default());
        assert_eq!(narrow, wide);
        assert!(narrow.phys >= 5 << 8 && narrow.fire >= 3 << 8);
    }

    #[test]
    fn enhanced_damage_times_base_saturates_instead_of_wrapping() {
        const STATS: &[(u32, i32)] = &[(MIN_DAMAGE, 4_000_000), (MAX_DAMAGE, 4_000_001), (DAMAGE_PERCENT, 200)];
        let run = |wide| {
            let mut host = host(wide, UNIT_PLAYER, STATS, &[], 0);
            calculate_physical_damage(&mut host, ATTACKER, true, None, 0, 0, 0, 0, 0x80)
        };
        assert_eq!(run(true), i32::MAX as u32);
        assert_eq!(run(false), 0);
    }

    #[test]
    fn deadly_strike_doubling_saturates() {
        const STATS: &[(u32, i32)] = &[(MIN_DAMAGE, 5_000_000), (MAX_DAMAGE, 5_000_000)];
        const DEADLY: &[(u32, i32)] = &[(DEADLY_STRIKE, 100)];
        let wide = offensive(true, UNIT_PLAYER, STATS, DEADLY, 0, Damage::default());
        let narrow = offensive(false, UNIT_PLAYER, STATS, DEADLY, 0, Damage::default());
        assert_eq!(wide.phys, i32::MAX);
        assert!(narrow.phys < 0);
        assert_eq!(wide.result_flags, narrow.result_flags);
    }

    #[test]
    fn monster_critical_doubles_every_type_with_clamping() {
        let input = Damage { hit_flags: 1, phys: 1_500_000_000, fire: 1_500_000_000, cold: 1_000, ..Damage::default() };
        let wide = offensive(true, UNIT_MONSTER, &[], &[], 100, input.clone());
        let narrow = offensive(false, UNIT_MONSTER, &[], &[], 100, input);
        assert_eq!((wide.phys, wide.fire, wide.cold), (i32::MAX, i32::MAX, 2_000));
        assert_eq!((narrow.phys, narrow.fire, narrow.cold), (-1_294_967_296, -1_294_967_296, 2_000));
    }

    #[test]
    fn elemental_range_shift_keeps_fixed_point_and_clamps() {
        const STATS: &[(u32, i32)] = &[(FIRE_MIN, 20_000_000), (FIRE_MAX, 20_000_000)];
        let wide = offensive(true, UNIT_PLAYER, STATS, &[], 0, Damage { hit_flags: 1, ..Damage::default() });
        let narrow = offensive(false, UNIT_PLAYER, STATS, &[], 0, Damage { hit_flags: 1, ..Damage::default() });
        assert_eq!(wide.fire, i32::MAX);
        assert_eq!(narrow.fire, 825_032_704);
    }

    #[test]
    fn conversion_percent_and_sums_clamp_to_saved_width() {
        let input = Damage { hit_flags: 1, phys: 2_000_000_000, conv: 1, conv_pct: 200, ..Damage::default() };
        let wide = offensive(true, UNIT_PLAYER, &[], &[], 0, input.clone());
        let narrow = offensive(false, UNIT_PLAYER, &[], &[], 0, input);
        assert_eq!((wide.phys, wide.fire), (0, i32::MAX));
        assert_eq!((narrow.phys, narrow.fire), (0, -294_967_296));
    }

    #[test]
    fn burn_rounding_scales_in_wide_precision() {
        let input = Damage { hit_flags: 1, burn: 20_000_000, ..Damage::default() };
        let wide = offensive(true, UNIT_PLAYER, &[], &[], 0, input.clone());
        let narrow = offensive(false, UNIT_PLAYER, &[], &[], 0, input);
        assert_eq!(wide.burn, 40_000_002);
        assert_eq!(narrow.burn, 20_000_000);
    }
}
