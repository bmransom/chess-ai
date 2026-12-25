---
title: Net retrain — design
description: Fix the training labels, drop positions a static evaluation cannot judge, then add output buckets and width — one change per net, each kept only if it beats the last.
---

> **Status:** Planned (2026-12-25) — tracked on the [board](../../ROADMAP.md).

# Net retrain — design

The shipped net learned from mislabeled positions. Fix the labels first; they may be worth
more than a bigger network, and every later net depends on them.

## The label defect

The Lichess dataset stores one row per candidate line. A position analyzed with several
lines has several rows at the same depth, each scoring a different first move. Only the
best line's score is the position's value. `build_dataset.py` (`deepest`) and
`fetch_lichess_evals.py` (`deepest_per_position`) sort by depth and keep the last row, so
among equals they keep an arbitrary line.

Measured on 2,377 positions from 60 random pages of the dataset, applying the same rule to
each page:

| Finding | Share |
|---|---|
| Several lines at the deepest depth | 39% |
| Label is not the best line's score | 19%, by 121 cp on average |
| Label is off by more than 50 cp | 9% |
| Side to move is in check | 8% |
| In check, or the best move captures or promotes | 30% |

The errors lean one way: each scores a worse move than the best, against the side to move.
The page sample approximates a full shard, where the order of equal depths may differ.

## Nets

Each net changes one thing. All train on 100M positions for 20 epochs, the point where the
[data-size sweep](../nnue-eval/design.md#controlled-data-size-sweep) flattened.

| Net | Change from the previous net | Engine work |
|---|---|---|
| A | Keep the best line: highest score at the deepest depth for the side to move | None |
| B | Drop positions in check, or whose best move captures or promotes; quiescence resolves those | None |
| C | Eight output buckets chosen by piece count, so endings get their own output weights | Net format `BNN2`; `BNN1` still loads |
| D | Hidden width 512 | Width read from the file, or a second build |

Net A also retrains the pipeline from scratch, so train the current labels on the same
shards as a control. Comparing A with the control isolates the labels.

Clamp the output weights to ±127/64 in training from net A on. Nine of the shipped net's
output weights exceed that, which blocks a faster 16-bit output step in the engine.

**Width costs speed.** The net's arithmetic took 38% of search time at width 256. Net D has
to win at equal time, not at equal nodes.

## Gate

- `verify` in `train.py`: the engine and the float model agree within quantization error.
- SPRT `[-10, +5]` at 200 ms per move against the best net so far. Keep a net only if it
  accepts H1 **and** its 95% interval lies above zero.
- `calibrate_elo.py` on the final net, with the settings recorded in
  [validation](../../../knowledge/validation.md).

`nets/net.nnue` changes only when a net passes. The current net stays available as the
baseline.

## Cost

| Step | Time | Basis |
|---|---|---|
| Download 8 of 20 shards, 18 GB | Depends on the connection | 2.2 GB per shard |
| Build one 100M dataset, 13 GB | At least 7 min | Feature extraction at 250k positions/s; reading and filtering shards is extra and unmeasured |
| Train width 256, with or without buckets | About 25 min | 1.36M positions/s measured on this machine |
| Train width 512 | About 45 min | 0.76M positions/s |
| One match | 10–60 min | This engine's matches on 2026-12-24 |

Eight shards should yield about 110M positions after net B's filter: some 21M per shard,
less 30% and the shallow evaluations. Peak disk use is about 45 GB: the shards and two
datasets.

## Risks

| Risk | Mitigation |
|---|---|
| Dropping captures removes the positions that teach material values | Net B is its own step; the match decides |
| Rare buckets see too few positions | Report the count per bucket; merge sparse ones |
| A control net on new shards differs from the shipped net | Match the control against the shipped net too |

## Out of scope

- **Game results as a training target.** The dataset has none, and `train.py --blend`
  mixes in a constant 0.5, not a result. It needs self-play games: a later step.
- **King-indexed features.** A king move would force an accumulator refresh.
