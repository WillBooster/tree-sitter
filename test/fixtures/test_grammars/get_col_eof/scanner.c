#include "tree_sitter/parser.h"

enum TokenType { CHAR };

void *tree_sitter_get_col_eof_external_scanner_create(void) { return NULL; }

void tree_sitter_get_col_eof_external_scanner_destroy(void *scanner) {}

unsigned tree_sitter_get_col_eof_external_scanner_serialize(void *scanner,
                                                            char *buffer) {
  return 0;
}

void tree_sitter_get_col_eof_external_scanner_deserialize(void *scanner,
                                                          const char *buffer,
                                                          unsigned length) {}

bool tree_sitter_get_col_eof_external_scanner_scan(void *scanner,
                                                   TSLexer *lexer,
                                                   const bool *valid_symbols) {
  if (!valid_symbols[CHAR] || lexer->eof(lexer)) {
    return false;
  }

  lexer->advance(lexer, false);
  uint32_t column = lexer->get_column(lexer);
  if (lexer->eof(lexer)) {
    for (unsigned i = 0; i < 1024; i++) {
      lexer->advance(lexer, false);
      if (lexer->get_column(lexer) != column || !lexer->eof(lexer)) return false;
    }
  }

  lexer->result_symbol = CHAR;
  lexer->mark_end(lexer);
  return true;
}
