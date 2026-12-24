#include "tree_sitter/parser.h"

#include <ctype.h>

enum TokenType { EMPTY, OPTION, ERROR_WORD, BRACE, HEREDOC_ARROW, NEWLINE, ERROR_RECOVERY };

void *tree_sitter_zero_width_recovery_cycle_external_scanner_create(void) { return NULL; }

void tree_sitter_zero_width_recovery_cycle_external_scanner_destroy(void *payload) {}

unsigned tree_sitter_zero_width_recovery_cycle_external_scanner_serialize(void *payload, char *buffer) {
  return 0;
}

void tree_sitter_zero_width_recovery_cycle_external_scanner_deserialize(
  void *payload, const char *buffer, unsigned length
) {}

static bool scan_one(TSLexer *lexer, enum TokenType symbol) {
  lexer->advance(lexer, false);
  lexer->result_symbol = symbol;
  return true;
}

bool tree_sitter_zero_width_recovery_cycle_external_scanner_scan(
  void *payload, TSLexer *lexer, const bool *valid_symbols
) {
  while (isspace(lexer->lookahead) && !(lexer->lookahead == '\n' && valid_symbols[NEWLINE])) {
    lexer->advance(lexer, true);
  }
  if (valid_symbols[ERROR_RECOVERY]) {
    if (lexer->lookahead == '}') {
      lexer->mark_end(lexer);
      lexer->result_symbol = EMPTY;
      return true;
    }
    if (!lexer->lookahead || lexer->lookahead == '-') return false;
    return scan_one(lexer, ERROR_WORD);
  }
  if (lexer->lookahead == '{' && valid_symbols[BRACE]) return scan_one(lexer, BRACE);
  if (lexer->lookahead == '\n' && valid_symbols[NEWLINE]) return scan_one(lexer, NEWLINE);
  // Where an option can begin, `-t<<` is returned as `<<` even though `<<` is not valid there, so
  // that the token at the start of a statement differs from the one after a word.
  if (lexer->lookahead == '-' && valid_symbols[OPTION]) {
    lexer->advance(lexer, false);
    while (isalpha(lexer->lookahead)) lexer->advance(lexer, false);
    if (lexer->lookahead != '<') return false;
    lexer->advance(lexer, false);
    if (lexer->lookahead != '<') return false;
    return scan_one(lexer, HEREDOC_ARROW);
  }
  return false;
}
