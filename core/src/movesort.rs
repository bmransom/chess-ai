//! MoveSorter — orders legal moves to improve pruning.
//!
//! Full search order: the transposition-table move (placed first by the search),
//! then checks, captures by MVV-LVA, and quiet moves. The quiet group leads with
//! the ply's killer moves, then sorts by history score, with the piece-square
//! change as the tiebreak.

use crate::attacks::{
    bishop_attacks, is_square_attacked, knight_attacks, line, pawn_attacks, rook_attacks,
    slider_blockers,
};
use crate::board::Board;
use crate::chess_move::Move;
use crate::eval::{mg_position_value, PIECE_VALUES};
use crate::movegen::{generate_legal, generate_legal_to};
use crate::types::{square_bb, Bitboard, Color, PieceType, Square, NUM_PIECE_TYPES};

/// Flattened size of the history table: side × from × to.
pub const HISTORY_SIZE: usize = 2 * 64 * 64;

static EMPTY_HISTORY: [i32; HISTORY_SIZE] = [0; HISTORY_SIZE];

/// Per-node ordering signals: the ply's killer moves and the history table.
pub struct OrderingContext<'a> {
    pub killers: [Option<Move>; 2],
    pub history: &'a [i32],
}

impl OrderingContext<'static> {
    /// No killers and zero history — for root fallbacks and tests.
    pub fn empty() -> OrderingContext<'static> {
        OrderingContext {
            killers: [None, None],
            history: &EMPTY_HISTORY,
        }
    }
}

/// The flattened history index for a move by the side to move.
pub fn history_index(color: Color, mv: Move) -> usize {
    color.index() * 4096 + (mv.from() as usize) * 64 + mv.to() as usize
}

pub fn in_check(board: &Board) -> bool {
    let us = board.side_to_move();
    is_square_attacked(board, board.king_square(us), us.opponent())
}

/// What decides whether a move gives check, computed once per position so that most
/// moves need not be played to find out.
struct CheckDetector {
    opponent_king: Square,
    /// The squares from which each piece type attacks the opponent's king.
    check_squares: [Bitboard; NUM_PIECE_TYPES],
    /// Pieces that give a discovered check when they leave the line to the king.
    discoverers: Bitboard,
}

impl CheckDetector {
    fn of(board: &Board) -> CheckDetector {
        let us = board.side_to_move();
        let king = board.king_square(us.opponent());
        let occupancy = board.occupied();
        let (diagonal, orthogonal) = (
            bishop_attacks(king, occupancy),
            rook_attacks(king, occupancy),
        );
        let mut check_squares = [0; NUM_PIECE_TYPES];
        check_squares[PieceType::Pawn.index()] = pawn_attacks(us.opponent(), king);
        check_squares[PieceType::Knight.index()] = knight_attacks(king);
        check_squares[PieceType::Bishop.index()] = diagonal;
        check_squares[PieceType::Rook.index()] = orthogonal;
        check_squares[PieceType::Queen.index()] = diagonal | orthogonal;
        CheckDetector {
            opponent_king: king,
            check_squares,
            discoverers: slider_blockers(board, king, us) & board.occupancy(us),
        }
    }

    /// Where `piece` could give check by moving from `from`; anywhere, if moving it could
    /// discover one.
    fn possible_check_squares(&self, piece: PieceType, from: Square) -> Bitboard {
        if self.discoverers & square_bb(from) != 0 {
            return !0;
        }
        self.check_squares[piece.index()]
    }

    /// Does playing `mv` give check to the opponent?
    fn gives_check(&self, board: &mut Board, mv: Move) -> bool {
        // These change more than one square's occupant, or its piece type; play them.
        if mv.is_promotion() || mv.is_en_passant() || mv.is_king_castle() || mv.is_queen_castle() {
            return gives_check_when_played(board, mv);
        }
        let (from, to) = (mv.from(), square_bb(mv.to()));
        let piece = board.piece_at(from).expect("mover present").piece_type;
        self.check_squares[piece.index()] & to != 0
            || (self.discoverers & square_bb(from) != 0 && line(self.opponent_king, from) & to == 0)
    }
}

/// Does `mv` give check to the opponent? Decided by playing it.
fn gives_check_when_played(board: &mut Board, mv: Move) -> bool {
    let undo = board.make_move(mv);
    let checked = in_check(board);
    board.unmake_move(mv, undo);
    checked
}

fn capture_value(board: &Board, mv: Move) -> i32 {
    if mv.is_en_passant() {
        return PIECE_VALUES[PieceType::Pawn.index()];
    }
    let aggressor = board.piece_at(mv.from()).expect("mover present").piece_type;
    let victim = board.piece_at(mv.to()).expect("victim present").piece_type;
    PIECE_VALUES[victim.index()] - PIECE_VALUES[aggressor.index()]
}

fn position_value_change(piece: PieceType, color: Color, from: Square, to: Square) -> i32 {
    mg_position_value(piece, color, to) - mg_position_value(piece, color, from)
}

