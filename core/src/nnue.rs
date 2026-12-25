//! NNUE evaluation — a borrowed 768 perspective network read inside the search.
//!
//! Architecture: `(768 -> 256)x2 -> 1`. A feature is a `(piece type, color,
//! square)` triple — 6 x 2 x 64 = 768 binary inputs. Two accumulators share one
//! feature transformer: one from the side-to-move's orientation, one from the
//! opponent's (the board vertically mirrored). A squared clipped-ReLU activates
//! each, the two concatenate, and a single output neuron produces a score.
//!
//! Integer-quantized: feature weights scale by `QA`, output weights by `QB`,
//! and the network output dequantizes to centipawns by `SCALE`. The 768
//! perspective net, the squared clipped-ReLU, and these constants follow the
//! `bullet` trainer's conventions; see `knowledge/glossary.md`.
//!
//! The accumulator updates incrementally: a move changes a few weight columns, so
//! make/unmake need no full recompute. The search keeps an `AccumulatorStack` across
//! make/unmake, which applies a move only when its position is evaluated; `evaluate`
//! reads the maintained accumulator, falling back to a full refresh
//! where none is initialized (the decision-tree scout and the flag-off engine).

use crate::board::Board;
use crate::chess_move::Move;
use crate::types::{pop_lsb, Color, PieceType, Square, NUM_PIECE_TYPES};

/// Input features: piece type x color x square.
pub const INPUT: usize = 768;
/// Accumulator width per perspective.
pub const HIDDEN: usize = 256;
/// Feature-transformer quantization scale (accumulator weights and bias).
const QA: i32 = 255;
/// Output-layer quantization scale (output weights).
const QB: i32 = 64;
/// Dequantization scale: network output to centipawns.
const SCALE: i32 = 400;
/// The evaluation is clamped to `±EVAL_LIMIT` centipawns — far above any real
/// material score, yet well below the search's mate threshold, so no network
/// output is ever mistaken for a forced mate.
const EVAL_LIMIT: i32 = 30_000;

/// File magic: brandobot network, format 1.
const MAGIC: [u8; 4] = *b"BNN1";
/// Feature-transformer weight count (feature-major: feature `f` owns `[f*HIDDEN..]`).
const FEATURE_WEIGHTS: usize = INPUT * HIDDEN;
/// Output weight count: one block per perspective.
const OUTPUT_WEIGHTS: usize = 2 * HIDDEN;
/// Header: magic(4) + input(4) + hidden(4) + qa(4) + qb(4) + scale(4).
const HEADER_LEN: usize = 24;
/// Total network file length, in bytes.
const FILE_LEN: usize = HEADER_LEN + (FEATURE_WEIGHTS + HIDDEN + OUTPUT_WEIGHTS) * 2 + 4;

/// A quantized 768 perspective network.
pub struct Network {
    /// Feature-transformer weights, feature-major: `[feature * HIDDEN + h]`.
    feature_weights: Vec<i16>,
    /// Feature-transformer bias, one per accumulator unit.
    feature_bias: Vec<i16>,
    /// Output weights: the first `HIDDEN` for the side-to-move accumulator, the
    /// next `HIDDEN` for the opponent's.
    output_weights: Vec<i16>,
    /// Output bias, at the `QA * QB` scale.
    output_bias: i32,
}

/// The two perspective accumulators — White's and Black's — each the
/// feature-transformer bias plus the column of every active feature from that
/// perspective's orientation. A piece add or remove updates both by a single
/// weight column, so make/unmake need no full recompute.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Accumulator {
    white: [i16; HIDDEN],
    black: [i16; HIDDEN],
}

/// A piece on a square — what one input feature stands for.
type PlacedPiece = (Color, PieceType, Square);

/// The feature changes one move makes.
#[derive(Clone, Copy)]
struct FeatureDelta {
    moved_from: PlacedPiece,
    /// Differs from `moved_from` in piece type when a pawn promotes.
    moved_to: PlacedPiece,
    captured: Option<PlacedPiece>,
    castled_rook: Option<(PlacedPiece, PlacedPiece)>,
}

