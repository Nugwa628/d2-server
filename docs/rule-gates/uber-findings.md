# Uber scenario findings (node `m2-23-uber`)

Headless scenario suite: `crates/d2-server-game/src/ruleset/classic_113c/uber_tests.rs`, run on the exported extended package (`DataProfile::D2r34Extended`, `GameRules::Classic113cExtended`) at base commit `ef657a2`.
Every test returns early (passes) unless `D2_SERVER_EXTENDED_MOD_DIR` and `D2_SERVER_TEST_DATA_D2R` are both set.
Recipe indices are 0-based positions in the parsed cube table (file row minus 2); skill and level numbers are table row ids. Verdicts: PASS, DEFECT, BLOCKED, GAP (the behaviour asked for does not exist in `d2-server`), NOTE.

## Scenario results

| # | Scenario | Test | Verdict |
| --- | --- | --- | --- |
| 1a | Start slot 71 refuses a cast in field and town | `start_slot_71_refuses_in_every_level_and_only_one_row_uses_it` | PASS |
| 1b | Book skill starts in a valid level, refused in an invalid one | `book_skill_596_has_no_server_function_so_no_level_starts_it` | GAP (U-1): refused in every level |
| 2a | Op 6 stat 538 flag needed by the recipe | `kill_flag_op6_needs_the_exact_counter_and_the_class_row` | PASS |
| 2b | Stat 538 on a live player unit | `kill_flag_stat_538_round_trips_on_a_live_player_unit` | PASS |
| 2c | The 30 s expiry of the flag | none (nothing in `d2-server` to test) | BLOCKED (U-3) |
| 3 | Op 3 gold threshold `666666` vs `666665` | `gold_threshold_op3_passes_at_666666_and_refuses_at_666665` | PASS |
| 4 | Op 18 trophy and charm, second use refused | `trophy_and_charm_op18_second_use_is_absorbed_by_the_decoy_row` | PASS |
| 5a | Uber level tables and bounds | `area_entry_level_tables_cover_the_uber_levels_and_block_portals_into_them` | PASS |
| 5b | Act 5 world generation places uber level markers | `area_entry_world_generation_places_markers_in_a_child_process_with_the_mod_overlay` (child `area_entry_world_generation_child`) | PASS, needs the process-wide overlay (U-4) |

### Scenario 1: start slot 71 and the summon book

- Only skill row 1110 has `srvstfunc` 71 (`skills.txt` row id 1110). `skill_gates::refuses_start` is true for it (`ruleset/classic_113c/skill_gates.rs:15`) and `slot_contract::validate` accepts the table under the classic profile (no id in 172..=190).
- As shipped, row 1110 has `ItemEffect` 0, so `event_skill_row` (`monster/item_events.rs:176`) drops it before the start slot is consulted. The test therefore builds two variants of the real row (`ItemEffect` 1, `ItemCheckStart` bit 2, `srvdofunc` of skill 47) that differ only in `srvstfunc`: 71 gives `cast_area_use_skill` false with mana unchanged (100) in a field room and a town room; 0 gives true in both. This isolates the slot (`monster/skill_cast.rs:1077`).
- The summon book is the unique row 176 (code `s0m`, type `summ`, `useable` 0) with one property: `oskill` skill 596 level 1.

## Findings

### U-1 (GAP): the summon book skill starts in no level

- Skill row 596: `srvstfunc` 0, `srvdofunc` 0, `InTown` 0, `summon` empty, `ItemEffect` 1, `ItemCheckStart` empty.
- Expected (brief): a cast succeeds in a valid level and is refused in an invalid one (town or wrong level).
- Actual: `Area::cast_area_use_skill` (`monster/live.rs:2594`) returns false with no mana spent in a field room and in a town room. `ai_cast_item_effect_skill` passes the row filter, `start_ok` is true because `ItemCheckStart` is empty (`monster/item_events.rs:921`), and `spawn_item_effect_skill` (`monster/skill_cast.rs:1115`) has no do function to run. There is no per-level gate for this skill anywhere in `d2-server`, so "valid vs invalid level" cannot be told apart.
- Root cause: the package row names no server function. Most other summon rows have `srvdofunc` 119 or 56 (e.g. rows 322, 373, 472-477, 631). Either the package row needs a do function (data), or the book's behaviour is meant to live outside `d2-server` (mod plugin).
- The test asserts the current refusal (both levels) so a fix flips it on purpose. Needs an owner ruling; no server code change is implied by the evidence.

### U-2 (NOTE): item-effect casts skip the `InTown` bit

