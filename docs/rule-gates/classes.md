# Rule-gate audit: class skill files (`skill_ama.rs`, `skill_druid.rs`, `skill_fire.rs`, `skill_pal.rs`, `skill_sor.rs`)

Node `m2-21-classes`: the 25 `INDEX.tsv` rows of the five files (`skill_ama.rs` has none: 0 rows; druid 5, fire 1, pal 8, sor 11), baseline lines.
The other `m2-21-classes` rows (`skill_nec.rs`, `skill_pet.rs`, `summon.rs`) are outside this lane's files.

Classes: A = D2R-added content (skills 357-428, srvdo 153-171, srvst 64-70) gated on `runs_d2r_added_content()` (row form
`runs_d2r_added_content() && row.uses_d2r_schema()`); B = D2R change to a vanilla mechanic, `uses_d2r34_rules()` gate kept so
`Classic113cExtended` takes the 1.13c branch; C = stock 1.13c id-keyed check (`< 360`), verdict `fidelity-113c` (decision D5): the
stock id behavior is kept; D = slot contract / data schema, follows the data profile.

| file:line | kind | id | vanilla name | slot | class | verdict |
|---|---|---|---|---|---|---|
| skill_druid.rs:332 | d2r34_skill | all druid do-funcs | n/a | delay columns | B | kept: native delays (`global_delay`, per-skill cooldown layer) are D2R's timing; classic reads the single delay |
| skill_druid.rs:463 | skill_id_compare | 401 | n/a | srvdo 123 | A | kept: inert exclusion of the D2R-added skill from the vanilla do-func 123 arm; never reached without that skill row |
| skill_druid.rs:486 | d2r34_rules | 221, 222, 226, 231, 236, 240, 241, 246, 247 | Raven, Poison Creeper, Oak Sage, Carrion Vine, Heart of Wolverine, Summon Dire Wolf, Solar Creeper, Spirit of Barbs, Summon Grizzly | srvdo 114, 115, 119 | B | kept: D2R aims from the target or cursor, classic re-resolves a unit target at the action frame |
| skill_druid.rs:538 | d2r34_rules | 373 | n/a | summon calc | A | switched: `runs_d2r_added_content()`, the demon roster is D2R-added |
| skill_druid.rs:538 | skill_id_compare | 373 | n/a | summon calc | A | switched: same expression as the row above |
| skill_fire.rs:22 | skill_id_compare | 398 | n/a | srvdo 156, missile 690, 708 | A | kept: pure missile matcher, its callers gate on `runs_d2r_added_content()`; no rule gate of its own |
| skill_pal.rs:195 | d2r34_rules | 96, 97, 106, 107, 111, 116 | Sacrifice, Smite, Zeal, Charge, Vengeance, Conversion | srvst start validation | B | kept: classic melee validates the selected unit at mode start |
| skill_pal.rs:195 | skill_id_compare | 96, 97, 106, 107, 111, 116 | Sacrifice, Smite, Zeal, Charge, Vengeance, Conversion | srvst start validation | C | kept (`fidelity-113c`): stock ids, no D2R-only id in the list; the roster is the 1.13c behavior itself |
| skill_pal.rs:199 | d2r34_rules | 96, 97, 106, 107, 111, 116 | Sacrifice, Smite, Zeal, Charge, Vengeance, Conversion | release target | B | kept: classic players re-resolve the target at release |
| skill_pal.rs:431 | d2r34_rules | 107 | Charge | srvdo 67 path step | B | kept: classic drops a vanished path target before the replan |
| skill_pal.rs:1076 | d2r34_rules | 101 | Holy Bolt | srvhit 7 | B | kept: native heal requires a registered actor owner under D2R rules only |
| skill_pal.rs:1076 | d2r34_skill | 101 | Holy Bolt | srvhit 7 | D | kept: `row.uses_d2r_schema()` guards the D2R missile table schema |
| skill_pal.rs:1177 | d2r34_rules | 101 | Holy Bolt | srvhit 7 | B | kept: D2R follows the direct AI owner of a pet, classic uses the hireling owner |
| skill_pal.rs:1245 | d2r34_rules | 112 | Blessed Hammer | missile hit | B | kept: classic hammers reroll their component against ordinary targets |
| skill_sor.rs:339 | d2r34_rules | 56 | Hydra | srvst 14 | B | kept: D2R checks the town at the point, classic resolves the room locally before paying |
| skill_sor.rs:652 | d2r34_rules | 384, 386, 387 | n/a | srvdo 23 | A | switched: `runs_d2r_added_content()`, enchantments are D2R-added |
| skill_sor.rs:659 | skill_id_compare | 386 | n/a | srvdo 23 | A | switched with the row above: keyed on the same `hex` flag |
| skill_sor.rs:775 | d2r34_rules | 43 | Telekinesis | srvst 12 | B | kept: classic busy-trade check at the action frame |
| skill_sor.rs:1052 | d2r34_skill | 414 | n/a | srvst 13 | A | switched: `runs_d2r_added_content() && row.uses_d2r_schema()` |
| skill_sor.rs:1052 | skill_id_compare | 414 | n/a | srvst 13 | A | switched with the row above |
| skill_sor.rs:1299 | d2r34_rules | 400 | n/a | event func 33, 34 | A | switched: `runs_d2r_added_content()`, sigil events |
| skill_sor.rs:1302 | d2r34_rules | 384, 386, 387 | n/a | event func 36, 37, 39, 40 | A | switched: `runs_d2r_added_content()`, enchantment events |
| skill_sor.rs:1303 | d2r34_rules | 405 | n/a | event func 38 | A | switched: `runs_d2r_added_content()`, health link event |
| skill_sor.rs:1688 | skill_id_compare | 0 | Attack | command start | C | kept (`fidelity-113c`): stock id, shared by every ruleset |
| skill_sor.rs:1692 | skill_id_compare | 2 | Throw | command start | C | kept (`fidelity-113c`): stock id, shared by every ruleset |
| skill_fire.rs:50 (new) | runs_d2r_added_content | 394, 398, 401 | n/a | srvdo 154, 156, 123 | A | added `runs_d2r_added_content()` at the top of `cast_fire_skill`: the Ring of Fire, Flame Wave and Apocalypse casts follow the data profile |

## Totals

25 index rows plus 1 added gate. A: 11 index rows (9 switched, 2 kept) plus the added gate. B: 10 (kept). C: 3 (kept, `fidelity-113c`). D: 1 (kept). `skill_ama.rs`: 0 rows.

## Notes

- Class C: no D2R-only (`>= 357`) or shorthand id sits in a class C list, so none was stripped; function-driven keying was not needed since the stock lists already match 1.13c behavior id for id.
- Not switched on purpose (owner `m2-21-cast`): the `skill_cast.rs` dispatch still tests `uses_d2r34_rules()` before `cast_fire_skill` and before the Ring of Fire missile hit, so `Classic113cExtended` reaches this file's Ring of Fire cast only after that file follows the same recipe.
- Tests: `class_gate_tests` modules in `skill_fire.rs` (Ring of Fire under D2R rules, `Classic113cExtended` on D2R data and `Legacy114d`), `skill_sor.rs` (Colossal Thunder Storm) and `skill_pal.rs` (stock paladin id roster) use synthetic rows and need no installed data.
