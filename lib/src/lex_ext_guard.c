#include "./lexer.h"

typedef struct {
  Length start;
  Length marked;
  Length end;
  TSSymbol symbol;
} SavedExtEofState;

static void ts_lexer_advance_ext_guarded(TSLexer *_self, bool skip);
static void ts_lex_step_ext_guard_prefix(Lexer *self, bool skip, int32_t cur);
static void ts_lex_step_ext_guard_body(Lexer *self, bool skip);
static void ts_lexer_jump_to_ext_limit(Lexer *self, bool skip);
static void ts_lex_restore_ext_limit(Lexer *self, const TSLexExtEofGuard *guard);
static inline Length ts_lex_next_ext_line_break(const TSLexExtEofGuard *guard, uint32_t cur);
static inline void ts_lex_disarm_ext_guard(Lexer *self);
static bool ts_lex_seek_ext_block_comment(Lexer *self, Length start_pos, uint32_t *comment_byte);
static void ts_lex_skip_ext_line_comment(Lexer *self);
static bool ts_lex_scan_ext_eof_suffix(
  Lexer *self, TSLexExtEofGuard *guard, uint32_t comment_byte
);
static void ts_lex_restore_ext_eof_state(Lexer *self, SavedExtEofState saved);
static inline bool ts_lex_is_ext_prefix_char(int32_t c);

void wb_ts_lexer_arm_ext_eof_guard(Lexer *self) {
  if (
    self->logger.log ||
    self->track_columns ||
    self->has_operation_limit ||
    self->current_included_range_index == self->included_range_count
  ) return;
  TSLexExtEofGuard *guard = ts_lexer_ext_eof_guard(self);
  if (guard->line_bounded && self->current_position.bytes >= guard->limit.bytes) {
    *guard = (TSLexExtEofGuard){0};
    return;
  }
  if (self->saved_advance == NULL) self->saved_advance = self->data.advance;
  self->data.advance = ts_lexer_advance_ext_guarded;
  self->ext_comment_phase = 0;
  self->ext_comment_byte = 0;
  self->ext_skip_target_byte = UINT32_MAX;
}

TS_NOINLINE void wb_ts_lexer_maybe_record_ext_eof_guard(Lexer *self, Length start_pos) {
  if (
    self->aborted ||
    self->logger.log ||
    self->track_columns ||
    self->has_operation_limit ||
    self->included_range_count != 1
  ) return;

  TSLexExtEofGuard *guard = ts_lexer_ext_eof_guard(self);
  guard->line_bounded = self->current_included_range_index != self->included_range_count;
  guard->limit = self->current_position;
  if (!guard->line_bounded && ++guard->probes > 8u) guard->checked = true;
  SavedExtEofState saved = {
    .start = self->token_start_position,
    .marked = self->marked_start_position,
    .end = self->token_end_position,
    .symbol = self->data.result_symbol,
  };

  uint32_t comment_byte = 0;
  if (ts_lex_seek_ext_block_comment(self, start_pos, &comment_byte)) {
    if (ts_lex_scan_ext_eof_suffix(self, guard, comment_byte)) {
      guard->active = !self->aborted && guard->limit.bytes - guard->min_safe_byte > 256u;
      guard->checked = guard->active || !guard->line_bounded;
    } else {
      // The scan may have read on for another reason than this comment, so the probe is not spent on it.
      if (!guard->line_bounded) guard->probes--;
      guard->checked = false;
    }
  }
  if (!self->aborted) ts_lex_restore_ext_eof_state(self, saved);
}

