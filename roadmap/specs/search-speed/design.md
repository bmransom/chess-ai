---
title: Search speed — design
description: Node-rate work that leaves the search tree bit-identical — legality and checks without playing moves, a lazy int16 accumulator, and a move picker.
---

> **Status:** Done (2026-12-24) — tracked on the [board](../../ROADMAP.md).

# Search speed — design

The search played and took back every pseudo-legal move up to three times per node: to
see whether any legal move exists, to generate the legal moves, and to find which give
check. Half the time went to that. This work removes it without changing the tree.

**Invariant.** For a fixed node budget, every step returns the same best move, score,
depth, node count, and principal variation as the build before it. Strength at equal
nodes is unchanged by construction; only the node rate moves.

## Decisions

| Step | Change | Guard |
|---|---|---|
| Build | `codegen-units = 1`, `lto = "fat"` | — |
| Mate and stalemate | `has_legal_move` stops at the first legal move | perft, determinism tests |
| Legality | `KingSafety`: pins and checkers once per position; only en passant and castling are played | agrees with playing the move at every node of a depth-3 walk; perft |
| Checks | `CheckDetector`: check squares and discoverers once per position; only promotions, en passant, and castling are played | the same walk |
| Accumulator | `int16` units on an `AccumulatorStack`; a move is applied only when its position is evaluated | equals a full refresh; a debug assertion at every evaluation |
| Output | `activated_dot` sums 16 lanes in `i32` | exact at its limits |
| Ordering | `MovePicker` finds the next-best move on demand | determinism tests |
| Quiescence | `generate_legal_to` leaves out quiet moves that cannot give check; `has_legal_move` generates one piece type at a time | equals filtering every legal move, at every node of the same walk |

**Overflow is rejected at load.** `Network::from_bytes` refuses a network whose
accumulator could leave `int16` for any 32 pieces, or whose output weights could
overflow a lane. Every net in `nets/` loads.

## Outcome

Measured 2026-12-24 on one thread: best of three runs over six positions at 250,000
nodes each.

| Cumulative step | PeSTO | NNUE |
|---|---|---|
| Baseline | 0.86M nps | 0.83M nps |
| Build settings | 0.89M | 0.87M |
| Early exit on the first legal move | 1.21M | 1.17M |
| Pins and checkers | 1.54M | 1.44M |
| Check detection | 1.90M | 1.68M |
| Lazy `int16` accumulator + lane-wise output | 1.88M | 1.87M |
| Move picker | **2.04M (2.4×)** | **2.18M (2.6×)** |

**Match: +218 Elo [+164, +283], accept-H1** after 72 pairs (LLR +2.98, bounds
`[-10, +5]`), against the build before this work, with the NNUE evaluation at 200 ms per
move. The estimate runs high because the SPRT stopped early, and a faster search gains
most at short time controls.

**Quiescence step**, measured the same way on the tree that skips losing exchanges:

| Step | PeSTO | NNUE |
|---|---|---|
| Before | 2.30M nps | 2.46M nps |
| Generate only captures and checks | **2.93M** | **3.00M** |

**Rejected: an evaluation cache.** A direct-mapped cache of 65,536 evaluations per search
hit 17–33% of the time and raised the node rate only 4%, too little to justify the state.

## Naming and provenance

| Term | Definition | Provenance |
|---|---|---|
| Pinned piece | A piece that shields its own king from a slider and may move only along that line | CPW "Pin" |
| Discovered check | A check given by a slider when another piece leaves its line | CPW "Discovered Check" |
| Move picker | Yields a node's moves best first, on demand | Stockfish `MovePicker` |
