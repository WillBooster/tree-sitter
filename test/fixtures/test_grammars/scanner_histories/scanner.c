#include "tree_sitter/parser.h"
#include <stdlib.h>

enum Token { START_A, START_B, ITEM_A, ITEM_B, END };

void *tree_sitter_scanner_histories_external_scanner_create(void) {
  return calloc(1, 1);
}

void tree_sitter_scanner_histories_external_scanner_destroy(void *payload) {
  free(payload);
}

unsigned tree_sitter_scanner_histories_external_scanner_serialize(void *payload, char *buffer) {
  buffer[0] = *(char *)payload;
  return 1;
}

void tree_sitter_scanner_histories_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {
  *(char *)payload = length ? buffer[0] : 0;
}

bool tree_sitter_scanner_histories_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid) {
  char *item = payload;
  switch (lexer->lookahead) {
    case '[':
      lexer->result_symbol = valid[START_A] ? START_A : START_B;
      break;
    case 'x':
      if (!*item) return false;
      lexer->result_symbol = *item;
      break;
    case ']':
      lexer->result_symbol = END;
      break;
    default:
      return false;
  }
  if (!valid[lexer->result_symbol]) return false;
  if (lexer->result_symbol == START_A) *item = ITEM_A;
  if (lexer->result_symbol == START_B) *item = ITEM_B;
  if (lexer->result_symbol == END) *item = 0;
  lexer->advance(lexer, false);
  return true;
}
