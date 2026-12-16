//! Classic 1.13c fire enchanted rules: the death explosion scales by the difficulty fraction alone.

#[cfg(test)]
mod tests {
    use crate::monster::live::combat::{death_tail::corpse_experience, umod};

    const HP: [i32; 3] = [1_000, 1_000_000, 2_097_152];
    /// `MonsterCEDamagePercent` of the installed table, Normal to Hell.
    const TABLE_PERCENT: [i32; 3] = [50, 35, 20];

    /// (maximum, minimum) per `HP` row and difficulty: 3/4, 2/3 and 1/8 of life, minimum 60 percent.
    const FRACTION_ONLY: [[(i32, i32); 3]; 3] = [
        [(750, 450), (667, 400), (125, 75)],
        [(750_000, 450_000), (666_667, 400_000), (125_000, 75_000)],
        [(1_572_864, 943_680), (1_398_102, 838_860), (262_144, 157_286)],
    ];

    /// The same rows with the table percent applied first, which the classic rules must not do.
    const DOUBLE_SCALED: [[(i32, i32); 3]; 3] = [
        [(375, 225), (234, 140), (25, 15)],
        [(375_000, 225_000), (233_334, 140_000), (25_000, 15_000)],
        [(786_413, 471_847), (489_324, 293_594), (52_427, 31_456)],
    ];

    #[test]
    fn classic_explosion_applies_the_fraction_once() {
        for (row, &max_hp) in HP.iter().enumerate() {
            for difficulty in 0..3u8 {
                let d = usize::from(difficulty);
                assert_eq!(umod::fire_enchanted_range(max_hp, difficulty), FRACTION_ONLY[row][d], "classic hp {max_hp} difficulty {d}");
            }
        }
    }

    #[test]
    fn other_profiles_keep_the_table_percent_before_the_fraction() {
        for (row, &max_hp) in HP.iter().enumerate() {
            for difficulty in 0..3u8 {
                let d = usize::from(difficulty);
                assert_eq!(umod::corpse_explode_range(max_hp, TABLE_PERCENT[d], difficulty), DOUBLE_SCALED[row][d], "table hp {max_hp} difficulty {d}");
                assert_ne!(FRACTION_ONLY[row][d], DOUBLE_SCALED[row][d]);
            }
        }
    }

    #[test]
    fn classic_damage_rolls_between_the_bounds_without_overflow() {
        for (row, &max_hp) in HP.iter().enumerate() {
            for difficulty in 0..3u8 {
                let (n, min) = FRACTION_ONLY[row][usize::from(difficulty)];
                let mut seed = crate::seed::Seed::from_words(0x1234, 0x5678);
                for _ in 0..64 {
                    let value = umod::fire_enchanted_damage(&mut seed, max_hp, difficulty);
                    assert!(value % 64 == 0 && (min << 6..=n << 6).contains(&value), "{value} hp {max_hp} difficulty {difficulty}");
                }
            }
        }
    }

    #[test]
    fn corpse_recovers_three_quarters_of_the_loss() {
        let recovered: Vec<i32> = [0, 1_000, 1_000_000, 0x10_0000, 0x10_0001, 2_097_152].into_iter().map(corpse_experience).collect();
        assert_eq!(recovered, [0, 750, 750_000, 786_432, 786_375, 1_572_825]);
    }
}