impl FeatureDelta {
    /// Mirrors `Board::make_move`'s piece changes. `board` is the position *before*
    /// `mv`.
    fn of(board: &Board, mv: Move) -> FeatureDelta {
        let us = board.side_to_move();
        let them = us.opponent();
        let (from, to) = (mv.from(), mv.to());
        let moving = board.piece_at(from).expect("from holds a piece").piece_type;
        let captured = if mv.is_en_passant() {
            let square = if us == Color::White { to - 8 } else { to + 8 };
            Some((them, PieceType::Pawn, square))
        } else if mv.is_capture() {
            let victim = board.piece_at(to).expect("capture has a target");
            Some((victim.color, victim.piece_type, to))
        } else {
            None
        };
        let rook = |from, to| ((us, PieceType::Rook, from), (us, PieceType::Rook, to));
        let castled_rook = match (us, mv.is_king_castle(), mv.is_queen_castle()) {
            (Color::White, true, _) => Some(rook(7, 5)),
            (Color::Black, true, _) => Some(rook(63, 61)),
            (Color::White, _, true) => Some(rook(0, 3)),
            (Color::Black, _, true) => Some(rook(56, 59)),
            _ => None,
        };
        FeatureDelta {
            moved_from: (us, moving, from),
            moved_to: (us, mv.promotion().unwrap_or(moving), to),
            captured,
            castled_rook,
        }
    }
}

/// The accumulators along the current search line. A move records only its feature
/// changes; its accumulator is computed when a position is evaluated, so a line that
/// is cut off first never pays for one.
pub(crate) struct AccumulatorStack {
    entries: Vec<StackEntry>,
    top: usize,
}

struct StackEntry {
    accumulator: Accumulator,
    /// The move into this entry from the one below; `None` once it is applied.
    pending: Option<FeatureDelta>,
}

impl AccumulatorStack {
    /// A stack whose bottom entry is a full refresh of `board`.
    pub(crate) fn new(net: &Network, board: &Board) -> AccumulatorStack {
        AccumulatorStack {
            entries: vec![StackEntry {
                accumulator: net.fresh_accumulator(board),
                pending: None,
            }],
            top: 0,
        }
    }

    /// Enter the position after `mv`. `board` is the position *before* it.
    pub(crate) fn push(&mut self, board: &Board, mv: Move) {
        let pending = Some(FeatureDelta::of(board, mv));
        self.top += 1;
        if self.top == self.entries.len() {
            let accumulator = self.entries[self.top - 1].accumulator.clone();
            self.entries.push(StackEntry {
                accumulator,
                pending,
            });
        } else {
            self.entries[self.top].pending = pending;
        }
    }

    /// Return to the position before the last `push`.
    pub(crate) fn pop(&mut self) {
        self.top -= 1;
    }

    /// The current position's accumulator, applying any moves still pending.
    pub(crate) fn current(&mut self, net: &Network) -> &Accumulator {
        let computed = (0..=self.top)
            .rev()
            .find(|&index| self.entries[index].pending.is_none())
            .expect("the bottom entry is never pending");
        for index in computed + 1..=self.top {
            let (below, above) = self.entries.split_at_mut(index);
            let entry = &mut above[0];
            if let Some(delta) = entry.pending.take() {
                net.advance(
                    &below[index - 1].accumulator,
                    &delta,
                    &mut entry.accumulator,
                );
            }
        }
        &self.entries[self.top].accumulator
    }
}

/// The 768 feature index for a piece, from `perspective`'s orientation. The
/// perspective side's pieces fill the first block; the opponent's the second.
/// Black's perspective mirrors the board vertically (`sq ^ 56`).
#[inline]
fn feature_index(
    perspective: Color,
    piece_color: Color,
    piece_type: PieceType,
    square: Square,
) -> usize {
    let color_block = if piece_color == perspective { 0 } else { 1 };
    let square = if perspective == Color::White {
        square
    } else {
        square ^ 56
    } as usize;
    color_block * (NUM_PIECE_TYPES * 64) + piece_type.index() * 64 + square
}

