# Rule-gate audit: items (owner node m2-21-items, lane m2-21-items)

Scope: all 58 `INDEX.tsv` rows of owner node m2-21-items (baseline 8a46f42): 17 in the owned files (equip, skill_select, skill_use, socket) and 41 in 12 read-only files (belt_use, body, corpse, cube, inv_ops, pickable, pickup, save, serialize, stats, tables/native, trade). The lane edited no Rust file. Lines are the `INDEX.tsv` baseline lines; the three `belt_use.rs` rows have drifted in the working tree and show the current line.

Classes: A = D2R-added content (skills 357-428, srvdo 153-171, srvst 64-70), gates on `runs_d2r_added_content()` (row form `runs_d2r_added_content() && row.uses_d2r_schema()`); B = D2R change to a vanilla mechanic, stays on `uses_d2r34_rules()`; C = stock 1.13c skill-id check below 360, kept per D5 (`fidelity-113c`), no behavior edit; D = slot-contract or data-schema check, follows `DataProfile`.

| file:line | kind | id | vanilla name | slot | class | verdict |
|---|---|---|---|---|---|---|
| crates/d2-server-game/src/item/equip.rs:69 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R keeps every skill modifier layer of an item, legacy reads the first 64 active layers |
| crates/d2-server-game/src/item/equip.rs:176 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: wearer weapon requirement percent is a D2R mechanic |
| crates/d2-server-game/src/item/skill_select.rs:150 | skill_id_compare | 5 | Left Hand Swing | n/a | C | kept per D5: stock id `SKILL_LEFT_HAND_SWING` |
| crates/d2-server-game/src/item/skill_select.rs:217 | skill_id_compare | 0-9 in `0..count` | n/a | n/a | D | keep: range check of a charstats default skill against the skill table length, follows the table |
| crates/d2-server-game/src/item/skill_select.rs:254 | skill_id_compare | 0 | Attack | n/a | C | kept per D5: stock id `SKILL_ATTACK`; also an id-indexed read `rules.get(skill)` (flag F3) |
| crates/d2-server-game/src/item/skill_select.rs:376 | skill_id_compare | n/a | n/a | n/a | C | kept per D5: set membership `grants.contains(&skill)`, no hardcoded id |
| crates/d2-server-game/src/item/skill_use.rs:162 | skill_id_compare | 2 | Throw | n/a | C | kept per D5: stock id `SKILL_THROW` |
| crates/d2-server-game/src/item/skill_use.rs:171 | skill_id_compare | 2 | Throw | n/a | C | kept per D5: stock id `SKILL_THROW` |
| crates/d2-server-game/src/item/skill_use.rs:174 | skill_id_compare | 2, 4 | Throw, Left Hand Throw | n/a | C | kept per D5: stock ids |
| crates/d2-server-game/src/item/skill_use.rs:175 | skill_id_compare | 5 | Left Hand Swing | n/a | C | kept per D5: stock id `SKILL_LEFT_HAND_SWING` |
| crates/d2-server-game/src/item/skill_use.rs:217 | skill_id_compare | 0 | Attack | n/a | C | kept per D5: stock id `SKILL_ATTACK` |
| crates/d2-server-game/src/item/skill_use.rs:245 | skill_id_compare | 4, 5 | Left Hand Throw, Left Hand Swing | n/a | C | kept per D5: stock ids |
| crates/d2-server-game/src/item/skill_use.rs:448 | skill_id_compare | 0 | Attack | n/a | C | kept per D5: stock id `SKILL_ATTACK`; also an id-indexed read `skill_rules.get(skill)` (flag F4) |
| crates/d2-server-game/src/item/skill_use.rs:458 | skill_id_compare | n/a | n/a | n/a | C | kept per D5: dedupe set `sent_0x21.contains(&skill)`, no hardcoded id |
| crates/d2-server-game/src/item/skill_use.rs:484 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: the used granted-skill entry survives until both equipment layers are gone, a data-profile layout of the granted-skill stats, not keyed on a skill id |
| crates/d2-server-game/src/item/socket.rs:71 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: saved runeword restore follows the item data schema |
| crates/d2-server-game/src/item/socket.rs:248 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: runeword activation on socketing requires the expansion flag only on D2R 3.4 |
| crates/d2-server-game/src/item/belt_use.rs:359 (now 364) | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: only classic refuses the quest-item use with a link command |
| crates/d2-server-game/src/item/belt_use.rs:1025 (now 1042) | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic refuses item use while a trade partner is attached |
| crates/d2-server-game/src/item/belt_use.rs:1317 (now 1335) | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic links the player on the town portal refusal sound |
| crates/d2-server-game/src/item/body.rs:113 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic broadcasts the requirements sound to the room |
| crates/d2-server-game/src/item/body.rs:128 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: classic keeps queued pickup commands across a drop, item wire framing |
| crates/d2-server-game/src/item/body.rs:549 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: body slot reset on storing follows the item data and framing |
| crates/d2-server-game/src/item/corpse.rs:170 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: classic cursor drop keeps the body slot for the next pickup, follows the item data |
| crates/d2-server-game/src/item/cube.rs:727 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: red portal recipes need the expansion pack; a D2R recipe output keyed on item kind, no skill id, outside Class A as defined |
| crates/d2-server-game/src/item/cube.rs:801 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: forced unique refusal check is a D2R mechanic |
| crates/d2-server-game/src/item/cube.rs:821 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: red portal output is D2R only, same note as cube.rs:727 |
| crates/d2-server-game/src/item/inv_ops.rs:231 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: body slot reset on cube insertion follows the item data |
| crates/d2-server-game/src/item/inv_ops.rs:486 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: body slot reset on grid exchange follows the item data |
| crates/d2-server-game/src/item/inv_ops.rs:506 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: body slot reset on grid placement follows the item data |
| crates/d2-server-game/src/item/pickable.rs:65 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: carry-one unique group column exists only in the D2R unique table |
| crates/d2-server-game/src/item/pickable.rs:80 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: carry-one key follows the unique table schema |
| crates/d2-server-game/src/item/pickup.rs:300 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep: predicate definition (`Inventory::uses_d2r_data`), no gate |
| crates/d2-server-game/src/item/pickup.rs:309 | d2r34_rules | n/a | n/a | n/a | D | keep: predicate definition (`Inventory::uses_d2r34_rules`), no gate |
| crates/d2-server-game/src/item/pickup.rs:310 | d2r34_rules | n/a | n/a | n/a | D | keep: same definition as pickup.rs:309, delegates to the runtime profile |
| crates/d2-server-game/src/item/pickup.rs:314 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep: `set_runtime_profile` copies the data profile into the inventory, no gate |
| crates/d2-server-game/src/item/pickup.rs:388 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: queue reclaim of an item dropped this frame follows the item framing |
| crates/d2-server-game/src/item/pickup.rs:418 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: new inventory takes its native flag from the data profile |
| crates/d2-server-game/src/item/pickup.rs:819 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: update flush order follows the item framing |
| crates/d2-server-game/src/item/pickup.rs:934 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: body slot reset on update follows the item data |
| crates/d2-server-game/src/item/save.rs:211 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: classic saves encode a body slot on every carried root, save schema |
| crates/d2-server-game/src/item/serialize.rs:192 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: native item level cap follows the D2R record layout |
| crates/d2-server-game/src/item/serialize.rs:380 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: native state layer representability follows the D2R record layout |
| crates/d2-server-game/src/item/stats.rs:479 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: levitation layer reads a D2R item table stat (203), data-profile layout |
| crates/d2-server-game/src/item/stats.rs:485 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: levitation layer needs the D2R item table and the expansion inventory |
| crates/d2-server-game/src/item/stats.rs:525 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: dual claw damage and skill bonuses for Assassin is a D2R mechanic; class check uses the Assassin class id, no skill id |
| crates/d2-server-game/src/item/stats.rs:530 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: hand-to-hand lookup needs the D2R item table |
| crates/d2-server-game/src/item/stats.rs:540 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: loaded equipment requirement recheck with restricted socket fillers is a D2R mechanic |
| crates/d2-server-game/src/item/tables/native.rs:65 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep: loading native tables promotes a classic profile to the D2R profile, no gate |
| crates/d2-server-game/src/item/tables/native.rs:97 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep: predicate definition (`ItemTables::uses_d2r_schema`), no gate |
| crates/d2-server-game/src/item/tables/native.rs:114 | d2r34_rules | n/a | n/a | n/a | D | keep: predicate definition (`ItemTables::uses_d2r34_rules`), no gate |
| crates/d2-server-game/src/item/tables/native.rs:115 | d2r34_rules | n/a | n/a | n/a | D | keep: same definition as tables/native.rs:114, delegates to the runtime profile |
| crates/d2-server-game/src/item/tables/native.rs:137 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: native item types resolve by code, legacy by fixed ordinal |
| crates/d2-server-game/src/item/tables/native.rs:166 | d2r34_skill (`uses_d2r_schema`) | n/a | n/a | n/a | D | keep `uses_d2r_schema()`: socket restriction column exists only in native item types |
| crates/d2-server-game/src/item/trade.rs:245 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: trade backup keeps the native ordering, follows the item framing |
| crates/d2-server-game/src/item/trade.rs:345 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: native transfers retain their save flags |
| crates/d2-server-game/src/item/trade.rs:425 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: trade offers move only between inventories on the same item framing |
| crates/d2-server-game/src/item/trade.rs:426 | d2r34_rules (`uses_d2r_data`) | n/a | n/a | n/a | D | keep `uses_d2r_data()`: same check as trade.rs:425, receiver side |
| `character/old_save.rs` (no INDEX row) | n/a | n/a | n/a | n/a | N/A | 1.14d save path, not edited; no gate pattern matches it |

