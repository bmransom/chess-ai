---
title: Search pruning — design
description: Null-move pruning before the move loop and late-move reductions inside it, in core/src/search.rs negamax, each measured by a time-control SPRT.
---

> **Status:** Done (2026-12-24) — tracked on the [board](../../ROADMAP.md).

# Search pruning — design

Null-move pruning and LMR live in `negamax` (`core/src/search.rs`) above the horizon;
[skipping losing exchanges](#skipping-losing-exchanges) prunes quiescence (`depth ≤ 0`). The current move loop recurses every move at `depth - 1` with no
reductions — that is the EBF ~3–6 we are fixing.

## Findings: the techniques need PVS underneath

A first cut implemented null-move and LMR directly on the plain-alpha-beta move
loop. Both reached greater depth but **regressed Elo** (null-move ≈ −107, LMR ≈ −127
at movetime 1000) and lost tactics (EPD 7/10 vs base 8/10). The cause is structural,
not tuning: in plain alpha-beta **every node carries a full window**, so the
reductions and the null-move fired in the *principal variation itself* and at the
root, corrupting the move actually played. A fixed-depth EPD confirmed it —
`LMR @ depth 8` solved fewer than `base @ depth 8` (its "depth" was unsound), while
`base` strengthened with real depth (8→9/10, depth 4→8).

LMR and null-move are designed to live **inside principal-variation search**
([CPW: PVS](https://www.chessprogramming.org/Principal_Variation_Search),
[CPW: LMR](https://www.chessprogramming.org/Late_Move_Reductions),
[CPW: Null Move Pruning](https://www.chessprogramming.org/Null_Move_Pruning)): PVS
gives the **PV / non-PV distinction** they require. So PVS is the substrate, added
first; the two techniques are then re-enabled **gated to non-PV nodes and never at
the root**.

## Principal-variation search (the substrate)

A node is a **PV node** when its window is open (`beta − alpha > 1`) and a **non-PV
node** when it is a null window (`beta − alpha == 1`). PVS searches the first
(best-ordered) move with the full window, then every later move with a null window
around `alpha` — a cheap "is this better than the current best?" probe — and
re-searches with the full window only when that probe raises `alpha` inside a PV
node.

```
for (i, mv) in moves {
    make(mv);
    let score = if i == 0 {
        -negamax(depth - 1, -beta, -alpha, ply + 1)        // first move: full-window PV
    } else {
        let r = lmr_reduction(...);                         // 0 unless late & quiet & non-PV & ...
        let mut s = -negamax(depth - 1 - r, -alpha - 1, -alpha, ply + 1);   // reduced scout
        if s > alpha && r > 0 {
            s = -negamax(depth - 1, -alpha - 1, -alpha, ply + 1);           // full-depth scout
        }
        if s > alpha && beta - alpha > 1 {
            s = -negamax(depth - 1, -beta, -alpha, ply + 1);                // PV re-search
        }
        s
    };
    unmake(mv);
    // ... alpha / best-move update unchanged ...
}
```

PVS, LMR, and null-move are on by default. Each sits behind an env toggle
(`BRANDO_PVS`, `BRANDO_LMR`, `BRANDO_NULL_MOVE`; `=0` disables it), so each can be
A/B'd against the build below it. LMR is inert without PVS. Two determinism tests
guard the single-threaded path: one records the default search, the other proves that
all toggles off still reproduces the original plain alpha-beta engine.

## Skipping losing exchanges

Quiescence searched every capture and check, including a queen taking a defended pawn.
Static exchange evaluation (`core/src/exchange.rs`) settles the recaptures on the target
square without playing a move; quiescence skips any move that loses material by it.

- In check nothing is skipped: there is no standing pat to fall back on.
- Quiescence now starts from the stand-pat score. Before, a side whose only capture was
  bad was scored as if forced to play it.
- Pins are ignored, as in most engines.
- `BRANDO_SEE=0` disables it.

Over 24 openings to depth 9 the tree shrank from 21.8M to 9.5M nodes. SPRT `[-10, +5]`
at 200 ms per move with the net, measured 2026-12-24:

| Match | Elo | Pairs | Verdict |
|---|---|---|---|
| Skip losing captures and checks vs the previous build | +81 [+43, +121] | 120 | accept-H1 |
| Skip losing captures and checks vs losing captures only | +99 [+58, +144] | 97 | accept-H1 |

Both estimates run high because the SPRT stopped early.

## Futility pruning

Within six plies of the horizon, a static evaluation far enough outside the window rarely
comes back inside it. Both forms apply only to non-PV nodes, out of check, with no mate
score in the window.

| Form | Condition | Effect |
|---|---|---|
| Reverse futility | `eval − 80 · depth ≥ beta` | Prune the node: return `beta` |
| Futility | `eval + 100 + 100 · depth ≤ alpha` | Skip quiet moves after the first; keep captures, promotions, and checks |

`BRANDO_REVERSE_FUTILITY=0` and `BRANDO_FUTILITY=0` disable them. SPRT `[-10, +5]` at
200 ms per move with the net, measured 2026-12-24:

| Match | Nodes to depth 11 | Elo | Pairs | Verdict |
|---|---|---|---|---|
| Reverse futility vs neither | 35.0M → 17.8M | +136 [+91, +185] | 74 | accept-H1 |
| Both vs reverse futility only | — | +15 [−4, +33] | 479 | accept-H1 |

Futility's interval includes zero: it is at most a small gain.

**Rejected: aspiration windows.** A ±25 window around the last iteration's score left the
tree the same size (35.0M → 35.3M nodes to depth 11), so no match was run.

## Null-move pruning

**Where.** After the TT probe and before move generation (~`search.rs:387`), at
nodes with `depth ≥ 3`.

**Idea.** Give the opponent a free move (we "pass"). If our position is still ≥
`beta` even after that gift, it is too good — the opponent has no real threat — so
we prune and return `beta`. A shallow, reduced search proves it cheaply.

```
if !is_pv && ply > 0 && depth >= 3 && !is_in_check && beta < MATE_THRESHOLD
        && has_non_pawn_material(board, board.side_to_move())
        && static_eval >= beta {
    let r = 2 + depth / 6;                       // reduction, grows with depth
    let undo = board.make_null_move();
    let (_, score) = self.negamax(board, depth - 1 - r, -beta, -beta + 1, ply + 1);
    board.unmake_null_move(undo);
    if -score >= beta { return (None, beta); }   // fail-high: prune
}
```

**Guards** (AC-1.1–1.3):
- `!is_pv && ply > 0` — never prune the principal variation or the root.
- `static_eval >= beta` — only try the pass when the position already looks good
  enough; otherwise a shallow null search can prune a real line.
- `!is_in_check` — a null move while in check is illegal.
- `has_non_pawn_material(side)` — the zugzwang guard: in king-and-pawn endings
  passing can be the *best* option, so the null-move assumption breaks. Computed
  from the side's bitboards (mirrors `eval.rs` material).
- `beta < MATE_THRESHOLD` — never manufacture a mate score from a pruned branch.

**Board dependency.** `Board::make_null_move() -> NullUndo` / `unmake_null_move`:
flip `side_to_move`, clear the en-passant square, and update the zobrist key for
both (the side-to-move key and the cleared EP file). No piece moves, so the **NNUE
accumulator is unchanged** — only the eval's perspective flips, which the existing
side-to-move handling already covers. A round-trip restores the board
bit-identically (AC-1.4), guarded by a unit test.

## Late-move reductions (LMR)

**Where.** Inside the move loop (~`search.rs:419`), per move, using the move's
index in the ordered list.

**Idea.** Move ordering puts the likely-best moves first. Later quiet moves are
unlikely to be best, so search them shallower first; only if one surprises us (it
raises `alpha`) do we pay for a full-depth re-search.

```
let gives_check = in_check(board);                       // after make_move
let quiet = !is_capture(board, mv) && !is_promotion(mv) && !gives_check;
let reduce = pvs && ply > 0 && depth >= 3 && index >= LMR_THRESHOLD && quiet
        && !is_in_check && Some(mv) != tt_move;
let r = if reduce { lmr_reduction(depth, index) } else { 0 };

let mut score = -self.negamax(board, depth - 1 - r, -alpha - 1, -alpha, ply + 1);
if r > 0 && -score > alpha {                             // reduced search beat alpha
    score = -self.negamax(board, depth - 1, -beta, -alpha, ply + 1);  // re-search full
}
```

- `LMR_THRESHOLD` — the first few moves (TT move, captures, killers) are never
  reduced; start at index `3`.
- `lmr_reduction(depth, index)` — the standard
  `0.75 + ln(depth)·ln(index)/2.25` curve, clamped so `depth - 1 - r ≥ 0`
  (AC-2.4).
- The reduced search uses a **null window** (`-alpha-1, -alpha`) — it only asks
  "is this move worth a full look?"; the full-depth re-search uses the real
  window (AC-2.2).
- `is_capture` / `is_promotion` read the move and target square; `gives_check` is
  `in_check` after `make_move` (AC-2.3).

## Measurement

Per the strength harness, each technique is A/B'd by a **time-control SPRT**
(`scripts/sprt.py --movetime`), null-move build vs base, then +LMR vs null-move —
retained only on a non-regressing verdict (AC-3.1). A depth-vs-time table
(AC-3.2) records the depth gained, and `scripts/epd_suite.py` guards tactics
(AC-3.3). These are search enhancements, not refactors, so the acceptance Scenario
is **updated** (the engine still answers `go` with a legal move and solves the
tactical set), not duplicated.

## Outcome

Measured 2026-12-24 with `BRANDO_*` toggles on one build. Each match is a
pentanomial SPRT, `[-10, +5]` Elo at α = β = 0.05: AC-3.1 asks for non-regression, so
the bounds sit around zero. Openings come from the UHO book, six games at a time.

| Candidate | Baseline | Evaluation | Time per move | Elo | Verdict |
|---|---|---|---|---|---|
| PVS | base | NNUE | 200 ms | −1.3 [−10.0, +7.4] | inconclusive, 1,500 pairs (LLR +0.92) |
| PVS + LMR | PVS | NNUE | 200 ms | +38 [+10, +67] | accept-H1, 191 pairs |
| PVS + LMR + null-move | PVS + LMR | NNUE | 200 ms | +36 [+9, +64] | accept-H1, 187 pairs |
| **All three** | base | NNUE | 1000 ms | **+185 [+132, +248]** | accept-H1, 42 pairs |
| **All three** | base | PeSTO | 500 ms | **+87 [+49, +127]** | accept-H1, 86 pairs |

- **All three are retained.** PVS alone did not reach a verdict. It stays because LMR
  and null-move depend on it and the full set wins with either evaluation.
- **The accepted estimates run high.** An SPRT that stops early overstates the gain;
  trust the direction more than the size.
- **Tactics hold** (AC-3.3): `bench/wac.epd` solves 9/10 at 1000 ms and 8/10 at
  200 ms, with and without pruning.
- **PVS is exact here:** the same best move as plain alpha-beta on 50 positions at
  depths 4, 5, and 6, for 14–20% fewer nodes.
- **Known limit:** both sides ignored game history, so repetition draws were common in
  every match. Re-measure once the search sees repetitions.

Depth reached with the NNUE evaluation, base → all three (AC-3.2):

| Position | 1500 ms | 3000 ms | 6000 ms |
|---|---|---|---|
| Middlegame | 6 → 9 | 7 → 10 | 7 → 12 |
| Tactical middlegame | 6 → 7 | 6 → 9 | 7 → 10 |
| Rook endgame | 9 → 14 | 10 → 16 | 11 → 18 |

## Naming and provenance

| Term | Definition | Provenance |
|---|---|---|
| Principal-variation search | Full window for the first move, null-window scouts for the rest, re-searching a scout that lands inside the window | CPW "Principal Variation Search" |
| Null-move pruning | Skipping a move to prove a position exceeds beta, pruning the subtree | CPW "Null Move Pruning" |
| Late-move reductions | Searching later, quiet moves at reduced depth, re-searching on a fail-high | CPW "Late Move Reductions" |
| Zugzwang guard | Disabling null-move pruning when the side has only king and pawns | CPW "Null Move Pruning § Zugzwang" |

## Risks

| Risk | Mitigation |
|---|---|
| Null-move blindness in zugzwang | The non-pawn-material guard; EPD solve-rate must not regress (AC-3.3). |
| LMR reduces a tactical move | Never reduce TT move, captures, promotions, or checks; the fail-high re-search recovers depth. |
| Tactical regression hidden by Elo noise | EPD suite is a separate, deterministic gate alongside the SPRT. |
| Null-move zobrist/EP bug | A make/unmake round-trip bit-identity test (AC-1.4). |
| Reduction underflows search depth | Clamp `depth - 1 - r ≥ 0` (AC-2.4); a unit test at `depth = 3`. |
