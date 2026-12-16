# Rule-gate audit: skill_bar.rs

Node `m2-21-bar`: the 24 `INDEX.tsv` rows of `skill_bar.rs`, with line numbers as in the index (before this lane's edits).

Classes: A = D2R-added content (skills 357-428, srvdo 153-171, srvst 64-70) now gated on `runs_d2r_added_content()`
(row form `runs_d2r_added_content() && row.uses_d2r_schema()`); B = D2R change to a vanilla mechanic, `uses_d2r34_rules()`
gate kept so it stays off under `Classic113cExtended`; C = hard-coded skill-id check, kept per D5 (`fidelity-113c`); D = slot
contract / data schema (none in this file).

| file:line | id | vanilla name | slot | class | verdict |
|---|---|---|---|---|---|
| skill_bar.rs:176 | 147, 215, 328 | Frenzy, MonFrenzy, BloodLordFrenzy | srvst 67, srvdo 9 | C | keep (D5 fidelity-113c): id list not edited; its only caller (1381) stays B-gated |
| skill_bar.rs:387 | srvdo 168, 170 | none (D2R-added) | srvdo 168, 170 | A | applied: `runs_d2r_added_content()` |
| skill_bar.rs:528 | srvst 68, srvdo 70 | Double Swing | srvst 68 | A | applied: `runs_added_skill(row)` |
| skill_bar.rs:553 | srvdo 168, 170 | none (D2R-added) | srvdo 168, 170 | A | applied: `runs_added_skill(row)` |
| skill_bar.rs:735 (d2r34_skill) | 151 | Whirlwind | srvdo 76 | B | kept: the spin start events stay D2R-only (`native_spin(row)` = srvdo 76 and `uses_d2r34_skill`) |
| skill_bar.rs:735 (skill_id_compare) | 151 | Whirlwind | srvdo 76 | C | applied (lane exception, bug 281): keyed on `srvdofunc == 76`, not the id |
| skill_bar.rs:745 | srvstop 1 | Whirlwind | srvdo 76 | B | kept: D2R stops the granted spin on equipment loss |
| skill_bar.rs:757 | srvstop 1 | Whirlwind | srvdo 76 | B | kept: D2R monster spin stop |
| skill_bar.rs:976 | srvdo 168 | none (D2R-added) | srvdo 168 | A | applied: `168 if runs_added_skill(row)` |
| skill_bar.rs:990 | srvdo 170 | none (D2R-added) | srvdo 170 | A | applied: `170 if runs_added_skill(row)` |
| skill_bar.rs:1013 | 19 | Impale | srvst 7 | B | kept: D2R's impact-range rework of the strike |
| skill_bar.rs:1030 (d2r34_rules) | 126 | Bash | srvst 32, srvdo 2 | B | kept: D2R keeps the target slot the queued hit saw |
| skill_bar.rs:1030 (skill_id_compare) | 126 | Bash | srvst 32, srvdo 2 | C | keep (D5 fidelity-113c): `skill_id == 126` not edited |
| skill_bar.rs:1184 | 133, 147 | Double Swing, Frenzy | srvdo 70, 9 | B | kept: D2R reads the saved target instead of re-tracking it |
| skill_bar.rs:1195 | 133, 147 | Double Swing, Frenzy | srvdo 70, 9 | B | kept: D2R picks the next victim by area search |
| skill_bar.rs:1381 | 147 | Frenzy | srvst 67, srvdo 9 | B | kept: native frenzy swing is D2R-only |
| skill_bar.rs:1493 | 140 | Double Throw | srvdo 74 | B | kept: D2R uses the main-hand weapon only |
| skill_bar.rs:1506 | 140 | Double Throw | srvdo 74 | B | kept: D2R launch path |
| skill_bar.rs:1531 | 150 | Grim Ward | srvdo 75 | B | kept: D2R uses the unit target |
| skill_bar.rs:1577 | 151 | Whirlwind | srvdo 76 | B | kept: D2R resolves the final strike window |
| skill_bar.rs:1590 (d2r34_skill) | 151 | Whirlwind | srvdo 76 | B | kept: D2R spin timing (`native_spin(row)`); classic rules fall to the 1.13c delay table |
| skill_bar.rs:1590 (skill_id_compare) | 151 | Whirlwind | srvdo 76 | C | applied (lane exception, bug 281): keyed on `srvdofunc == 76`, not the id |
| skill_bar.rs:1842 (d2r34_rules) | 143 | Leap Attack | srvdo 78 | B | kept: D2R follows a point, not the victim |
| skill_bar.rs:1842 (skill_id_compare) | 143 | Leap Attack | srvdo 78 | C | keep (D5 fidelity-113c): `skill_id == 143` not edited |

Summary (24 rows): A 5 applied (387, 528, 553, 976, 990), B 14 kept, C 3 kept (D5 fidelity-113c: 176, 1030, 1842) and 2 applied by the Whirlwind exception (735, 1590), D 0.
