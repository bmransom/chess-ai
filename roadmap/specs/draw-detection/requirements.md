---
title: Draw detection — requirements
description: The search sees draws by repetition, stalemate, and insufficient material, so the engine converts won games instead of repeating.
---

> **Status:** Done (2026-12-24) — tracked on the [board](../../ROADMAP.md).

# Draw detection — requirements

The search kept only its own line and forgot the game's earlier positions, so the
engine could not see a threefold repetition coming. In 32 games at 100 ms per move it
drew 13 by repetition while more than two pawns ahead.

## Story 1 — Repetition

As a player of the engine, I want it to see repetition, so it converts won games and
saves lost ones.

- AC-1.1 WHEN `position` carries `moves`, THE SYSTEM SHALL give the search every position since the last capture or pawn move.
- AC-1.2 WHEN a line repeats a position first reached inside the search, THE SYSTEM SHALL score it 0.
- AC-1.3 WHEN a line reaches a position that has already occurred twice, THE SYSTEM SHALL score it 0.
- AC-1.4 WHILE searching the root and the replies to it, THE SYSTEM SHALL NOT return a stored transposition-table value.
- AC-1.5 WHEN the root position is itself a draw, THE SYSTEM SHALL still search its moves and return the best one.
- AC-1.6 THE SYSTEM SHALL NOT match a position across a null move.

## Story 2 — Dead draws

As the maintainer, I want dead draws scored 0, so the search does not aim for them.

- AC-2.1 WHEN neither side has the material to give checkmate, THE SYSTEM SHALL score the position 0.
- AC-2.2 WHEN the side to move is stalemated, THE SYSTEM SHALL score the position 0 at every depth, quiescence included.

## Story 3 — First search

- AC-3.1 WHEN the engine starts, THE SYSTEM SHALL build its lookup tables before it answers a command, so the first search does not spend its clock on them.

## Out of scope

Damping the evaluation as the fifty-move clock rises, a mop-up term, output buckets,
and tablebases. Each is a separate later card.