/// Units `activated_dot` sums side by side; the compiler maps them to vector registers.
const LANES: usize = 16;
/// The largest output-weight magnitude for which a lane of `activated_dot` cannot
/// overflow: `HIDDEN / LANES` terms of at most `QA² · weight`.
const MAX_OUTPUT_WEIGHT: i32 = i32::MAX / (QA * QA * (HIDDEN / LANES) as i32);

/// One perspective's share of the output: each unit through the squared clipped-ReLU
/// (clamp to `[0, QA]`, then square), times its weight, summed.
fn activated_dot(units: &[i16; HIDDEN], weights: &[i16]) -> i64 {
    let mut lanes = [0i32; LANES];
    for (units, weights) in units.chunks_exact(LANES).zip(weights.chunks_exact(LANES)) {
        for lane in 0..LANES {
            let clamped = units[lane].clamp(0, QA as i16) as i32;
            lanes[lane] += clamped * weights[lane] as i32 * clamped;
        }
    }
    lanes.iter().map(|&lane| lane as i64).sum()
}

impl Network {
    /// Parse a quantized network from its little-endian byte image. Rejects a
    /// file whose magic, dimensions, or quantization scales do not match this
    /// compiled architecture, or whose length is wrong.
    pub fn from_bytes(bytes: &[u8]) -> Result<Network, String> {
        if bytes.len() != FILE_LEN {
            return Err(format!(
                "network file is {} bytes, expected {FILE_LEN}",
                bytes.len()
            ));
        }
        if bytes[0..4] != MAGIC {
            return Err("network file has a bad magic header".to_string());
        }
        let header = |at: usize| {
            i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let checks = [
            ("input dimension", header(4), INPUT as i32),
            ("hidden dimension", header(8), HIDDEN as i32),
            ("QA", header(12), QA),
            ("QB", header(16), QB),
            ("SCALE", header(20), SCALE),
        ];
        for (name, found, expected) in checks {
            if found != expected {
                return Err(format!("network {name} is {found}, expected {expected}"));
            }
        }

        let mut cursor = HEADER_LEN;
        let mut take_i16 = |count: usize| -> Vec<i16> {
            let values = bytes[cursor..cursor + count * 2]
                .chunks_exact(2)
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            cursor += count * 2;
            values
        };
        let feature_weights = take_i16(FEATURE_WEIGHTS);
        let feature_bias = take_i16(HIDDEN);
        let output_weights = take_i16(OUTPUT_WEIGHTS);
        let output_bias = i32::from_le_bytes([
            bytes[cursor],
            bytes[cursor + 1],
            bytes[cursor + 2],
            bytes[cursor + 3],
        ]);

        let network = Network {
            feature_weights,
            feature_bias,
            output_weights,
            output_bias,
        };
        network.check_accumulator_range()?;
        network.check_output_weights()?;
        Ok(network)
    }

    /// Serialize to the little-endian byte image `from_bytes` reads. Test-only
    /// until the Wave 2 trainer-export converter consumes it in production.
    #[cfg(test)]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(FILE_LEN);
        bytes.extend_from_slice(&MAGIC);
        for value in [INPUT as i32, HIDDEN as i32, QA, QB, SCALE] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        for weight in self
            .feature_weights
            .iter()
            .chain(&self.feature_bias)
            .chain(&self.output_weights)
        {
            bytes.extend_from_slice(&weight.to_le_bytes());
        }
        bytes.extend_from_slice(&self.output_bias.to_le_bytes());
        bytes
    }

