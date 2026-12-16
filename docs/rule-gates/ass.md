# Rule-gate audit: Assassin skills (`skill_ass.rs`, owner node m2-21-ass)

Every `INDEX.tsv` row owned by m2-21-ass (9 rows, baseline 8a46f42; 8 sites, since the pair at 563/564 is one expression) plus the one gate this lane adds.
Classes: A = D2R-added content (skills 357-428, srvdo 153-171, srvst 64-70); B = D2R vanilla balance or mechanic change that stays off under Classic113cExtended; C = classic hardcoded skill-id check `< 360` (pending D5); D = slot-contract or data-schema check.
Lines are the `INDEX.tsv` baseline lines; the lane's added import shifts every site below line 3 by one in the working tree.

| file:line | id | vanilla name | slot | class | verdict |
|---|---|---|---|---|---|
| crates/d2-server-game/src/monster/skill_ass.rs:241 | 254, 255, 259, 260, 265, 269, 270, 274, 275, 280 and left-hand swing | Tiger Strike, Dragon Talon, Fists of Fire, Dragon Claw, Cobra Strike, Claws of Thunder, Dragon Tail, Blades of Ice, Dragon Flight, Phoenix Strike, Attack | srvdo 34, 35, 42, 46, 50, 52 | B | keep `!uses_d2r34_rules()`: classic charge builders and finishers use the skill animation only off D2R 3.4 |
| crates/d2-server-game/src/monster/skill_ass.rs:311 | 255, 260, 270, 275 | Dragon Talon, Dragon Claw, Dragon Tail, Dragon Flight | srvdo 42, 46, 50, 52 | B | keep `uses_d2r34_skill`: only D2R skips the attack rating roll while charged |
| crates/d2-server-game/src/monster/skill_ass.rs:324 | 254, 255, 259, 260, 265, 269, 270, 274, 275, 280 | martial arts skills | srvdo 34, 35, 42, 46, 50, 52 | B | keep `!uses_d2r34_rules()`: classic players re-resolve the target at each marker |
| crates/d2-server-game/src/monster/skill_ass.rs:563 | 255, 260, 270, 275 | Dragon Talon, Dragon Claw, Dragon Tail, Dragon Flight | srvdo 42, 46, 50, 52 | B | keep `uses_d2r34_rules()`: charge cost per finisher is a D2R mechanic |
| crates/d2-server-game/src/monster/skill_ass.rs:564 | 255, 260, 270, 275 | Dragon Talon, Dragon Claw, Dragon Tail, Dragon Flight | prgchargesconsumed column | D | keep `uses_d2r_schema()`: guards a D2R-only column, follows the data profile |
| crates/d2-server-game/src/monster/skill_ass.rs:688 | 254, 259, 260, 265, 269, 274, 280 | Tiger Strike, Fists of Fire, Dragon Claw, Cobra Strike, Claws of Thunder, Blades of Ice, Phoenix Strike | srvst 23, 25 | B | keep `uses_d2r34_skill`: native start zeroes the strike counter, classic checks melee reach or a target |
| crates/d2-server-game/src/monster/skill_ass.rs:725 | 255 | Dragon Talon | srvst 24, calc1 | B | keep `uses_d2r34_skill`: native kicks release per hit, classic queues at start |
| crates/d2-server-game/src/monster/skill_ass.rs:818 | 254, 259, 260, 265, 269, 274, 280 | claw strikes | srvdo 34, 35, 46 | B | keep `uses_d2r34_skill`: native claws alternate by attack entry |
| crates/d2-server-game/src/monster/skill_ass.rs:1191 | 255 | Dragon Talon | srvdo 42 | B | keep `uses_d2r34_skill`: native talon releases charges on every kick |
| crates/d2-server-game/src/monster/skill_ass.rs:1648 (new) | 273 | Mind Blast | srvdo 51 | B | added `uses_d2r34_rules()`: D2R 3.4 evaluates calc2 for the conversion length; every classic ruleset, including Classic113cExtended, reads Param3 and rolls Param4 (bug #527) |

## Class counts

A: 0. B: 8 existing plus 1 new. C: 0 (`skill_ass.rs` holds no hardcoded skill-id check `< 360`, so nothing is `pending-D5`). D: 1.

## Notes

- Class A: no site in this file gates D2R-added skills; none was edited.
- Class C: none to log as `pending-D5`; `m2-21-residual` has nothing to apply here.
- Mind Blast chance and length draws keep their order: the chance roll on the caster's seed first, then one `draw_below(Param4)` only after a successful conversion.
- The charge release dispatch (`ass_srv_do`) handles srvprgfunc 36-41 and 143 only; function 51 reached through a charge slot logs an unsupported release and does not convert. Unchanged by this lane.
