#ifndef TREE_SITTER_SUBTREE_H_
#define TREE_SITTER_SUBTREE_H_

#ifdef __cplusplus
extern "C" {
#endif

#include <limits.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include "./length.h"
#include "./array.h"
#include "./error_costs.h"
#include "./host.h"
#include "tree_sitter/api.h"
#include "./parser.h"

#define TS_TREE_STATE_NONE USHRT_MAX
#define NULL_SUBTREE ((Subtree) {.bits = 0})

#define SUBTREE_INLINE_BIT 1ULL
#define SUBTREE_INLINE_FLAGS_SHIFT 1
#define SUBTREE_INLINE_VISIBLE (TS_SYMBOL_METADATA_VISIBLE << SUBTREE_INLINE_FLAGS_SHIFT)
#define SUBTREE_INLINE_NAMED (TS_SYMBOL_METADATA_NAMED << SUBTREE_INLINE_FLAGS_SHIFT)
#define SUBTREE_INLINE_EXTRA (1ULL << 3)
#define SUBTREE_INLINE_MISSING (1ULL << 4)
#define SUBTREE_INLINE_EXTERNAL (1ULL << 5)

#define SUBTREE_INLINE_SYMBOL_SHIFT 6
#define SUBTREE_INLINE_SYMBOL_MASK 0x1FFFULL
#define SUBTREE_INLINE_SIZE_SHIFT 19
#define SUBTREE_INLINE_SIZE_MASK 0xFFFULL
#define SUBTREE_INLINE_PAD_BYTES_SHIFT 31
#define SUBTREE_INLINE_PAD_BYTES_MASK 0xFFFULL
#define SUBTREE_INLINE_PAD_ROWS_SHIFT 43
#define SUBTREE_INLINE_PAD_ROWS_MASK 0xFFULL
// A nonzero scanner state replaces the column only when column = bytes - rows.
#define SUBTREE_INLINE_SCANNER_STATE (1ULL << 51)
#define SUBTREE_INLINE_PAD_COLS_SHIFT 52
#define SUBTREE_INLINE_PAD_COLS_MASK 0xFFFULL

#define TS_MAX_INLINE_TREE_SYMBOL 0x1FFFu
#define TS_MAX_INLINE_TREE_LENGTH 0x1000u

#define SUBTREE_REF_MAX UINT8_MAX
#define SUBTREE_FLAG_VISIBLE TS_SYMBOL_METADATA_VISIBLE
#define SUBTREE_FLAG_NAMED TS_SYMBOL_METADATA_NAMED
#define SUBTREE_SYMBOL_FLAGS (SUBTREE_FLAG_VISIBLE | SUBTREE_FLAG_NAMED)
#define SUBTREE_FLAG_EXTRA (1u << 2)
#define SUBTREE_FLAG_HAS_EXTERNAL_TOKENS (1u << 3)
// Missing nodes are always leaves (`child_count == 0`); completed-prefix is internal-only (`child_count > 0`).
#define SUBTREE_FLAG_MISSING (1u << 4)
#define SUBTREE_FLAG_COMPLETED_PREFIX (1u << 4)
#define SUBTREE_FLAG_TRAILING_EXTRA (1u << 5)
#define SUBTREE_FLAG_EXTRA_GROUP (1u << 6)
#define SUBTREE_FLAG_UNBALANCED_REPEAT (1u << 7)

#include "./parse_rank.h"

typedef struct {
  Length padding;
  Length size;
} SubtreeLengths;

typedef union LengthSlot {
  SubtreeLengths value;
  union LengthSlot *next;
} LengthSlot;

typedef struct {
  _Alignas(8) uint64_t lengths;
  uint32_t error_cost;
  uint32_t child_count;
  uint32_t scanner_state_id;
  TSSymbol symbol;
  uint16_t production_id;
  uint16_t repeat_depth;
  uint8_t ref_count;
  uint8_t flags;

  union {
    struct {
      uint32_t visible_child_count;
      uint32_t named_child_count;
      uint32_t visible_descendant_count;
      // The items of the repetition this node groups: its children other than extras, with each
      // child of the same symbol counted by its own items.
      uint32_t repetition_item_count;
      union {
        TSRoleRank dynamic_precedence;
        uint32_t stack_link_count;
      };
    };
    struct {
      int32_t lookahead_char;
      uint32_t identifier_roles;
      bool promoted_identifier;
    };
  };
} SubtreeHeapData;

typedef union {
  uint64_t bits;
  const SubtreeHeapData *ptr;
} Subtree;

typedef union {
  uint64_t bits;
  SubtreeHeapData *ptr;
} MutableSubtree;

enum {
  CachedLookahead,
  CachedExtraLookahead,
  CachedExtraInternalFallback,
};

typedef struct {
  Subtree subtree;
  TSStateId parse_state;
  // Saturating number of stack nodes between the previous error and the one that this token was paused at.
  uint16_t node_count_since_error;
  uint8_t cache_kind;
  bool is_keyword : 1;
  bool is_keyword_exact : 1;
  bool has_external_scanner_state_change : 1;
  bool rejected_guard : 1;
  bool has_pending_reductions : 1;
} LookaheadToken;

#define NULL_LOOKAHEAD ((LookaheadToken) {.subtree = {.bits = 0}})

typedef Array(Subtree) SubtreeArray;
typedef Array(MutableSubtree) MutableSubtreeArray;

typedef struct TreeArenaLargeBlock {
  struct TreeArenaLargeBlock *prev;
  struct TreeArenaLargeBlock *next;
  uint64_t data[];
} TreeArenaLargeBlock;

typedef struct TreeArenaSlab {
  struct TreeArenaSlab *next;
  TreeArenaLargeBlock *large_blocks;
  volatile uint32_t ref_count;
  uint32_t used;
  uint64_t data[];
} TreeArenaSlab;

#define TREE_ARENA_BIN_COUNT 9
#define MAX_SPARE_CHILD_ARRAYS 4

typedef struct {
  TreeArenaSlab *head;
  void *free_bins[TREE_ARENA_BIN_COUNT];
  LengthSlot *free_lengths;
} TreeArena;

// The two sides of a repetition comparison, walked in step from their ends.
typedef struct {
  SubtreeArray left;
  SubtreeArray right;
  TSSymbol symbol;
} RepetitionCursor;

// The work of `wb_ts_subtree_compare`, kept between calls for its capacity. `cursors` keeps the
// arrays of finished cursors for reuse; only the first `active` are in use.
typedef struct {
  SubtreeArray pairs;
  // The children of the current pair where a shared tail is replaced by its children.
  SubtreeArray left_children;
  SubtreeArray right_children;
  Array(RepetitionCursor) cursors;
  uint32_t active;
} CompareState;

typedef struct {
  const TSLanguage *language;
  TSNameRoleStore *role_store;
  bool has_promoted_identifiers;
  TreeArena arena;
  Subtree *spare_children[MAX_SPARE_CHILD_ARRAYS];
  unsigned spare_count;
  MutableSubtreeArray tree_stack;
  CompareState compare_state;
  // An estimate of the work since the parse started: the child links of created nodes, the iterators at each step of a
  // stack traversal, the extras taken out of their groups, and the comparisons of stack versions while condensing.
  // Counting the comparisons outside of condensing too made some repeated errors take six times as long.
  uint64_t work;
  // Several stack versions can keep histories that span one long construct, and process them again at every later error.
  // While `work` exceeds this budget, which grows with the parsed bytes, condensing and merging keep only the first of
  // the competing versions that contain errors, so that recovery takes time linear in the input size.
  uint64_t work_budget;
  // The binary logarithm of the size of the input's code unit. Error costs and the work budget count code units, so that
  // they are the same for the UTF-8 and the UTF-16 encoding of ASCII text.
  uint8_t code_unit_shift;
} SubtreePool;

static inline bool ts_subtree_pool_exceeds_work_budget(const SubtreePool *self) {
  return self->work > self->work_budget;
}

SubtreeArray wb_ts_subtree_array_new(SubtreePool *, uint32_t capacity);
SubtreeArray wb_ts_subtree_array_copy(SubtreePool *, SubtreeArray);
void wb_ts_subtree_array_clear(SubtreePool *pool, SubtreeArray *self);
void wb_ts_subtree_array_delete(SubtreePool *pool, SubtreeArray *self);
void wb_ts_subtree_array_remove_trailing_extras(SubtreeArray *self, SubtreeArray *destination);
void wb_ts_subtree_array_reverse(SubtreeArray *self);

void wb_ts_subtree_pool_clear(SubtreePool *self);
void wb_ts_subtree_pool_delete(SubtreePool *self);
TreeArenaSlab *wb_ts_subtree_pool_take_arena(SubtreePool *self);
void wb_ts_tree_arena_slab_free_all(TreeArenaSlab *head);
SubtreeHeapData *wb_ts_subtree_pool_alloc_node(SubtreePool *self, uint32_t child_count);

Subtree wb_ts_subtree_new_leaf(
  SubtreePool *pool, TSSymbol symbol, Length padding, Length size,
  bool has_external_tokens, uint32_t scanner_state_id, const TSLanguage *language
);
Subtree wb_ts_subtree_new_error(
  SubtreePool *pool, int32_t lookahead_char, Length padding, Length size,
  const TSLanguage *language
);
Subtree wb_ts_subtree_new_extra_group(
  SubtreePool *pool, Subtree left, Subtree right, const TSLanguage *language
);
MutableSubtree wb_ts_subtree_finish_node(SubtreePool *pool, SubtreeHeapData *data, TSSymbol symbol,
                                         uint32_t child_count, unsigned production_id,
                                         const TSLanguage *language);
MutableSubtree wb_ts_subtree_new_node(
  SubtreePool *pool,
  TSSymbol symbol,
  SubtreeArray *children,
  unsigned production_id,
  const TSLanguage *language
);
MutableSubtree wb_ts_subtree_init_scratch_node(SubtreePool *pool, TSSymbol symbol,
                                               SubtreeArray *scratch_trees, unsigned production_id,
                                               const TSLanguage *language);
Subtree wb_ts_subtree_new_error_node(
  SubtreePool *pool,
  SubtreeArray *children,
  bool extra,
  const TSLanguage *language
);
Subtree wb_ts_subtree_new_missing_leaf(
  SubtreePool *pool,
  TSSymbol symbol,
  Length padding,
  const TSLanguage *language
);
void wb_ts_subtree_compact_identifiers(SubtreePool *, MutableSubtree);
Subtree wb_ts_subtree_set_identifier_roles(SubtreePool *, Subtree, uint32_t);
MutableSubtree wb_ts_subtree_make_mut(SubtreePool *pool, Subtree self);
void wb_ts_subtree_retain(Subtree self);
void wb_ts_subtree_release(SubtreePool *pool, Subtree self);
void wb_ts_subtree_recycle_lengths(SubtreePool *pool, SubtreeHeapData *node);
int wb_ts_subtree_compare(Subtree left, Subtree right, SubtreePool *pool);
uint32_t wb_ts_subtree_unshared_child_count(Subtree self, const TSLanguage *language);
void wb_ts_subtree_set_symbol(
  SubtreePool *pool, MutableSubtree *self, TSSymbol symbol, const TSLanguage *language
);
unsigned wb_ts_subtree_compress(SubtreePool *pool, MutableSubtree self, unsigned count,
                                const TSLanguage *language, MutableSubtreeArray *stack);
void wb_ts_subtree_summarize_children(SubtreePool *pool, MutableSubtree self, const TSLanguage *language);

typedef struct {
  bool include_all;
  bool pretty;
  size_t initial_indent_level;
} SubtreeStringOptions;

char *wb_ts_subtree_string(
  Subtree self, TSSymbol alias_symbol, bool alias_is_named,
  const TSLanguage *language, SubtreeStringOptions options
);
void wb_ts_subtree_print_dot_graph(Subtree self, const TSLanguage *language, FILE *f);

static inline uint64_t ts_subtree_inline_raw(uint64_t bits) {
#if TS_BIG_ENDIAN && TS_PTR_SIZE == 32
  return (bits >> 32) | (bits << 32);
#else
  return bits;
#endif
}

static inline bool ts_subtree_is_inline(Subtree self) {
  return ((uintptr_t)self.ptr & 1u) != 0;
}

static inline bool ts_mutable_subtree_is_inline(MutableSubtree self) {
  return ((uintptr_t)self.ptr & 1u) != 0;
}

static inline Subtree ts_subtree_from_ptr(const SubtreeHeapData *ptr) {
  Subtree result = {.bits = 0};
  result.ptr = ptr;
  return result;
}

static inline MutableSubtree ts_mutable_subtree_from_ptr(SubtreeHeapData *ptr) {
  MutableSubtree result = {.bits = 0};
  result.ptr = ptr;
  return result;
}

static inline bool ts_subtree_heap_flag(const SubtreeHeapData *data, uint8_t flag) {
  return (data->flags & flag) != 0;
}

static inline void ts_subtree_heap_set_flag(SubtreeHeapData *data, uint8_t flag, bool value) {
  if (value) {
    data->flags |= flag;
  } else {
    data->flags &= (uint8_t)~flag;
  }
}

static inline uint8_t ts_subtree_heap_ref_count(const SubtreeHeapData *data) {
  return data->ref_count;
}

static inline TSSymbol ts_subtree_symbol(Subtree self) {
  return ts_subtree_is_inline(self)
    ? (TSSymbol)((ts_subtree_inline_raw(self.bits) >> SUBTREE_INLINE_SYMBOL_SHIFT) & SUBTREE_INLINE_SYMBOL_MASK)
    : self.ptr->symbol;
}

static inline bool ts_subtree_visible(Subtree self) {
  return ts_subtree_is_inline(self)
    ? (ts_subtree_inline_raw(self.bits) & SUBTREE_INLINE_VISIBLE) != 0
    : ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_VISIBLE);
}