    /// A fresh accumulator built from every piece — the full refresh. The
    /// incremental path (`advance`) must agree with this for
    /// any reachable position; the equivalence is the fast path's correctness gate.
    pub(crate) fn fresh_accumulator(&self, board: &Board) -> Accumulator {
        let bias: [i16; HIDDEN] = self.feature_bias[..]
            .try_into()
            .expect("one bias per accumulator unit");
        let mut accumulator = Accumulator {
            white: bias,
            black: bias,
        };
        for &color in &[Color::White, Color::Black] {
            for &piece_type in &PieceType::ALL {
                let mut pieces = board.pieces(color, piece_type);
                while pieces != 0 {
                    let square = pop_lsb(&mut pieces);
                    self.add_piece(&mut accumulator, color, piece_type, square);
                }
            }
        }
        accumulator
    }

    /// Add a piece's feature column to both perspectives.
    fn add_piece(&self, acc: &mut Accumulator, color: Color, piece: PieceType, square: Square) {
        self.update_piece(acc, color, piece, square, 1);
    }

    /// Remove a piece's feature column from both perspectives — the exact inverse
    /// of `add_piece`.
    #[cfg(test)]
    fn remove_piece(&self, acc: &mut Accumulator, color: Color, piece: PieceType, square: Square) {
        self.update_piece(acc, color, piece, square, -1);
    }

    fn update_piece(
        &self,
        acc: &mut Accumulator,
        color: Color,
        piece: PieceType,
        square: Square,
        sign: i16,
    ) {
        for (perspective, units) in [
            (Color::White, &mut acc.white),
            (Color::Black, &mut acc.black),
        ] {
            let column = self.column(perspective, (color, piece, square));
            for (unit, weight) in units.iter_mut().zip(column) {
                *unit = unit.wrapping_add(sign.wrapping_mul(*weight));
            }
        }
    }

    /// One feature's weights: what the piece adds to `perspective`'s accumulator.
    #[inline]
    fn column(&self, perspective: Color, (color, piece, square): PlacedPiece) -> &[i16; HIDDEN] {
        let start = feature_index(perspective, color, piece, square) * HIDDEN;
        self.feature_weights[start..start + HIDDEN]
            .try_into()
            .expect("a column is HIDDEN wide")
    }

    /// Write into `next` the accumulator after `delta`, reading the one before it from
    /// `previous`. Equals a full refresh of the position after the move.
    fn advance(&self, previous: &Accumulator, delta: &FeatureDelta, next: &mut Accumulator) {
        for (perspective, from, to) in [
            (Color::White, &previous.white, &mut next.white),
            (Color::Black, &previous.black, &mut next.black),
        ] {
            // Every move lifts one piece and sets one down; do both while copying.
            let removed = self.column(perspective, delta.moved_from);
            let added = self.column(perspective, delta.moved_to);
            for unit in 0..HIDDEN {
                to[unit] = from[unit]
                    .wrapping_sub(removed[unit])
                    .wrapping_add(added[unit]);
            }
            if let Some(captured) = delta.captured {
                let column = self.column(perspective, captured);
                for (unit, weight) in to.iter_mut().zip(column) {
                    *unit = unit.wrapping_sub(*weight);
                }
            }
            if let Some((rook_from, rook_to)) = delta.castled_rook {
                let removed = self.column(perspective, rook_from);
                let added = self.column(perspective, rook_to);
                for unit in 0..HIDDEN {
                    to[unit] = to[unit]
                        .wrapping_sub(removed[unit])
                        .wrapping_add(added[unit]);
                }
            }
        }
    }

    /// Reject a network whose output weights could overflow `activated_dot`.
    fn check_output_weights(&self) -> Result<(), String> {
        match self
            .output_weights
            .iter()
            .find(|weight| (**weight as i32).abs() > MAX_OUTPUT_WEIGHT)
        {
            Some(weight) => Err(format!(
                "network output weight {weight} exceeds ±{MAX_OUTPUT_WEIGHT}"
            )),
            None => Ok(()),
        }
    }

