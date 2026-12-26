#ifndef TREE_SITTER_LEXER_H_
#define TREE_SITTER_LEXER_H_

#ifdef __cplusplus
extern "C" {
#endif

#include "./length.h"
#include "./subtree.h"
#include "tree_sitter/api.h"
#include "./parser.h"

#ifndef TS_NOINLINE
#if defined _WIN32 && !defined __GNUC__
#define TS_NOINLINE __declspec(noinline)
#else
#define TS_NOINLINE __attribute__((noinline))
#endif
#endif

#ifndef TS_FORCE_INLINE
#if defined _WIN32 && !defined __GNUC__
#define TS_FORCE_INLINE static __forceinline
#else
#define TS_FORCE_INLINE static inline __attribute__((always_inline))
#endif
#endif

#ifndef TS_LIKELY
#if defined(__GNUC__) || defined(__clang__)
#define TS_LIKELY(x) __builtin_expect(!!(x), 1)
#define TS_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
#define TS_LIKELY(x) (x)
#define TS_UNLIKELY(x) (x)
#endif
#endif

typedef struct TSLexDeadEndCache TSLexDeadEndCache;

extern const TSRange wb_ts_default_range;

typedef struct {
  uint32_t value;
  bool valid;
  bool valid_for_replay;
} ColumnData;

typedef struct {
  Length position;
  ColumnData column;
  ColumnData display_column;
  uint32_t tab_width;
} ColumnCheckpoint;

#define TS_COLUMN_QUERY_COUNT 4u

// The positions of the last column queries. Stack versions ask for columns at their own positions in turn, so with a
// single checkpoint every step back to an earlier position would count the line from its start.
typedef struct {
  ColumnCheckpoint checkpoints[TS_COLUMN_QUERY_COUNT];
  uint32_t oldest;
} ColumnQueries;

typedef struct {
  uint32_t lo;
  uint32_t span;
} TSLexRange;

#define TS_LEX_LOOP_CACHE_SIZE 8

typedef struct {
  const uint16_t *table;
  TSLexRange class_range;
  TSLexRange loop_ranges[TS_LEX_LOOP_CACHE_SIZE];
  uint32_t total_words;
  uint16_t state_count;
  uint16_t template_count;
  uint16_t class_count;
  uint16_t unicode_range_count;
  uint16_t tag_count;
  uint16_t replacement_class;
  uint16_t unicode_class;
  uint16_t loop_actions[TS_LEX_LOOP_CACHE_SIZE];
  uint8_t next_loop;
  bool wide_base;
  bool direct_keyword_lookup;
  uint32_t comb_len;
  uint32_t ext_transitions_len;
  uint32_t ext_accepts_len;
  const uint16_t *ascii_class;
  const uint16_t *unicode_ends;
  const uint16_t *unicode_classes;
  const uint16_t *state_meta;
  const uint16_t *comb;
  const uint16_t *ext_transitions;
  const uint16_t *ext_accepts;
} TSLexTableView;

typedef struct {
  Length eof_pos;
  Length last_nl;
  Length last_cr;
  uint32_t min_safe_byte;
  uint8_t probes;
  bool checked;
  bool active;
} TSLexExtEofGuard;

typedef struct {
  Length token_start;
  Length token_end;
  uint32_t start_byte;
  uint32_t scanner_state_id;
  uint32_t new_scanner_state_id;
  uint16_t external_lex_state;
  TSStateId extra_probe_caller;
  TSSymbol result_symbol;
  bool found_token;
  uint32_t recovered_opener_end;
  bool valid;
} TSLexExtScanCache;

// The end of text that the lexer skipped in the error state because no token started in it.
typedef struct {
  Length end;
  uint32_t scanner_state_id;
  uint16_t lex_state;
  uint16_t external_lex_state;
} TSLexErrorSkip;

#define TS_LEX_ERROR_ATTEMPT_DISTANCE 16u

typedef struct {
  uint32_t byte;
  uint32_t skip_index_plus_1;
} TSLexErrorAttempt;

// The rest of a skip depends only on where the lexer tries to find a token, its mode and the scanner state, so every
// position that it tried leads to the same end again. Only some of these positions are remembered to save memory: a skip
// that meets an earlier one tries the same positions from there on, and soon reaches a remembered one.
typedef struct {
  Array(TSLexErrorSkip) skips;
  // The positions of the current skip to remember.
  Array(uint32_t) attempts;
  // A hash table of the remembered positions of all earlier skips.
  TSLexErrorAttempt *slots;
  uint32_t slot_count;
  uint32_t used_slot_count;
} TSLexErrorSkips;

typedef struct {
  uint32_t start;
  uint32_t stops;
  Length end;
} TSCommentBoundary;

typedef struct {
  uint32_t start;
  Length eof;
  Array(TSCommentBoundary) boundaries;
} TSUnterminatedComments;

typedef Array(char) IdentifierBytes;

typedef struct {
  TSLexer data;
  Length current_position;
  Length token_start_position;
  Length marked_start_position;
  Length token_end_position;

  const TSRange *included_ranges;
  const char *chunk;
  TSInput input;
  TSLogger logger;

  uint32_t included_range_count;
  uint32_t current_included_range_index;
  uint32_t chunk_start;
  uint32_t chunk_size;
  uint32_t lookahead_size;
  uint32_t ascii_stride;
  uint32_t ascii_limit;
  uint32_t advance_count;
  uint32_t first_decode_error_byte;
  bool track_columns;
  bool has_operation_limit;
  bool aborted;
  bool has_decode_error;
  bool token_has_decode_error;
  bool (*check_progress)(void *payload, unsigned operations);
  void *progress_payload;
  void (*saved_advance)(TSLexer *, bool);
  uint32_t ext_comment_byte;
  uint32_t ext_skip_target_byte;
  uint8_t ext_comment_phase;
  char lookahead_buffer[4];
  ColumnData column_data;
  ColumnData display_column_data;
  uint32_t display_tab_width;
  ColumnCheckpoint start_column_checkpoint;
  ColumnCheckpoint end_column_checkpoint;
  ColumnQueries column_queries;
  ColumnQueries display_column_queries;
  TSLexDeadEndCache *dead_ends;
  TSLexExtEofGuard ext_eof_guard;
  TSUnterminatedComments comments;
  bool scanned_comment;
  uint32_t recovered_opener_end;
  TSLexExtScanCache ext_scan_cache[2];
  TSLexErrorSkips error_skips;
  TSLexTableView main_lex_cache;
  TSLexTableView kw_lex_cache;

  char debug_buffer[TREE_SITTER_SERIALIZATION_BUFFER_SIZE];
} Lexer;

const char *wb_ts_lexer_identifier_bytes(Lexer *, Length, uint32_t, IdentifierBytes *);
void wb_ts_lexer_init(Lexer *self);
void wb_ts_lexer_delete(Lexer *self);
void wb_ts_lexer_clear_cache(Lexer *self);
void wb_ts_lexer_clear_dead_ends(Lexer *self);
uint32_t wb_ts_lexer_find_error_skip(const TSLexErrorSkips *self, uint32_t byte, const TSLexErrorSkip *skip);
void wb_ts_lexer_record_error_attempts(TSLexErrorSkips *self, uint32_t skip_index);
void wb_ts_lexer_goto_dead_end(Lexer *self, Length position);
TSBlockCommentResult wb_ts_lexer_scan_block_comment(TSLexer *, uint32_t);
void wb_ts_lexer_arm_ext_eof_guard(Lexer *self);
void wb_ts_lexer_maybe_record_ext_eof_guard(Lexer *self, Length start_pos);
void wb_ts_lexer_set_input(Lexer *self, TSInput input);
void wb_ts_lexer_set_logger(Lexer *self, TSLogger logger);
void wb_ts_lexer_set_progress_callback(
  Lexer *self,
  bool (*check_progress)(void *payload, unsigned operations),
  void *payload
);
void wb_ts_lexer_reset(Lexer *self, Length position);
void wb_ts_lexer_start(Lexer *self);
void wb_ts_lexer_get_lookahead(Lexer *self);
bool wb_ts_lexer_flush_operations(Lexer *self);
Length wb_ts_lexer_current_end(const Lexer *self);
void wb_ts_lexer_mark_end(Lexer *self);
void wb_ts_lexer_advance_ascii_columns(Lexer *self, Length from, Length to, bool marked_end);
bool wb_ts_lexer_set_included_ranges(Lexer *self, const TSRange *ranges, uint32_t count);
const TSRange *wb_ts_lexer_included_ranges(const Lexer *self, uint32_t *count);

static inline TSInputEncoding ts_lexer_encoding(const Lexer *self) {
#ifdef TS_WEB_INPUT_ENCODING
  (void)self;
  return TS_WEB_INPUT_ENCODING;
#else
  return self->input.encoding;
#endif
}

static inline uint8_t ts_lexer_code_unit_shift(const Lexer *self) {
  TSInputEncoding encoding = ts_lexer_encoding(self);
  return encoding == TSInputEncodingUTF16LE || encoding == TSInputEncodingUTF16BE;
}

static inline void ts_lexer_reset_fast(Lexer *self, Length position) {
  if (TS_UNLIKELY(position.bytes != self->current_position.bytes)) {
    wb_ts_lexer_reset(self, position);
  }
}

static inline void ts_lexer_start_fast(Lexer *self) {
  if (TS_LIKELY(
    self->current_position.bytes < self->ascii_limit &&
    (uint32_t)self->data.lookahead < 0x80u &&
    !self->track_columns
  )) {
    self->token_start_position = self->current_position;
    self->token_end_position = LENGTH_UNDEFINED;
    self->marked_start_position = LENGTH_UNDEFINED;
    self->data.result_symbol = 0;
    self->aborted = false;
    self->has_decode_error = false;
    self->token_has_decode_error = false;
    return;
  }
  wb_ts_lexer_start(self);
}

static const uint32_t LEXER_ADVANCES_PER_OPERATION = 64;

static inline void ts_lexer_finish_fast(Lexer *self) {
  if (TS_UNLIKELY(!self->has_operation_limit && self->advance_count >= LEXER_ADVANCES_PER_OPERATION)) {
    wb_ts_lexer_flush_operations(self);
  }
  if (TS_UNLIKELY(!length_is_undefined(self->marked_start_position))) {
    self->token_start_position = self->marked_start_position;
  }
  if (TS_UNLIKELY(length_is_undefined(self->token_end_position))) {
    wb_ts_lexer_mark_end(self);
  }
}

static inline void ts_lexer_begin_external_scan(Lexer *self) {
  self->scanned_comment = false;
  self->recovered_opener_end = 0;
  if (TS_UNLIKELY(self->ext_eof_guard.active)) {
    wb_ts_lexer_arm_ext_eof_guard(self);
  }
}

static inline bool ts_lexer_token_includes_recovered_comment(const Lexer *self) {
  return self->recovered_opener_end &&
    self->token_start_position.bytes < self->recovered_opener_end &&
    self->token_end_position.bytes >= self->recovered_opener_end;
}

static inline void ts_lexer_end_external_scan(Lexer *self, Length start_pos, bool found_token) {
  if (TS_UNLIKELY(self->saved_advance != NULL)) {
    self->data.advance = self->saved_advance;
    self->saved_advance = NULL;
  } else if (TS_UNLIKELY(
    !self->scanned_comment &&
    !self->ext_eof_guard.checked &&
    self->current_included_range_index == self->included_range_count &&
    self->current_position.bytes > start_pos.bytes &&
    self->current_position.bytes - start_pos.bytes > 256u &&
    (!found_token || (
      !length_is_undefined(self->token_end_position) &&
      self->token_end_position.bytes <= start_pos.bytes
    ))
  )) {
    wb_ts_lexer_maybe_record_ext_eof_guard(self, start_pos);
  }
}

#ifdef __cplusplus
}
#endif

#endif  // TREE_SITTER_LEXER_H_