static void ts_lexer_advance_ext_guarded(TSLexer *_self, bool skip) {
  Lexer *self = (Lexer *)_self;
  if (TS_UNLIKELY(self->track_columns)) {
    ts_lex_disarm_ext_guard(self);
    self->data.advance(&self->data, skip);
    return;
  }
  int32_t cur = self->data.lookahead;
  switch (self->ext_comment_phase) {
    case 0:
      ts_lex_step_ext_guard_prefix(self, skip, cur);
      return;
    case 1:
      self->saved_advance(&self->data, skip);
      if (ts_lex_is_ext_line_break(cur)) self->ext_comment_phase = 0;
      return;
    case 2:
      self->saved_advance(&self->data, skip);
      self->ext_comment_phase = 3;
      return;
    default:
      ts_lex_step_ext_guard_body(self, skip);
      return;
  }
}

static void ts_lex_step_ext_guard_prefix(Lexer *self, bool skip, int32_t cur) {
  if (cur == '/') {
    uint32_t slash_byte = self->current_position.bytes;
    self->saved_advance(&self->data, skip);
    int32_t next = self->data.lookahead;
    if (next == '/') {
      self->ext_comment_phase = 1;
    } else if (next == '*' && slash_byte >= ts_lexer_ext_eof_guard(self)->min_safe_byte) {
      self->ext_comment_byte = slash_byte;
      self->ext_skip_target_byte = slash_byte + 16u;
      self->ext_comment_phase = 2;
    } else {
      ts_lex_disarm_ext_guard(self);
    }
    return;
  }
  if (ts_lex_is_ext_prefix_char(cur)) {
    self->saved_advance(&self->data, skip);
    return;
  }
  ts_lex_disarm_ext_guard(self);
  self->data.advance(&self->data, skip);
}

static void ts_lex_step_ext_guard_body(Lexer *self, bool skip) {
  if (
    !length_is_undefined(self->token_end_position) &&
    self->token_end_position.bytes > self->ext_comment_byte
  ) {
    ts_lex_disarm_ext_guard(self);
    self->data.advance(&self->data, skip);
    return;
  }
  if (self->current_position.bytes < self->ext_skip_target_byte) {
    self->saved_advance(&self->data, skip);
    return;
  }
  ts_lexer_jump_to_ext_limit(self, skip);
}

static void ts_lexer_jump_to_ext_limit(Lexer *self, bool skip) {
  const TSLexExtEofGuard *guard = ts_lexer_ext_eof_guard(self);
  if (guard->line_bounded && self->current_position.bytes >= guard->limit.bytes) {
    ts_lex_disarm_ext_guard(self);
    self->data.advance(&self->data, skip);
    return;
  }
  Length next_lb = ts_lex_next_ext_line_break(guard, self->current_position.bytes);
  if (!length_is_undefined(next_lb)) {
    self->advance_count++;
    if (!wb_ts_lexer_flush_operations(self)) {
      ts_lex_disarm_ext_guard(self);
      return;
    }
    wb_ts_lexer_goto_dead_end(self, next_lb);
    if (skip) self->token_start_position = self->current_position;
    return;
  }
  self->advance_count += 64u;
  if (!wb_ts_lexer_flush_operations(self)) {
    ts_lex_disarm_ext_guard(self);
    return;
  }
  ts_lex_restore_ext_limit(self, guard);
  if (skip) self->token_start_position = guard->limit;
  ts_lex_disarm_ext_guard(self);
}

static inline Length ts_lex_next_ext_line_break(const TSLexExtEofGuard *guard, uint32_t cur) {
  Length nl = guard->last_nl;
  if (!length_is_undefined(nl) && cur < nl.bytes) return nl;
  Length cr = guard->last_cr;
  if (!length_is_undefined(cr) && cur < cr.bytes) return cr;
  return LENGTH_UNDEFINED;
}

static inline void ts_lex_disarm_ext_guard(Lexer *self) {
  if (self->saved_advance != NULL) {
    self->data.advance = self->saved_advance;
    self->saved_advance = NULL;
  }
}

