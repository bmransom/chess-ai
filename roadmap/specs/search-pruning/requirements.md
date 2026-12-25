---
title: Search pruning — requirements
description: Null-move pruning and late-move reductions so alpha-beta reaches materially greater depth in the same time budget, raising playing strength.
---

> **Status:** Done (2026-12-24) — tracked on the [board](../../ROADMAP.md).

# Search pruning — requirements

The Searcher is a basic alpha-beta with a transposition table, killer/history
ordering, and quiescence — but **none of the selective-search techniques** that
drive depth. It reaches only depth 6 at `movetime 1500` (effective branching
factor ~3–6), where a pruned search reaches depth 12–20 (EBF ~2). Two standard
techniques close most of that gap: **null-move pruning** and **late-move
reductions**. Greater depth is the dominant strength lever here — far larger than
the eval terms or parallelism measured to date — and it is the prerequisite that
lets Lazy SMP (paused, depth-starved) eventually pay off.

Each technique is gated behind its own time-control SPRT and retained only if it
gains Elo, per the repo's compose-and-A/B principle.

## Story 1 — Null-move pruning

As the maintainer, I want the search to skip a move and prove a position is "too
good" cheaply, so it prunes whole subtrees and reaches greater depth.

- AC-1.1 WHEN a node is neither the root nor in the principal variation, the side to move is not in check and has non-pawn material, `depth ≥ 3`, the static evaluation is at least `beta`, and `beta` is below the mate range, THE SYSTEM SHALL search a null move at reduced depth on a null window around `beta` and return a `beta` cutoff if that search fails high.
- AC-1.2 WHILE the side to move is in check OR has only king and pawns, THE SYSTEM SHALL NOT apply null-move pruning (legality and zugzwang guard).
- AC-1.3 THE SYSTEM SHALL NOT report a mate score that originates from a null-move cutoff.
- AC-1.4 WHEN a null move is made and unmade, THE SYSTEM SHALL restore the board (side to move, en-passant square, zobrist key) bit-identically.

## Story 2 — Late-move reductions (LMR)

As the maintainer, I want late, quiet moves searched shallower first, so the
search spends its depth on the moves most likely to be best.

- AC-2.1 WHEN searching a quiet move below the root, beyond the first `LMR_THRESHOLD` moves, at `depth ≥ 3` while not in check, THE SYSTEM SHALL search it first at a reduced depth.
- AC-2.2 WHEN a reduced search of a late move raises `alpha`, THE SYSTEM SHALL re-search that move at full depth before trusting its score.
- AC-2.3 THE SYSTEM SHALL NOT reduce the transposition-table move, captures, promotions, checking moves, or any move while the side to move is in check.
- AC-2.4 THE SYSTEM SHALL never let a reduction take the child depth below the quiescence entry (no negative search depth).

## Story 3 — Measured strength and depth

As the maintainer, I want each technique proven before it is kept, so the engine
only ships changes that gain Elo.

- AC-3.1 THE SYSTEM SHALL record a time-control SPRT for each technique against the immediately prior build; a technique is retained only if its Elo does not regress.
- AC-3.2 THE SYSTEM SHALL record a depth-versus-time profile (e.g. `movetime 1500/3000/6000`) before and after, showing the depth gained.
- AC-3.3 THE SYSTEM SHALL keep the tactical EPD solve-rate (`scripts/epd_suite.py`) non-regressed — pruning must not blind the search to tactics.

## Out of scope

Futility pruning, razoring, aspiration windows, SEE-based ordering, and search
extensions — each a separate later card once null-move and LMR land. The
single-threaded `(best_move, node_count)` determinism baseline used by the paused
parallel-search work is **expected to change** and will be re-recorded; it is not
a constraint on this feature.
