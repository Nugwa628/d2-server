# Rule-gate audit: monster AI, auras and hireling load (owner node m2-21-ai)

Every `INDEX.tsv` row (baseline 8a46f42) in the lane's eleven files: `ai_act4`, `ai_act5`, `ai_baal`, `ai_boss`, `ai_hire`, `ai_move`, `ai_shadow`, `ai_special`, `aura`, `item_charges`, `merc_load`. That is 25 rows; `ai_boss.rs` and `item_charges.rs` have none. The row at `ai_pet.rs:97` is outside the eleven files and not audited here. Lines are the `INDEX.tsv` lines and match the working tree.
Classes (D5 `fidelity-113c`): A = D2R-added content (skills 357-428, srvdo 153-171, srvst 64-70, AI ids 148-154), switch to `runs_d2r_added_content()`; B = D2R vanilla balance or mechanic change, stays on `uses_d2r34_rules()`; C = classic id-keyed behavior below 360 or a handle check that is not an id compare, kept as is; D = slot-contract or data-schema check, follows `DataProfile`.

| file:line | kind | id | vanilla name | slot | class | verdict |
|---|---|---|---|---|---|---|
| crates/d2-server-game/src/monster/ai_act4.rs:80 | skill_id_compare | slot 0 sentinel (negative = none) | n/a | monstats skill slot 0 | D | keep: `skill0 >= 0` tests the monster stat skill slot for a missing entry, not a skill id |
| crates/d2-server-game/src/monster/ai_act4.rs:1017 | skill_id_compare | handle | n/a | n/a | C | keep: `skill == 0` is a null skill handle check |
| crates/d2-server-game/src/monster/ai_act4.rs:1201 | skill_id_compare | handle | n/a | n/a | C | keep: `skill == 0` is a null skill handle check |
| crates/d2-server-game/src/monster/ai_act5.rs:135 | skill_id_compare | handle | n/a | n/a | C | keep: `skill != 0` is a null skill handle check on the owner lookup |
| crates/d2-server-game/src/monster/ai_baal.rs:85 | skill_id_compare | handle | n/a | n/a | C | keep: `skill == 0` is a null skill handle check |
| crates/d2-server-game/src/monster/ai_baal.rs:526 | skill_id_compare | handle (id 286 looked up) | Baal Monster Spawn | no srvst, no srvdo | C | keep: `skill == 0` is a null handle after the 286 lookup; the id is below 360 |
| crates/d2-server-game/src/monster/ai_hire.rs:277 | skill_id_compare | 41 | Inferno | srvst 11, srvdo 19 | C | keep stock id-keyed Inferno handling |
| crates/d2-server-game/src/monster/ai_move.rs:336 | skill_id_compare | 167 | Nest | srvst 49, srvdo 91 | C | keep stock id-keyed reachability exclusion |
| crates/d2-server-game/src/monster/ai_move.rs:349 | skill_id_compare | 164 | AndrialSpray | srvst 46, srvdo 88 | C | keep stock id-keyed target-required rule |
| crates/d2-server-game/src/monster/ai_move.rs:383 | skill_id_compare | 199 | DiabPrison | srvdo 104 | C | keep stock id-keyed predefined spawn check |
| crates/d2-server-game/src/monster/ai_move.rs:387 | skill_id_compare | 184 | MonTeleport | srvdo 98 | C | keep stock id-keyed room and collision check |
| crates/d2-server-game/src/monster/ai_move.rs:398 | skill_id_compare | 203 | DesertTurret | srvdo 105 | C | keep stock id-keyed line-of-sight mask |
| crates/d2-server-game/src/monster/ai_shadow.rs:130 | skill_id_compare | 0 | Attack | srvst 1, srvdo 1 | C | keep: id 0 returns before the mana cost lookup |
| crates/d2-server-game/src/monster/ai_shadow.rs:257 | skill_id_compare | handle | n/a | n/a | C | keep: `skill == 0` is a null handle before the attack fallback is added |
| crates/d2-server-game/src/monster/ai_shadow.rs:263 | skill_id_compare | handle | n/a | n/a | C | keep: `skill == 0` is a null handle after the fallback |
| crates/d2-server-game/src/monster/ai_shadow.rs:456 | skill_id_compare | handle | n/a | n/a | C | keep: `skill != 0` ends the skill list walk |
| crates/d2-server-game/src/monster/ai_special.rs:58 | d2r34_rules | AI 148 | n/a | AI table extension | A | switched to `runs_d2r_added_content()` via `added_ai_entry`: D2R-added AI id follows the data profile |
| crates/d2-server-game/src/monster/ai_special.rs:61 | d2r34_rules | AI 149-154 | n/a | AI table extension | A | switched to `runs_d2r_added_content()` via `added_ai_entry`: D2R-added AI ids follow the data profile |
| crates/d2-server-game/src/monster/aura.rs:278 | d2r34_rules | n/a | n/a | aura state list | B | keep `uses_d2r34_rules()`: the aura placeholder list keeps its normal expiry only on D2R 3.4 |
| crates/d2-server-game/src/monster/aura.rs:305 | d2r34_rules | n/a | n/a | aura state list | B | keep `uses_d2r34_rules()`: D2R drops the old aura list without unwinding its stats |
| crates/d2-server-game/src/monster/aura.rs:405 | d2r34_rules | n/a | n/a | resist penalty clamp | B | keep `uses_d2r34_rules()`: D2R measures immunity before overlapping penalties |
| crates/d2-server-game/src/monster/aura.rs:673 | d2r34_rules | n/a | n/a | target flag 0x100000 | B | keep `uses_d2r34_rules()`: D2R melee range slack for the extra target flag; the flag is a mechanic bit, not tied to a skill id |
| crates/d2-server-game/src/monster/merc_load.rs:550 | d2r34_rules | n/a | n/a | hireling pet data | B | keep `uses_d2r34_rules()`: D2R copies the hireling name id into the pet data |
| crates/d2-server-game/src/monster/merc_load.rs:728 | d2r34_rules | n/a | n/a | hireling equip | B | keep `!uses_d2r34_rules()`: only classic restarts the walk animation speed on equip |
| crates/d2-server-game/src/monster/merc_load.rs:754 | d2r34_rules | n/a | n/a | hireling item events | B | keep `!uses_d2r34_rules()`: D2R registers item event layers only for restricted jewels |

## Class counts

A: 2 (both switched). B: 7 (all kept). C: 15 (all kept). D: 1 (kept). Total 25.

## Notes

- Class A: `ai_special.rs` selects D2R-added AI table entries through `AiHost`. The lane added `AiHost::runs_d2r_added_content()` (default false, in `ai.rs`) and its live implementation in `live_ai.rs`, authorized by the wave lead. The two sites now call the new `added_ai_entry` helper, covered by `added_ai_entries_follow_the_data_profile` (Classic113cExtended and vanilla D2R data on, Legacy114d off).
- Class C: none were edited. Most of the 15 rows are null handle checks that the id-compare scan matched; none sits at or above id 357.
- No Class C row needs a D5 verdict: stock 1.13c id-keyed behavior is kept as is (D5 `fidelity-113c`).
