---
title: Draw detection — tasks
description: Waved plan — game history, dead draws, startup warm-up, then a match.
---

> **Status:** Done (2026-12-24) — tracked on the [board](../../ROADMAP.md).

# Draw detection — tasks

- **1.1 Game history.** Carry the game's Zobrist keys from `set_position` to the search,
  single-threaded and parallel. *Gate: AC-1.1 — the repetition Scenario passes.*
- **1.2 Repetition rule.** One repeat inside the search, two in the game; never across a
  null move; no stored cutoff at ply 0 or 1; the root always searches. *Gate:
  AC-1.2–1.6 — unit tests for the winning side, the losing side, and a drawn root.*
- **2.1 Dead draws.** Insufficient material and stalemate score 0 at every depth.
  *Gate: AC-2.1–2.2 — unit tests.*
- **3.1 Startup.** Build the lookup tables in `Searcher::new`. *Gate: AC-3.1 — the
  first-search Scenario passes.*
- **4.1 Measure.** An SPRT against the previous build, refereed by true threefold.
  *Gate: the result is recorded; the change stays only if Elo does not regress.*