static inline bool ts_subtree_named(Subtree self) {
  return ts_subtree_is_inline(self)
    ? (ts_subtree_inline_raw(self.bits) & SUBTREE_INLINE_NAMED) != 0
    : ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_NAMED);
}

static inline bool ts_subtree_extra(Subtree self) {
  return ts_subtree_is_inline(self)
    ? (ts_subtree_inline_raw(self.bits) & SUBTREE_INLINE_EXTRA) != 0
    : ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_EXTRA);
}

static inline bool ts_subtree_missing(Subtree self) {
  return ts_subtree_is_inline(self)
    ? (ts_subtree_inline_raw(self.bits) & SUBTREE_INLINE_MISSING) != 0
    : self.ptr->child_count == 0 && ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_MISSING);
}

static inline bool ts_subtree_has_external_tokens(Subtree self) {
  return ts_subtree_is_inline(self)
    ? (ts_subtree_inline_raw(self.bits) & SUBTREE_INLINE_EXTERNAL) != 0
    : ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_HAS_EXTERNAL_TOKENS);
}

static inline uint32_t ts_subtree_identifier_roles(Subtree self) {
  return self.ptr && !ts_subtree_is_inline(self) && self.ptr->child_count == 0 ? self.ptr->identifier_roles : 0;
}

