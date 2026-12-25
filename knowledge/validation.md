---
title: Validation
description: Every verification gate — command, what it catches, when it fires.
type: reference
---

<!-- foundry-seed: validation v1 -->

# Validation

A **gate** is a verification command whose recorded PASS is the evaluator for
done-ness — the gate decides, never the author's assertion.

Every gate fires from two triggers: `.githooks/pre-push` (fast feedback; bypass
once with `git push --no-verify`) and CI (the non-bypassable backstop) — the same
script both times.

## Gates

Add a row for every gate.

- Heavy gates (long benchmarks, full suites) stay manual; add a row with trigger "manual".

| Gate | Command | Catches | Trigger |
|---|---|---|---|
| Quick gate | `scripts/check-fast.sh` | lint, unit tests, doc frontmatter | pre-push + CI |
| EPD tactical suite | `scripts/epd_suite.py <suite>` | tactical-strength regressions (solve-rate) | manual |
| Self-play Elo | `scripts/selfplay.py` | a fixed-N Elo strength delta vs a baseline | manual |
| Fair-match SPRT | `scripts/sprt.py` | a bounded-error keep/drop verdict on an eval term | manual |
| Stockfish calibration | `scripts/calibrate_elo.py` | strength on Stockfish's `UCI_Elo` scale, against an engine other than our own | manual |

Match results up to and including search pruning (Epic 7) used a looser draw rule: a
game ended when the side to move *could* repeat a position a third time. `match_core.py`
now waits for the third occurrence. Do not compare Elo figures across that change.

**Calibration, 2026-12-24.** The same net, one thread, 300 ms per move, 24 opening pairs
per level. Self-play gains shrink against another engine, so prefer this figure when
stating strength. Stockfish calibrated its levels at longer time controls: compare runs
with the same settings, not with rating lists.

| Build | Levels | Elo |
|---|---|---|
| Before search pruning became the default (Epic 7) | 2200, 2500, 2800 | 2399 [2328, 2468] |
| `d7e4cc1` | 2600, 2800, 3000, 3190 | 2697 [2642, 2750] |
