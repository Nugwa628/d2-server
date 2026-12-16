# Rule gates: Warlock lane (m2-21-warlock)

Audit of the 32 `INDEX.tsv` rows owned by this lane. All Warlock skills are D2R-added content (class A),
so every rules gate here moved from `uses_d2r34_rules()` / `uses_d2r34_skill()` to `runs_d2r_added_content()`
(row form: `rules.runs_d2r_added_content() && row.uses_d2r_schema()`).

Contract (asserted by the tests of the touched modules):

| Profile | `uses_d2r34_rules()` | `runs_d2r_added_content()` |
| --- | --- | --- |
| D2R 3.4 vanilla | true | true |
| D2R 3.4 data with `Classic113cExtended` rules | false | true |
| Legacy 1.14d | false | false |

The skill ids are D2R-added, so there is no vanilla skill name (`n/a`). Slot is the Skills.txt row index (equal to the id).

| file:line | kind | id | vanilla name | slot | class | verdict |
| --- | --- | --- | --- | --- | --- | --- |
| skill_bind.rs:21 | skill_id_compare | 382 | n/a | 382 | A | kept (id compare inside an already gated path) |
| skill_bind.rs:125 | d2r34_rules | 382 | n/a | 382 | A | switched |
| skill_bind.rs:127 | d2r34_skill | 382 | n/a | 382 | A | kept (schema half of the row form, paired with :125) |
| skill_bind.rs:282 | d2r34_skill | 382 | n/a | 382 | A | switched |
| skill_blood_oath.rs:12 | d2r34_skill | 378 | n/a | 378 | A | switched |
| skill_blood_oath.rs:38 | d2r34_skill | 382 | n/a | 382 | D | kept (data-schema check only, no rules gate) |
| skill_hex.rs:18 | skill_id_compare | 385, 386, 389 | n/a | 385, 386, 389 | A | kept |
| skill_hex.rs:112 | skill_id_compare | 389 | n/a | 389 | A | kept |
| skill_sigil.rs:24 | skill_id_compare | 393, 396, 400 | n/a | 393, 396, 400 | A | kept |
| skill_sigil.rs:28 | skill_id_compare | 402 | n/a | 402 | A | kept |
| skill_sigil.rs:91 | skill_id_compare | 396 | n/a | 396 | A | kept |
| skill_sigil.rs:112 | skill_id_compare | 396 | n/a | 396 | A | kept |
| skill_sigil.rs:114 | skill_id_compare | 400 | n/a | 400 | A | kept |
| skill_sigil.rs:167 | skill_id_compare | 403 | n/a | 403 | A | kept |
| skill_warlock_weapon.rs:44 | skill_id_compare | 388 | n/a | 388 | A | kept |
| skill_warlock_weapon.rs:91 | d2r34_rules | 391, 392 | n/a | 391, 392 | A | switched |
| skill_warlock_weapon.rs:91 | skill_id_compare | 391, 392 | n/a | 391, 392 | A | kept |
| skill_warlock_weapon.rs:106 | skill_id_compare | 391 | n/a | 391 | A | kept |
| skill_warlock_weapon.rs:138 | skill_id_compare | 388, 390 | n/a | 388, 390 | A | kept |
| skill_warlock_weapon.rs:145 | skill_id_compare | 391 | n/a | 391 | A | kept |
| skill_warlock_weapon.rs:157 | skill_id_compare | 390 | n/a | 390 | A | kept |
| skill_warlock_weapon.rs:159 | skill_id_compare | 392 | n/a | 392 | A | kept |
| skill_warlock_weapon.rs:181 | skill_id_compare | 392 | n/a | 392 | A | kept |
| skill_warlock_weapon.rs:187 | skill_id_compare | 390 | n/a | 390 | A | kept |
| skill_warlock_weapon.rs:192 | skill_id_compare | 388 | n/a | 388 | A | kept |
| warlock_events.rs:22 | d2r34_rules | 373, 376, 377, 382 | n/a | 373, 376, 377, 382 | A | switched |
| warlock_events.rs:22 | skill_id_compare | 373, 376, 377, 382 | n/a | 373, 376, 377, 382 | A | kept |
| warlock_events.rs:29 | d2r34_rules | 379-382 | n/a | 379-382 | A | switched |
| warlock_events.rs:29 | skill_id_compare | 379-382 | n/a | 379-382 | A | kept |
| warlock_events.rs:67 | d2r34_rules | 373-382 (roster) | n/a | 373-382 | A | switched |
| warlock_events.rs:101 | skill_id_compare | 382 | n/a | 382 | A | kept |
| warlock_events.rs:126 | d2r34_rules | 373-382 (roster) | n/a | 373-382 | A | switched |

Totals: 32 rows, 8 switched, 24 kept. No class B or C site exists in this lane.

Not switched on purpose: the dispatch entries in `skill_cast.rs` (`dispatch_srvdofunc`, owner m2-21-cast) still
test `uses_d2r34_rules()` before routing Bind and the demon skills here, so under `Classic113cExtended` those casts
reach this lane only once that file follows the same recipe.