- Skill row 807 (`srvdofunc` 8, `InTown` 0, `ItemEffect` 1) starts through `cast_area_use_skill` in a town room (mana unchanged, cast true), same as in a field room.
- The town block `town_blocks_skill` / `cancel_town_skill` (`monster/combat.rs:2752`, `monster/combat.rs:2758`) is only called from the player-click paths (`monster/skill_cast.rs:804`, `monster/live.rs:7157`, `monster/skill_sor.rs`), not from the item-effect path (`monster/item_events.rs:850`).
- Not asserted: whether stock 1.13c blocks charged or item-triggered skills in town is not established by this lane. Flagged for the owner.

### U-3 (BLOCKED): no timed kill-flag producer or 30 s expiry in `d2-server`

- Recipes 10740-10746 (op 6, param 538, value 2240, one per class row 0-6) compare the player's current stat 538 for equality (`item/cube.rs:603`, `stat_op` at `item/cube.rs:393`; stat 538 has no value shift, 12 send bits). The cube host reads `unit.stat(538)` live (`monster/item_bridge.rs:1159`); the test confirms a live player unit stores and returns 538 = 2240.
- Nothing in `d2-server` sets stat 538 or removes it later: the only references to 538 are wire and save tests (`egress/tests.rs`, `character/egress_client.rs`, `character/native_write/tests.rs`). The package ships asset overlays only (no server plugin entry). So the flag, its 30 s window and its reset must come from a component outside this repository; the 30 s timing is not verifiable here.
- What is verified: with the flag at 2240 the class row matches (recipe index = row); at 0, 2239, 2241 or 2021 it does not; a row of another class never matches. First use stamps item stat 313 = 1 on the output; a second use meets decoy recipe (op 18, param 313, value 1) first.

### U-4 (NOTE): per-source mod dir overlays excel tables only

- `DataSource::with_mod_dir` (`d2-server-data/src/data_source.rs:581`) takes `data/global/excel/*.txt` only. Preset files (`lvlprest` ordinal 1094 slot 0, `expansion/icecave/*.ds1`) resolve through the process-wide overlay installed by `init_server_mods` (`d2-server-data/src/mods.rs:428`).
- Without it `WorldSource::generate_act5_for_difficulty` (`world/generated.rs:827`) fails with `missing archive member ... lvlprest.bin ... ordinal 1094, slot 0` even though the file is present in the package. The server host installs the overlay, so this is a headless-harness trap, not a server defect.
- The suite installs the overlay only in a child process (`area_entry_world_generation_child`, re-run of the test binary with `--exact`) so no other lib test sees process-wide state.

### U-5 (NOTE): scenario 3 and 4 refusal is a decoy or catch-all, not an empty result

- Gold: recipes 70, 85, 100, 115, 130, 145, 160 (op 3, param 14, value 666666; classes 0, 6, 4, 5, 2, 3, 1). At 666666, 666667, 999999 the recipe matches and the output carries the mod. At 666665, 1, 0 the next table row (recipe index + 1, no op, no mods) matches and returns the input unchanged. `Transmute.recipe` is `Some(index + 1)`, never `None`.
- Trophy and charm: recipes 16-22 (op 6, param 538, value 2021) with decoys 9-15 (op 18, param 522, value 1) listed first. First use: the real recipe matches and sets item stat 522 = 1. Second use (same flag, new charm): decoy 9..15 matches, stat 522 stays 1, the output mod list is unchanged (no stacking).
- Gold is read as unit stat 14 (carried gold). Stash gold is a different stat and is not counted (`monster/item_bridge.rs:1159`).

### U-6 (DATA NOTE, not a server defect): description mismatch

- Recipes 85, 100, 115, 130, 145, 160 carry the text "skip if gold < 500000" in `description` but value 666666. The server uses the value (`item/cube.rs:603`), so the effective threshold is 666666 for all seven classes.

### Scenario 5 detail

- `levels` has 138 rows (ids 0-137). `prevent_town_portal` (levels column at 0x1AD, `world/generated.rs:375`) is true exactly for levels 1, 40, 75, 103, 109, 136, 137; length 138 so level 138 is out of bounds.
- With the overlay (child process), Act 5 generation succeeds for difficulty 0, 1 and 2 with no plains error, and gives one marker each for levels 134 (4038, 1738, 11), 135 (4027, 2912, 11), 136 (5034, 1016, 11) and 137 (5010, 2025, 11). The package has no cube recipe with a portal output into these levels (only the kind-1 portal recipe, row index 2).

## Defects

None found in `d2-server` gameplay or engine code at `ef657a2`. U-1 is a data or design gap needing an owner ruling, U-3 is a missing external component, U-2 needs an owner ruling on stock behaviour.
