//! Static exchange evaluation: the material a move wins or loses once both sides
//! have made every worthwhile recapture on its target square. Reads the board's
//! attackers without playing a move; pins are ignored.

use crate::attacks::attackers_through;
use crate::board::Board;
use crate::chess_move::Move;
use crate::eval::PIECE_VALUES;
use crate::types::{square_bb, Bitboard, Color, PieceType, Square};

/// Far above any exchange, so a king never captures on a square still attacked.
const KING_VALUE: i32 = 20_000;

fn value(piece: PieceType) -> i32 {
    match piece {
        PieceType::King => KING_VALUE,
        _ => PIECE_VALUES[piece.index()],
    }
}

/// The material balance of `mv` for the side playing it, in centipawns.
pub fn static_exchange(board: &Board, mv: Move) -> i32 {
    let (from, to) = (mv.from(), mv.to());
    let mover = board.piece_at(from).expect("mover present").piece_type;
    let us = board.side_to_move();
    let mut occupancy = board.occupied() ^ square_bb(from);

    let mut won = board
        .piece_at(to)
        .map_or(0, |victim| value(victim.piece_type));
    if mv.is_en_passant() {
        occupancy ^= square_bb(if us == Color::White { to - 8 } else { to + 8 });
        won = value(PieceType::Pawn);
    }
    let mut standing = value(mover);
    if let Some(promotion) = mv.promotion() {
        won += value(promotion) - value(PieceType::Pawn);
        standing = value(promotion);
    }
    won - best_recapture(
        board,
        to,
        us.opponent(),
        standing,
        occupancy | square_bb(to),
    )
}

/// The most `side` can win by capturing the piece worth `standing` on `square`, taking
/// with its least valuable attacker; zero when it is better to leave it.
fn best_recapture(
    board: &Board,
    square: Square,
    side: Color,
    standing: i32,
    occupancy: Bitboard,
) -> i32 {
    let attackers = attackers_through(board, square, side, occupancy) & occupancy;
    let Some((piece, from)) = PieceType::ALL.into_iter().find_map(|piece| {
        let candidates = attackers & board.pieces(side, piece);
        (candidates != 0).then(|| (piece, candidates & candidates.wrapping_neg()))
    }) else {
        return 0;
    };
    let reply = best_recapture(
        board,
        square,
        side.opponent(),
        value(piece),
        occupancy ^ from,
    );
    (standing - reply).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movegen::generate_legal;

    fn exchange(fen: &str, uci: &str) -> i32 {
        let mut board = Board::from_fen(fen).unwrap();
        let mv = generate_legal(&mut board)
            .into_iter()
            .find(|mv| mv.to_uci() == uci)
            .unwrap_or_else(|| panic!("{uci} is not legal in {fen}"));
        static_exchange(&board, mv)
    }

    #[test]
    fn exchanges_settle_to_the_expected_material() {
        let [pawn, knight, bishop, rook, queen, _] = PIECE_VALUES;
        // The first two are the Chess Programming Wiki's worked examples.
        for (fen, uci, expected) in [
            // An undefended pawn.
            (
                "1k1r4/1pp4p/p7/4p3/8/P5P1/1PP4P/2K1R3 w - - 0 1",
                "e1e5",
                pawn,
            ),
            // Defended twice, with batteries behind both sides.
            (
                "1k1r3q/1ppn3p/p4b2/4p3/8/P2N2P1/1PP1R1BP/2K1Q3 w - - 0 1",
                "d3e5",
                pawn - knight,
            ),
            // A pawn takes a defended queen.
            ("4k3/8/2p5/3q4/4P3/8/8/4K3 w - - 0 1", "e4d5", queen - pawn),
            // The rook behind the first one joins in once the line opens.
            ("3rk3/8/8/3p4/8/8/3R4/3RK3 w - - 0 1", "d2d5", pawn),
            // A king may not recapture a defended piece.
            ("8/8/4k3/3n4/8/8/3R4/3RK3 w - - 0 1", "d2d5", knight),
            // En passant, recaptured.
            ("4k3/2p5/8/3pP3/8/8/8/4K3 w - d6 0 2", "e5d6", 0),
            // Quiet moves: onto a safe square, then onto one a pawn attacks.
            ("4k3/8/3p4/8/8/8/6B1/4K3 w - - 0 1", "g2e4", 0),
            ("4k3/3p4/8/8/4B3/8/8/4K3 w - - 0 1", "e4c6", -bishop),
            // A promotion the rook takes back.
            ("r3k3/1P6/8/8/8/8/8/4K3 w - - 0 1", "b7b8q", -pawn),
            (
                "1r2k3/P7/8/8/8/8/8/4K3 w - - 0 1",
                "a7b8q",
                rook + queen - pawn,
            ),
        ] {
            assert_eq!(exchange(fen, uci), expected, "{uci} in {fen}");
        }
    }
}