static inline uint32_t ts_subtree_scanner_state_id(Subtree self) {
  if (ts_subtree_is_inline(self)) {
    uint64_t raw = ts_subtree_inline_raw(self.bits);
    if (!(raw & SUBTREE_INLINE_SCANNER_STATE)) return 0;
    return (uint32_t)(raw >> SUBTREE_INLINE_PAD_COLS_SHIFT);
  }
  if (
    self.ptr &&
    ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_HAS_EXTERNAL_TOKENS)
  ) {
    return self.ptr->scanner_state_id;
  }
  return 0;
}

static inline size_t ts_subtree_alloc_size(uint32_t child_count) {
  return child_count * sizeof(Subtree) + sizeof(SubtreeHeapData);
}

static inline bool ts_subtree_trailing_extra(Subtree self) {
  return ts_subtree_extra(self) || (
    !ts_subtree_is_inline(self) &&
    self.ptr->child_count > 0 &&
    ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_TRAILING_EXTRA)
  );
}

#define ts_subtree_children(self) \
  (ts_subtree_is_inline((Subtree) {.bits = (self).bits}) ? (Subtree *)NULL : (Subtree *)((self).ptr) - (self).ptr->child_count)

static inline void ts_subtree_set_extra(MutableSubtree *self, bool is_extra) {
  if (ts_mutable_subtree_is_inline(*self)) {
    uint64_t raw = ts_subtree_inline_raw(self->bits);
    raw = is_extra ? (raw | SUBTREE_INLINE_EXTRA) : (raw & ~SUBTREE_INLINE_EXTRA);
    self->bits = ts_subtree_inline_raw(raw);
  } else {
    ts_subtree_heap_set_flag(self->ptr, SUBTREE_FLAG_EXTRA, is_extra);
  }
}

