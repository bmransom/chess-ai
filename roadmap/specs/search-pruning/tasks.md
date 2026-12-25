---
title: Search pruning — tasks
description: Waved plan — null-move pruning (with the Board null-move primitive), then late-move reductions, each measured by a time-control SPRT before the next.
---

> **Status:** Done (2026-12-24) — tracked on the [board](../../ROADMAP.md).

# Search pruning — tasks

Each wave builds on the last and is gated by its own SPRT — a technique that does
not gain Elo is reverted before the next wave starts. Quiescence and the
single-threaded entry shape are untouched.

## Wave 0 — Principal-variation search (the substrate)

The first cut of Waves 1–2 (committed `3e7cdfa`, `068c886`, now default-off)
regressed Elo because plain alpha-beta has no PV / non-PV distinction, so the
reductions fired in the principal variation and at the root. PVS supplies that
distinction and must land first.

- **0.1 PVS in the move loop.** Search the first move with the full window; later
  moves with a null window (`-alpha-1, -alpha`), re-searching with the full window
  only when the scout raises `alpha` in a PV node (`beta - alpha > 1`). Behind a
  `BRANDO_PVS` toggle. *Gate: at a fixed depth, PVS returns the same best move as
  plain alpha-beta on a position set (PVS is exact); perft and tactical tests green.*
- **0.2 Re-gate null-move and LMR to non-PV + non-root.** Null-move only when
  `beta - alpha == 1` and `ply > 0`; LMR reductions only on the null-window scouts
  of late quiet moves (never the first move, the root, or a PV re-search). *Gate: a
  fixed-depth EPD where `PVS+LMR @ depth d` solves no fewer than `base @ depth d`.*
- **0.3 Measure.** Time-control SPRTs: PVS vs base, then PVS+LMR vs PVS, then
  PVS+LMR+null vs PVS+LMR. *Gate: AC-3.1–3.3 — each gain recorded; EPD non-regressed;
  a stage is kept only if Elo does not regress.*
  **Measured (2026-12-24) — all three retained.** PVS alone is inconclusive (−1.3 Elo
  after 1,500 pairs); LMR and null-move each accept H1 on top of it, and the full set
  beats base with both evaluations. See the design's Outcome.

## Wave 1 — Null-move pruning

- **1.1 `Board` null-move primitive.** Add `make_null_move() -> NullUndo` and
  `unmake_null_move(undo)`: flip `side_to_move`, clear the en-passant square, and
  update the zobrist key for both. No piece state changes. *Gate: AC-1.4 — a
  make/unmake round-trip restores `side_to_move`, the EP square, and the zobrist
  key bit-identically (unit test).*
- **1.2 `has_non_pawn_material`.** A side has a knight, bishop, rook, or queen —
  read from the board bitboards. *Gate: a unit test on a king-and-pawn position
  (false) and a position with a minor piece (true).*
- **1.3 Null-move pruning in `negamax`.** Insert the guarded null-move search
  after the TT probe (depth ≥ 3, not in check, non-pawn material, `beta` below
  mate). *Gate: AC-1.1–1.3 — a unit test that a clearly-winning quiet position
  prunes; the mate-score and in-check guards hold; perft and tactical tests green.*
- **1.4 Measure.** Depth-vs-time profile + a time-control SPRT (null-move vs base).
  *Gate: AC-3.1–3.2 — the gain is recorded; retained only if Elo does not regress.*

## Wave 2 — Late-move reductions

- **2.1 Move classification.** `is_capture(board, mv)` and `is_promotion(mv)`
  helpers; detect `gives_check` via `in_check` after `make_move`. *Gate: unit
  tests on a capture, a promotion, and a checking move.*
- **2.2 LMR table.** `lmr_reduction(depth, index)` — a precomputed table seeded
  from `0.75 + ln(depth)·ln(index)/2.25`, clamped so the child depth stays ≥ 0.
  *Gate: AC-2.4 — a unit test that `depth = 3` never yields a negative child depth.*
- **2.3 LMR in the move loop.** Reduce late quiet moves (index ≥ `LMR_THRESHOLD`,
  depth ≥ 3, not in check, not the TT move) on a null window; re-search at full
  depth on a fail-high. *Gate: AC-2.1–2.3 — a unit test that a late quiet move is
  reduced and that a fail-high re-searches; perft and tactical tests green.*
- **2.4 Measure.** Depth-vs-time profile + a time-control SPRT (+LMR vs null-move).
  *Gate: AC-3.1–3.3 — the gain is recorded; EPD solve-rate non-regressed; retained
  only if Elo does not regress.*

## Wave 3 — Docs, scenario & board

- **3.1 Scenario & glossary.** Update the acceptance Scenario (the engine answers
  `go` with a legal move and solves the tactical set under pruning); add
  `null-move pruning`, `late-move reductions`, and `zugzwang guard` to
  `knowledge/glossary.md` with provenance. *Gate: `python3 scripts/knowledge.py
  check` clean.*
- **3.2 Re-baseline & board.** Re-record the single-threaded `(best_move,
  node_count)` determinism baseline (the search changed by design) and note it for
  the paused parallel-search work; move the Epic cards to Done. *Gate: recorded
  `scripts/check-fast.sh` PASS.*
