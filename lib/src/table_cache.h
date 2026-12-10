#ifndef TREE_SITTER_TABLE_CACHE_H_
#define TREE_SITTER_TABLE_CACHE_H_

#ifdef __cplusplus
extern "C" {
#endif

#include <stdint.h>
#include <string.h>
#include "./language.h"

#define TABLE_CACHE_BITS 12
#define TABLE_CACHE_SLOT_COUNT (1u << TABLE_CACHE_BITS)

typedef struct {
  uint32_t *slots;
  // The layout belongs to the language and stays with the parser when slots are exchanged.
  ActionLayout layout;
} TableCache;

static inline void ts_table_cache_invalidate(TableCache *self) {
  if (self->slots) memset(self->slots, 0, TABLE_CACHE_SLOT_COUNT * sizeof(*self->slots));
}

static inline uint16_t ts_table_lookup_uncached(
  const TSLanguage *language, TSStateId state, TSSymbol symbol, bool is_goto
) {
  return is_goto
    ? ts_language_lookup_goto(language, state, symbol)
    : ts_language_lookup(language, state, symbol);
}

static inline uint16_t ts_table_cache_lookup(
  TableCache self,
  const TSLanguage *language,
  TSStateId state,
  TSSymbol symbol,
  bool is_goto
) {
  if (!is_goto && state < language->large_state_count) {
    return language->parse_table[(uint32_t)state * language->token_count + symbol];
  }
  // XOR is one-to-one for symbols that fit in the index. With the state tag, the slot
  // position therefore identifies the entire key. Wider symbols must bypass the cache.
  if (symbol >= TABLE_CACHE_SLOT_COUNT) return ts_table_lookup_uncached(language, state, symbol, is_goto);
  uint32_t state_hash = (uint32_t)state * 0x9e3779b1u;
  uint32_t index = (state_hash >> (32 - TABLE_CACHE_BITS)) ^ symbol;
  uint32_t cached = self.slots[index];
  // Zero denotes an empty slot. For UINT16_MAX the tag is 65536 and can never hit.
  uint32_t tag = (uint32_t)state + 1;
  if ((cached >> 16) == tag) return (uint16_t)cached;
  uint16_t value = ts_table_lookup_uncached(language, state, symbol, is_goto);
  self.slots[index] = (tag << 16) | value;
  return value;
}

static inline void ts_table_cache_entry(
  TableCache self,
  const TSLanguage *language,
  TSStateId state,
  TSSymbol symbol,
  TableEntry *result
) {
  if (symbol >= language->token_count) {
    *result = (TableEntry) {0};
    return;
  }
  uint16_t cell = ts_table_cache_lookup(self, language, state, symbol, false);
  ts_language_decode_entry(language, self.layout, cell, result);
}

static inline bool ts_table_cache_has_actions(
  TableCache self,
  const TSLanguage *language,
  TSStateId state,
  TSSymbol symbol
) {
  return symbol < language->token_count && ts_table_cache_lookup(self, language, state, symbol, false) != 0;
}

static inline TSStateId ts_table_cache_next_state(
  TableCache self,
  const TSLanguage *language,
  TSStateId state,
  TSSymbol symbol
) {
  if (symbol >= language->symbol_count || state >= language->state_count) return 0;
  if (symbol >= language->token_count) return ts_table_cache_lookup(self, language, state, symbol, true);
  TableEntry entry;
  ts_table_cache_entry(self, language, state, symbol, &entry);
  if (entry.action_count == 0) return 0;
  uint32_t action = entry.actions[entry.action_count - 1];
  if ((action & TS_PARSE_ACTION_TYPE_MASK) != TSParseActionTypeShift) return 0;
  return action & TS_PARSE_ACTION_EXTRA ? state : ts_packed_shift_state(action);
}

#ifdef __cplusplus
}
#endif

#endif  // TREE_SITTER_TABLE_CACHE_H_