    /// Reject a network whose accumulator could overflow `i16`: for each unit, the
    /// bias plus the 32 largest (or smallest) weights bounds any legal position.
    fn check_accumulator_range(&self) -> Result<(), String> {
        const MAX_PIECES: usize = 32;
        for unit in 0..HIDDEN {
            let mut weights: Vec<i32> = (0..INPUT)
                .map(|feature| self.feature_weights[feature * HIDDEN + unit] as i32)
                .collect();
            weights.sort_unstable();
            let bias = self.feature_bias[unit] as i32;
            let low: i32 = weights[..MAX_PIECES].iter().map(|w| w.min(&0)).sum();
            let high: i32 = weights[INPUT - MAX_PIECES..]
                .iter()
                .map(|w| w.max(&0))
                .sum();
            if bias + low < i16::MIN as i32 || bias + high > i16::MAX as i32 {
                return Err(format!(
                    "network accumulator unit {unit} could overflow i16"
                ));
            }
        }
        Ok(())
    }

    /// The white-positive evaluation from a built accumulator. The network output
    /// is side-to-move relative; this negates it for Black so it matches the
    /// hand-written evaluation's sign, a drop-in at the search seam.
    pub(crate) fn evaluate_accumulator(&self, acc: &Accumulator, side: Color) -> i32 {
        let (stm, nstm) = match side {
            Color::White => (&acc.white, &acc.black),
            Color::Black => (&acc.black, &acc.white),
        };
        let (stm_weights, nstm_weights) = self.output_weights.split_at(HIDDEN);
        let sum = activated_dot(stm, stm_weights) + activated_dot(nstm, nstm_weights);

        // The squared activation carries an extra QA factor; divide it out, add
        // the bias at the QA*QB scale, then dequantize to centipawns.
        let activated = sum / QA as i64 + self.output_bias as i64;
        let relative = (activated * SCALE as i64) / (QA as i64 * QB as i64);
        // Clamp well below the search's mate threshold so no network output is
        // ever misread as a forced mate.
        let relative = relative.clamp(-(EVAL_LIMIT as i64), EVAL_LIMIT as i64) as i32;
        if side == Color::White {
            relative
        } else {
            -relative
        }
    }

    /// The white-positive static evaluation in centipawns, by full refresh.
    pub fn evaluate(&self, board: &Board) -> i32 {
        let accumulator = self.fresh_accumulator(board);
        self.evaluate_accumulator(&accumulator, board.side_to_move())
    }
}