static bool ts_lex_seek_ext_block_comment(Lexer *self, Length start_pos, uint32_t *comment_byte) {
  wb_ts_lexer_goto_dead_end(self, start_pos);
  uint32_t limit = start_pos.bytes + 256u;
  while (self->current_included_range_index < self->included_range_count && !self->aborted) {
    int32_t c = self->data.lookahead;
    if (ts_lex_is_ext_prefix_char(c)) {
      if (self->current_position.bytes >= limit) return false;
      self->data.advance(&self->data, false);
      continue;
    }
    if (c != '/') return false;
    uint32_t slash_byte = self->current_position.bytes;
    self->data.advance(&self->data, false);
    if (self->data.lookahead == '*') {
      self->data.advance(&self->data, false);
      *comment_byte = slash_byte;
      return true;
    }
    if (self->data.lookahead != '/') return false;
    ts_lex_skip_ext_line_comment(self);
    limit = self->current_position.bytes + 256u;
  }
  return false;
}

static void ts_lex_skip_ext_line_comment(Lexer *self) {
  while (
    self->current_included_range_index < self->included_range_count &&
    !self->aborted &&
    !ts_lex_is_ext_line_break(self->data.lookahead)
  ) {
    self->data.advance(&self->data, false);
  }
}

static bool ts_lex_scan_ext_eof_suffix(
  Lexer *self,
  TSLexExtEofGuard *guard,
  uint32_t comment_byte
) {
  Length last_nl = LENGTH_UNDEFINED;
  Length last_cr = LENGTH_UNDEFINED;
  int32_t prev = 0;
  while (self->current_position.bytes < guard->limit.bytes && !self->aborted) {
    if (self->current_included_range_index == self->included_range_count) return false;
    int32_t cur = self->data.lookahead;
    Length pos = self->current_position;
    self->data.advance(&self->data, false);
    if (prev == '*' && cur == '/') return false;
    bool at_final_crlf = cur == '\r' && self->data.lookahead == '\n' && self->current_position.bytes == guard->limit.bytes;
    if (guard->line_bounded && ts_lex_is_ext_line_break(cur) && !at_final_crlf) return false;
    if (cur == '\n' || cur == 0x2028 || cur == 0x2029) last_nl = pos;
    else if (cur == '\r') last_cr = pos;
    prev = cur;
  }
  guard->min_safe_byte = comment_byte;
  guard->last_nl = last_nl;
  guard->last_cr = last_cr;
  return self->current_position.bytes == guard->limit.bytes;
}

static void ts_lex_restore_ext_eof_state(Lexer *self, SavedExtEofState saved) {
  ts_lex_restore_ext_limit(self, ts_lexer_ext_eof_guard(self));
  self->token_start_position = saved.start;
  self->marked_start_position = saved.marked;
  self->token_end_position = saved.end;
  self->data.result_symbol = saved.symbol;
}

static void ts_lex_restore_ext_limit(Lexer *self, const TSLexExtEofGuard *guard) {
  if (guard->line_bounded) {
    wb_ts_lexer_goto_dead_end(self, guard->limit);
    return;
  }
  self->current_position = guard->limit;
  self->current_included_range_index = self->included_range_count;
  self->chunk = NULL;
  self->chunk_size = 0;
  self->chunk_start = 0;
  self->ascii_limit = 0;
  self->utf8_fast_limit = 0;
  self->data.lookahead = '\0';
  self->lookahead_size = 1;
}

static inline bool ts_lex_is_ext_prefix_char(int32_t c) {
  uint32_t u = (uint32_t)c;
  if (u < 0x80u) {
    return u == ' ' || (u - '\t') <= ('\r' - '\t') ||
      ((u | 32u) - 'a') < 26u || (u - '0') < 10u ||
      u == '_' || u == '$' || u == '>' || u == '?';
  }
  if (u >= 0x2000u && u <= 0x200bu) return true;
  return u == 0x85u || u == 0xa0u || u == 0x1680u || u == 0x2028u ||
    u == 0x2029u || u == 0x202fu || u == 0x205fu || u == 0x2060u ||
    u == 0x3000u || u == 0xfeffu;
}
