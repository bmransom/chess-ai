//! Searcher — iterative deepening with alpha-beta pruning, quiescence, the
//! transposition table, mate-distance scoring, and a triangular principal
//! variation. Deepens one ply at a time within a time budget.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::board::Board;
use crate::chess_move::Move;
use crate::eval;
use crate::exchange::static_exchange;
use crate::movegen::has_legal_move;
use crate::movesort::{
    get_moves_to_dequiet, history_index, in_check, prioritize_legal_moves, OrderingContext,
    HISTORY_SIZE,
};
use crate::nnue::{AccumulatorStack, Network};
use crate::tt::{Flag, HashEntry, TranspositionTable};
use crate::types::Color;

/// A checkmate scores `MATE - ply`; any score within `MAX_PLY` of `MATE` is a mate.
const MATE: i32 = 99999;
const MAX_PLY: i32 = 1000;
const MATE_THRESHOLD: i32 = MATE - MAX_PLY;
/// Quiescence stops descending captures below this depth.
const QUIESCENCE_FLOOR: i32 = -5;
/// Poll the clock every this many nodes.
const STOP_CHECK_INTERVAL: u64 = 64;
/// Reserve this much wall-clock so the engine never flags.
const MOVE_OVERHEAD_MS: u64 = 50;
/// Sudden-death moves-to-go assumption.
const SUDDEN_DEATH_MOVES: u64 = 30;
/// Cap a move at this fraction of the remaining time (percent).
const MAX_BUDGET_PERCENT: u64 = 40;
/// PV table / ply array bound.
const MAX_SEARCH_PLY: usize = 128;
/// Clamp history scores to keep them bounded and ordering stable.
const HISTORY_MAX: i32 = 1 << 24;
/// The deepest node futility pruning applies to, in either direction.
const FUTILITY_MAX_DEPTH: i32 = 6;
/// How far above beta, per ply left, the static evaluation must be to prune a node.
const REVERSE_FUTILITY_MARGIN: i32 = 80;
/// How far below alpha the static evaluation must be to skip quiet moves: a base, plus
/// this much per ply left.
const FUTILITY_BASE: i32 = 100;
const FUTILITY_MARGIN: i32 = 100;
/// Per-helper depth-skip schedule (Stockfish `SkipSize`/`SkipPhase`, `search.cpp`):
/// helper `i` skips root depth `d` when `((d + SKIP_PHASE[j]) / SKIP_SIZE[j])` is odd,
/// `j = (i − 1) mod 20`, fanning the workers across plies (Wave 6 search diversity).
const SKIP_SIZE: [i32; 20] = [1, 1, 2, 2, 2, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4, 4];
const SKIP_PHASE: [i32; 20] = [0, 1, 0, 1, 2, 0, 1, 2, 3, 4, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9];

/// Late-move reductions: the first this-many moves (the TT move and captures lead
/// the order) keep full depth; later quiet moves may be reduced.
const LMR_THRESHOLD: usize = 3;

/// The depth reduction for a late quiet move — the standard log-log curve, clamped
/// to `[1, depth - 2]` so the reduced child never drops below depth 1 (AC-2.4).
fn lmr_reduction(depth: i32, move_index: usize) -> i32 {
    let r = (0.75 + (depth as f64).ln() * (move_index as f64).ln() / 2.25) as i32;
    r.clamp(1, (depth - 2).max(1))
}

/// Whether a search-pruning toggle is on: the default, unless its environment
/// variable is `0`. The toggles exist so a match can A/B one technique.
fn toggle_enabled(variable: &str) -> bool {
    std::env::var(variable).map_or(true, |value| value != "0")
}

/// The limits for one search. All times are milliseconds.
#[derive(Clone, Copy, Default)]
pub struct SearchLimits {
    pub max_depth: u32,
    pub move_time_ms: Option<u64>,
    pub white_time_ms: Option<u64>,
    pub black_time_ms: Option<u64>,
    pub white_increment_ms: u64,
    pub black_increment_ms: u64,
    pub moves_to_go: Option<u32>,
    /// Stop after this many searched nodes — a deterministic, equal-effort budget
    /// for fair-match measurement. Bounds the search exactly, independent of the clock.
    pub node_limit: Option<u64>,
}

/// The outcome of a search. `score` is internal (centipawns or a mate score);
/// the seam converts it to `score_centipawns` / `mate_in_moves`.
pub struct SearchResult {
    pub best_move: Option<Move>,
    pub score: i32,
    pub depth: i32,
    pub nodes: u64,
    pub elapsed_ms: u64,
    pub principal_variation: Vec<Move>,
}

/// A node in a captured decision tree (debug diagnostic).
pub struct TreeNode {
    pub mv: Move,
    pub value: i32,
    pub children: Vec<TreeNode>,
}

pub struct Searcher<'a, Tt: TranspositionTable> {
    transposition_table: &'a Tt,
    /// Zobrist keys of the game's earlier positions followed by the current search
    /// line, for repetition detection.
    position_history: Vec<u64>,
    /// Index of the search root in `position_history`; entries before it are the
    /// game's earlier positions.
    root_index: usize,
    /// Repetition lookback stops here: a null move is not a legal move, so no
    /// position before one can be repeated after it.
    repetition_floor: usize,
    /// History-heuristic scores, indexed `[side][from][to]` flattened.
    history: Vec<i32>,
    /// Two killer moves per ply.
    killers: Vec<[Option<Move>; 2]>,
    nodes: u64,
    deadline: Option<Instant>,
    node_limit: Option<u64>,
    stopped: bool,
    /// Set when running as a parallel worker: a stop flag shared with peer workers
    /// so they halt together when the budget expires. `None` single-threaded, which
    /// keeps `should_stop` — and the whole `Threads = 1` path — bit-identical.
    shared_stop: Option<&'a AtomicBool>,
    /// Worker index for depth staggering (Wave 6): 0 is the main worker (and the
    /// single-threaded path), which never skips a depth; helpers `> 0` follow the
    /// skip schedule so the workers search different plies.
    skip_index: usize,
    /// Triangular table: `pv_table[ply]` is the principal variation from `ply`.
    pv_table: Vec<Vec<Move>>,
    /// The NNUE network, when one is loaded; otherwise the hand-written
    /// evaluation is used. Selected once per search via [`Searcher::with_eval_net`].
    eval_net: Option<&'a Network>,
    /// The NNUE accumulators along the current line — started at the search root when
    /// a net is loaded, then pushed and popped around each make/unmake so leaf
    /// evaluation needs no full refresh.
    accumulators: Option<AccumulatorStack>,
    /// Whether null-move pruning is enabled. On by default; `BRANDO_NULL_MOVE=0`
    /// disables it so an SPRT can A/B it.
    null_move: bool,
    /// Whether late-move reductions are enabled. On by default; `BRANDO_LMR=0`
    /// disables them. They need `pvs` and are inert without it.
    lmr: bool,
    /// Whether principal-variation search is enabled — the substrate LMR and
    /// null-move need. On by default; `BRANDO_PVS=0` disables it. With all three
    /// off the move loop is plain full-window alpha-beta.
    pvs: bool,
    /// Whether quiescence skips moves that lose material by static exchange
    /// evaluation. On by default; `BRANDO_SEE=0` disables it.
    skip_losing_exchanges: bool,
    /// Whether a shallow node whose static evaluation clears beta by a margin is pruned.
    /// On by default; `BRANDO_REVERSE_FUTILITY=0` disables it.
    reverse_futility: bool,
    /// Whether a shallow node whose static evaluation trails alpha by a margin skips its
    /// quiet moves. On by default; `BRANDO_FUTILITY=0` disables it.
    futility: bool,
}