// Each half stores a 15-bit byte count and an 8-bit row and column. On
// one line the column equals the byte count. An odd word instead points
// to both full lengths in the tree's arena.
static inline Length ts_subtree_short_length(uint32_t bits) {
  uint32_t bytes = (bits >> 1) & 0x7fff;
  uint32_t rows = (bits >> 16) & 0xff;
  return (Length) {.bytes = bytes, .extent = {rows, rows ? bits >> 24 : bytes}};
}

static inline LengthSlot *ts_subtree_long_lengths(uint64_t bits) {
  return (LengthSlot *)(uintptr_t)(bits - 1);
}

static inline Length ts_subtree_heap_padding(const SubtreeHeapData *data) {
  return data->lengths & 1
    ? ts_subtree_long_lengths(data->lengths)->value.padding
    : ts_subtree_short_length((uint32_t)data->lengths);
}

static inline Length ts_subtree_heap_size(const SubtreeHeapData *data) {
  return data->lengths & 1
    ? ts_subtree_long_lengths(data->lengths)->value.size
    : ts_subtree_short_length((uint32_t)(data->lengths >> 32));
}

static inline Length ts_subtree_padding(Subtree self) {
  if (ts_subtree_is_inline(self)) {
    uint64_t raw = ts_subtree_inline_raw(self.bits);
    Length result = {
      .bytes = (uint32_t)((raw >> SUBTREE_INLINE_PAD_BYTES_SHIFT) & SUBTREE_INLINE_PAD_BYTES_MASK),
      .extent = {
        (uint32_t)((raw >> SUBTREE_INLINE_PAD_ROWS_SHIFT) & SUBTREE_INLINE_PAD_ROWS_MASK),
        (uint32_t)((raw >> SUBTREE_INLINE_PAD_COLS_SHIFT) & SUBTREE_INLINE_PAD_COLS_MASK),
      },
    };
    if (raw & SUBTREE_INLINE_SCANNER_STATE) result.extent.column = result.bytes - result.extent.row;
    return result;
  }
  return ts_subtree_heap_padding(self.ptr);
}

