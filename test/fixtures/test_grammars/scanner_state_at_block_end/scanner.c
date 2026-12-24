#include "tree_sitter/parser.h"

#include <ctype.h>
#include <stdlib.h>

void *tree_sitter_scanner_state_at_block_end_external_scanner_create(void) { return calloc(1, 1); }

void tree_sitter_scanner_state_at_block_end_external_scanner_destroy(void *payload) { free(payload); }

unsigned tree_sitter_scanner_state_at_block_end_external_scanner_serialize(void *payload, char *buffer) {
  buffer[0] = *(char *)payload;
  return 1;
}

void tree_sitter_scanner_state_at_block_end_external_scanner_deserialize(
  void *payload, const char *buffer, unsigned length
) {
  *(char *)payload = length ? buffer[0] : 0;
}

// Reads all whitespace after a block, and changes the state for every block.
bool tree_sitter_scanner_state_at_block_end_external_scanner_scan(
  void *payload, TSLexer *lexer, const bool *valid_symbols
) {
  if (!valid_symbols[0]) return false;
  lexer->mark_end(lexer);
  while (isspace(lexer->lookahead)) lexer->advance(lexer, true);
  ++*(unsigned char *)payload;
  lexer->result_symbol = 0;
  return true;
}
