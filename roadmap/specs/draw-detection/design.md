---
title: Draw detection — design
description: How game history reaches the search, how repetition is counted, and what the change measured.
---

> **Status:** Done (2026-12-24) — tracked on the [board](../../ROADMAP.md).

# Draw detection — design

## Decisions

| Decision | Choice | Why |
|---|---|---|
| Where history lives | `Searcher.game_history` in `lib.rs`; Zobrist keys, cleared by a capture or pawn move | The seam already replays `moves`; earlier positions cannot recur after an irreversible move. |
| How it reaches the search | `with_game_history` seeds `position_history` | One list holds the game, then the search line; `root_index` separates them. |
| Repeat inside the search | One repeat is a draw | A line that recurs once can recur again; stopping there saves depth. |
| Repeat of a game position | Needs the full threefold count | One earlier occurrence is not yet a draw. |
| Transposition table | No cutoff at ply 0 or 1 | A stored value ignores this game's history and can hide a drawing reply. |
| Null move | `repetition_floor` stops the lookback | A pass is not a legal move, so a position before it cannot be repeated after it. |
| Insufficient material | `Board::has_insufficient_material` | At most one minor piece, or only bishops on one square color. |

The transposition table still mixes values from different histories deeper in the tree
(the graph-history interaction problem). Checking plies 0 and 1 afresh removes the case
that lost games: a stored winning score hiding an immediate draw.

## Known limit

`Board` keys en passant on every double pawn push, even when no capture is possible.
The first occurrence of such a position therefore has a different key and is not
counted, so the search can see that repetition one occurrence late.

## Naming and provenance

| Term | Definition | Provenance |
|---|---|---|
| Threefold repetition | The same position occurring three times, a draw | FIDE Laws 9.2; CPW "Repetitions" |
| Insufficient material | Neither side can give checkmate by any sequence of moves | FIDE Laws 5.2.2; CPW "Material" |

## Outcome

Old and new builds, both with search pruning on, over 32 UHO openings and 12 basic won
endgames at 100 ms per move:

| Measure | Before | After |
|---|---|---|
| Games drawn with one side more than two pawns ahead | 13 of 32 | 0 of 32 |
| Basic won endgames converted | 4 of 12 | 10 of 12 |
| Depth of a first search given 100 ms (rook against king) | 1 | 9 |
| Node rate | 890,114 nps | 889,360 nps |

Bishop and knight against king still does not convert with either evaluation.

**Match (2026-12-24): +81 Elo [+45, +120], accept-H1** after 122 pairs (LLR +2.98,
bounds `[-10, +5]`). Candidate and baseline differ only in this change; both use the
NNUE evaluation and search pruning, at 200 ms per move from the UHO book. The estimate
runs high because the SPRT stopped early.

The match counted a repetition only once a position had occurred three times. Results up
to and including search pruning ended a game as soon as the side to move *could* repeat,
which inflated draws. They are comparable with each other, not with this one or later
ones. `scripts/match_core.py` now applies the strict rule.
