# Rule-gate audit: residual (owner node m2-21-residual, lane m2-21-residual)

Scope: the 112 `INDEX.tsv` rows no other lane file covers: the 57 `m2-21-residual` rows (live.rs, live_world*.rs, character.rs, object_effects.rs, live/ and others) and the leftover rows of files the Wave 2 lanes did not own (can_use.rs, skills.rs, skill_pet.rs, summon.rs, skill_nec.rs, skill_demons.rs, mon_skill.rs, live_ai.rs, ai.rs, ai_act3.rs, colossal.rs, death_tail.rs, item_bridge.rs, item_events.rs, missile_extra.rs, missile_fns.rs, npc_merc.rs).
Lines are the `INDEX.tsv` baseline lines (8a46f42); the working tree has drifted in live.rs, live_world.rs, summon.rs, mon_skill.rs and item_events.rs.

Classes (D5 `fidelity-113c`): A = D2R-added content (skills 357-428, srvdo 153-171, srvst 64-70, Warlock, herald, colossal), gates on `runs_d2r_added_content()` (row form `runs_d2r_added_content() && row.uses_d2r_schema()`); B = D2R change to a vanilla mechanic, stays on `uses_d2r34_rules()`; C = stock 1.13c id-keyed check below 360, kept per D5 (`fidelity-113c`); D = slot-contract or data-schema check, follows `DataProfile`.

Totals: A 38, B 45, C 11, D 18.