/// The ordering score for a non-MVV-LVA move: promotion is a queen's worth;
/// otherwise capture gain plus the piece-square change.
pub fn evaluate_move_value(board: &Board, mv: Move) -> i32 {
    if mv.promotion().is_some() {
        return PIECE_VALUES[PieceType::Queen.index()];
    }
    let mut value = 0;
    if mv.is_capture() {
        value += capture_value(board, mv);
    }
    let color = board.side_to_move();
    let piece = board.piece_at(mv.from()).expect("mover present").piece_type;
    value += position_value_change(piece, color, mv.from(), mv.to());
    value
}

fn victim_and_aggressor(board: &Board, mv: Move) -> (i32, i32) {
    if mv.is_en_passant() {
        let pawn = PIECE_VALUES[PieceType::Pawn.index()];
        return (pawn, pawn);
    }
    let aggressor = board.piece_at(mv.from()).expect("mover present").piece_type;
    let victim = board.piece_at(mv.to()).expect("victim present").piece_type;
    (
        PIECE_VALUES[victim.index()],
        PIECE_VALUES[aggressor.index()],
    )
}

/// Yields moves best first, finding each only when asked: most nodes cut off after a
/// few moves, so sorting the rest would be wasted.
pub struct MovePicker {
    /// Moves not yet yielded, each with its ordering key; the highest goes first.
    remaining: Vec<(u64, Move)>,
}

impl MovePicker {
    pub fn is_empty(&self) -> bool {
        self.remaining.is_empty()
    }

    /// Yield `mv` before every other move, if it is here.
    pub fn first(mut self, mv: Option<Move>) -> MovePicker {
        if let Some(entry) = self.remaining.iter_mut().find(|entry| Some(entry.1) == mv) {
            entry.0 = u64::MAX;
        }
        self
    }
}

impl Iterator for MovePicker {
    type Item = Move;

    fn next(&mut self) -> Option<Move> {
        let best = (0..self.remaining.len()).max_by_key(|&index| self.remaining[index].0)?;
        Some(self.remaining.swap_remove(best).1)
    }
}

/// Which group a move is searched in; a later group sorts above an earlier one.
#[derive(Clone, Copy, PartialEq)]
enum MoveGroup {
    Quiet,
    Capture,
    Check,
}

/// Score `moves` for ordering, keeping those `keep` accepts by group.
fn pick_from(
    board: &mut Board,
    detector: &CheckDetector,
    moves: Vec<Move>,
    context: &OrderingContext,
    keep: impl Fn(MoveGroup) -> bool,
) -> MovePicker {
    let mut remaining = Vec::with_capacity(moves.len());
    for (index, mv) in moves.into_iter().enumerate() {
        let group = if detector.gives_check(board, mv) {
            MoveGroup::Check
        } else if mv.is_capture() {
            MoveGroup::Capture
        } else {
            MoveGroup::Quiet
        };
        if keep(group) {
            remaining.push((ordering_key(board, mv, group, index, context), mv));
        }
    }
    MovePicker { remaining }
}

/// One number that orders a move: its group, then the group's own order, then the
/// order it was generated in. Bits, high to low: group (2), killer (2), history or
/// victim (32), value or aggressor (20), generation order (8).
fn ordering_key(
    board: &Board,
    mv: Move,
    group: MoveGroup,
    index: usize,
    context: &OrderingContext,
) -> u64 {
    /// Lifts a move value, always far smaller, to a positive number.
    const VALUE_OFFSET: i32 = 1 << 19;
    let (killer, major, minor) = match group {
        MoveGroup::Check => (0, 0, VALUE_OFFSET + evaluate_move_value(board, mv)),
        // Most Valuable Victim, Least Valuable Aggressor.
        MoveGroup::Capture => {
            let (victim, aggressor) = victim_and_aggressor(board, mv);
            (0, victim, VALUE_OFFSET - aggressor)
        }
        // Killers, then history, with the piece-square change as the tiebreak.
        MoveGroup::Quiet => {
            let killer = if context.killers[0] == Some(mv) {
                2
            } else if context.killers[1] == Some(mv) {
                1
            } else {
                0
            };
            let history = context.history[history_index(board.side_to_move(), mv)];
            (
                killer,
                history,
                VALUE_OFFSET + evaluate_move_value(board, mv),
            )
        }
    };
    (group as u64) << 62
        | killer << 60
        | (major as u64) << 28
        | (minor as u64) << 8
        | (255 - index as u64) // no position has more than 218 legal moves
}

/// Legal moves ordered checks → captures (MVV-LVA) → quiet (killers, history, value).
pub fn prioritize_legal_moves(board: &mut Board, context: &OrderingContext) -> MovePicker {
    let detector = CheckDetector::of(board);
    let moves = generate_legal(board);
    pick_from(board, &detector, moves, context, |_| true)
}

