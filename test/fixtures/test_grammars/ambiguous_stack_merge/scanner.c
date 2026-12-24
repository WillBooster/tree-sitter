#include "tree_sitter/parser.h"

enum { A, B, A_MARKER, B_MARKER };

void *tree_sitter_ambiguous_stack_merge_external_scanner_create(void) { return NULL; }

void tree_sitter_ambiguous_stack_merge_external_scanner_destroy(void *payload) {}

unsigned tree_sitter_ambiguous_stack_merge_external_scanner_serialize(void *payload, char *buffer) { return 0; }

void tree_sitter_ambiguous_stack_merge_external_scanner_deserialize(
  void *payload, const char *buffer, unsigned length
) {}

bool tree_sitter_ambiguous_stack_merge_external_scanner_scan(
  void *payload, TSLexer *lexer, const bool *valid_symbols
) {
  bool a = valid_symbols[A_MARKER] || (valid_symbols[A] && !valid_symbols[B]);
  bool b = valid_symbols[B_MARKER] || (valid_symbols[B] && !valid_symbols[A]);
  if (a == b) return false;
  while (lexer->lookahead == ' ') lexer->advance(lexer, true);
  if (lexer->lookahead != 'x') return false;
  lexer->advance(lexer, false);
  lexer->result_symbol = a ? A : B;
  return true;
}
