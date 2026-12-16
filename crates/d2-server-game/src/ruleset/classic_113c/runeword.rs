//! Classic 1.13c runeword rules: every socket filled, fillers in exact order, normal bases only.

#[cfg(test)]
mod tests {
    use crate::item::drop::quality;
    use crate::item::generate::{Item, mode, stat};
    use crate::item::item_save_replenish_tests::make_item;
    use crate::item::runeword::{RuneRow, calculate_runeword};
    use crate::item::tables::{ITEMS_STRIDE, ITEMTYPES_STRIDE, ItemRow, ItemTables, ItemTypeRow};

    const SWORD: usize = 0;
    const EL: usize = 1;
    const JEWEL: usize = 2;
    const CODES: [u32; 3] = [0x2030_3061, 0x2030_3062, 0x2030_3063];

    /// A sword base, an El rune and a jewel, with a one-rune row and a jewel, jewel, El row.
    fn tables() -> ItemTables {
        let mut types = vec![ItemTypeRow(vec![0; ITEMTYPES_STRIDE]); 80];
        for row in &mut types {
            row.0[0x21] = 0xFF;
        }
        types[30].0[4..6].copy_from_slice(&45i16.to_le_bytes());
        let items = [30i16, 74, 70]
            .iter()
            .zip(CODES)
            .map(|(ty, code)| {
                let mut row = ItemRow(vec![0; ITEMS_STRIDE]);
                row.0[0x80..0x84].copy_from_slice(&code.to_le_bytes());
                row.0[0x11E..0x120].copy_from_slice(&ty.to_le_bytes());
                row
            })
            .collect();
        let mut tables = ItemTables::synthetic(items, types, vec![]);
        let recipe = |name: &[u8], runes: &[i32]| {
            let mut row = RuneRow::default();
            row.name = name.to_vec();
            row.complete = true;
            row.runes[..runes.len()].copy_from_slice(runes);
            row.itypes[0] = 45;
            row
        };
        tables.runes = vec![recipe(b"Single", &[EL as i32]), recipe(b"Jewelword", &[JEWEL as i32, JEWEL as i32, EL as i32])];
        tables
    }

    fn base(tables: &ItemTables, fillers: &[usize], sockets: i32) -> Item {
        let mut item = make_item(tables, 1, &CODES[SWORD].to_le_bytes(), mode::CONTAINER, 0, 0);
        item.set(stat::ITEM_NUMSOCKETS, sockets);
        item.socketed = fillers.iter().map(|&class| make_item(tables, 2, &CODES[class].to_le_bytes(), mode::SOCKETED, 0, 0)).collect();
        item
    }

    fn name(tables: &ItemTables, item: &Item) -> Option<Vec<u8>> {
        calculate_runeword(tables, item).map(|row| row.name.clone())
    }

    #[test]
    fn one_rune_in_one_socket_makes_the_runeword() {
        let t = tables();
        assert_eq!(name(&t, &base(&t, &[EL], 1)), Some(b"Single".to_vec()));
    }

    #[test]
    fn jewel_first_rows_match_in_exact_socket_order() {
        let t = tables();
        assert_eq!(name(&t, &base(&t, &[JEWEL, JEWEL, EL], 3)), Some(b"Jewelword".to_vec()));
        assert_eq!(name(&t, &base(&t, &[EL, JEWEL, JEWEL], 3)), None);
        assert_eq!(name(&t, &base(&t, &[JEWEL, EL, JEWEL], 3)), None);
    }

    #[test]
    fn every_socket_must_hold_a_filler() {
        let t = tables();
        assert_eq!(name(&t, &base(&t, &[JEWEL, EL], 3)), None, "two fillers in three sockets");
        assert_eq!(name(&t, &base(&t, &[EL], 3)), None, "the one-rune row needs a one-socket base");
        assert_eq!(name(&t, &base(&t, &[], 3)), None, "no fillers");
    }

    #[test]
    fn magic_through_tempered_bases_never_make_a_runeword() {
        let t = tables();
        for q in 1..=3 {
            let mut item = base(&t, &[EL], 1);
            item.quality = q;
            assert!(calculate_runeword(&t, &item).is_some(), "quality {q}");
        }
        for q in quality::MAGIC..=9 {
            let mut item = base(&t, &[EL], 1);
            item.quality = q;
            assert!(calculate_runeword(&t, &item).is_none(), "quality {q}");
        }
    }
}
