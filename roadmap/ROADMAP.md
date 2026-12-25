---
title: Roadmap
description: The tracked kanban board — the single source of truth for cross-spec status.
---

<!-- foundry-seed: roadmap v2 -->

# Roadmap

## Board conventions

Run `scripts/board.sh` to render the board; `scripts/board.sh "Epic 0"` filters to one epic.

- A **card** is one table row: `Work | Status | Spec | Depends on`. Claim a card by
  adding `(@<owner>)` to its Work cell; never take a card another agent owns.
  Respect the Depends-on column.
- An **In progress** card names where its work lives: the branch, and the absolute
  worktree path when the work sits in a separate or out-of-repo worktree. A harness that
  resumes the card reads this to find existing work instead of guessing.
- A card's **status** is its column: `Backlog → Ready → In progress → Validating →
  Done` (+ `Superseded`, terminal). `Blocked` and the owner are flags, not columns.
- The dashboard groups cards by **epic**; the epic order is the priority order.
- **`Done` requires a recorded gate PASS** — the gate is the evaluator, not the
  author's assertion.
- The un-carded idea pool is `roadmap/BACKLOG.md`; an idea stays there until committed.

### Status taxonomy

Use these words in board tables and spec status headers.

| Status | Meaning |
|---|---|
| Done | Implemented and verified by a recorded gate PASS. |
| Validating | Code landed; the repo's canonical gate is running. |
| In progress | Partially implemented, being hardened, or recently landed with known follow-up. |
| Ready | Spec'd — `roadmap/specs/<feature>/` design and tasks approved, prerequisites met; claimable. |
| Planned | Accepted direction; not started, or scheduled behind prerequisites. |
| Backlog | Captured, not yet committed to build. |
| Blocked | Direction known; work waits on an external dependency or an earlier workstream. |
| Superseded | Preserved for history or rationale; no longer the forward plan. |

## Standing rules

**Naming.** `knowledge/glossary.md` is the vocabulary contract. Use `Done`, never "complete", for implementation state. Inline the most-violated glossary rules here as they emerge.
- The board wins over any per-feature spec.
- Every spec status header points here.

## Status Dashboard

### Epic 0 — Rust engine core (PyO3)

Port the move-picking core to a native Rust crate (`brandobot_core`, via PyO3 and
maturin) with hand-rolled bitboards; Python keeps only the UCI loop and Flask API
as thin wrappers. A faithful port — same evaluation and search — so strength comes
from native speed. Lands before iterative deepening, which then builds on the Rust
Searcher.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Crate scaffold + maturin + gate wiring (@branransom) | Done | [rust-engine-core](specs/rust-engine-core/design.md) | — |
| Bitboard Board + make/unmake + Zobrist (@branransom) | Done | [rust-engine-core](specs/rust-engine-core/design.md) | Crate scaffold + maturin + gate wiring |
| Move generation + perft suite (@branransom) | Done | [rust-engine-core](specs/rust-engine-core/design.md) | Bitboard Board + make/unmake + Zobrist |
| Evaluation, MoveSorter, TranspositionTable (@branransom) | Done | [rust-engine-core](specs/rust-engine-core/design.md) | Move generation + perft suite |
| Searcher (negamax + alpha-beta + quiescence + TT) (@branransom) | Done | [rust-engine-core](specs/rust-engine-core/design.md) | Evaluation, MoveSorter, TranspositionTable |
| UCI + Flask wrappers on `brandobot_core` (@branransom) | Done | [rust-engine-core](specs/rust-engine-core/design.md) | Searcher (negamax + alpha-beta + quiescence + TT) |
| Cutover: remove python-chess + docs (@branransom) | Done | [rust-engine-core](specs/rust-engine-core/design.md) | UCI + Flask wrappers on `brandobot_core` |

### Epic 1 — Iterative deepening with principal variation

Replace fixed-depth search with iterative deepening on the Rust Searcher: deepen
within a time budget, reuse the transposition table across depths, and report the
principal variation. Improves move quality and enables timed play on lichess.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Transposition-table reuse + mate-distance scoring (@branransom) | Done | [iterative-deepening](specs/iterative-deepening/design.md) | Rust engine core |
| Time budget (`SearchLimits`) (@branransom) | Done | [iterative-deepening](specs/iterative-deepening/design.md) | Transposition-table reuse + mate-distance scoring |
| Iterative-deepening loop + stop (@branransom) | Done | [iterative-deepening](specs/iterative-deepening/design.md) | Time budget (`SearchLimits`) |
| Principal variation (triangular PV-table) (@branransom) | Done | [iterative-deepening](specs/iterative-deepening/design.md) | Iterative-deepening loop + stop |
| Time-aware `search` seam (PyO3) (@branransom) | Done | [iterative-deepening](specs/iterative-deepening/design.md) | Principal variation (triangular PV-table) |
| UCI time controls (`go` + `info pv`) (@branransom) | Done | [iterative-deepening](specs/iterative-deepening/design.md) | Time-aware `search` seam (PyO3) |

### Epic 2 — Strength measurement

Turn engine changes into a measured strength delta: an EPD tactical suite that
reports a solve-rate and a self-play match that reports an Elo estimate, with
python-chess as the independent oracle. Verifies every future search and eval
change instead of guessing. The next step is to strengthen the self-play
decision rule so short, flat runs are not over-interpreted.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| EPD tactical suite (solve-rate) (@branransom) | Done | [strength-harness](specs/strength-harness/design.md) | Iterative deepening |
| Self-play match (Elo) (@branransom) | Done | [strength-harness](specs/strength-harness/design.md) | Iterative deepening |
| Gate self-test + docs (@branransom) | Done | [strength-harness](specs/strength-harness/design.md) | EPD tactical suite (solve-rate), Self-play match (Elo) |
| Fair-match harness + acceptance rule (@branransom) | Done | [fair-match-harness](specs/fair-match-harness/design.md) | Self-play match (Elo) |

### Epic 3 — Killer-move and history ordering

Order quiet moves with killer moves and the history heuristic so alpha-beta cuts
more and the search reaches greater depth in the same time. Ordering stays one
composed function; the gain is measured with the strength harness.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Killer moves (@branransom) | Done | [killers-history](specs/killers-history/design.md) | Iterative deepening |
| History heuristic (@branransom) | Done | [killers-history](specs/killers-history/design.md) | Killer moves |
| Measure (Elo) + docs (@branransom) | Done | [killers-history](specs/killers-history/design.md) | History heuristic, Strength measurement |

### Epic 4 — Evaluation

Replace material-plus-PST with a tapered evaluation on PeSTO's tuned tables, then
add mobility, king safety, and pawn structure. Retire the binary `is_endgame`
flag. The fair-match SPRT measured the full positional eval at **+26.5 Elo
[+6.9, +46.2]** over PeSTO-only ([report](specs/evaluation/fair-match-measurement.md)),
so the terms are kept; isolating each at strict bounds is impractical at this
engine's speed, so per-term retention stays unverified.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Tapered foundation (PeSTO) + retire `is_endgame` (@branransom) | Done | [evaluation](specs/evaluation/design.md) | Iterative deepening, Strength measurement |
| Mobility (@branransom) | Done | [evaluation](specs/evaluation/design.md) | Tapered foundation (PeSTO) + retire `is_endgame`, Fair-match harness + acceptance rule |
| King safety (@branransom) | Done | [evaluation](specs/evaluation/design.md) | Tapered foundation (PeSTO) + retire `is_endgame`, Fair-match harness + acceptance rule |
| Pawn structure (@branransom) | Done | [evaluation](specs/evaluation/design.md) | Tapered foundation (PeSTO) + retire `is_endgame`, Fair-match harness + acceptance rule |
| Docs + cumulative measurement (@branransom) | Done | [measurement](specs/evaluation/fair-match-measurement.md) | Mobility, King safety, Pawn structure |

### Epic 5 — NNUE evaluation

Add a learned static evaluation inside the existing alpha-beta search: borrow the
simplest viable modern architecture — a 768 perspective network
(`(768 → 256)×2 → 1`), trained on PyTorch (MPS) over self-play positions
labeled by a teacher engine (Stockfish eval — knowledge distillation),
integer-quantized, and updated incrementally on make/unmake. The net stays ours;
only the training label is borrowed, which rating lists accept. The new path sits
behind a flag; PeSTO stays as the fallback and the SPRT baseline. Supervised
distillation, not AlphaZero MCTS — the classical search is unchanged. The net
ships only on a fair-match SPRT pass over PeSTO. Teacher-labeling throughput, not
integration, is the dominant cost.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Borrow the architecture — net format, loader, full-refresh inference, flagged drop-in (@bmransom, `feat/nnue-eval`) | Done | [nnue-eval](specs/nnue-eval/design.md) | Evaluation, Iterative deepening |
| Training pipeline — Lichess eval data (HF parquet) → compact numpy, PyTorch/MPS train + export to .nnue (@bmransom, `feat/nnue-eval`) | Done | [nnue-eval](specs/nnue-eval/design.md) | Borrow the architecture, Self-play match (Elo) |
| Incremental accumulator — make/unmake deltas, refresh == incremental, node rate (@bmransom, `feat/nnue-eval`) | Done | [nnue-eval](specs/nnue-eval/design.md) | Borrow the architecture |
| Measure strength — SPRT vs the PeSTO build: net #3 +115 Elo [+91, +141], accept-H1 (@bmransom, `feat/nnue-eval`) | Done | [nnue-eval](specs/nnue-eval/design.md) | Training pipeline, Incremental accumulator, Fair-match harness + acceptance rule |
| Docs + glossary + board | Planned | [nnue-eval](specs/nnue-eval/design.md) | Measure strength |

### Epic 6 — Parallel search

Add Lazy SMP — N worker searches sharing one transposition table — so the engine
deepens within the same time budget. The single-threaded path stays the default
and bit-identical (the fair-match harness's deterministic basis); the parallel
speedup is measured at a time control. The TT backend is a monomorphized generic,
not a runtime strategy.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Generic TranspositionTable backend (@branransom) | Done | [parallel-search](specs/parallel-search/design.md) | Rust engine core |
| Lockless atomic table (@branransom) | Done | [parallel-search](specs/parallel-search/design.md) | Generic TranspositionTable backend |
| Lazy SMP coordinator (@branransom) | Done | [parallel-search](specs/parallel-search/design.md) | Lockless atomic table |
| Threads option + configurable Hash + seam guards (@branransom) | Done | [parallel-search](specs/parallel-search/design.md) | Lazy SMP coordinator |
| Measure (time-control SPRT) + docs: Threads=4 vs 1, +128 Elo [+87, +172] at 200 ms (@branransom) | Done | [parallel-search](specs/parallel-search/design.md) | Epic 7 (Done) |

### Epic 7 — Search pruning

Add null-move pruning and late-move reductions — the two selective-search
techniques the basic alpha-beta lacks — so the search reaches depth 12+ (from
depth 6) in the same time and plays materially stronger. This is the dominant
strength lever and the prerequisite that unblocks Epic 6: Lazy SMP measured ≤0
because the search is depth-starved. Each technique is gated by its own
time-control SPRT and kept only if it gains Elo.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Null-move pruning (+ `Board` null-move) (@branransom) | Done | [search-pruning](specs/search-pruning/design.md) | Rust engine core |
| Principal-variation search + late-move reductions (@branransom) | Done | [search-pruning](specs/search-pruning/design.md) | Null-move pruning |
| Measure + docs + re-baseline: +185 Elo [+132, +248] with the net, +87 [+49, +127] on PeSTO (@branransom) | Done | [search-pruning](specs/search-pruning/design.md) | Principal-variation search + late-move reductions |
| Skip losing exchanges in quiescence (static exchange evaluation): +81 Elo [+43, +121] at 200 ms (@branransom) | Done | [search-pruning](specs/search-pruning/design.md) | Measure + docs + re-baseline |
| Futility + reverse futility pruning: +136 Elo [+91, +185] and +15 [−4, +33] at 200 ms (@branransom) | Done | [search-pruning](specs/search-pruning/design.md) | Skip losing exchanges in quiescence |

### Epic 8 — Draw detection

Let the search see the draws it was blind to: repetition of the game's own positions,
stalemate at the horizon, and insufficient material. Without this the engine repeated
moves in won games. Found while researching endgame play.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Game history + repetition, dead draws, startup warm-up (@branransom) | Done | [draw-detection](specs/draw-detection/design.md) | Search pruning |
| Measure + docs: +81 Elo [+45, +120] (@branransom) | Done | [draw-detection](specs/draw-detection/design.md) | Game history + repetition, dead draws, startup warm-up |

### Epic 9 — Search speed

Raise the node rate without changing the search tree: decide legality and checks
without playing moves, update the accumulator only when a position is evaluated, and
order moves on demand.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Legality, checks, lazy accumulator, move picker: 2.6× node rate with the net, +218 Elo [+164, +283] at 200 ms (@branransom) | Done | [search-speed](specs/search-speed/design.md) | Draw detection |

### Epic 10 — Net retrain

The shipped net learned from mislabeled positions: about one label in five scored a move
other than the best. Fix the labels, filter the positions, then add output buckets and
width. Each net changes one thing and ships only if it beats the last.

| Work | Status | Spec | Depends on |
|---|---|---|---|
| Correct labels, with a control net (@branransom) | Planned | [net-retrain](specs/net-retrain/design.md) | NNUE evaluation |
| Filter positions a static evaluation cannot judge (@branransom) | Planned | [net-retrain](specs/net-retrain/design.md) | Correct labels, with a control net |
| Output buckets, then width 512 (@branransom) | Planned | [net-retrain](specs/net-retrain/design.md) | Filter positions a static evaluation cannot judge |