/// Moves searched in quiescence: every evasion when in check, else checks +
/// captures.
pub fn get_moves_to_dequiet(board: &mut Board, context: &OrderingContext) -> MovePicker {
    if in_check(board) {
        return prioritize_legal_moves(board, context);
    }
    let detector = CheckDetector::of(board);
    let enemy = board.occupancy(board.side_to_move().opponent());
    // Leave out quiet moves that cannot give check instead of generating them all.
    let moves = generate_legal_to(board, |piece, from| {
        enemy | detector.possible_check_squares(piece, from)
    });
    pick_from(board, &detector, moves, context, |group| {
        group != MoveGroup::Quiet
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_groups_checks_then_captures_then_quiets() {
        let mut board =
            Board::from_fen("rnbqkbnr/pppp1ppp/8/4p2Q/4P3/8/PPPP1PPP/RNB1KBNR w KQkq - 0 1")
                .unwrap();
        let ranks: Vec<u8> = prioritize_legal_moves(&mut board, &OrderingContext::empty())
            .map(|mv| {
                if gives_check_when_played(&mut board.clone(), mv) {
                    0
                } else if mv.is_capture() {
                    1
                } else {
                    2
                }
            })
            .collect();
        let mut sorted = ranks.clone();
        sorted.sort_unstable();
        assert_eq!(
            ranks, sorted,
            "moves must be grouped checks, captures, quiets"
        );
    }

    #[test]
    fn check_detection_agrees_with_playing_the_move() {
        fn walk(board: &mut Board, depth: u32) {
            let detector = CheckDetector::of(board);
            // Quiescence generates only captures and checks: it must miss none of them.
            let context = OrderingContext::empty();
            let evading = in_check(board);
            let dequieting: Vec<Move> = get_moves_to_dequiet(board, &context).collect();
            let filtered: Vec<Move> = prioritize_legal_moves(board, &context)
                .filter(|&mv| evading || mv.is_capture() || gives_check_when_played(board, mv))
                .collect();
            assert_eq!(dequieting, filtered, "{}", board.to_fen());
            for mv in generate_legal(board) {
                assert_eq!(
                    detector.gives_check(board, mv),
                    gives_check_when_played(board, mv),
                    "{} in {}",
                    mv.to_uci(),
                    board.to_fen()
                );
                if depth > 1 {
                    let undo = board.make_move(mv);
                    walk(board, depth - 1);
                    board.unmake_move(mv, undo);
                }
            }
        }
        for fen in [
            "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1",
            "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1",
            "r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1",
            "rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8",
        ] {
            walk(&mut Board::from_fen(fen).unwrap(), 3);
        }
    }

    #[test]
    fn mvv_lva_prefers_capturing_the_higher_value_victim() {
        let mut board = Board::from_fen("6k1/p7/8/3q4/4P3/8/8/Q3K3 w - - 0 1").unwrap();
        let first_capture = prioritize_legal_moves(&mut board, &OrderingContext::empty())
            .find(|mv| mv.is_capture() && !gives_check_when_played(&mut board.clone(), *mv));
        assert_eq!(first_capture.unwrap().to_uci(), "e4d5");
    }

    fn quiet_moves(fen: &str) -> (Board, Vec<Move>) {
        let mut board = Board::from_fen(fen).unwrap();
        let quiets = ordered_quiets(&mut board, &OrderingContext::empty());
        (board, quiets)
    }

    fn ordered_quiets(board: &mut Board, context: &OrderingContext) -> Vec<Move> {
        let moves = generate_legal(board);
        let detector = CheckDetector::of(board);
        pick_from(board, &detector, moves, context, |group| {
            group == MoveGroup::Quiet
        })
        .collect()
    }

    #[test]
    fn the_first_move_leads_and_the_rest_keep_their_order() {
        let mut board =
            Board::from_fen("r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1")
                .unwrap();
        let context = OrderingContext::empty();
        let plain: Vec<Move> = prioritize_legal_moves(&mut board, &context).collect();
        let last = *plain.last().unwrap();
        let led: Vec<Move> = prioritize_legal_moves(&mut board, &context)
            .first(Some(last))
            .collect();
        assert_eq!(led[0], last);
        assert_eq!(led[1..], plain[..plain.len() - 1]);
        assert_eq!(plain.len(), generate_legal(&mut board).len());
    }

    #[test]
    fn a_killer_quiet_sorts_ahead_of_its_peers() {
        let (mut board, quiets) = quiet_moves("4k3/8/8/8/8/8/8/R3K3 w - - 0 1");
        assert!(quiets.len() >= 6);
        let killer = quiets[3];
        let context = OrderingContext {
            killers: [Some(killer), None],
            history: &EMPTY_HISTORY,
        };
        let ordered = ordered_quiets(&mut board, &context);
        assert_eq!(ordered[0], killer);
    }

    #[test]
    fn history_orders_otherwise_equal_quiets() {
        let (mut board, quiets) = quiet_moves("4k3/8/8/8/8/8/8/R3K3 w - - 0 1");
        let favored = quiets[3];
        let mut history = vec![0i32; HISTORY_SIZE];
        history[history_index(board.side_to_move(), favored)] = 1000;
        let context = OrderingContext {
            killers: [None, None],
            history: &history,
        };
        let ordered = ordered_quiets(&mut board, &context);
        assert_eq!(ordered[0], favored);
    }
}
