# Rule-gate audit: skill_cast.rs

Node `m2-21-cast`: the 75 `INDEX.tsv` rows of `monster/skill_cast.rs` (the index lists 75, not 84), with line numbers as in the index (before this lane's edits).

Classes: A = D2R-added content (skills 357-428, srvdo 153-171, srvst 64-70) now gated on `runs_d2r_added_content()` (row form
`runs_d2r_added_content() && row.uses_d2r_schema()`); B = D2R change to a vanilla mechanic, `uses_d2r34_rules()` gate kept so it stays off
under `Classic113cExtended`; C = stock 1.13c id-keyed behaviour below 357; D = slot contract / data schema, follows `DataProfile`.

Decision D5 (`fidelity-113c`): class C keeps the stock 1.13c id-keyed behaviour. Only D2R-only (357 and up, or D2R-changed) sites and
shorthand hardcodes are stripped. Every class C site here is a stock id (3, 5, 10, 14, 19, 24, 34) inside an already classic branch, so none was edited.
Slot is the Skills.txt row index (equal to the id) for skill keyed rows, and the server function number where the site is function keyed.

| file:line | kind | id | vanilla name | slot | class | verdict |
| --- | --- | --- | --- | --- | --- | --- |
| skill_cast.rs:109 | d2r34_rules | all | all skills | formula host | B | kept: the formula host flag `with_d2r34_rules` is D2R mechanics, off under Classic113cExtended |
| skill_cast.rs:324 | d2r34_skill | all | n/a | calc opcode 0x2B | D | kept: follows the row schema |
| skill_cast.rs:325 | d2r34_skill | all | n/a | calc opcode 0x2C | D | kept: follows the row schema |
| skill_cast.rs:327 | d2r34_skill | all | n/a | calc opcode 0x2E | D | kept: follows the row schema |
| skill_cast.rs:587 | d2r34_rules | all | all skills | formula host | B | kept: same host flag as 109 |
| skill_cast.rs:668 | d2r34_skill | 19 | Impale | srvst 7 | B | kept: D2R reworks the strike; classic rules take the 1.13c start |
| skill_cast.rs:670 | skill_id_compare | 5 | Left Hand Swing | skill row 5, anim mode 16 | C | kept (fidelity-113c): stock 1.13c id below 357 |
| skill_cast.rs:699 | d2r34_rules | 391, 392 | n/a | srvst 68, anim mode 18 | A | switched: `runs_d2r_added_skill(&row)` |
| skill_cast.rs:751 | d2r34_rules | srvdo 9, 69, 70, 72, 74, 75, 114, 115, 119 | all skills | srvdo (function keyed) | B | kept: classic arrow and strike target tracking, already keyed on `srvdofunc` |
| skill_cast.rs:760 | d2r34_rules | srvdo 10, 12, 13 | all skills | srvdo (function keyed) | B | kept: classic strike target tracking, already keyed on `srvdofunc` |
| skill_cast.rs:794 | d2r34_rules | 3 | Unsummon | srvst 3 | B | kept: D2R keeps the corpse owner check out of the start |
| skill_cast.rs:794 | skill_id_compare | 3 | Unsummon | skill row 3 | C | kept (fidelity-113c): stock 1.13c id below 357 |
| skill_cast.rs:810 | d2r34_rules | classic arrow skills | all skills | anim mode 7, srvmissile 0 | B | kept: classic single-arrow cast path |
| skill_cast.rs:854 | d2r34_skill | 405, 417, 419 | n/a | srvst pet start | A | switched: `runs_d2r_added_skill(&row)` (the inner gates of `skill_pet.rs` belong to m2-21-classes) |
| skill_cast.rs:855 | skill_id_compare | 405 | n/a | skill row 405 | A | kept: id compare inside an already gated path |
| skill_cast.rs:861 | skill_id_compare | 419 | n/a | skill row 419 | A | kept: id compare inside an already gated path |
| skill_cast.rs:867 | skill_id_compare | 417 | n/a | skill row 417 | A | kept: id compare inside an already gated path |
| skill_cast.rs:896 | d2r34_rules | 373-382 | n/a | srvst 0, 64, 69 | A | switched: `runs_d2r_added_skill(&row)` |
| skill_cast.rs:896 | skill_id_compare | 373-382 | n/a | skill rows 373-382 | A | kept: id range inside the gated path |
| skill_cast.rs:897 | skill_id_compare | 382 | n/a | skill row 382 | A | kept: id compare inside the gated path |
| skill_cast.rs:912 | d2r34_rules | 391, 392 | n/a | srvst 68 | A | switched: `runs_d2r_added_skill(&row)` |
| skill_cast.rs:923 | d2r34_rules | 147, 215, 328 | Frenzy | srvst 67 | B | kept: the native Frenzy swing is D2R-only, same ruling as `skill_bar.md` 1381 |
| skill_cast.rs:938 | skill_id_compare | 5 | Left Hand Swing | srvst 1 | C | kept (fidelity-113c): stock 1.13c id below 357 |
| skill_cast.rs:1052 | d2r34_rules | 10, 14, 19, 24, 34 | Jab, Power Strike, Impale, Charged Strike, Lightning Strike | skill rows 10, 14, 19, 24, 34 | B | kept: classic javelin strike re-targeting stays off under D2R rules |
| skill_cast.rs:1052 | skill_id_compare | 10, 14, 19, 24, 34 | Jab, Power Strike, Impale, Charged Strike, Lightning Strike | skill rows 10, 14, 19, 24, 34 | C | kept (fidelity-113c): stock 1.13c ids below 357 |
| skill_cast.rs:1076 | d2r34_rules | 382 | n/a | srvst 64, srvdo 158 | A | switched: `runs_d2r_added_skill(&row)` |
| skill_cast.rs:1076 | skill_id_compare | 382 | n/a | skill row 382 | A | kept: id compare inside the gated path |
| skill_cast.rs:1080 | d2r34_rules | 373-381 | n/a | skill rows 373-381 | A | switched: `runs_d2r_added_skill(&row)` |
| skill_cast.rs:1080 | skill_id_compare | 373-381 | n/a | skill rows 373-381 | A | kept: id range inside the gated path |
| skill_cast.rs:1089 | d2r34_rules | 147, 215, 328 | Frenzy | srvst 67 | B | kept: native Frenzy swing, as 923 |
| skill_cast.rs:1145 | d2r34_skill | 405, 417, 419 | n/a | srvdo pet attack | A | switched: `runs_d2r_added_skill(..)` |
| skill_cast.rs:1148 | d2r34_rules | 382 | n/a | srvdo 158 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1148 | skill_id_compare | 382 | n/a | skill row 382 | A | kept: id compare inside the gated path |
| skill_cast.rs:1151 | d2r34_rules | 373-381 | n/a | skill rows 373-381 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1151 | skill_id_compare | 373-381 | n/a | skill rows 373-381 | A | kept: id range inside the gated path |
| skill_cast.rs:1156 | d2r34_skill | n/a | n/a | srvdo 168-171 | A | switched: `!runs_d2r_added_skill(&row)` |
| skill_cast.rs:1160 | d2r34_rules | classic player casts | all skills | srvdo (function keyed) | B | kept: the classic player handler arms stay off under D2R rules |
| skill_cast.rs:1163 | d2r34_rules | 109 | Town Portal | srvdo 109 | D | kept: `uses_d2r_data()` follows the data profile |
| skill_cast.rs:1164 | d2r34_rules | 393, 396, 400 | n/a | srvdo 157 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1165 | d2r34_skill | 402 | n/a | srvdo 28 | A | kept: schema half of the row form, paired with 1166 |
| skill_cast.rs:1165 | skill_id_compare | 402 | n/a | skill row 402 | A | kept: id compare inside the gated path |
| skill_cast.rs:1166 | d2r34_rules | 402 | n/a | srvdo 28 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1168 | d2r34_rules | 388, 390, 391, 392 | n/a | srvdo 164, 166 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1174 | d2r34_rules | 394, 398, 401 | n/a | srvdo 154, 156, 123 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1176 | d2r34_rules | 384 | n/a | srvdo 165 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1176 | skill_id_compare | 384 | n/a | skill row 384 | A | kept: id compare inside the gated path |
| skill_cast.rs:1182 | skill_id_compare | 5 | Left Hand Swing | srvdo 1 | C | kept (fidelity-113c): stock 1.13c id below 357 |
| skill_cast.rs:1185 | d2r34_rules | 5 | Left Hand Swing | srvdo 1 | B | kept: D2R skips the target recheck for the offhand swing |
| skill_cast.rs:1232 | d2r34_rules | srvdo 144 | all skills | srvdo 144 | B | kept: D2R changes the classic Sorceress handler |
| skill_cast.rs:1242 | d2r34_rules | srvdo 114, 115, 119 | all skills | srvdo 114, 115, 119 | B | kept: D2R druid result rule |
| skill_cast.rs:1244 | d2r34_rules | 147, 215, 328 | Frenzy | srvdo 9 | B | kept: native Frenzy action, as 923 |
| skill_cast.rs:1252 | d2r34_rules | srvdo 47 | all skills | srvdo 47 | B | kept: classic assassin handler stays off under D2R rules |
| skill_cast.rs:1256 | d2r34_rules | 399 | n/a | srvdo 167 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1256 | skill_id_compare | 399 | n/a | skill row 399 | A | kept: id compare inside the gated path |
| skill_cast.rs:1267 | d2r34_rules | 393, 396, 400, 402 | n/a | srvdo 157, 28 | A | switched: `!runs_d2r_added_content()` |
| skill_cast.rs:1267 | d2r34_skill | 393, 396, 400, 402 | n/a | row schema | A | kept: schema half of the row form |
| skill_cast.rs:1267 | skill_id_compare | 393, 396, 400, 402 | n/a | skill rows 393, 396, 400, 402 | A | kept: id compare inside the gated path |
| skill_cast.rs:1282 | d2r34_skill | 393, 396, 400, 402 | n/a | row schema | A | kept: schema half of the row form |
| skill_cast.rs:1282 | skill_id_compare | 393, 396, 400, 402 | n/a | skill rows 393, 396, 400, 402 | A | kept: id compare inside the gated path |
| skill_cast.rs:1283 | d2r34_rules | 373-382, 388-394, 398, 401 | n/a | srvdo 154, 156, 123, 164, 166, 158 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:1284 | skill_id_compare | 373-382 | n/a | skill rows 373-382 | A | kept: id range inside the gated path |
| skill_cast.rs:1294 | d2r34_rules | classic player releases | all skills | srvdo 9, 27, 47, 52, 70, 114-116, 119, 144 | B | kept: classic release costs for a failed player action |
| skill_cast.rs:1329 | d2r34_skill | all | n/a | global delay, local cooldown | B | kept: D2R per-skill cooldown layers; classic rules start the skill delay state from `delay` |
| skill_cast.rs:1347 | d2r34_skill | all | n/a | helper definition | B | kept: `uses_d2r34_skill` stays the B gate |
| skill_cast.rs:1348 | d2r34_rules | all | n/a | helper definition | B | kept: `uses_d2r34_skill` stays the B gate |
| skill_cast.rs:1348 | d2r34_skill | all | n/a | helper definition | B | kept: `uses_d2r34_skill` stays the B gate |
| skill_cast.rs:1411 | d2r34_skill | 19 | Impale | srvst 7 | B | kept: D2R always-hit rule |
| skill_cast.rs:1488 | d2r34_rules | area targets | all skills | area flag 0x100000 | B | kept: D2R melee range rule for area search |
| skill_cast.rs:1796 | d2r34_rules | 22 | Guided Arrow | srvdo 10 | B | kept: classic aim point for a lost target |
| skill_cast.rs:2006 | d2r34_rules | 394 | n/a | srvhit 1 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:2017 | d2r34_rules | 388, 390, 391, 392 | n/a | srvhit 34, 42 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:2018 | d2r34_rules | 399 | n/a | srvhit 41 | A | switched: `runs_d2r_added_content()` |
| skill_cast.rs:2236 | d2r34_rules | n/a | n/a | srvdmg 15 | A | switched: `runs_d2r_added_content()` with the missile row schema |
| skill_cast.rs:2236 | d2r34_skill | n/a | n/a | row schema of the missile row | A | kept: schema half of the row form |
| skill_cast.rs:2240 | d2r34_rules | 388 | n/a | srvdmg 16 | A | switched: `runs_d2r_added_content()` |

Totals: 75 rows, A 42 (23 switched, 19 kept), B 24 (all kept), C 5 (all kept, `fidelity-113c`), D 4 (all kept).
Switched 23, kept 52.

## Added gate: start slot 71

`srvstfunc == 71` is a free slot of D2R's server start table whose function refuses every cast: no mana spent, no do function, no hit.
`ruleset/classic_113c/skill_gates.rs::refuses_start` (class D, follows the row schema, so legacy rows are untouched) is checked first in
`srv_start_skill` and `start_item_effect_skill`, before the mod hook, the mana check and the do function.

## Global delay under `Classic113cExtended`

The per-skill cooldown layers (`start_native_delays`, `global_delay` and `delay` as a local cooldown, line 1329) are class B and stay
D2R-only. Under `Classic113cExtended` the `delay` column starts the shared skill delay state: a 245 frame delay blocks every delayed
cast for 245 frames and attaches no cooldown list. A test pins both branches.

## Notes for fan-in

- `skill_pet.rs` (owner m2-21-classes) still tests `uses_d2r34_rules()` / `uses_d2r34_skill()` at its lines 26, 50 and 141. The dispatch at
  853 and 1145 here now routes pet skills 405, 417 and 419 under `Classic113cExtended`; until those inner gates follow the same recipe the cast is refused there.
- `can_use.rs` (not in this lane's owned files) keeps `uses_d2r34_rules()` at the warlock weapon check (line 73) and the per-skill cooldown (line 149).
- `skill_bar.rs::runs_added_skill` duplicates `skill_gates::runs_added_skill`; the bar lane can delegate to it.