/// A deterministic, non-trivial network for tests — varied small weights so the
/// equivalence and symmetry checks are meaningful (all-zero would pass them
/// vacuously). Crate-visible so the search tests can load a net too.
#[cfg(test)]
pub(crate) fn test_network() -> Network {
    let pattern =
        |index: usize| ((index as u64).wrapping_mul(2_654_435_761) >> 8).rem_euclid(17) as i16 - 8;
    Network {
        feature_weights: (0..FEATURE_WEIGHTS).map(pattern).collect(),
        feature_bias: (0..HIDDEN).map(|i| pattern(i + 7)).collect(),
        output_weights: (0..OUTPUT_WEIGHTS).map(|i| pattern(i + 3)).collect(),
        output_bias: 25,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movegen::generate_legal;
    use crate::types::make_square;

    fn deterministic() -> Network {
        test_network()
    }

    #[test]
    fn start_position_evaluates_to_a_bounded_score() {
        let score = deterministic().evaluate(&Board::startpos());
        assert!(score.abs() < 30_000, "score {score} is out of sane range");
    }

    #[test]
    fn color_mirror_swapping_side_to_move_negates() {
        // White knight d4, white to move; and its vertical-flip + color-swap with
        // Black to move. The perspective design makes the white-positive score
        // antisymmetric, independent of the weights.
        let net = deterministic();
        let position = Board::from_fen("4k3/8/8/8/3N4/8/8/4K3 w - - 0 1").unwrap();
        let mirror = Board::from_fen("4k3/8/8/3n4/8/8/8/4K3 b - - 0 1").unwrap();

        assert_eq!(net.evaluate(&mirror), -net.evaluate(&position));
    }

    #[test]
    fn incremental_add_remove_matches_a_full_refresh() {
        // Move a white knight d4 -> f5 by remove + add; the incrementally updated
        // accumulator must equal a fresh accumulator of the knight-on-f5 position.
        let net = deterministic();
        let before = Board::from_fen("4k3/8/8/8/3N4/8/8/4K3 w - - 0 1").unwrap();
        let after = Board::from_fen("4k3/8/8/5N2/8/8/8/4K3 w - - 0 1").unwrap();

        let mut accumulator = net.fresh_accumulator(&before);
        net.remove_piece(
            &mut accumulator,
            Color::White,
            PieceType::Knight,
            make_square(3, 3),
        );
        net.add_piece(
            &mut accumulator,
            Color::White,
            PieceType::Knight,
            make_square(5, 4),
        );

        assert_eq!(accumulator, net.fresh_accumulator(&after));
    }

    #[test]
    fn add_then_remove_restores_the_accumulator() {
        let net = deterministic();
        let original = net.fresh_accumulator(&Board::startpos());

        let mut accumulator = original.clone();
        net.add_piece(
            &mut accumulator,
            Color::Black,
            PieceType::Rook,
            make_square(3, 3),
        );
        net.remove_piece(
            &mut accumulator,
            Color::Black,
            PieceType::Rook,
            make_square(3, 3),
        );

        assert_eq!(accumulator, original);
    }

    /// Play `uci` through an accumulator stack, then assert it equals a full refresh of the resulting position.
    fn assert_incremental(net: &Network, fen: &str, uci: &str) {
        let mut board = Board::from_fen(fen).unwrap();
        let mv = generate_legal(&mut board)
            .iter()
            .copied()
            .find(|candidate| candidate.to_uci() == uci)
            .unwrap_or_else(|| panic!("{uci} is not legal in {fen}"));

        let mut stack = AccumulatorStack::new(net, &board);
        stack.push(&board, mv);
        board.make_move(mv);

        assert_eq!(
            *stack.current(net),
            net.fresh_accumulator(&board),
            "after {uci} from {fen}"
        );
    }

    #[test]
    fn a_pushed_move_matches_a_full_refresh_for_every_move_type() {
        let net = deterministic();
        // quiet, capture, en passant, both castles, promotion, promotion-capture.
        assert_incremental(
            &net,
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1",
            "e2e4",
        );
        assert_incremental(
            &net,
            "rnbqkbnr/ppp1pppp/8/3p4/4P3/8/PPPP1PPP/RNBQKBNR w KQkq d6 0 2",
            "e4d5",
        );
        assert_incremental(
            &net,
            "rnbqkbnr/ppp1pppp/8/3pP3/8/8/PPPP1PPP/RNBQKBNR w KQkq d6 0 3",
            "e5d6",
        );
        assert_incremental(
            &net,
            "rnbqk2r/pppp1ppp/5n2/2b1p3/2B1P3/5N2/PPPP1PPP/RNBQK2R w KQkq - 4 4",
            "e1g1",
        );
        assert_incremental(
            &net,
            "r3k2r/pppqbppp/2npbn2/4p3/4P3/2NPBN2/PPPQBPPP/R3K2R w KQkq - 0 1",
            "e1c1",
        );
        assert_incremental(&net, "4k3/P7/8/8/8/8/8/4K3 w - - 0 1", "a7a8q");
        assert_incremental(&net, "1r2k3/P7/8/8/8/8/8/4K3 w - - 0 1", "a7b8q");
    }

    #[test]
    fn the_stack_stays_consistent_through_a_game() {
        // A Ruy Lopez line — quiet moves, two captures, and both sides castling. Read
        // at every third ply only, so most moves are still pending when it is; then
        // unwound, so each earlier position must come back exactly.
        let net = deterministic();
        let mut board = Board::startpos();
        let mut stack = AccumulatorStack::new(&net, &board);
        let mut expected = vec![net.fresh_accumulator(&board)];
        for uci in [
            "e2e4", "e7e5", "g1f3", "b8c6", "f1b5", "a7a6", "b5c6", "d7c6", "e1g1", "f8d6", "d2d4",
            "e5d4", "f3d4", "g8f6", "b1c3", "e8g8",
        ] {
            let mv = generate_legal(&mut board)
                .iter()
                .copied()
                .find(|candidate| candidate.to_uci() == uci)
                .unwrap_or_else(|| panic!("{uci} is not legal"));
            stack.push(&board, mv);
            board.make_move(mv);
            expected.push(net.fresh_accumulator(&board));
            if expected.len() % 3 == 0 {
                assert_eq!(stack.current(&net), expected.last().unwrap(), "after {uci}");
            }
        }
        while expected.len() > 1 {
            stack.pop();
            expected.pop();
            assert_eq!(stack.current(&net), expected.last().unwrap());
        }
    }

    #[test]
    fn a_sibling_move_replaces_the_one_before_it() {
        let net = deterministic();
        let board = Board::startpos();
        let mut stack = AccumulatorStack::new(&net, &board);
        for mv in generate_legal(&mut board.clone()) {
            let mut after = board.clone();
            stack.push(&board, mv);
            after.make_move(mv);
            assert_eq!(*stack.current(&net), net.fresh_accumulator(&after));
            stack.pop();
        }
    }

    #[test]
    fn activated_dot_is_exact_at_its_limits() {
        // Every unit past the clamp, every weight at the limit: the largest sum there is.
        let limit = MAX_OUTPUT_WEIGHT as i16;
        let expected = 255i64 * 255 * MAX_OUTPUT_WEIGHT as i64 * HIDDEN as i64;
        let units = [i16::MAX; HIDDEN];
        assert_eq!(activated_dot(&units, &[limit; HIDDEN]), expected);
        assert_eq!(activated_dot(&units, &[-limit; HIDDEN]), -expected);
        assert_eq!(activated_dot(&[-5; HIDDEN], &[limit; HIDDEN]), 0);
    }

    #[test]
    fn from_bytes_rejects_an_output_weight_that_could_overflow() {
        let mut net = deterministic();
        net.output_weights[0] = MAX_OUTPUT_WEIGHT as i16 + 1;
        assert!(Network::from_bytes(&net.to_bytes()).is_err());
    }

    #[test]
    fn from_bytes_rejects_an_accumulator_that_could_overflow() {
        let mut net = deterministic();
        for feature in 0..32 {
            net.feature_weights[feature * HIDDEN] = 1_100; // 32 of them pass 32,767
        }
        assert!(Network::from_bytes(&net.to_bytes()).is_err());
    }

    #[test]
    fn output_is_clamped_below_the_mate_threshold() {
        let mut net = deterministic();
        net.output_bias = 10_000_000; // forces the raw score past the limit
        assert_eq!(net.evaluate(&Board::startpos()), EVAL_LIMIT);
    }

    #[test]
    fn to_bytes_round_trips_through_from_bytes() {
        let net = deterministic();
        let loaded = Network::from_bytes(&net.to_bytes()).unwrap();

        let board =
            Board::from_fen("r1bqkbnr/pppp1ppp/2n5/4p3/4P3/5N2/PPPP1PPP/RNBQKB1R w KQkq - 0 1")
                .unwrap();
        assert_eq!(loaded.evaluate(&board), net.evaluate(&board));
    }

    #[test]
    fn from_bytes_rejects_a_bad_magic() {
        let mut bytes = deterministic().to_bytes();
        bytes[0] = b'X';
        assert!(Network::from_bytes(&bytes).is_err());
    }

    #[test]
    fn from_bytes_rejects_a_wrong_dimension() {
        let mut bytes = deterministic().to_bytes();
        bytes[4..8].copy_from_slice(&512i32.to_le_bytes()); // input dimension
        assert!(Network::from_bytes(&bytes).is_err());
    }

    #[test]
    fn from_bytes_rejects_a_truncated_file() {
        let mut bytes = deterministic().to_bytes();
        bytes.truncate(bytes.len() - 1);
        assert!(Network::from_bytes(&bytes).is_err());
    }
}