static inline Length ts_subtree_size(Subtree self) {
  if (ts_subtree_is_inline(self)) {
    uint32_t bytes = (uint32_t)((ts_subtree_inline_raw(self.bits) >> SUBTREE_INLINE_SIZE_SHIFT) & SUBTREE_INLINE_SIZE_MASK);
    Length result = {.bytes = bytes, .extent = {0, bytes}};
    return result;
  }
  return ts_subtree_heap_size(self.ptr);
}

static inline Length ts_subtree_total_size(Subtree self) {
  return length_add(ts_subtree_padding(self), ts_subtree_size(self));
}

static inline uint32_t ts_subtree_padding_bytes(Subtree self) {
  return ts_subtree_padding(self).bytes;
}

static inline uint32_t ts_subtree_size_bytes(Subtree self) {
  return ts_subtree_size(self).bytes;
}

static inline uint32_t ts_subtree_total_bytes(Subtree self) {
  return ts_subtree_padding_bytes(self) + ts_subtree_size_bytes(self);
}

static inline uint32_t ts_subtree_child_count(Subtree self) {
  return ts_subtree_is_inline(self) ? 0 : self.ptr->child_count;
}

static inline uint32_t ts_subtree_stack_link_count(Subtree self) {
  return self.ptr && !ts_subtree_is_inline(self) && ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_EXTRA_GROUP)
    ? self.ptr->stack_link_count
    : 1;
}

