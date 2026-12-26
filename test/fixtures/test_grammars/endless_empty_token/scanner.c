#include "tree_sitter/alloc.h"
#include "tree_sitter/parser.h"

#include <string.h>

enum TokenType { INDENT, SAME };

void *tree_sitter_endless_empty_token_external_scanner_create(void) { return ts_calloc(1, sizeof(uint32_t)); }
void tree_sitter_endless_empty_token_external_scanner_destroy(void *payload) { ts_free(payload); }

unsigned tree_sitter_endless_empty_token_external_scanner_serialize(void *payload, char *buffer) {
  memcpy(buffer, payload, sizeof(uint32_t));
  return sizeof(uint32_t);
}

void tree_sitter_endless_empty_token_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {
  *(uint32_t *)payload = 0;
  if (length > 0) memcpy(payload, buffer, length);
}

bool tree_sitter_endless_empty_token_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
  if (!valid_symbols[INDENT] && !valid_symbols[SAME]) return false;
  lexer->result_symbol = valid_symbols[INDENT] ? INDENT : SAME;
  if (lexer->result_symbol == INDENT) ++*(uint32_t *)payload;
  lexer->mark_end(lexer);
  return true;
}