## Files with no INDEX row and no gate pattern

`character/hotkeys.rs`, `character/new_character.rs`, `item/affix.rs`, `item/tables.rs`, `npc/mod.rs`, `npc/price.rs`, `quest/a4q1.rs`, `quest/mod.rs`, `world/shrines.rs`: 0 rows, 0 matches of `uses_d2r34_rules`, `is_d2r34`, `GameRules::D2r34`, `uses_d2r_data`, `uses_d2r34_skill`, `uses_d2r_schema` or a skill-id comparison in the working tree.

## Counts

Rows 58 (+1 `old_save.rs` N/A line). A: 0 (none switched, none found in the read-only files, so no `Class A (flag for coordinator)`). B: 12 (3 owned + 9 read-only, kept). C: 11 (kept per D5, no behavior edit). D: 35 (3 owned + 32 read-only, kept; 8 of them are predicate definitions or profile plumbing with no gate). N/A: 1.

## Flagged id-indexed reads (`skills[N]`, for review, not edited)

All index the skill table directly by skill id; whether a D2R-added id (357+) can reach them under `Classic113cExtended` is not decided here:

- F1 `item/skill_select.rs:167`: `rules.get(previous.skill)`
- F2 `item/skill_select.rs:436`: `rules.get(skill)` in the allocation bonus
- F3 `item/skill_select.rs:253`: `rules.get(skill)` for the single-skill class check
- F4 `item/skill_use.rs:446`: `skill_rules.get(skill)` for the single-skill class check
- F5 `item/skill_use.rs:262`: `skill_rules.get(hand.skill)` in `can_use_skill`
- F6 `item/skill_use.rs:352`: `skill_rules.get(hand.skill)` in `can_use_skill_with_weapon`