static inline uint32_t ts_subtree_repeat_depth(Subtree self) {
  return ts_subtree_is_inline(self) || ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_EXTRA_GROUP)
    ? 0
    : self.ptr->repeat_depth;
}

static inline uint32_t ts_subtree_is_repetition(Subtree self) {
  return ts_subtree_is_inline(self)
    ? 0
    : !ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_NAMED) &&
      !ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_VISIBLE) &&
      self.ptr->child_count != 0;
}

static inline uint32_t ts_subtree_visible_descendant_count(Subtree self) {
  return (ts_subtree_is_inline(self) || self.ptr->child_count == 0)
    ? 0
    : self.ptr->visible_descendant_count;
}

static inline uint32_t ts_subtree_visible_child_count(Subtree self) {
  return ts_subtree_child_count(self) > 0 ? self.ptr->visible_child_count : 0;
}

static inline uint32_t ts_subtree__error_extent_cost(const SubtreePool *pool, Length size) {
  return
    ERROR_COST_PER_RECOVERY +
    ERROR_COST_PER_SKIPPED_CODE_UNIT * (size.bytes >> pool->code_unit_shift) +
    ERROR_COST_PER_SKIPPED_LINE * size.extent.row;
}

static inline uint32_t ts_subtree_error_cost(Subtree self) {
  if (ts_subtree_missing(self)) {
    return ERROR_COST_PER_MISSING_TREE + ERROR_COST_PER_RECOVERY;
  }
  return ts_subtree_is_inline(self) ? 0 : self.ptr->error_cost;
}

static inline bool ts_subtree_has_completed_prefix(Subtree self) {
  if (ts_subtree_child_count(self) == 0) return false;
  return ts_subtree_error_cost(self) == 0 || (
    !ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_VISIBLE) &&
    ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_COMPLETED_PREFIX)
  );
}

static inline TSRoleRank ts_subtree_dynamic_precedence(Subtree self) {
  if (ts_subtree_child_count(self) == 0 || ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_EXTRA_GROUP)) {
    return 0;
  }
  return self.ptr->dynamic_precedence;
}

static inline uint16_t ts_subtree_production_id(Subtree self) {
  if (ts_subtree_child_count(self) > 0 && !ts_subtree_heap_flag(self.ptr, SUBTREE_FLAG_EXTRA_GROUP)) {
    return self.ptr->production_id;
  }
  return 0;
}

static inline bool ts_subtree_is_error(Subtree self) {
  return ts_subtree_symbol(self) == ts_builtin_sym_error;
}

static inline bool ts_subtree_is_eof(Subtree self) {
  return ts_subtree_symbol(self) == ts_builtin_sym_end;
}

static inline Subtree ts_subtree_from_mut(MutableSubtree self) {
  return (Subtree) {.bits = self.bits};
}

static inline MutableSubtree ts_subtree_to_mut_unsafe(Subtree self) {
  return (MutableSubtree) {.bits = self.bits};
}

#ifdef __cplusplus
}
#endif

#endif  // TREE_SITTER_SUBTREE_H_
