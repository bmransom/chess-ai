Feature: UCI chess engine
  brandobot speaks the UCI protocol over stdin/stdout. Every bridge — lichess-bot,
  a GUI, the acceptance harness — depends on this handshake.

  Scenario: the engine announces itself over UCI
    Given the chess engine is available
    When it receives the "uci" command
    Then it replies "uciok"

  Scenario: it reports a move and a principal variation under a movetime budget
    Given the chess engine is available
    When it searches the start position with "movetime 200"
    Then it replies "bestmove"
    And it reports a principal variation

  Scenario: it still finds the winning tactic with search pruning on
    Given the chess engine is available
    When it searches "rnbqkb1r/pppp1ppp/8/4P3/6n1/7P/PPPNPPP1/R1BQKBNR b KQkq - 0 1" with "depth 5"
    Then it plays "g4e3"

  Scenario: it avoids a threefold repetition when it is winning
    Given the chess engine is available
    When it searches "8/8/8/4k3/8/4K3/8/3R4 w - - 0 1" after "d1d8 e5f6 d8d1 f6e5 d1d8 e5f6 d8d1 f6e5" with "depth 5"
    Then its move does not repeat the position a third time

  Scenario: its first search after startup is a real search
    Given the chess engine is available
    When it searches the start position with "movetime 150"
    Then it reaches at least depth 3

  Scenario: it honors a fixed node budget with "go nodes"
    Given the chess engine is available
    When it searches the start position with "nodes 100000"
    Then it replies "bestmove"
    And it searches at least 90000 nodes