| file:line | kind | id | vanilla name | slot | class | verdict |
| --- | --- | --- | --- | --- | --- | --- |
| character.rs:435 | skill_id_compare | 5 | Left Hand Swing | 5 | C | keep (D5 fidelity-113c): stock id kept |
| character.rs:5755 | skill_id_compare | 0 | Attack | 0 | C | keep (D5 fidelity-113c): stock id kept |
| character.rs:5966 | skill_id_compare | 0 | Attack | 0 | C | keep (D5 fidelity-113c): stock id kept |
| character.rs:5997 | skill_id_compare | 0 | Attack | 0 | C | keep (D5 fidelity-113c): stock id kept |
| character/live_world.rs:1124 | d2r34_rules | n/a | n/a | n/a | D | keep: mode-message framing is the D2R wire format (`uses_d2r_data()`), follows `DataProfile` |
| character/live_world.rs:1136 | d2r34_rules | n/a | n/a | n/a | D | keep: same wire-format check as 1124, follows `DataProfile` |
| character/live_world.rs:176 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic rules validate a point cast against the last accepted frame, D2R accepts it as sent |
| character/live_world.rs:2243 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: ordered object casts are the classic mechanic |
| character/live_world.rs:2299 | d2r34_rules | n/a | n/a | n/a | A | switched: `uses_d2r_data()` (same predicate as `runs_d2r_added_content()`), the terror zone calendar is D2R-added content |
| character/live_world.rs:2955 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, the colossal summit fight reset is D2R-added content |
| character/live_world.rs:3089 | d2r34_rules | n/a | n/a | n/a | D | keep: difficulty scaling event is a D2R wire message (`uses_d2r_data()`) |
| character/live_world.rs:3120 | d2r34_rules | n/a | n/a | n/a | D | keep: same wire message as 3089 |
| character/live_world.rs:4351 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic rules drain queued world skill uses at the end of the frame |
| character/live_world_npc.rs:424 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R ignores unidentified items at Larzuk and Anya |
| character/live_world_points.rs:296 | d2r34_skill | n/a | n/a | n/a | D | keep: item table schema check (`uses_d2r_schema()`), follows the data profile |
| character/live_world_points.rs:613 | skill_id_compare | n/a | n/a | n/a | D | keep: refund loop over the skill table with a granted-skill lookup, no skill id literal |
| character/party_automap.rs:324 | skill_id_compare | n/a | n/a | n/a | D | keep: `passivestate` column check, no skill id literal |
| monster/ai.rs:245 | d2r34_rules | n/a | n/a | n/a | B | keep: `AiHost::uses_d2r34_rules` default; the Class A sibling `runs_d2r_added_content` is already in the trait (m2-21-ai) |
| monster/ai_act3.rs:1242 | skill_id_compare | n/a | n/a | n/a | D | keep: `skill != 0` tests the handle returned by `GetSkillByIdAndOwner`, no skill id gate |
| monster/can_use.rs:149 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R per-skill cooldown layers, same recipe as skill_cast.rs:1329 |
| monster/can_use.rs:149 | d2r34_skill | n/a | n/a | n/a | B | keep: schema half of the row form, paired with the rules half above |
| monster/can_use.rs:180 | skill_id_compare | 0 | Attack | 0 | C | keep (D5 fidelity-113c): stock id kept |
| monster/can_use.rs:77 | d2r34_rules | 388-392 | n/a | 388-392 | A | switched: `runs_d2r_added_skill(&row)`, the warlock weapon check is D2R-added content |
| monster/colossal.rs:27 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, the colossal summit is D2R-added content |
| monster/death_tail.rs:414 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic ally-info body poll, D2R skips it |
| monster/item_bridge.rs:1207 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: item operation ordering and 1.x sound framing differ in D2R |
| monster/item_bridge.rs:1225 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: item operation ordering and 1.x sound framing differ in D2R |
| monster/item_bridge.rs:595 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: item operation ordering and 1.x sound framing differ in D2R |
| monster/item_bridge.rs:621 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: item operation ordering and 1.x sound framing differ in D2R |
| monster/item_bridge.rs:758 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: item operation ordering and 1.x sound framing differ in D2R |
| monster/item_events.rs:458 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R lets the damage packet override the after-kill divisor |
| monster/item_events.rs:81 | d2r34_rules | 386 | n/a | 386 | A | switched: `runs_d2r_added_content()`, Siphon after-kill stats |
| monster/item_events.rs:812 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, `colossal_cast` is D2R-added content |
| monster/item_events.rs:854 | skill_id_compare | 0 | Attack | 0 | C | keep (D5 fidelity-113c): stock id kept (INDEX line, the code has moved) |
| monster/item_events.rs:93 | d2r34_rules | 381 | n/a | 381 | A | switched: `runs_d2r_added_content()`, consumed Goatman Crushing Blow |
| monster/live.rs:2009 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, herald population is D2R-added content |
| monster/live.rs:2086 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic character loading queues the neutral update |
| monster/live.rs:2200 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic room transfer step |
| monster/live.rs:2505 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic ground pickup sync |
| monster/live.rs:2876 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic queues world skill uses |
| monster/live.rs:2891 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: same classic queue as 2876 |
| monster/live.rs:2898 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: same classic queue as 2876 |
| monster/live.rs:2900 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: same classic queue as 2876 |
| monster/live.rs:3378 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R silent room membership |
| monster/live.rs:3692 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R monster view assignment |
| monster/live.rs:4592 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R monster view of the player |
| monster/live.rs:5101 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, herald promotion is D2R-added content |
| monster/live.rs:5489 | d2r34_rules | 386 | n/a | 386 | A | switched: `runs_d2r_added_content()`, Siphon state expiry |
| monster/live.rs:5494 | d2r34_rules | 381 | n/a | 381 | A | switched: `runs_d2r_added_content()`, Consume state expiry |
| monster/live.rs:5497 | d2r34_rules | 405 | n/a | 405 | A | switched: `runs_d2r_added_content()`, Health Link state expiry |
| monster/live.rs:657 | d2r34_rules | n/a | n/a | n/a | D | keep: `Rules::uses_d2r_data` predicate definition |
| monster/live.rs:658 | d2r34_rules | n/a | n/a | n/a | D | keep: body of the `uses_d2r_data` definition |
| monster/live.rs:661 | d2r34_rules | n/a | n/a | n/a | B | keep: `Rules::uses_d2r34_rules` predicate definition; `runs_d2r_added_content` sits beside it |
| monster/live.rs:662 | d2r34_rules | n/a | n/a | n/a | B | keep: body of the `uses_d2r34_rules` definition |
| monster/live.rs:7161 | skill_id_compare | 0, 5 | Attack, Left Hand Swing | 0, 5 | C | keep (D5 fidelity-113c): stock id kept |
| monster/live.rs:7164 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R resolves the skill range from its row, `warlock_melee_skill` only adds D2R-added skills to that branch |
| monster/live.rs:7171 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R filters the target at startup only for Attack |
| monster/live.rs:7174 | skill_id_compare | 0, 2, 3 | Attack, Throw, Unsummon | 0, 2, 3 | C | keep (D5 fidelity-113c): stock id kept |
| monster/live.rs:7188 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic loc skills approach even within melee reach |
| monster/live.rs:7662 | d2r34_rules | n/a | n/a | n/a | D | keep: monster `no_prevent_monster_heal` class flag exists only in D2R data (`uses_d2r_data()`) |
| monster/live.rs:8038 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R state-based resist and immunity tables |
| monster/live.rs:8089 | d2r34_rules | 378 | n/a | 378 | A | switched: `runs_d2r_added_content()`, Blood Oath damage transfer |
| monster/live/herald.rs:117 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, herald kills are D2R-added content |
| monster/live/inactive.rs:142 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic room retirement queues direct packets to viewers |
| monster/live/inactive.rs:250 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, colossal participants are D2R-added content |
| monster/live/monster_status.rs:120 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: monster status views are a D2R client feature |
| monster/live_ai.rs:1235 | d2r34_rules | n/a | n/a | n/a | B | keep: `AiHost::uses_d2r34_rules` implementation; `runs_d2r_added_content` follows at 1238 (m2-21-ai) |
| monster/live_ai.rs:1236 | d2r34_rules | n/a | n/a | n/a | B | keep: body of the implementation above |
| monster/live_ai.rs:2336 | d2r34_skill | n/a | n/a | n/a | D | keep: `uses_d2r_schema()` bounds the calc column read, follows the data profile |
| monster/missile_extra.rs:233 | d2r34_rules | 401 | n/a | 401 | A | switched: `runs_d2r_added_content()`, Apocalypse impact (srvdo 163) |
| monster/missile_fns.rs:405 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content() && row.uses_d2r_schema()`, colossal axe bolt star (missile function 60) |
| monster/missile_fns.rs:405 | d2r34_skill | n/a | n/a | n/a | A | switched: schema half of the row form, paired with the rules half above |
| monster/mon_skill.rs:1458 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R Vine Attack sub-missiles (srvdo 130) fire at the target point |
| monster/mon_skill.rs:1565 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R corpse consumption target rules (srvdo 137) |
| monster/mon_skill.rs:1573 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic Rage aura state (srvdo 137) |
| monster/mon_skill.rs:297 | skill_id_compare | n/a | n/a | n/a | D | keep: monster skill list lookup, no skill id literal |
| monster/mon_skill.rs:3036 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, the colossal base is D2R-added content |
| monster/mon_skill.rs:315 | skill_id_compare | n/a | n/a | n/a | D | keep: monster skill list lookup, no skill id literal |
| monster/mon_skill.rs:317 | skill_id_compare | 0-5 | Attack, Kick, Throw, Unsummon, Left Hand Throw, Left Hand Swing | 0-5 | C | keep (D5 fidelity-113c): stock id kept |
| monster/mon_skill.rs:322 | skill_id_compare | 199 | Diablo prison | 199 | C | keep (D5 fidelity-113c): stock id kept |
| monster/mon_skill.rs:941 | d2r34_rules | 169 | n/a | 169 | A | switched: `runs_d2r_added_content() && row.uses_d2r_schema()`, srvdo 169 Ancients heal |
| monster/mon_skill.rs:941 | d2r34_skill | 169 | n/a | 169 | A | switched: schema half of the row form, paired with the rules half above |
| monster/mon_skill.rs:942 | d2r34_rules | 171 | n/a | 171 | A | switched: `runs_d2r_added_content() && row.uses_d2r_schema()`, srvdo 171 charged bolt disk |
| monster/mon_skill.rs:942 | d2r34_skill | 171 | n/a | 171 | A | switched: schema half of the row form, paired with the rules half above |
| monster/npc_merc.rs:366 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R mercenary item events follow the equipment sync |
| monster/skill_demons.rs:173 | skill_id_compare | 379, 381 | n/a | 379, 381 | A | kept: id compare inside the gated Warlock path |
| monster/skill_demons.rs:196 | skill_id_compare | 375 | n/a | 375 | A | kept: id compare inside the gated Warlock path |
| monster/skill_demons.rs:23 | skill_id_compare | 375, 378-381 | n/a | 375, 378-381 | A | kept: `requires_demon` roster of D2R-added Warlock skills; its callers in summon.rs are switched |
| monster/skill_nec.rs:654 | d2r34_rules | 373, 376, 377 | n/a | 373, 376, 377 | A | switched: `runs_d2r_added_content()`, Warlock minion registration |
| monster/skill_nec.rs:654 | skill_id_compare | 373, 376, 377 | n/a | 373, 376, 377 | A | kept: id list of the Warlock minions |
| monster/skill_pet.rs:14 | skill_id_compare | 405, 417, 419 | n/a | 405, 417, 419 | A | kept: id list of the D2R-added demon pet skills |
| monster/skill_pet.rs:141 | d2r34_skill | 405 | n/a | 405 | A | switched: `runs_d2r_added_skill(&row)`, Health Link expiry |
| monster/skill_pet.rs:26 | d2r34_rules | 417, 419, 405 | n/a | 417, 419, 405 | A | switched: `runs_d2r_added_content()`, active demon check |
| monster/skill_pet.rs:50 | d2r34_skill | 405, 417, 419 | n/a | 405, 417, 419 | A | switched: `runs_d2r_added_skill(row)`, pet action recheck |
| monster/skill_pet.rs:56 | skill_id_compare | 417, 419 | n/a | 417, 419 | A | kept: id compare inside the gated pet action |
| monster/skills.rs:107 | d2r34_skill | n/a | n/a | n/a | D | keep: `uses_d2r_schema()` selects the skill table schema, follows the data profile |
| monster/skills.rs:160 | d2r34_skill | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R synergy levels follow the owner current ranks |
| monster/skills.rs:283 | d2r34_skill | n/a | n/a | n/a | D | keep: `uses_d2r_schema()` selects the skill table schema, follows the data profile |
| monster/skills.rs:396 | d2r34_skill | n/a | n/a | n/a | D | keep: `uses_d2r_schema()` selects the skill table schema, follows the data profile |
| monster/skills.rs:410 | d2r34_skill | n/a | n/a | n/a | D | keep: `uses_d2r_schema()` selects the skill table schema, follows the data profile |
| monster/summon.rs:1493 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R native summon passives (sunder, mastery, pierce) |
| monster/summon.rs:1498 | skill_id_compare | 382 | n/a | 382 | A | kept: Bind id compare inside the B-gated passive copy |
| monster/summon.rs:1511 | skill_id_compare | 0 | none (no skill) | 0 | C | keep (D5 fidelity-113c): stock sentinel kept |
| monster/summon.rs:1780 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic town walk can be interrupted by an object cast |
| monster/summon.rs:1819 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic clears the item target before an object cast |
| monster/summon.rs:1822 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: D2R accepts an untargetable object |
| monster/summon.rs:2311 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic ammunition refill on telekinesis pickup |
| monster/summon.rs:2319 | d2r34_rules | n/a | n/a | n/a | B | keep `uses_d2r34_rules()`: classic inventory sound after telekinesis pickup |
| monster/summon.rs:835 | d2r34_rules | 375, 378-381 | n/a | 375, 378-381 | A | switched: `runs_d2r_added_content()`, demon commands grant no pet slots |
| monster/summon.rs:879 | d2r34_rules | 375, 378-381 | n/a | 375, 378-381 | A | switched: `runs_d2r_added_content()`, same demon command filter |
| world/object_effects.rs:1972 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, colossal altar reset |
| world/object_effects.rs:2029 | d2r34_rules | n/a | n/a | n/a | A | switched: `runs_d2r_added_content()`, colossal statue wake (objects 584-586) |

## Notes for fan-in

- The three `skill_pet.rs` gates and the `can_use.rs` warlock weapon check that `skill_cast.md` and `warlock.md` left open now follow `runs_d2r_added_content()`, so pet skills 405, 417 and 419 start under `Classic113cExtended`.
- `skill_bar.md`, `ass.md` and `combat.md` carry the D5 verdicts in place; no row is duplicated and no row is pending.
- Coverage is checked by `file:line` against `INDEX.tsv`: 396 of 396 rows appear in the nine audit files.
