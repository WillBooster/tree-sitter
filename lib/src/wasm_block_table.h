#ifndef TREE_SITTER_WASM_BLOCK_TABLE_H_
#define TREE_SITTER_WASM_BLOCK_TABLE_H_

#include "./language.h"

typedef struct {
  const TSLanguage *language;
  ActionLayout layout;
  size_t words;
  uint64_t checked[(UINT16_MAX + 1u) / 64];
} BlockActions;

static bool valid_block_action(const BlockActions *actions, uint32_t word) {
  const TSLanguage *language = actions->language;
  uint32_t type = word & TS_PARSE_ACTION_TYPE_MASK;
  if (type > TSParseActionTypeReduceExtra) return false;
  if (type == TSParseActionTypeShift) return ts_packed_shift_state(word) < language->state_count;
  if (ts_packed_parse_action_is_reduce(word)) {
    if (word & TS_PARSE_ACTION_INLINE_REDUCE) {
      if (type != TSParseActionTypeReduce) return false;
    } else {
      uint32_t offset = ts_packed_reduce_offset(actions->layout, word);
      if (offset >= actions->words || actions->words - offset < 2) return false;
    }
    ReduceAction action = ts_language_reduce_action(language, actions->layout, word);
    return action.symbol < language->symbol_count && action.production_id < language->production_id_count;
  }
  return true;
}

static bool valid_block_action_list(const BlockActions *actions, uint32_t offset) {
  if (offset >= actions->words) return false;
  const uint32_t *list = actions->language->parse_actions + offset;
  uint32_t count = list[0] >> TS_PARSE_ACTION_COUNT_SHIFT;
  if (count > actions->words - offset) return false;
  for (uint32_t i = 0; i < count; i++) {
    if (!valid_block_action(actions, list[i])) return false;
  }
  return true;
}

static bool valid_terminal_cells(BlockActions *actions, const uint16_t *cells, size_t count) {
  for (size_t i = 0; i < count; i++) {
    uint16_t offset = cells[i] & actions->layout.list_mask;
    uint64_t bit = UINT64_C(1) << (offset % 64);
    if (actions->checked[offset / 64] & bit) continue;
    if (!valid_block_action_list(actions, offset)) return false;
    actions->checked[offset / 64] |= bit;
  }
  return true;
}

static uint32_t max_block_id(const uint16_t *values, size_t count, bool wide, bool allow_self) {
  uint32_t max_id = 0;
  for (size_t i = 0; i < count; i++) {
    uint32_t id = wide ? ts_language__small_offset(values + 2 * i) : values[i];
    if (allow_self && id == UINT16_MAX) continue;
    if (id > max_id) max_id = id;
  }
  return max_id;
}

static bool valid_block_rows(
  const uint16_t *table, size_t words, uint32_t columns, uint32_t states, uint32_t max_cell, BlockActions *actions
) {
  if (!states || !columns || columns >= words) return false;
  uint32_t levels = table[columns];
  if (!levels || levels > 16) return false;
  size_t header = columns + 1 + 5 * levels;
  if (header + states > words) return false;
  uint32_t max_id = max_block_id(table + header, states, false, false);
  const uint16_t *descriptor = table + columns + 1;
  size_t end = header + states;
  for (; levels; levels--, descriptor += 5) {
    size_t offset = ts_language__small_offset(descriptor);
    uint32_t width = descriptor[3], wide = descriptor[4];
    if (offset < end || offset > words || descriptor[2] >= 16 ||
        (width != 2 && width != 4) || wide > 1) return false;
    uint64_t count = ((uint64_t)max_id + 1) * width;
    if (count > (words - offset) / (1u + wide)) return false;
    end = offset + (size_t)count * (1u + wide);
    if (levels == 1 && actions) {
      return !wide && valid_terminal_cells(actions, table + offset, (size_t)count);
    }
    max_id = max_block_id(table + offset, (size_t)count, wide != 0, levels == 1);
  }
  return max_id <= max_cell;
}

static bool valid_block_lookaheads(const uint16_t *sets, size_t words, size_t states, uint32_t columns) {
  if (!columns || !states || states > words) return false;
  size_t width = (columns + 15) / 16;
  size_t count = (size_t)max_block_id(sets, states, false, false) + 1;
  if (count > (words - states) / width) return false;
  unsigned bits = columns % 16;
  if (bits) {
    for (size_t i = 0; i < count; i++) {
      if (sets[states + (i + 1) * width - 1] >> bits) return false;
    }
  }
  return true;
}

static bool valid_block_tables(const TSLanguage *language, size_t bytes, size_t action_bytes) {
  BlockActions actions = {
    .language = language,
    .layout = ts_language_action_layout(language),
    .words = action_bytes / sizeof(uint32_t),
  };
  if (!valid_terminal_cells(&actions, language->parse_table, (size_t)language->token_count * language->large_state_count)) return false;
  if (ts_language_action_abi(language) >= TS_EXTRA_RETURN_ABI) {
    uint32_t modes = language->lex_mode_ids ? language->lex_mode_count : language->state_count;
    for (uint32_t i = 0; i < modes; i++) {
      const TSLexerMode *mode = &language->lex_modes[i];
      if (mode->lex_state == UINT16_MAX && !valid_terminal_cells(&actions, &mode->extra_return_action, 1)) return false;
    }
  }
  size_t words = bytes / sizeof(uint16_t);
  if (words < 4) return false;
  const uint16_t *table = language->small_parse_table;
  size_t split = ts_language__small_offset(table);
  size_t sets = ts_language__small_offset(table + 2);
  return split >= 4 && split < sets && sets <= words &&
    valid_block_lookaheads(table + sets, words - sets, language->state_count - language->large_state_count, language->token_count) &&
    valid_block_rows(table + 4, split - 4, language->token_count,
      language->state_count - language->large_state_count, UINT16_MAX, &actions) &&
    valid_block_rows(table + split, sets - split, language->symbol_count - language->token_count,
      language->state_count, language->state_count - 1, NULL);
}

#endif