impl<'a, Tt: TranspositionTable> Searcher<'a, Tt> {
    pub fn new(transposition_table: &'a Tt) -> Searcher<'a, Tt> {
        Searcher::with_optional_stop(transposition_table, None)
    }

    /// A worker for the parallel coordinator: it shares `shared_stop` with its peers
    /// so they all halt together once one of them reaches the budget.
    fn new_worker(
        transposition_table: &'a Tt,
        shared_stop: &'a AtomicBool,
        skip_index: usize,
    ) -> Searcher<'a, Tt> {
        let mut searcher = Searcher::with_optional_stop(transposition_table, Some(shared_stop));
        searcher.skip_index = skip_index;
        searcher
    }

    /// Whether this worker skips iterative-deepening `depth` (Wave 6 staggering).
    /// Worker 0, the single-threaded path, and the mandatory first ply never skip,
    /// so every worker keeps a completed result and `Threads = 1` is bit-identical.
    fn should_skip(&self, depth: i32) -> bool {
        if self.skip_index == 0 || depth <= 1 {
            return false;
        }
        let j = (self.skip_index - 1) % SKIP_SIZE.len();
        ((depth + SKIP_PHASE[j]) / SKIP_SIZE[j]) % 2 == 1
    }

    fn with_optional_stop(
        transposition_table: &'a Tt,
        shared_stop: Option<&'a AtomicBool>,
    ) -> Searcher<'a, Tt> {
        crate::attacks::warm();
        Searcher {
            transposition_table,
            position_history: Vec::new(),
            root_index: 0,
            repetition_floor: 0,
            history: vec![0; HISTORY_SIZE],
            killers: vec![[None, None]; MAX_SEARCH_PLY],
            nodes: 0,
            deadline: None,
            node_limit: None,
            stopped: false,
            shared_stop,
            skip_index: 0,
            pv_table: vec![Vec::new(); MAX_SEARCH_PLY],
            eval_net: None,
            accumulators: None,
            null_move: toggle_enabled("BRANDO_NULL_MOVE"),
            lmr: toggle_enabled("BRANDO_LMR"),
            pvs: toggle_enabled("BRANDO_PVS"),
            skip_losing_exchanges: toggle_enabled("BRANDO_SEE"),
            reverse_futility: toggle_enabled("BRANDO_REVERSE_FUTILITY"),
            futility: toggle_enabled("BRANDO_FUTILITY"),
        }
    }

    /// Set every search-pruning toggle, overriding the environment.
    #[cfg(test)]
    fn with_pruning(mut self, enabled: bool) -> Searcher<'a, Tt> {
        self.null_move = enabled;
        self.lmr = enabled;
        self.pvs = enabled;
        self.skip_losing_exchanges = enabled;
        self.reverse_futility = enabled;
        self.futility = enabled;
        self
    }

    /// Evaluate leaf positions with `net` instead of the hand-written
    /// evaluation. `None` keeps the hand-written evaluation. Chains onto `new`.
    pub fn with_eval_net(mut self, net: Option<&'a Network>) -> Searcher<'a, Tt> {
        self.eval_net = net;
        self
    }

    /// Seed repetition detection with the Zobrist keys of the game's positions
    /// before the search root, oldest first. Chains onto `new`.
    pub fn with_game_history(mut self, game_history: &[u64]) -> Searcher<'a, Tt> {
        self.position_history = game_history.to_vec();
        self.root_index = game_history.len();
        self
    }

    /// The white-positive static evaluation: the NNUE network when one is
    /// loaded, else the hand-written evaluation. Both share the sign convention,
    /// so the search seam is identical for either.
    fn evaluate(&mut self, board: &Board) -> i32 {
        match self.eval_net {
            Some(net) => match &mut self.accumulators {
                Some(accumulators) => {
                    let accumulator = accumulators.current(net);
                    let score = net.evaluate_accumulator(accumulator, board.side_to_move());
                    debug_assert_eq!(
                        score,
                        net.evaluate(board),
                        "incremental accumulator diverged from a full refresh"
                    );
                    score
                }
                None => net.evaluate(board),
            },
            None => eval::evaluate(board),
        }
    }

    /// `evaluate` from the side to move's view: positive when it is better.
    fn evaluate_for_mover(&mut self, board: &Board) -> i32 {
        let score = self.evaluate(board);
        if board.side_to_move() == Color::White {
            score
        } else {
            -score
        }
    }

    /// Iteratively deepen within `limits` and return the best result. `now` is the
    /// search start; the clock is measured from it.
    pub fn search(
        &mut self,
        board: &mut Board,
        limits: &SearchLimits,
        now: Instant,
    ) -> SearchResult {
        self.deadline = compute_budget_ms(board.side_to_move(), limits)
            .map(|budget| now + Duration::from_millis(budget));
        self.node_limit = limits.node_limit;
        self.accumulators = self.eval_net.map(|net| AccumulatorStack::new(net, board));
        let max_depth = limits.max_depth.max(1) as i32;

        // Fallback so we always return a legal move, even if depth 1 is cut off.
        let mut result = SearchResult {
            best_move: prioritize_legal_moves(board, &OrderingContext::empty()).next(),
            score: 0,
            depth: 0,
            nodes: 0,
            elapsed_ms: 0,
            principal_variation: Vec::new(),
        };

        for depth in 1..=max_depth {
            if self.should_skip(depth) {
                continue; // a helper worker staggers onto other depths (Wave 6)
            }
            let (best_move, score) = self.negamax(board, depth, -MATE, MATE, 0);
            if self.stopped {
                break; // discard this incomplete iteration
            }
            if best_move.is_some() {
                result.best_move = best_move;
            }
            result.score = score;
            result.depth = depth;
            result.principal_variation = self.pv_table[0].clone();
            if is_mate_score(score) {
                break; // a forced mate is found; deeper search cannot improve it
            }
        }

        result.nodes = self.nodes;
        result.elapsed_ms = now.elapsed().as_millis() as u64;
        result
    }

    /// The best move searched to a fixed `depth`, no time limit. Used by the HTTP
    /// path and the tactical tests.
    pub fn best_move(&mut self, board: &mut Board, depth: i32) -> Option<Move> {
        self.accumulators = self.eval_net.map(|net| AccumulatorStack::new(net, board));
        let (best, _score) = self.negamax(board, depth, -MATE, MATE, 0);
        if best.is_some() {
            return best;
        }
        prioritize_legal_moves(board, &OrderingContext::empty()).next()
    }

    /// Capture a decision tree `tree_depth` plies deep — the debug diagnostic.
    pub fn capture_tree(
        &mut self,
        board: &mut Board,
        search_depth: i32,
        tree_depth: u32,
        ply: i32,
    ) -> Vec<TreeNode> {
        if tree_depth == 0 {
            return Vec::new();
        }
        let moves = prioritize_legal_moves(board, &self.ordering_context(ply));
        let mut nodes = Vec::new();
        for mv in moves {
            let undo = board.make_move(mv);
            let (_, child_score) = self.negamax(board, search_depth - 1, -MATE, MATE, ply + 1);
            let children = self.capture_tree(board, search_depth - 1, tree_depth - 1, ply + 1);
            board.unmake_move(mv, undo);
            nodes.push(TreeNode {
                mv,
                value: -child_score,
                children,
            });
        }
        nodes
    }

    fn should_stop(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        // A peer worker reached the budget and signalled; stop with them. `None`
        // single-threaded, so this branch is inert and the path stays bit-identical.
        if let Some(shared_stop) = self.shared_stop {
            if shared_stop.load(Ordering::Relaxed) {
                self.stopped = true;
                return true;
            }
        }
        // The node budget is checked every node (not batched), so even a tiny limit
        // binds exactly; the clock is polled in batches to amortize `Instant::now`.
        if let Some(limit) = self.node_limit {
            if self.nodes >= limit {
                self.stopped = true;
                return true;
            }
        }
        if self.nodes.is_multiple_of(STOP_CHECK_INTERVAL) {
            if let Some(deadline) = self.deadline {
                if Instant::now() >= deadline {
                    self.stopped = true;
                    // Signal peer workers so they stop at their next check.
                    if let Some(shared_stop) = self.shared_stop {
                        shared_stop.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
        self.stopped
    }

    fn negamax(
        &mut self,
        board: &mut Board,
        depth: i32,
        alpha: i32,
        beta: i32,
        ply: i32,
    ) -> (Option<Move>, i32) {
        let zobrist_key = board.zobrist();
        self.position_history.push(zobrist_key);
        let result = self.search_node(board, depth, alpha, beta, ply, zobrist_key);
        self.position_history.pop();
        result
    }

    fn search_node(
        &mut self,
        board: &mut Board,
        depth: i32,
        mut alpha: i32,
        mut beta: i32,
        ply: i32,
        zobrist_key: u64,
    ) -> (Option<Move>, i32) {
        self.nodes += 1;
        if self.should_stop() {
            return (None, 0);
        }
        if (ply as usize) < MAX_SEARCH_PLY {
            self.pv_table[ply as usize].clear();
        }

        let is_in_check = in_check(board);
        let has_legal_move = has_legal_move(board);

        if !has_legal_move && is_in_check {
            return (None, -(MATE - ply));
        }
        if !has_legal_move {
            return (None, 0); // stalemate
        }
        // The root never returns early on a draw: it must search its moves, because
        // the caller plays the one it returns.
        if ply > 0 && (board.has_insufficient_material() || self.is_draw(board, zobrist_key)) {
            return (None, 0);
        }

        let original_alpha = alpha;

        // A PV node has an open window; a null-window node (`beta - alpha == 1`) is
        // non-PV. LMR and null-move are restricted to non-PV nodes, where over-pruning
        // cannot corrupt the principal variation. Captured before the TT narrows it.
        let is_pv = beta - alpha > 1;

        let stored_entry = self.transposition_table.probe(zobrist_key);
        if let Some(stored) = stored_entry {
            // A stored value knows nothing of this game's history. Search the root and
            // the replies to it afresh, so that a reply that draws by repetition is
            // seen even when the table already holds a winning score.
            if ply > 1 && stored.depth >= depth {
                let value = value_from_tt(stored.value, ply);
                match stored.flag {
                    Flag::Exact => return (stored.best_move, value),
                    Flag::LowerBound => alpha = alpha.max(value),
                    Flag::UpperBound => beta = beta.min(value),
                }
                if alpha >= beta {
                    return (stored.best_move, value);
                }
            }
        }
        let tt_move = stored_entry.and_then(|entry| entry.best_move);

        // Futility pruning, in either direction, trusts the static evaluation near the
        // horizon: non-PV nodes only, out of check, with no mate in the window.
        let shallow = !is_pv
            && ply > 0
            && (1..=FUTILITY_MAX_DEPTH).contains(&depth)
            && !is_in_check
            && !is_mate_score(alpha)
            && !is_mate_score(beta);
        let static_eval = if shallow && (self.reverse_futility || self.futility) {
            Some(self.evaluate_for_mover(board))
        } else {
            None
        };

        // Reverse futility pruning: so far above beta that no shallow search is likely to
        // bring the score back down.
        if self.reverse_futility
            && static_eval.is_some_and(|eval| eval - REVERSE_FUTILITY_MARGIN * depth >= beta)
        {
            return (None, beta);
        }
        // Futility pruning: so far below alpha that a quiet move will not reach it.
        let skip_quiets = self.futility
            && static_eval
                .is_some_and(|eval| eval + FUTILITY_BASE + FUTILITY_MARGIN * depth <= alpha);

        // Null-move pruning: give the opponent a free move; if our position is still
        // at least `beta` after a reduced-depth search, it is too good to need a full
        // search — prune. Skipped in check (a null move would be illegal), in
        // king-and-pawn endings (zugzwang breaks the "a free move only helps"
        // assumption), and against a mate-range beta (no mate from a pruned branch).
        if self.null_move
            && !is_pv
            && ply > 0
            && depth >= 3
            && !is_in_check
            && beta < MATE_THRESHOLD
            && board.has_non_pawn_material(board.side_to_move())
        {
            // Only when the static eval already meets beta. The standard guard: if we
            // are not already winning, a shallow null search can falsely conclude we
            // are and prune a real line — the tactical blindness this avoids.
            let static_eval = static_eval.unwrap_or_else(|| self.evaluate_for_mover(board));
            if static_eval >= beta {
                let reduction = 2 + depth / 6;
                let undo = board.make_null_move();
                let floor =
                    std::mem::replace(&mut self.repetition_floor, self.position_history.len());
                let (_, null_score) =
                    self.negamax(board, depth - 1 - reduction, -beta, -beta + 1, ply + 1);
                self.repetition_floor = floor;
                board.unmake_null_move(undo);
                if self.stopped {
                    return (None, 0);
                }
                if -null_score >= beta {
                    return (None, beta);
                }
            }
        }

        let mut best_score = -MATE;
        let moves = if depth <= 0 {
            let stand_pat = self.evaluate_for_mover(board);
            if !is_in_check {
                if stand_pat >= beta {
                    return (None, beta);
                }
                alpha = alpha.max(stand_pat);
                best_score = stand_pat; // declining every capture is always an option
            }
            if depth < QUIESCENCE_FLOOR {
                return (None, stand_pat);
            }
            let captures_and_checks = get_moves_to_dequiet(board, &self.ordering_context(ply));
            if captures_and_checks.is_empty() {
                return (None, stand_pat);
            }
            captures_and_checks.first(tt_move)
        } else {
            prioritize_legal_moves(board, &self.ordering_context(ply)).first(tt_move)
        };

        let mut best_move: Option<Move> = None;
        for (move_index, mv) in moves.enumerate() {
            // A capture or check that loses material rarely beats standing pat. When in
            // check there is no standing pat, so every evasion is searched.
            if self.skip_losing_exchanges
                && depth <= 0
                && !is_in_check
                && static_exchange(board, mv) < 0
            {
                continue;
            }
            if let Some(accumulators) = &mut self.accumulators {
                accumulators.push(board, mv);
            }
            let undo = board.make_move(mv);
            if skip_quiets
                && move_index > 0
                && !mv.is_capture()
                && mv.promotion().is_none()
                && !in_check(board)
            {
                board.unmake_move(mv, undo);
                if let Some(accumulators) = &mut self.accumulators {
                    accumulators.pop();
                }
                continue;
            }
            // Late-move reductions: a late, quiet move is unlikely to be best, so
            // search its scout shallower. Never the first move, the root, a capture,
            // promotion, check, or the TT move — and only with PVS underneath, whose
            // re-search recovers any reduced move that beats alpha (what makes it sound).
            let reduction = if self.lmr
                && self.pvs
                && depth >= 3
                && ply > 0
                && move_index >= LMR_THRESHOLD
                && !is_in_check
                && !mv.is_capture()
                && mv.promotion().is_none()
                && Some(mv) != tt_move
                && !in_check(board)
            // the move is played: does it give check?
            {
                lmr_reduction(depth, move_index)
            } else {
                0
            };
            // PVS: the first move opens the window; later moves get a null-window scout
            // (reduced if eligible), re-searched at full depth on a fail-high, then with
            // the full window if it lands inside it (a new principal variation). With
            // PVS off every move uses the full window — plain alpha-beta, the base.
            let move_score = if self.pvs && depth > 0 && move_index > 0 {
                let mut score = -self
                    .negamax(board, depth - 1 - reduction, -alpha - 1, -alpha, ply + 1)
                    .1;
                if score > alpha && reduction > 0 {
                    score = -self
                        .negamax(board, depth - 1, -alpha - 1, -alpha, ply + 1)
                        .1;
                }
                if score > alpha && score < beta {
                    score = -self.negamax(board, depth - 1, -beta, -alpha, ply + 1).1;
                }
                score
            } else {
                -self.negamax(board, depth - 1, -beta, -alpha, ply + 1).1
            };
            board.unmake_move(mv, undo);
            if let Some(accumulators) = &mut self.accumulators {
                accumulators.pop();
            }
            if self.stopped {
                return (None, 0);
            }

            if depth <= 0 && move_score >= beta {
                return (best_move, beta);
            }
            if move_score > best_score {
                best_score = move_score;
                best_move = Some(mv);
                if depth > 0 {
                    self.update_pv(ply, mv);
                }
            }
            alpha = alpha.max(best_score);
            if alpha >= beta {
                if depth > 0 {
                    self.record_cutoff(board, mv, depth, ply);
                }
                break;
            }
        }

        let flag = if best_score <= original_alpha {
            Flag::UpperBound
        } else if best_score >= beta {
            Flag::LowerBound
        } else {
            Flag::Exact
        };
        self.transposition_table.replace(HashEntry {
            zobrist: zobrist_key,
            best_move,
            depth,
            value: value_to_tt(best_score, ply),
            flag,
            age: board.halfmove_clock(),
        });

        (best_move, best_score)
    }

    fn update_pv(&mut self, ply: i32, mv: Move) {
        let ply = ply as usize;
        if ply + 1 >= MAX_SEARCH_PLY {
            return;
        }
        let mut line = Vec::with_capacity(self.pv_table[ply + 1].len() + 1);
        line.push(mv);
        let child_line = self.pv_table[ply + 1].clone();
        line.extend(child_line);
        self.pv_table[ply] = line;
    }

    /// Whether the current position is drawn by the fifty-move rule or repetition.
    /// One repeat of a position reached inside the search is a draw: if the line
    /// can recur once it can recur again, and stopping there saves the depth. A
    /// position from the game itself needs the full threefold count.
    fn is_draw(&self, board: &Board, zobrist_key: u64) -> bool {
        if board.halfmove_clock() >= 100 {
            return true;
        }
        let current = self.position_history.len() - 1;
        // Only positions since the last capture or pawn move can recur.
        let oldest = current
            .saturating_sub(board.halfmove_clock() as usize)
            .max(self.repetition_floor);
        let mut game_repeats = 0;
        for index in (oldest..current).rev() {
            if self.position_history[index] != zobrist_key {
                continue;
            }
            if index > self.root_index {
                return true;
            }
            game_repeats += 1;
            if game_repeats == 2 {
                return true;
            }
        }
        false
    }

    fn ordering_context(&self, ply: i32) -> OrderingContext<'_> {
        let killers = self
            .killers
            .get(ply as usize)
            .copied()
            .unwrap_or([None, None]);
        OrderingContext {
            killers,
            history: &self.history,
        }
    }

    /// Credit a quiet move that caused a beta-cutoff: store it as a killer for the
    /// ply and bump its history score.
    fn record_cutoff(&mut self, board: &Board, mv: Move, depth: i32, ply: i32) {
        if mv.is_capture() || mv.promotion().is_some() {
            return;
        }
        if let Some(slot) = self.killers.get_mut(ply as usize) {
            if slot[0] != Some(mv) {
                slot[1] = slot[0];
                slot[0] = Some(mv);
            }
        }
        let index = history_index(board.side_to_move(), mv);
        self.history[index] = (self.history[index] + depth * depth).min(HISTORY_MAX);
    }
}

/// Lazy SMP: run `thread_count` independent searches that share one transposition
/// table and return thread 0's result. Each worker runs the unchanged
/// iterative-deepening loop on its own cloned `Board` and per-worker state; the
/// workers share only the table (by `&`), the deadline (each computes the same one
/// from `limits` and `now`), and a stop flag so they halt together. The reported
/// `nodes` is the workers' sum (UCI `info nodes`).
///
/// The table must be `Sync`, so only `LocklessTranspositionTable` reaches this
/// path; the single-threaded `ExclusiveTranspositionTable` is `!Sync` and cannot.
pub fn search_parallel<Tt: TranspositionTable + Sync>(
    board: &Board,
    limits: &SearchLimits,
    now: Instant,
    transposition_table: &Tt,
    thread_count: usize,
    eval_net: Option<&Network>,
    game_history: &[u64],
) -> SearchResult {
    let shared_stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..thread_count.max(1))
            .map(|index| {
                let mut worker_board = board.clone();
                let shared_stop = &shared_stop;
                scope.spawn(move || {
                    let mut searcher =
                        Searcher::new_worker(transposition_table, shared_stop, index)
                            .with_eval_net(eval_net)
                            .with_game_history(game_history);
                    searcher.search(&mut worker_board, limits, now)
                })
            })
            .collect();
        let results: Vec<SearchResult> = workers
            .into_iter()
            .map(|worker| worker.join().expect("a search worker panicked"))
            .collect();
        let total_nodes: u64 = results.iter().map(|result| result.nodes).sum();
        let mut result = select_result(results);
        result.nodes = total_nodes;
        result
    })
}

