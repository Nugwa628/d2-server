# Rule-gate audit: combat

Scope: the 35 `INDEX.tsv` rows of `combat.rs` (owner node `m2-21-combat`). `combat_tables.rs` and `defense.rs` have 0 rows.
Lines are the INDEX lines (94cdf4b); the only later shift is the death-penalty extraction (`4866` is now `4861`).

Classes: A = D2R-added content (skills 357-428, srvdo 153-171, srvst 64-70) gates on `runs_d2r_added_content()`
(row form `runs_d2r_added_content() && row.uses_d2r_schema()`); B = D2R change to a vanilla mechanic, stays on
`uses_d2r34_rules()`; C = hardcoded skill-id check below 360, kept per D5 (`fidelity-113c`), no behavior edit;
D = data-schema check, follows the data profile.

Totals: A 17 applied + 1 id-only, B 8 kept, C 6 kept (D5 fidelity-113c), D 3 kept.

| file:line | id | vanilla name | slot | class | verdict |
|---|---|---|---|---|---|
| combat.rs:1552 | - | mastery stat by EType | schema | D | kept: `uses_d2r_schema()` follows the data profile |
| combat.rs:2234 | 357-428 | - | D2R-added | A | applied |
| combat.rs:2258 | - | - | - | B | kept: inventory sound is a 1.x client path, off under D2R rules |
| combat.rs:2269 | - | - | - | B | kept |
| combat.rs:2277 | - | - | - | B | kept |
| combat.rs:2294 | - | - | - | B | kept |
| combat.rs:2614 | 0-5 | Attack, Kick, Throw, Unsummon, Left Hand Throw, Left Hand Swing | reused | C | keep (D5 fidelity-113c) |
| combat.rs:2664 | 406, 412, 413 | - | D2R-added | A | applied: next-hit map expiry follows the sites that fill it |
| combat.rs:2786 | 0 | Attack | reused | C | keep (D5 fidelity-113c) |
| combat.rs:2801 | 0, 2 | Attack, Throw | reused | C | keep (D5 fidelity-113c) |
| combat.rs:2809 | 0 | Attack | reused | C | keep (D5 fidelity-113c) |
| combat.rs:2816 | 2 | Throw | reused | C | keep (D5 fidelity-113c) |
| combat.rs:2840 | - | - | - | B | kept: monster skill-target filter is the 1.x behaviour |
| combat.rs:3311 | - | - | srvdo | A | applied: footprint of an added missile row (row form) |
| combat.rs:3320 | 357-428 | - | srvdo | A | applied |
| combat.rs:3333 | 357-428 | - | srvdo | A | applied |
| combat.rs:3454 | - | - | - | B | kept: skill-calc formula switch for D2R's changed vanilla formulas |
| combat.rs:3506 | - | - | srvdo | A | applied: same footprint helper as 3311 |
| combat.rs:3570 | 357-428 | - | srvdo | A | applied |
| combat.rs:3571 | 357-428 | - | srvdo | A | applied |
| combat.rs:3577 | 357-428 | - | srvdo | A | applied |
| combat.rs:3579 | 357-428 | - | srvdo | A | applied |
| combat.rs:3767 | 357-428 | - | srvdo | A | applied |
| combat.rs:3953 (d2r34_rules) | 406, 412-414 | - | D2R-added | A | applied (row form) |
| combat.rs:3953 (d2r34_skill) | 406, 412-414 | - | D2R-added | A | applied (row form) |
| combat.rs:3999 | 406, 412, 413 | - | D2R-added | A | applied |
| combat.rs:4020 | 406, 412, 413 | - | D2R-added | A | applied |
| combat.rs:409 | - | - | schema | D | kept: `MissileRow::uses_d2r_schema` definition |
| combat.rs:4182 | - | - | D2R-added | A | applied |
| combat.rs:4567 | 0 | Attack | reused | C | keep (D5 fidelity-113c) |
| combat.rs:4574 | - | - | - | B | kept: repeat-cast interruption is a D2R change |
| combat.rs:4866 | - | - | - | B | kept: idle-return marker cleanup is the 1.x order |
| combat.rs:544 | - | - | schema | D | kept: `SkillRow::uses_d2r_schema` definition |
| combat.rs:883 | - | - | D2R-added | A | applied through its callers (3311, 3506); parameter renamed |
| combat.rs:889 | 406, 412, 413 | - | D2R-added | A | id-only: callers 3999 and 4020 carry the gate, no edit |

## Classic 1.13c rules in this lane

- Block rate: `block_rate()` and `Ctx::player_block_rate()` equal the oracle for every row of `golden/block_rate.tsv`
  (590 rows: toblock x factor x dexterity x level x expansion, no-shield rows, the cap of 75, negative rates unfloored).
  No discrepancy; the running `rate / 3` lives in `hit.rs` and matches the oracle.
- Death penalty: `apply_death_exp_penalty` now calls `death_penalty::lose_experience`. The percent comes from
  DifficultyLevels (0 / 1 / 1 on this data profile). Vector: level 30, experience 421,500, span 407,000-436,000 loses 290 on
  Nightmare and Hell and nothing on Normal; a loss that would reach the level start leaves start + 1 and reports only the
  experience that was above the start. No discrepancy.
