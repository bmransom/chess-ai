"""Estimate brandobot's Elo from matches vs Stockfish at calibrated levels.

Stockfish's `UCI_LimitStrength` + `UCI_Elo` make it play at a target rating.
brandobot plays each opening twice against each level, once per color, because the
UHO book favors one side. One rating is then fitted to every game at once, with a
95% interval from resampling the pairs.

Stockfish calibrated `UCI_Elo` at longer time controls, so read the rating as a
ballpark and compare only runs with the same settings.

    .venv/bin/python scripts/calibrate_elo.py --levels 2600 2800 3000
"""

import argparse
import os
import random
import subprocess
import sys
import threading
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

import chess.engine

sys.path.insert(0, str(Path(__file__).resolve().parent))
from match_core import Adjudicator, load_openings, make_limit, play_pair  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
BRANDOBOT = [sys.executable, str(ROOT / "src" / "main.py")]
STOCKFISH = str(ROOT / "bin" / "stockfish")
SF_ELO_RANGE = (1320, 3190)
MAX_PLIES = 300
# The search range for the fitted rating. A fit at either end means every game was won
# or every game lost, so the levels do not bracket the engine.
FIT_RANGE = (0.0, 5000.0)
WHITE_POINTS = {"1-0": 1.0, "1/2-1/2": 0.5, "0-1": 0.0}


def expected_score(rating, level):
    return 1.0 / (1.0 + 10.0 ** ((level - rating) / 400.0))


def fit_elo(scores):
    """The rating whose expected total equals the actual total, over `(level, score)`
    pairs — the maximum-likelihood rating under the logistic model."""
    low, high = FIT_RANGE
    for _ in range(50):
        middle = (low + high) / 2.0
        if sum(expected_score(middle, level) - score for level, score in scores) > 0:
            high = middle
        else:
            low = middle
    return (low + high) / 2.0


def elo_interval(scores, samples=1000, seed=0):
    """A 95% bootstrap interval: refit after resampling the pairs within each level."""
    by_level = {}
    for level, score in scores:
        by_level.setdefault(level, []).append((level, score))
    rng = random.Random(seed)
    fits = sorted(
        fit_elo([pair for pairs in by_level.values() for pair in rng.choices(pairs, k=len(pairs))])
        for _ in range(samples)
    )
    return fits[int(0.025 * samples)], fits[int(0.975 * samples) - 1]


def bot_points(white_game, black_game):
    """brandobot's points in a pair: its White game, then its Black game."""
    return WHITE_POINTS[white_game.result], 1.0 - WHITE_POINTS[black_game.result]


def adjudicator():
    """Ends a game only when both engines agree it is hopeless. The bar is higher than in
    `sprt.py`: a strength-limited Stockfish can still throw a won game away."""
    return Adjudicator(resign_cp=1500, resign_plies=8)


def level(value):
    number = int(value)
    if not SF_ELO_RANGE[0] <= number <= SF_ELO_RANGE[1]:
        raise argparse.ArgumentTypeError(f"{number} is outside Stockfish's {SF_ELO_RANGE}")
    return number


def play_all(command, levels, openings, limit, workers):
    """Yield `(level, white points, black points)` for every level and opening. Each
    worker keeps one engine of each kind; levels are interleaved."""
    local = threading.local()
    engines = []

    def play_one(target, index):
        if not hasattr(local, "engines"):
            local.engines = tuple(
                chess.engine.SimpleEngine.popen_uci(argv, stderr=subprocess.DEVNULL)
                for argv in (command, [STOCKFISH])
            )
            engines.extend(local.engines)
        bot, stockfish = local.engines
        stockfish.configure({"UCI_LimitStrength": True, "UCI_Elo": target})
        pair = play_pair(
            bot,
            stockfish,
            openings[index],
            limit,
            MAX_PLIES,
            pair_index=(target, index),
            adjudicator_factory=adjudicator,
        )
        return target, *bot_points(*pair)

    with ThreadPoolExecutor(workers) as pool:
        try:
            games = [
                pool.submit(play_one, target, index)
                for index in range(len(openings))
                for target in levels
            ]
            for finished in as_completed(games):
                yield finished.result()
        finally:
            pool.shutdown(wait=True, cancel_futures=True)
            for engine in engines:
                engine.close()


def main():
    parser = argparse.ArgumentParser(description="Estimate brandobot's Elo vs Stockfish levels.")
    parser.add_argument("--net", default=str(ROOT / "nets" / "net.nnue"))
    parser.add_argument("--levels", type=level, nargs="+", default=[2600, 2800, 3000])
    parser.add_argument("--pairs", type=int, default=24, help="openings per level, two games each")
    parser.add_argument("--movetime", type=float, default=0.3, help="seconds per move")
    parser.add_argument("--threads", type=int, default=1, help="brandobot search threads")
    parser.add_argument(
        "--workers",
        type=int,
        default=max(1, (os.cpu_count() or 2) // 2),
        help="games at once; workers x threads should not exceed the cores",
    )
    parser.add_argument("--openings", type=Path, default=ROOT / "bench" / "uho_4060_v4.epd")
    parser.add_argument("--seed", type=int, default=0)
    args = parser.parse_args()

    command = BRANDOBOT + (["--net", args.net] if args.net else [])
    command += ["--threads", str(args.threads)]
    book = load_openings(args.openings)
    openings = random.Random(args.seed).sample(book, min(args.pairs, len(book)))
    limit = make_limit(args.movetime * 1000, None)

    points = {target: [] for target in args.levels}
    total = len(openings) * len(args.levels)
    for done, (target, *pair) in enumerate(
        play_all(command, args.levels, openings, limit, args.workers), 1
    ):
        points[target].append(pair)
        if done % 10 == 0 or done == total:
            print(f"{done}/{total} pairs", file=sys.stderr)

    for target in args.levels:
        games = [score for pair in points[target] for score in pair]
        print(
            f"vs Stockfish {target}: +{games.count(1.0)} ={games.count(0.5)} "
            f"-{games.count(0.0)}  ({100 * sum(games) / len(games):.0f}%)"
        )
    scores = [(target, sum(pair) / 2.0) for target in args.levels for pair in points[target]]
    total_points = sum(score for _, score in scores)
    if total_points in (0.0, float(len(scores))):
        print("no estimate: every game had the same winner; choose other --levels")
        return 1
    low, high = elo_interval(scores)
    print(
        f"Elo {fit_elo(scores):.0f} [{low:.0f}, {high:.0f}] at {args.movetime * 1000:.0f} ms "
        f"per move, {args.threads} thread(s), on Stockfish's UCI_Elo scale"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