/// Pick the move the workers most agree on, weighted by each worker's depth and
/// score, and return the deepest worker proposing it (Stockfish best-thread
/// voting). A worker reporting a nearer mate carries the higher score, so it
/// outvotes a deeper non-mate; ties break toward greater depth.
fn select_result(results: Vec<SearchResult>) -> SearchResult {
    // A forced mate found by any worker is decisive — prefer the nearest. A helper
    // can find one sooner (it skips toward depth), so worker 0 may not have it yet.
    if let Some(index) = results
        .iter()
        .enumerate()
        .filter(|(_, worker)| worker.score >= MATE_THRESHOLD)
        .max_by_key(|(_, worker)| worker.score)
        .map(|(index, _)| index)
    {
        return results.into_iter().nth(index).expect("index is valid");
    }

    // Otherwise return worker 0: the only worker that searched every depth, so its
    // result is the highest quality. Thread voting was a net loss here — a staggered
    // helper reaches a higher depth NUMBER by skipping plies, but that result is
    // weaker than worker 0's, and voting kept selecting it. The helpers' value is in
    // enriching the shared TT (which worker 0 reads), not in handing over the move.
    results
        .into_iter()
        .next()
        .expect("thread_count is at least 1")
}

pub fn is_mate_score(score: i32) -> bool {
    score.abs() >= MATE_THRESHOLD
}

/// The number of moves to mate, signed (positive when the side to move gives
/// mate), or None when `score` is not a mate score. UCI `score mate` is in moves.
pub fn mate_in_moves(score: i32) -> Option<i32> {
    if score >= MATE_THRESHOLD {
        Some((MATE - score + 1) / 2)
    } else if score <= -MATE_THRESHOLD {
        Some(-((MATE + score + 1) / 2))
    } else {
        None
    }
}

/// Store mate scores relative to the node (add the distance to root), so a
/// transposed entry stays correct.
fn value_to_tt(value: i32, ply: i32) -> i32 {
    if value >= MATE_THRESHOLD {
        value + ply
    } else if value <= -MATE_THRESHOLD {
        value - ply
    } else {
        value
    }
}

/// Re-relativize a stored mate score to this node's distance from the root.
fn value_from_tt(value: i32, ply: i32) -> i32 {
    if value >= MATE_THRESHOLD {
        value - ply
    } else if value <= -MATE_THRESHOLD {
        value + ply
    } else {
        value
    }
}

/// The per-move time budget in milliseconds, or None for a depth-only search.
fn compute_budget_ms(side: Color, limits: &SearchLimits) -> Option<u64> {
    if let Some(move_time) = limits.move_time_ms {
        return Some(move_time.saturating_sub(MOVE_OVERHEAD_MS));
    }
    let (remaining, increment) = match side {
        Color::White => (limits.white_time_ms, limits.white_increment_ms),
        Color::Black => (limits.black_time_ms, limits.black_increment_ms),
    };
    let remaining = remaining?;
    let divisor = limits
        .moves_to_go
        .map(|moves| moves as u64)
        .unwrap_or(SUDDEN_DEATH_MOVES)
        .max(1);
    let budget = remaining / divisor + increment * 7 / 10;
    let cap = remaining * MAX_BUDGET_PERCENT / 100;
    Some(budget.min(cap).saturating_sub(MOVE_OVERHEAD_MS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movegen::generate_legal;
    use crate::tt::{ExclusiveTranspositionTable, LocklessTranspositionTable};

    fn searcher_for(fen: &str) -> (Board, ExclusiveTranspositionTable) {
        let board = Board::from_fen(fen).unwrap();
        let table = ExclusiveTranspositionTable::new();
        (board, table)
    }

    fn best(fen: &str, depth: i32) -> String {
        let (mut board, table) = searcher_for(fen);
        let mut searcher = Searcher::new(&table);
        searcher
            .best_move(&mut board, depth)
            .expect("a legal move exists")
            .to_uci()
    }

    fn run_search(fen: &str, limits: SearchLimits) -> SearchResult {
        let (mut board, table) = searcher_for(fen);
        let mut searcher = Searcher::new(&table);
        searcher.search(&mut board, &limits, Instant::now())
    }

    const STARTPOS: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
    const MIDGAME: &str = "r1bqk2r/pppp1ppp/2n2n2/2b1p3/2B1P3/3P1N2/PPP2PPP/RNBQK2R w KQkq - 0 1";
    const MATE_IN_ONE: &str = "6k1/5ppp/8/8/8/8/5PPP/R5K1 w - - 0 1";

    #[test]
    fn search_with_a_net_keeps_the_accumulator_consistent() {
        // With a net loaded the incrementally-maintained accumulator must track a
        // full refresh at every evaluated node — a debug_assert in `evaluate`
        // enforces it under debug builds — and the search must still return a
        // legal move. The castling position exercises the rook deltas in-tree.
        let net = crate::nnue::test_network();
        let castling = "r3k2r/pppqbppp/2npbn2/4p3/4P3/2NPBN2/PPPQBPPP/R3K2R w KQkq - 0 1";
        for fen in [STARTPOS, MIDGAME, castling] {
            let (mut board, table) = searcher_for(fen);
            let mv = Searcher::new(&table)
                .with_eval_net(Some(&net))
                .best_move(&mut board, 4)
                .expect("a legal move exists");
            assert!(
                generate_legal(&mut board).contains(&mv),
                "search returned an illegal move {} for {fen}",
                mv.to_uci()
            );
        }
    }

    // --- Wave 6: tactics preserved ---

    #[test]
    fn records_the_pesto_shift_in_the_threatened_mate_position() {
        // PeSTO moved this quiet choice f8f7 -> f5g6; the pawn-structure term
        // shifts it back to f8f7. A recorded quiet move, not a forced tactic.
        assert_eq!(
            best(
                "1r3rk1/p1p3pp/3bp3/1p1P1q2/P3pP2/2B1P2P/1P4Q1/4K1NR b K - 0 1",
                3
            ),
            "f8f7"
        );
    }

    #[test]
    fn moves_the_king_out_of_a_mating_net() {
        assert_eq!(
            best(
                "1r1qr3/pppbbQ1k/2n1p1p1/2PpP3/3P4/2P2N2/P1B2PP1/1RB1K3 b - - 0 1",
                3
            ),
            "h7h8"
        );
    }

    #[test]
    fn finds_the_mate_in_three() {
        assert_eq!(best("r5rk/5p1p/5R2/4B3/8/8/7P/7K w", 3), "f6a6");
    }

    #[test]
    fn declines_to_sacrifice_the_rook() {
        assert_ne!(
            best("2r3k1/6p1/5p1p/p2r4/3p4/6B1/PPP2PPP/R3R1K1 w - - 0 1", 3),
            "e1e8"
        );
    }

    // --- Wave 2: time budget ---

    #[test]
    fn budget_honors_movetime() {
        let limits = SearchLimits {
            move_time_ms: Some(1000),
            ..Default::default()
        };
        assert_eq!(compute_budget_ms(Color::White, &limits), Some(950));
    }

    #[test]
    fn budget_in_sudden_death_is_a_thirtieth_plus_increment() {
        let limits = SearchLimits {
            white_time_ms: Some(60_000),
            white_increment_ms: 1_000,
            ..Default::default()
        };
        // 60000/30 + 0.7*1000 - 50 = 2000 + 700 - 50.
        assert_eq!(compute_budget_ms(Color::White, &limits), Some(2_650));
    }

    #[test]
    fn budget_divides_by_moves_to_go() {
        let limits = SearchLimits {
            white_time_ms: Some(60_000),
            moves_to_go: Some(10),
            ..Default::default()
        };
        assert_eq!(compute_budget_ms(Color::White, &limits), Some(5_950));
    }

    #[test]
    fn budget_is_capped_at_forty_percent() {
        let limits = SearchLimits {
            white_time_ms: Some(1_000),
            moves_to_go: Some(1),
            ..Default::default()
        };
        // remaining/1 = 1000, capped to 400, minus 50.
        assert_eq!(compute_budget_ms(Color::White, &limits), Some(350));
    }

    #[test]
    fn budget_is_none_without_a_clock_or_movetime() {
        let limits = SearchLimits {
            max_depth: 4,
            ..Default::default()
        };
        assert_eq!(compute_budget_ms(Color::White, &limits), None);
    }

    // --- Wave 3: iterative deepening loop ---

    #[test]
    fn search_reaches_the_requested_depth() {
        let result = run_search(
            STARTPOS,
            SearchLimits {
                max_depth: 4,
                ..Default::default()
            },
        );
        assert_eq!(result.depth, 4);
        assert!(result.best_move.is_some());
    }

    #[test]
    fn a_tiny_budget_still_returns_a_move() {
        let result = run_search(
            MIDGAME,
            SearchLimits {
                max_depth: 64,
                move_time_ms: Some(1),
                ..Default::default()
            },
        );
        assert!(result.best_move.is_some());
    }

    #[test]
    fn a_movetime_search_stays_within_a_sane_bound() {
        let result = run_search(
            MIDGAME,
            SearchLimits {
                max_depth: 64,
                move_time_ms: Some(200),
                ..Default::default()
            },
        );
        assert!(result.best_move.is_some());
        assert!(result.elapsed_ms < 2_000, "elapsed {}", result.elapsed_ms);
    }

    // --- Fair-match Wave 1: node-limited search ---

    #[test]
    fn node_limit_binds_the_search() {
        let result = run_search(
            STARTPOS,
            SearchLimits {
                max_depth: 64,
                node_limit: Some(50_000),
                ..Default::default()
            },
        );
        assert!(result.best_move.is_some());
        // The budget binds (not the depth-64 default) and binds tightly: the
        // search stops at the node that reaches the limit, plus a small unwind.
        assert!(result.nodes >= 50_000, "nodes {}", result.nodes);
        assert!(result.nodes < 60_000, "nodes {}", result.nodes);
    }

    #[test]
    fn node_limit_search_is_deterministic() {
        let limits = SearchLimits {
            max_depth: 64,
            node_limit: Some(20_000),
            ..Default::default()
        };
        let first = run_search(MIDGAME, limits);
        let second = run_search(MIDGAME, limits);
        assert_eq!(first.best_move, second.best_move);
        assert_eq!(first.nodes, second.nodes);
    }

    #[test]
    fn a_tiny_node_budget_still_returns_a_move() {
        let result = run_search(
            MIDGAME,
            SearchLimits {
                max_depth: 64,
                node_limit: Some(1),
                ..Default::default()
            },
        );
        assert!(result.best_move.is_some());
    }

    // --- Wave 4: principal variation ---

    #[test]
    fn pv_first_move_is_the_best_move() {
        let result = run_search(
            STARTPOS,
            SearchLimits {
                max_depth: 4,
                ..Default::default()
            },
        );
        assert_eq!(
            result.principal_variation.first().copied(),
            result.best_move
        );
    }

    #[test]
    fn pv_is_a_legal_sequence() {
        let result = run_search(
            MIDGAME,
            SearchLimits {
                max_depth: 4,
                ..Default::default()
            },
        );
        let mut board = Board::from_fen(MIDGAME).unwrap();
        for mv in &result.principal_variation {
            let legal = generate_legal(&mut board);
            assert!(legal.contains(mv), "{} not legal", mv.to_uci());
            board.make_move(*mv);
        }
    }

    // --- Wave 1.2: mate-distance scoring ---

    #[test]
    fn mate_score_survives_a_tt_round_trip() {
        let root_relative = MATE - 5;
        let stored = value_to_tt(root_relative, 3);
        assert_eq!(value_from_tt(stored, 3), root_relative);
    }

    #[test]
    fn a_faster_mate_scores_higher() {
        let mate_in_one = run_search(
            MATE_IN_ONE,
            SearchLimits {
                max_depth: 4,
                ..Default::default()
            },
        );
        let mate_in_three = run_search(
            "r5rk/5p1p/5R2/4B3/8/8/7P/7K w",
            SearchLimits {
                max_depth: 4,
                ..Default::default()
            },
        );
        assert!(is_mate_score(mate_in_one.score));
        assert!(is_mate_score(mate_in_three.score));
        assert!(mate_in_one.score > mate_in_three.score);
        assert_eq!(mate_in_moves(mate_in_one.score), Some(1));
        assert_eq!(mate_in_moves(mate_in_three.score), Some(3));
    }

    // --- Wave 1.1: transposition-table reuse ---

    #[test]
    fn a_warm_table_reduces_nodes() {
        fn nodes(fen: &str, depth: i32, warm: bool) -> u64 {
            let (mut board, table) = searcher_for(fen);
            if warm {
                let mut warmup = Searcher::new(&table);
                warmup.best_move(&mut board, depth - 1);
            }
            let mut searcher = Searcher::new(&table);
            searcher.best_move(&mut board, depth);
            searcher.nodes
        }
        let cold = nodes(MIDGAME, 5, false);
        let warm = nodes(MIDGAME, 5, true);
        assert!(warm < cold, "warm {warm} should be < cold {cold}");
    }

    // --- Epic 3: killers and history ---

    #[test]
    fn killers_and_history_update_on_a_quiet_cutoff() {
        let mut board = Board::from_fen("4k3/8/8/8/8/8/8/R3K3 w - - 0 1").unwrap();
        let table = ExclusiveTranspositionTable::new();
        let mut searcher = Searcher::new(&table);

        // AC-3.1: a new Searcher starts empty.
        assert!(searcher.killers.iter().all(|slot| *slot == [None, None]));
        assert!(searcher.history.iter().all(|&score| score == 0));

        let quiets: Vec<Move> = generate_legal(&mut board)
            .into_iter()
            .filter(|mv| !mv.is_capture() && mv.promotion().is_none())
            .collect();
        let (first, second) = (quiets[0], quiets[1]);

        // AC-1.1, AC-2.1: a quiet cutoff stores a killer and adds depth².
        searcher.record_cutoff(&board, first, 4, 0);
        assert_eq!(searcher.killers[0][0], Some(first));
        assert_eq!(
            searcher.history[history_index(board.side_to_move(), first)],
            16
        );

        // AC-1.4: a distinct killer shifts into the first slot.
        searcher.record_cutoff(&board, second, 3, 0);
        assert_eq!(searcher.killers[0], [Some(second), Some(first)]);

        // AC-1.3: recording the same killer leaves the slots unchanged.
        searcher.record_cutoff(&board, second, 2, 0);
        assert_eq!(searcher.killers[0], [Some(second), Some(first)]);
    }

    #[test]
    fn history_accumulates_across_iterations() {
        // AC-3.2: the table fills as iterative deepening runs.
        let mut board = Board::from_fen(MIDGAME).unwrap();
        let table = ExclusiveTranspositionTable::new();
        let mut searcher = Searcher::new(&table);
        searcher.search(
            &mut board,
            &SearchLimits {
                max_depth: 5,
                ..Default::default()
            },
            Instant::now(),
        );
        assert!(searcher.history.iter().any(|&score| score > 0));
    }

    // --- Parallel search Wave 1: the Threads=1 determinism basis (AC-2.2) ---

    /// A node-limited search over a fixed position set. Node counts are pure
    /// logic (not timing), so the `(best_move, nodes)` pairs are reproducible
    /// across machines — the basis a `Threads=1` engine must match bit-for-bit.
    const DETERMINISM_POSITIONS: [&str; 6] = [
        STARTPOS,
        MIDGAME,
        "1r3rk1/p1p3pp/3bp3/1p1P1q2/P3pP2/2B1P2P/1P4Q1/4K1NR b K - 0 1",
        "1r1qr3/pppbbQ1k/2n1p1p1/2PpP3/3P4/2P2N2/P1B2PP1/1RB1K3 b - - 0 1",
        "2r3k1/6p1/5p1p/p2r4/3p4/6B1/PPP2PPP/R3R1K1 w - - 0 1",
        "r5rk/5p1p/5R2/4B3/8/8/7P/7K w",
    ];

    fn determinism_baseline(pruning: bool) -> Vec<(String, u64)> {
        DETERMINISM_POSITIONS
            .iter()
            .map(|fen| {
                let (mut board, table) = searcher_for(fen);
                let limits = SearchLimits {
                    max_depth: 64,
                    node_limit: Some(20_000),
                    ..Default::default()
                };
                let result = Searcher::new(&table).with_pruning(pruning).search(
                    &mut board,
                    &limits,
                    Instant::now(),
                );
                (
                    result.best_move.map(|mv| mv.to_uci()).unwrap_or_default(),
                    result.nodes,
                )
            })
            .collect()
    }

    fn assert_baseline(pruning: bool, expected: &[(&str, u64)]) {
        let expected: Vec<(String, u64)> = expected
            .iter()
            .map(|(mv, nodes)| (mv.to_string(), *nodes))
            .collect();
        assert_eq!(determinism_baseline(pruning), expected);
    }

    #[test]
    fn threads_one_search_is_bit_identical() {
        // Recorded when futility pruning, in both directions, became the default. Any change to the
        // search tree shows up here and must be re-recorded.
        assert_baseline(
            true,
            &[
                ("g1f3", 20_002), // PVS re-searches count nodes past the stop
                ("e1g1", 20_001),
                ("f8f7", 20_000),
                ("h7h8", 438),
                ("a1c1", 20_001),
                ("f6a6", 135),
            ],
        );
    }

    #[test]
    fn pruning_off_is_the_plain_alpha_beta_engine() {
        // Captured on the single-`&mut TranspositionTable` engine before the
        // generic-TT refactor and before pruning. With the toggles off the search
        // must still reproduce it, so an A/B baseline is the engine it claims to be.
        // Draw detection later moved one count (h7h8, from 2,650) and no best move.
        assert_baseline(
            false,
            &[
                ("b1c3", 20_000),
                ("b1c3", 20_000),
                ("f8f7", 20_000),
                ("h7h8", 2_630),
                ("a1c1", 20_000),
                ("f6a6", 190),
            ],
        );
    }

    // --- Parallel search Wave 3: the Lazy SMP coordinator ---

    fn parallel_depth_four(fen: &str, threads: usize) -> SearchResult {
        let table = LocklessTranspositionTable::new();
        let board = Board::from_fen(fen).unwrap();
        let limits = SearchLimits {
            max_depth: 4,
            ..Default::default()
        };
        search_parallel(&board, &limits, Instant::now(), &table, threads, None, &[])
    }

    #[test]
    fn parallel_search_returns_thread_zero_legal_move() {
        // AC-1.1, AC-1.2: workers share one table; thread 0's move (and its PV head)
        // come back, and the move is legal in the root position.
        let result = parallel_depth_four(MIDGAME, 4);
        let best = result.best_move.expect("a legal move");
        let mut board = Board::from_fen(MIDGAME).unwrap();
        assert!(generate_legal(&mut board).contains(&best));
        assert_eq!(result.principal_variation.first().copied(), Some(best));
    }

    #[test]
    fn parallel_search_stops_within_the_budget() {
        // AC-1.3: the shared deadline halts every worker and the coordinator returns
        // a completed iteration's move promptly.
        let table = LocklessTranspositionTable::new();
        let board = Board::from_fen(MIDGAME).unwrap();
        let limits = SearchLimits {
            max_depth: 64,
            move_time_ms: Some(200),
            ..Default::default()
        };
        let result = search_parallel(&board, &limits, Instant::now(), &table, 4, None, &[]);
        assert!(result.best_move.is_some());
        assert!(result.elapsed_ms < 2_000, "elapsed {}", result.elapsed_ms);
    }

    #[test]
    fn parallel_search_finds_the_forced_mate() {
        // Correctness through the shared table: thread 0 still proves the mate.
        let result = parallel_depth_four("r5rk/5p1p/5R2/4B3/8/8/7P/7K w", 4);
        assert!(is_mate_score(result.score), "score {}", result.score);
    }

    #[test]
    fn parallel_search_sums_worker_nodes() {
        // AC-5.2: the reported `nodes` is the workers' sum, so four workers report at
        // least as many nodes as a single-threaded search of the same position.
        let parallel = parallel_depth_four(MIDGAME, 4);
        let single = run_search(
            MIDGAME,
            SearchLimits {
                max_depth: 4,
                ..Default::default()
            },
        );
        assert!(
            parallel.nodes >= single.nodes,
            "parallel {} single {}",
            parallel.nodes,
            single.nodes
        );
    }

    // --- Parallel search Wave 6: depth staggering + thread voting ---

    #[test]
    fn staggering_keeps_the_main_worker_complete_and_skips_helper_depths() {
        // AC-7.1–7.2: worker 0 never skips; a helper skips some depths but never the
        // first ply, so every worker keeps a completed result.
        let table = ExclusiveTranspositionTable::new();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let main = Searcher::new_worker(&table, &stop, 0);
        let helper = Searcher::new_worker(&table, &stop, 3);
        for depth in 1..=12 {
            assert!(!main.should_skip(depth), "the main worker never skips");
        }
        assert!(!helper.should_skip(1), "no worker skips the first ply");
        assert!(
            (2..=12).any(|depth| helper.should_skip(depth)),
            "a helper must skip some depth to diversify"
        );
    }

    fn result(best_move: Option<Move>, score: i32, depth: i32) -> SearchResult {
        SearchResult {
            best_move,
            score,
            depth,
            nodes: 0,
            elapsed_ms: 0,
            principal_variation: Vec::new(),
        }
    }

    #[test]
    fn select_returns_worker_zero_not_a_leapfrogged_helper() {
        // AC-7.3: worker 0 (index 0) searched every depth; a helper reached a higher
        // depth NUMBER by skipping plies but its result is weaker — return worker 0.
        let winner = select_result(vec![
            result(Some(Move(10)), 30, 6), // worker 0: solid depth 6
            result(Some(Move(20)), 80, 8), // a leapfrogged helper: flimsy depth 8
        ]);
        assert_eq!(winner.best_move, Some(Move(10)));
    }

    #[test]
    fn select_prefers_a_mate_from_any_worker() {
        // AC-7.4: a forced mate found by any worker is decisive, over worker 0's
        // non-mate (a helper can reach it sooner by skipping toward depth).
        let winner = select_result(vec![
            result(Some(Move(10)), 30, 6),
            result(Some(Move(20)), MATE - 5, 8),
        ]);
        assert_eq!(winner.best_move, Some(Move(20)));
    }

    // --- Draw detection ---

    /// White is a rook up; the halfmove clock leaves room for a ten-ply history.
    const ROOK_UP: &str = "8/8/8/4k3/8/4K3/8/3R4 w - - 10 20";

    fn search_with_history(fen: &str, history: &[u64], depth: u32) -> SearchResult {
        let (mut board, table) = searcher_for(fen);
        let limits = SearchLimits {
            max_depth: depth,
            ..Default::default()
        };
        Searcher::new(&table)
            .with_game_history(history)
            .search(&mut board, &limits, Instant::now())
    }

    /// A ten-position game history in which `key` has already occurred twice.
    fn seen_twice(key: u64) -> Vec<u64> {
        let mut history: Vec<u64> = (1..=10).collect();
        history[3] = key;
        history[7] = key;
        history
    }

    fn key_after(fen: &str, mv: Move) -> u64 {
        let mut board = Board::from_fen(fen).unwrap();
        board.make_move(mv);
        board.zobrist()
    }

    #[test]
    fn the_winning_side_avoids_a_threefold_repetition() {
        let natural = search_with_history(ROOK_UP, &[], 4).best_move.unwrap();
        let history = seen_twice(key_after(ROOK_UP, natural));
        let result = search_with_history(ROOK_UP, &history, 4);
        assert_ne!(result.best_move, Some(natural));
        assert!(result.score > 300, "still winning, got {}", result.score);
    }

    #[test]
    fn the_losing_side_takes_a_threefold_repetition() {
        let lost = ROOK_UP.replace(" w ", " b ");
        let mut board = Board::from_fen(&lost).unwrap();
        let escape = generate_legal(&mut board)[0];
        let result = search_with_history(&lost, &seen_twice(key_after(&lost, escape)), 4);
        assert_eq!((result.best_move, result.score), (Some(escape), 0));
    }

    #[test]
    fn a_drawn_root_still_searches_its_moves() {
        let root = Board::from_fen(ROOK_UP).unwrap().zobrist();
        let result = search_with_history(ROOK_UP, &seen_twice(root), 4);
        assert!(result.score > 300, "searched, got {}", result.score);
    }

    #[test]
    fn repetition_counts_once_in_the_search_and_twice_in_the_game() {
        let (board, table) = searcher_for(ROOK_UP);
        let key = board.zobrist();
        let is_draw = |history: &[u64], root_index: usize, floor: usize| {
            let mut searcher = Searcher::new(&table);
            searcher.position_history = history.to_vec();
            searcher.root_index = root_index;
            searcher.repetition_floor = floor;
            searcher.is_draw(&board, key)
        };
        // One repeat after the root is a draw; one before it is not; two are.
        assert!(is_draw(&[1, key, 2, 3, 4, key], 0, 0));
        assert!(!is_draw(&[1, key, 2, 3, 4, key], 3, 0));
        assert!(is_draw(&[key, 1, 2, 3, key, 5, 6, 7, key], 6, 0));
        // A null move between the two hides the earlier position.
        assert!(!is_draw(&[1, key, 2, 3, 4, key], 0, 3));
    }

    #[test]
    fn stalemate_at_the_horizon_is_a_draw() {
        let (mut board, table) = searcher_for("7k/5K2/6Q1/8/8/8/8/8 b - - 0 1");
        let mut searcher = Searcher::new(&table);
        assert_eq!(searcher.negamax(&mut board, 0, -MATE, MATE, 1).1, 0);
    }

    #[test]
    fn insufficient_material_scores_zero() {
        for fen in [
            "8/8/4k3/8/8/3NK3/8/8 w - - 0 1",
            "8/8/4k3/8/8/3BK3/8/8 w - - 0 1",
        ] {
            assert_eq!(search_with_history(fen, &[], 4).score, 0, "{fen}");
        }
    }

    // --- Quiescence ---

    #[test]
    fn quiescence_may_decline_a_bad_capture() {
        // White's only capture loses the knight to e6xd5, or takes the last pawn and
        // reaches a dead draw. White need not play it, so each position is worth its
        // static evaluation.
        for fen in [
            "4k3/8/4p3/3p4/8/2N5/8/4K3 w - - 0 1",
            "8/8/4k3/3p4/8/1B6/8/4K3 w - - 0 1",
        ] {
            let (mut board, table) = searcher_for(fen);
            let static_score = eval::evaluate(&board);
            let mut searcher = Searcher::new(&table);
            let (_, score) = searcher.negamax(&mut board, 0, -MATE, MATE, 1);
            assert_eq!(score, static_score, "{fen}");
        }
    }

    #[test]
    fn quiescence_skips_losing_exchanges_unless_in_check() {
        fn nodes(fen: &str, enabled: bool) -> u64 {
            let (mut board, table) = searcher_for(fen);
            let mut searcher = Searcher::new(&table).with_pruning(enabled);
            searcher.negamax(&mut board, 0, -MATE, MATE, 1);
            searcher.nodes
        }
        // Nxd5 loses the knight: the capture is never searched.
        let losing_capture = "4k3/8/4p3/3p4/8/2N5/8/4K3 w - - 0 1";
        assert_eq!(nodes(losing_capture, true), 1);
        assert!(nodes(losing_capture, false) > 1);
        // In check, the only legal move, Rf1, is searched though it loses the rook.
        let in_check = "4k3/8/8/8/8/5R2/6PP/4r2K w - - 0 1";
        assert!(nodes(in_check, true) > 1);
    }

    // --- Futility pruning ---

    /// The score and node count of a null-window search at `alpha`, two plies deep, one ply
    /// below the root, with `configure` applied to the searcher.
    fn null_window(
        fen: &str,
        alpha: i32,
        configure: impl Fn(&mut Searcher<ExclusiveTranspositionTable>),
    ) -> (i32, u64) {
        let (mut board, table) = searcher_for(fen);
        let mut searcher = Searcher::new(&table).with_pruning(true);
        configure(&mut searcher);
        let (_, score) = searcher.negamax(&mut board, 2, alpha, alpha + 1, 1);
        (score, searcher.nodes)
    }

    #[test]
    fn reverse_futility_prunes_a_node_far_above_beta() {
        let queen_up = "4k3/pppp4/8/8/8/8/PPPP4/3QK3 w - - 0 1";
        assert_eq!(null_window(queen_up, 0, |_| {}), (1, 1));
        let (_, nodes) = null_window(queen_up, 0, |s| s.reverse_futility = false);
        assert!(nodes > 1);
        // In check the evaluation cannot be trusted, so the node is searched.
        let in_check = "4k3/pppp4/8/8/8/8/PPPPr3/3QK3 w - - 0 1";
        assert!(null_window(in_check, 0, |_| {}).1 > 1);
    }

    #[test]
    fn futility_skips_quiet_moves_far_below_alpha() {
        let queen_down = "3qk3/pppp4/8/8/8/8/PPPP4/4K3 w - - 0 1";
        let (score, nodes) = null_window(queen_down, 0, |_| {});
        let (full_score, full_nodes) = null_window(queen_down, 0, |s| s.futility = false);
        assert!(score <= 0 && full_score <= 0);
        assert!(nodes < full_nodes, "{nodes} against {full_nodes}");
    }

    #[test]
    fn futility_never_skips_a_quiet_check() {
        // White is far behind but Ra8 mates. A stored best move, Kf1, goes first, so the
        // mating move is a later one that futility pruning could skip.
        let (mut board, table) = searcher_for("6k1/5ppp/8/8/8/1nnn4/1n3PPP/R5K1 w - - 0 1");
        let first = generate_legal(&mut board)
            .into_iter()
            .find(|mv| mv.to_uci() == "g1f1");
        assert!(first.is_some());
        table.replace(HashEntry {
            zobrist: board.zobrist(),
            best_move: first,
            depth: 0,
            value: -900,
            flag: Flag::UpperBound,
            age: 0,
        });
        let mut searcher = Searcher::new(&table).with_pruning(true);
        let (best_move, score) = searcher.negamax(&mut board, 1, -100, -99, 1);
        assert_eq!(best_move.unwrap().to_uci(), "a1a8");
        assert!(is_mate_score(score));
    }
}
