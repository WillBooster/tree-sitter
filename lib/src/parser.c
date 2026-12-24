#include <stdio.h>
#include <limits.h>
#include <stdbool.h>
#include <inttypes.h>
#include "tree_sitter/api.h"
#include "./alloc.h"
#include "./array.h"
#include "./error_costs.h"
#include "./language.h"
#include "./name_map.h"
#include "./length.h"
#include "./lexer.h"
#include "./lex_table.h"
#include "./stack.h"
#include "./subtree.h"
#include "./table_cache.h"
#include "./tree.h"
#include "./ts_assert.h"
#include "./unicode.h"
#include "./wasm_store.h"

#define LOG(...)                                                                            \
  if (self->lexer.logger.log || self->dot_graph_file) {                                     \
    snprintf(self->lexer.debug_buffer, TREE_SITTER_SERIALIZATION_BUFFER_SIZE, __VA_ARGS__); \
    ts_parser__log(self);                                                                   \
  }

#define LOG_LOOKAHEAD(symbol_name, size)                  \
  if (self->lexer.logger.log || self->dot_graph_file) {   \
    ts_parser__log_lookahead(self, symbol_name, size);    \
  }

#ifdef __wasm__
#define LOG_STACK() ((void)0)
#define LOG_TREE(tree) ((void)(tree))
#else
#define LOG_STACK()                                                              \
  if (self->dot_graph_file) {                                                    \
    wb_ts_stack_print_dot_graph(self->stack, self->language, self->dot_graph_file); \
    fputs("\n\n", self->dot_graph_file);                                         \
  }

#define LOG_TREE(tree)                                                      \
  if (self->dot_graph_file) {                                               \
    wb_ts_subtree_print_dot_graph(tree, self->language, self->dot_graph_file); \
    fputs("\n", self->dot_graph_file);                                      \
  }
#endif

#define SYM_NAME(symbol) wb_ts_language_symbol_name(self->language, symbol)

#define TREE_NAME(tree) SYM_NAME(ts_subtree_symbol(tree))

#define MAX_VERSION_COUNT_OVERFLOW 4
#define MAX_ENDING_TOKEN_COUNT 32
// Bounds the reductions followed to find the constructs that the end of the input leaves open. An `else if` branch in C
// takes about eight. Must be a power of two.
#define MAX_REACHABLE_STATE_COUNT 8192
#ifndef TREE_SITTER_MAX_VERSION_COUNT
#define TREE_SITTER_MAX_VERSION_COUNT 6
#endif
_Static_assert(
  (TREE_SITTER_MAX_VERSION_COUNT) > 0 &&
  (TREE_SITTER_MAX_VERSION_COUNT) <= UINT_MAX - MAX_VERSION_COUNT_OVERFLOW,
  "TREE_SITTER_MAX_VERSION_COUNT must be positive and leave room for overflow versions"
);
static const unsigned MAX_VERSION_COUNT = (TREE_SITTER_MAX_VERSION_COUNT) | 0;
static const unsigned MAX_SUMMARY_DEPTH = 16;
// Bounds how many reductions error recovery performs in a row on one stack version without reaching a shift, in case a
// parse table's reductions never reach one. A chain that does reach one grows with the nesting depth of the input (about
// four reductions per level of nested Kotlin if-expressions), so the bound must stay far above realistic nesting.
static const unsigned MAX_CHAINED_REDUCTION_COUNT = 4096;
// Bounds the tokens inserted at the end of the input to close nested constructs, because every one tries many tokens.
static const unsigned MAX_CLOSING_TOKEN_COUNT = 64;
// Bounds the readings of the input that are kept after each of these tokens.
static const unsigned MAX_CLOSED_READING_COUNT = 16;
// Bounds the comments skipped to find the opening token of a construct.
static const unsigned MAX_OPENING_TOKEN_DISTANCE = 256;
// Bounds the error-containing versions created during one pass over the stack that advance in the same pass while a
// version at least as good is already ahead of them. A chain of nested expressions with an ambiguous repair at each
// level creates one per level, which made recovery take time cubic in the depth. On the example corpora of the
// WillBooster grammars, 64 turned a Kotlin file into one ERROR node.
static const unsigned MAX_FORKS_PER_PASS = 128;
// Bounds the reductions of a pass in the same way, because each version can reduce the whole nested expression. The next
// passes pay off what exceeds this allowance. Smaller ones gave some Kotlin files larger ERROR nodes.
static const unsigned MAX_REDUCTIONS_PER_PASS = 2048;
// Merging fewer forks before condensation compares their error costs gave some C++ repairs an additional ERROR node.
static const unsigned MAX_UNMERGED_FORKS_PER_PASS = 16;
// Bounds the reductions that each error after the first performs beyond the nodes added since the previous error.
// Without it, every error inside a deeply nested construct rebuilds the whole construct. Recovery looks only
// MAX_SUMMARY_DEPTH entries deep, but ambiguous constructs take many reductions per entry: on the C++ example corpus, a
// limit of 128 turned the rest of a file into one ERROR node.
static const unsigned MAX_REPEATED_REDUCTION_COUNT = 256;
// Bounds the stack nodes that the dry runs of all missing tokens on one stack version visit. Beyond it, tokens are
// inserted for real.
static const unsigned MAX_DRY_RUN_STEPS = 512;
#define DRY_RUN_MEMO_SIZE 64
static const unsigned MAX_COST_DIFFERENCE = 18 * ERROR_COST_PER_SKIPPED_TREE;
// A recovery stays provisional, which protects it and its competitors from pruning, until an error-containing reduction
// reaches the root. Inside a construct spanning the rest of the file (a C++ namespace, a C include guard), that happens
// only at EOF, so every competing recovery path stays alive and the parse takes about twice as long. A recovery whose
// version has pushed this many more nodes counts as confirmed; on the C and C++ example corpora, smaller bounds leave
// more C files with additional ERROR nodes.
static const unsigned MAX_PROVISIONAL_RECOVERY_NODE_COUNT = 300;
static const unsigned OP_COUNT_PER_PARSER_CALLBACK_CHECK = 100;

typedef struct {
  uint64_t hash;
  uint32_t offset;
  uint32_t length;
  uint32_t left;
  uint32_t right;
  uint32_t level;
} ScannerStateEntry;

typedef struct ScannerStateTable {
  Array(char) bytes;
  Array(ScannerStateEntry) entries;
  Array(uint32_t) buckets;
  uint64_t seed;
} ScannerStateTable;

typedef struct {
  LookaheadToken token;
  uint32_t scanner_state_id;
  uint32_t byte_index;
  bool after_extra;
} TokenCache;

typedef struct {
  Subtree tree;
  uint32_t value;
} NameSubtreeValue;

typedef struct {
  uint32_t parent;
  uint32_t opening_byte;
  uint32_t names;
  uint32_t locals;
  uint32_t entry_names;
  uint32_t entry_locals;
  uint32_t joined_locals;
  uint32_t pending;
  uint32_t invalidated;
  uint32_t pending_scope;
  uint32_t closing_destination;
  uint32_t transferred_names;
  uint32_t joined_names;
  uint32_t joined_invalidated;
  uint32_t file_names;
  uint32_t joined_file_names;
  uint32_t captures;
  uint16_t scope;
  uint16_t collect_locals;
  bool transparent;
  bool choice;
  bool has_prior;
  bool has_otherwise;
} NameScope;

_Static_assert(sizeof(NameScope) == 76, "interned scope records must have no padding");

typedef struct {
  uint32_t left, right, index;
} ScopeJoinStep;

typedef struct {
  ScannerStateTable scopes;
  uint32_t cached_scopes[16];
  NameMapPool maps;
  ScannerStateTable ranks;
  IdentifierBytes name_bytes;
  struct {
    uint32_t start, size, key;
  } name_keys[16];
  ScannerStateTable scope_pairs;
  Array(uint32_t) pair_results;
  Array(ScopeJoinStep) scope_join_path;
  ScannerStateTable subtree_keys;
  Array(NameSubtreeValue) subtree_values;
  Array(TSNode) spine_nodes;
} NameRolesWorkspace;

typedef struct {
  const StackNode *node;
  uint32_t pop_count;
  TSSymbol symbol;
} DryRunStep;

// A parse state that reductions for some token can lead to. Unless it is the head of a version, a reduced node that is
// only assumed lies between `node` and `state`.
typedef struct {
  const StackNode *node;
  TSStateId state;
  bool is_head;
  uint32_t slot;
} ReachableState;

// A construct by the node below its first child and its symbol.
typedef struct {
  const StackNode *node;
  TSSymbol symbol;
} OpenConstruct;

typedef enum {
  StateEndingUnknown,
  StateEndingImpossible,
  StateEndingPossible,
  // The token can be a construct by itself, such as an empty statement.
  StateEndingOnlyChild,
} StateEnding;

struct TSParser {
  Lexer lexer;
  Stack *stack;
  SubtreePool tree_pool;
  ScannerStateTable scanner_states;
  const TSLanguage *language;
  TSWasmStore *wasm_store;
  ReduceActionSet reduce_actions;
  Subtree finished_tree;
  SubtreeArray trailing_extras;
  SubtreeArray trailing_extras2;
  SubtreeArray scratch_trees;
  StackBudgetChoices budget_choices;
  Array(DryRunStep) dry_run_steps;
  Array(ReachableState) reachable_states;
  Array(uint32_t) reachable_state_slots;
  // Caches by parse state whether the token that leads to it can end a construct.
  Array(uint8_t) state_endings;
  Array(OpenConstruct) closable_constructs;
  TokenCache token_cache;
  struct {
    uint32_t byte;
    uint32_t scanner_state_id;
    uint32_t context_id;
    bool valid;
    bool matched;
  } extra_eof;
  void *external_scanner_payload;
  FILE *dot_graph_file;
  unsigned accept_count;
  uint64_t operation_count;
  uint64_t total_operation_count;
  uint64_t max_operations;
  StackVersion accept_version;
  StackSliceArray accept_slices;
  uint32_t accept_index;
  bool accept_collected;
  bool accept_from_condense;
  unsigned accept_min_error_cost;
  TSParseOptions parse_options;
  TSParseState parse_state;
  bool has_scanner_error;
  bool canceled_balancing;
  bool exceeded_max_operations;
  bool has_error;
  bool performed_guard_repair;
  // Versions below this index are kept aside while the input is completed. Reductions neither merge into them nor count
  // them towards the version limit.
  uint32_t reserved_version_count;
  uint32_t reduction_debt;
  TableCache table_cache;
  NameRolesWorkspace *name_roles;
};

typedef struct {
  unsigned cost;
  unsigned node_count;
  TSRoleRank dynamic_precedence;
  bool is_in_error;
  bool is_paused;
  bool is_unconfirmed;
  uint64_t unconfirmed_recovery;
} ErrorStatus;

typedef enum {
  ErrorComparisonTakeLeft,
  ErrorComparisonPreferLeft,
  ErrorComparisonNone,
  ErrorComparisonPreferRight,
  ErrorComparisonTakeRight,
} ErrorComparison;

typedef struct {
  const char *string;
  uint32_t length;
} TSStringInput;

// StringInput

static const char *ts_string_input_read(
  void *_self,
  uint32_t byte,
  TSPoint point,
  uint32_t *length
) {
  (void)point;
  TSStringInput *self = (TSStringInput *)_self;
  if (byte >= self->length) {
    *length = 0;
    return "";
  } else {
    *length = self->length - byte;
    return self->string + byte;
  }
}

// Parser - Private

static void ts_parser__log(TSParser *self) {
  if (self->lexer.logger.log) {
    self->lexer.logger.log(
      self->lexer.logger.payload,
      TSLogTypeParse,
      self->lexer.debug_buffer
    );
  }

  if (self->dot_graph_file) {
    fprintf(self->dot_graph_file, "graph {\nlabel=\"");
    for (char *chr = &self->lexer.debug_buffer[0]; *chr != 0; chr++) {
      if (*chr == '"' || *chr == '\\') fputc('\\', self->dot_graph_file);
      fputc(*chr, self->dot_graph_file);
    }
    fprintf(self->dot_graph_file, "\"\n}\n\n");
  }
}

static char ts_parser__log_escape(char c) {
  switch (c) {
    case '\t': return 't';
    case '\n': return 'n';
    case '\v': return 'v';
    case '\f': return 'f';
    case '\r': return 'r';
    case '\\': return '\\';
    default: return 0;
  }
}

static void ts_parser__log_lookahead(TSParser *self, const char *symbol, uint32_t size) {
  char *buf = self->lexer.debug_buffer;
  size_t capacity = sizeof(self->lexer.debug_buffer);
  static const char prefix[] = "lexed_lookahead sym:";
  size_t off = sizeof(prefix) - 1;
  memcpy(buf, prefix, off);
  for (; *symbol; symbol++) {
    char escape = ts_parser__log_escape(*symbol);
    if (off + (escape ? 2u : 1u) >= capacity) {
      U8_TRUNCATE_IF_INCOMPLETE(buf, sizeof(prefix) - 1, off);
      break;
    }
    if (escape) buf[off++] = '\\';
    buf[off++] = escape ? escape : *symbol;
  }
  snprintf(buf + off, capacity - off, ", size:%u", (unsigned)size);
  ts_parser__log(self);
}

static void ts_parser__log_version_limit(
  TSParser *self,
  const char *operation,
  StackVersion version,
  bool limit_reached
) {
  if (!limit_reached) return;
  LOG("version_limit operation:%s, version:%u, limit:%u, overflow:%u, halted:%u",
    operation, version, MAX_VERSION_COUNT, MAX_VERSION_COUNT_OVERFLOW,
    wb_ts_stack_halted_version_count(self->stack));
}

// code-gauge-allow functionCognitiveComplexity -- compares version status before recovery cost and precedence
static ErrorComparison ts_parser__compare_versions(
  TSParser *self,
  ErrorStatus a,
  ErrorStatus b
) {
  (void)self;
  if (!a.is_in_error && b.is_in_error) {
    if (a.cost < b.cost) {
      return ErrorComparisonTakeLeft;
    } else {
      return ErrorComparisonPreferLeft;
    }
  }

  if (a.is_in_error && !b.is_in_error) {
    if (b.cost < a.cost) {
      return ErrorComparisonTakeRight;
    } else {
      return ErrorComparisonPreferRight;
    }
  }

  if (a.cost < b.cost) {
    if ((b.cost - a.cost) * (1 + a.node_count) > MAX_COST_DIFFERENCE) {
      return ErrorComparisonTakeLeft;
    } else {
      return ErrorComparisonPreferLeft;
    }
  }

  if (b.cost < a.cost) {
    if ((a.cost - b.cost) * (1 + b.node_count) > MAX_COST_DIFFERENCE) {
      return ErrorComparisonTakeRight;
    } else {
      return ErrorComparisonPreferRight;
    }
  }

  if (ts_rank_better(self->tree_pool.role_store, a.dynamic_precedence, b.dynamic_precedence)) {
    return ErrorComparisonPreferLeft;
  }
  if (ts_rank_better(self->tree_pool.role_store, b.dynamic_precedence, a.dynamic_precedence)) {
    return ErrorComparisonPreferRight;
  }
  return ErrorComparisonNone;
}

// A recovery can resume inside a construct the input never closes. Until it reaches the root
// state or outlives MAX_PROVISIONAL_RECOVERY_NODE_COUNT, its lower error cost must not discard
// another resumed parse.
// Paused heads have not tried recovery for their lookahead yet; an active head
// alone is not evidence that their continuation cannot finish the construct.
static ErrorComparison ts_parser__compare_ranked_versions(
  TSParser *self,
  ErrorStatus higher,
  ErrorStatus lower
) {
  ErrorComparison comparison = ts_parser__compare_versions(self, higher, lower);
  bool displaces_higher = comparison == ErrorComparisonPreferRight || comparison == ErrorComparisonTakeRight;
  bool paused_recovery = higher.is_paused && higher.unconfirmed_recovery;
  bool has_unconfirmed_recovery = lower.unconfirmed_recovery &&
    lower.unconfirmed_recovery != higher.unconfirmed_recovery;
  if (self->performed_guard_repair && higher.is_in_error && lower.is_in_error &&
      lower.unconfirmed_recovery != higher.unconfirmed_recovery) {
    if (comparison == ErrorComparisonTakeLeft && lower.unconfirmed_recovery) return ErrorComparisonPreferLeft;
    if (comparison == ErrorComparisonTakeRight && higher.unconfirmed_recovery) return ErrorComparisonPreferRight;
  }
  if (comparison == ErrorComparisonTakeLeft && higher.unconfirmed_recovery &&
      higher.unconfirmed_recovery != lower.unconfirmed_recovery &&
      (!lower.is_in_error || lower.is_paused)) {
    return ErrorComparisonPreferLeft;
  }
  if (displaces_higher &&
      (lower.is_unconfirmed || has_unconfirmed_recovery || paused_recovery) &&
      (!higher.is_in_error || paused_recovery || (has_unconfirmed_recovery && higher.is_paused))) {
    return lower.is_unconfirmed ? ErrorComparisonNone : ErrorComparisonPreferRight;
  }
  return comparison;
}

static ErrorStatus ts_parser__version_status(
  TSParser *self,
  StackVersion version
) {
  unsigned cost = wb_ts_stack_error_cost(self->stack, version);
  bool is_paused = wb_ts_stack_is_paused(self->stack, version);
  if (is_paused) cost += ERROR_COST_PER_SKIPPED_TREE;
  return (ErrorStatus) {
    .cost = cost,
    .node_count = wb_ts_stack_node_count_since_error(self->stack, version),
    .dynamic_precedence = wb_ts_stack_dynamic_precedence(self->stack, version),
    .is_in_error = is_paused || wb_ts_stack_state(self->stack, version) == ERROR_STATE,
    .is_paused = is_paused,
    .is_unconfirmed = wb_ts_stack_has_unconfirmed_missing_token(self->stack, version),
    .unconfirmed_recovery = wb_ts_stack_unconfirmed_recovery(self->stack, version),
  };
}

static bool ts_parser__finished_cost_is_bound(const TSParser *self) {
  return self->finished_tree.ptr && (!self->performed_guard_repair || !ts_subtree_error_cost(self->finished_tree));
}

static bool ts_parser__better_version_exists(
  TSParser *self,
  StackVersion version,
  unsigned version_count,
  unsigned cost
) {
  if (ts_parser__finished_cost_is_bound(self) && ts_subtree_error_cost(self->finished_tree) <= cost) {
    return true;
  }

  Length position = wb_ts_stack_position(self->stack, version);
  ErrorStatus status = {
    .cost = cost,
    .is_in_error = false,
    .dynamic_precedence = wb_ts_stack_dynamic_precedence(self->stack, version),
    .node_count = wb_ts_stack_node_count_since_error(self->stack, version),
  };

  for (StackVersion i = 0; i < version_count; i++) {
    if (i == version ||
        !wb_ts_stack_is_active(self->stack, i) ||
        wb_ts_stack_position(self->stack, i).bytes < position.bytes) continue;
    ErrorStatus status_i = ts_parser__version_status(self, i);
    if (status_i.is_unconfirmed || status_i.unconfirmed_recovery) continue;
    switch (ts_parser__compare_versions(self, status, status_i)) {
      case ErrorComparisonTakeRight:
        return true;
      case ErrorComparisonPreferRight:
        if (wb_ts_stack_can_merge(self->stack, i, version)) return true;
        break;
      default:
        break;
    }
  }

  return false;
}

static bool ts_parser__should_prune_recovery(
  TSParser *self,
  StackVersion version,
  unsigned current_cost,
  unsigned skipped_trees,
  unsigned skipped_bytes,
  unsigned skipped_rows
) {
  unsigned version_count = wb_ts_stack_version_count(self->stack);
  if (!self->finished_tree.ptr && version_count == 1) return false;

  unsigned cost = current_cost +
    skipped_trees * ERROR_COST_PER_SKIPPED_TREE +
    skipped_bytes * ERROR_COST_PER_SKIPPED_CHAR +
    skipped_rows * ERROR_COST_PER_SKIPPED_LINE;
  return ts_parser__better_version_exists(self, version, version_count, cost);
}

static void ts_parser__external_scanner_create(
  TSParser *self
) {
  if (self->language && self->language->external_scanner.states) {
    if (wb_ts_language_is_wasm(self->language)) {
      self->external_scanner_payload = (void *)(uintptr_t)wb_ts_wasm_store_call_scanner_create(
        self->wasm_store
      );
      if (wb_ts_wasm_store_has_error(self->wasm_store)) {
        self->has_scanner_error = true;
      }
    } else if (self->language->external_scanner.create) {
      self->external_scanner_payload = self->language->external_scanner.create();
    }
  }
}

static void ts_parser__external_scanner_destroy(
  TSParser *self
) {
  if (
    self->language &&
    self->external_scanner_payload &&
    self->language->external_scanner.destroy &&
    !wb_ts_language_is_wasm(self->language)
  ) {
    self->language->external_scanner.destroy(
      self->external_scanner_payload
    );
  }
  self->external_scanner_payload = NULL;
}

static unsigned ts_parser__external_scanner_serialize(TSParser *self) {
  uint32_t length = wb_ts_language_is_wasm(self->language)
    ? wb_ts_wasm_store_call_scanner_serialize(
        self->wasm_store, (uintptr_t)self->external_scanner_payload, self->lexer.debug_buffer
      )
    : self->language->external_scanner.serialize(
        self->external_scanner_payload, self->lexer.debug_buffer
      );
  if (wb_ts_language_is_wasm(self->language) && wb_ts_wasm_store_has_error(self->wasm_store)) {
    self->has_scanner_error = true;
  }
  ts_assert(length <= TREE_SITTER_SERIALIZATION_BUFFER_SIZE);
  return length;
}

static uint32_t scanner_state_table_intern(
  ScannerStateTable *self,
  const char *data,
  uint32_t length
);

static void ts_parser__external_scanner_deserialize(
  TSParser *self,
  const char *data,
  uint32_t length
) {
  if (wb_ts_language_is_wasm(self->language)) {
    wb_ts_wasm_store_call_scanner_deserialize(
      self->wasm_store, (uintptr_t)self->external_scanner_payload, data, length
    );
    if (wb_ts_wasm_store_has_error(self->wasm_store)) self->has_scanner_error = true;
  } else {
    self->language->external_scanner.deserialize(self->external_scanner_payload, data, length);
  }
}

static const char *scanner_state_table_get(
  const ScannerStateTable *self,
  uint32_t id,
  uint32_t *length
) {
  if (id == 0) {
    *length = 0;
    return NULL;
  }
  ScannerStateEntry entry = self->entries.contents[id - 1];
  *length = entry.length;
  return self->bytes.contents + entry.offset;
}

static bool ts_parser__external_scanner_scan(
  TSParser *self,
  TSStateId external_lex_state
) {
  if (wb_ts_language_is_wasm(self->language)) {
    bool result = wb_ts_wasm_store_call_scanner_scan(
      self->wasm_store,
      (uintptr_t)self->external_scanner_payload,
      external_lex_state * ts_language_external_state_stride(self->language)
    );
    if (wb_ts_wasm_store_has_error(self->wasm_store)) {
      self->has_scanner_error = true;
    }
    return result;
  } else {
    const bool *valid_external_tokens = ts_language_enabled_external_tokens(
      self->language,
      external_lex_state
    );
    return self->language->external_scanner.scan(
      self->external_scanner_payload,
      &self->lexer.data,
      valid_external_tokens
    );
  }
}

static inline TSLexerMode ts_parser__lex_mode_for_extra_context(TSLexerMode mode, bool after_extra);

static inline bool ts_parser__is_empty_internal_token_in_error_state(TSStateId, Subtree);

static bool ts_parser__can_reuse_cached_token(
  TSParser *self,
  StackVersion version,
  TSStateId state,
  LookaheadToken cached,
  bool leaf_after_extra,
  TableEntry *table_entry
) {
  TSSymbol leaf_symbol = ts_subtree_symbol(cached.subtree);
  bool is_immediate = wb_ts_language_symbol_metadata(self->language, leaf_symbol).immediate;
  bool after_extra = wb_ts_stack_after_extra(self->stack, version);
  if (after_extra != leaf_after_extra) return false;
  if (after_extra && is_immediate) {
    return false;
  }
  TSStateId leaf_state = cached.parse_state;
  if (
    leaf_state != state &&
    (leaf_symbol == self->language->keyword_capture_token || !ts_table_entry_is_reusable(self->table_cache.layout, table_entry)) &&
    cached.is_keyword_exact
  ) return false;

  TSLexerMode current_lex_mode = ts_parser__lex_mode_for_extra_context(
    wb_ts_language_lex_mode_for_state(self->language, state), after_extra
  );
  TSLexerMode leaf_lex_mode = ts_parser__lex_mode_for_extra_context(
    wb_ts_language_lex_mode_for_state(self->language, leaf_state), leaf_after_extra
  );

  // At the end of a non-terminal extra, the lexer returns NULL_LOOKAHEAD so the parser
  // reduces at symbol 0 rather than consuming the next token.
  if (current_lex_mode.lex_state == (uint16_t)(-1)) return false;

  if (ts_parser__is_empty_internal_token_in_error_state(state, cached.subtree)) return false;

  if (
    table_entry->action_count > 0 &&
    memcmp(&leaf_lex_mode, &current_lex_mode, sizeof(TSLexerMode)) == 0 &&
    (
      leaf_symbol != self->language->keyword_capture_token ||
      (!cached.is_keyword && leaf_state == state)
    )
  ) return true;

  if (ts_subtree_size(cached.subtree).bytes == 0 && leaf_symbol != ts_builtin_sym_end) return false;

  return current_lex_mode.external_lex_state == 0 && ts_table_entry_is_reusable(self->table_cache.layout, table_entry);
}

// The lexer ignores empty internal tokens in the error state, so a cached one is not reused there.
static inline bool ts_parser__is_empty_internal_token_in_error_state(TSStateId state, Subtree token) {
  return state == ERROR_STATE &&
    ts_subtree_total_bytes(token) == 0 &&
    ts_subtree_symbol(token) != ts_builtin_sym_end &&
    !ts_subtree_has_external_tokens(token);
}

typedef struct {
  TSLexerMode lex_mode;
  Length start_position;
  uint32_t external_scanner_state_id;
  uint32_t new_scanner_state_id;
  bool found_external_token;
  bool saw_empty_external;
  TSStateId extra_probe_caller;
  bool external_scanner_state_changed;
  bool error_mode;
  bool skipped_error;
  bool retry_internal;
  bool internal_eof;
  bool internal_already_failed;
  Length failed_internal_position;
  Length failed_internal_token_start;
  ColumnData failed_internal_column_data;
  int32_t first_error_character;
  Length error_start_position;
  Length error_end_position;
} LexLoopState;

static bool ts_parser__eof_token_is_usable(TSParser *, StackVersion, TSSymbol);
static inline void ts_parser__init_lex_loop(
  TSParser *, StackVersion, TSStateId, TSLexerMode, LexLoopState *
);
static inline bool ts_parser__lookup_keyword(TSParser *, bool *, TSSymbol *);
TS_SPEED_INLINE int ts_parser__try_lex_external(TSParser *, StackVersion, TSStateId, LexLoopState *);
TS_SPEED_INLINE bool ts_parser__reuse_ext_scan_cache(TSParser *, StackVersion, TSStateId, uint32_t, LexLoopState *, bool *);
TS_SPEED_INLINE int ts_parser__run_ext_scan(TSParser *, Length, LexLoopState *, bool *);
TS_SPEED_INLINE bool ts_parser__accept_empty_ext_token(
  TSParser *, StackVersion, TSStateId, const LexLoopState *
);
static inline bool ts_parser__can_cache_ext_scan(const TSParser *);
TS_SPEED_INLINE bool ts_parser__lex_internal_attempt(TSParser *, LexLoopState *);
static LookaheadToken ts_parser__get_extra_cached_token(TSParser *, StackVersion, TSStateId, size_t, uint32_t, uint8_t);
static inline bool ts_parser__can_reuse_extra_cached_token(TSParser *, StackVersion, TSStateId);
static inline bool ts_parser__can_accept_internal_token(TSParser *, TSStateId, bool, bool);
static inline bool ts_parser__resolve_empty_recovery_token(TSParser *, TSStateId, const LexLoopState *, bool);
static inline void ts_parser__enter_lex_error_mode(TSParser *, StackVersion, bool, LexLoopState *);
static inline void ts_parser__defer_failed_internal(TSParser *, LexLoopState *);
static inline bool ts_parser__advance_skipped_error(TSParser *, LexLoopState *);
TS_SPEED_INLINE LookaheadToken ts_parser__finish_lexed_token(
  TSParser *, StackVersion, TSStateId, const LexLoopState *, bool
);
TS_SPEED_INLINE bool ts_parser__resolve_keyword(
  TSParser *, StackVersion, TSStateId, TSSymbol *, bool *, bool *, bool
);
static bool ts_parser__recovery_accepts_keyword(
  TSParser *, StackVersion, TSStateId, TSSymbol
);
static Subtree ts_parser__new_decode_error_token(
  SubtreePool *, TSSymbol, Length, Length, const TSLanguage *
);

static bool ts_parser__check_lexer_progress(void *payload, unsigned operations) {
  TSParser *self = payload;
  self->total_operation_count += operations;
  if (self->max_operations && self->total_operation_count > self->max_operations) {
    self->exceeded_max_operations = true;
    return false;
  }
  return true;
}

// code-gauge-allow functionCognitiveComplexity -- coordinates external scanner, internal lexer, error mode, and skipped-error loop
// code-gauge-allow functionNcss -- coordinates external scanner, internal lexer, error mode, and skipped-error loop
static LookaheadToken ts_parser__lex(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state
) {
  TSLexerMode lex_mode = wb_ts_language_lex_mode_for_state(self->language, parse_state);
  if (lex_mode.lex_state == (uint16_t)-1) {
    LOG("no_lookahead_after_non_terminal_extra");
    return NULL_LOOKAHEAD;
  }

  LexLoopState st;
  ts_parser__init_lex_loop(self, version, parse_state, lex_mode, &st);
  ts_lexer_reset_fast(&self->lexer, st.start_position);

  for (bool did_iterate = false;; did_iterate = true) {
    if (did_iterate && !ts_parser__check_lexer_progress(self, 1)) return NULL_LOOKAHEAD;
    bool internal_only = st.retry_internal;
    st.retry_internal = false;

    if (st.lex_mode.external_lex_state != 0 && !internal_only) {
      int ext = ts_parser__try_lex_external(self, version, parse_state, &st);
      if (ext < 0) return NULL_LOOKAHEAD;
      if (ext > 0) break;
      if (!st.error_mode && self->token_cache.token.cache_kind == CachedExtraInternalFallback) {
        LookaheadToken internal = ts_parser__get_extra_cached_token(
          self, version, parse_state, st.start_position.bytes, st.external_scanner_state_id, CachedExtraInternalFallback
        );
        if (internal.subtree.ptr) return internal;
      }
    }

    bool found_token = ts_parser__lex_internal_attempt(self, &st);
    if (self->exceeded_max_operations) return NULL_LOOKAHEAD;
    if (internal_only && found_token && self->lexer.data.result_symbol == ts_builtin_sym_end) {
      st.internal_eof = true;
      wb_ts_lexer_reset(&self->lexer, st.start_position);
      continue;
    }
    found_token = ts_parser__resolve_empty_recovery_token(self, parse_state, &st, found_token);
    if (ts_parser__can_accept_internal_token(self, parse_state, st.error_mode, found_token)) break;

    if (!st.error_mode) {
      ts_parser__enter_lex_error_mode(self, version, found_token, &st);
      continue;
    }
    if (internal_only) {
      ts_parser__defer_failed_internal(self, &st);
      continue;
    }
    if (ts_parser__advance_skipped_error(self, &st)) break;
    if (self->exceeded_max_operations) return NULL_LOOKAHEAD;
  }

  return ts_parser__finish_lexed_token(self, version, parse_state, &st, false);
}

static inline void ts_parser__init_lex_loop(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state,
  TSLexerMode lex_mode,
  LexLoopState *st
) {
  st->lex_mode = ts_parser__lex_mode_for_extra_context(
    lex_mode, wb_ts_stack_after_extra(self->stack, version)
  );
  st->start_position = wb_ts_stack_position(self->stack, version);
  st->external_scanner_state_id = wb_ts_stack_external_scanner_state_id(self->stack, version);
  st->new_scanner_state_id = 0;
  st->found_external_token = false;
  st->saw_empty_external = false;
  st->extra_probe_caller = 0;
  st->external_scanner_state_changed = false;
  st->error_mode = parse_state == ERROR_STATE;
  st->skipped_error = false;
  st->retry_internal = false;
  st->internal_eof = false;
  st->internal_already_failed = false;
}

TS_SPEED_INLINE int ts_parser__try_lex_external(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state,
  LexLoopState *st
) {
  Length current_position = self->lexer.current_position;
  ColumnData column_data = self->lexer.column_data;
  bool found_token = false;
  if (!ts_parser__reuse_ext_scan_cache(self, version, parse_state, current_position.bytes, st, &found_token)) {
    if (ts_parser__run_ext_scan(self, current_position, st, &found_token) < 0) return -1;
  }
  if (found_token && self->lexer.token_end_position.bytes <= current_position.bytes) {
    st->saw_empty_external = true;
    found_token = ts_parser__accept_empty_ext_token(self, version, parse_state, st);
  }
  if (found_token) {
    st->found_external_token = true;
    return 1;
  }
  ts_lexer_reset_fast(&self->lexer, current_position);
  self->lexer.column_data = column_data;
  return 0;
}

static inline bool ts_parser__ext_scan_cache_matches(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state,
  uint32_t start_byte,
  const LexLoopState *st,
  const TSLexExtScanCache *c
) {
  if (
    !c->valid ||
    c->start_byte != start_byte ||
    c->external_lex_state != st->lex_mode.external_lex_state ||
    c->scanner_state_id != st->external_scanner_state_id
  ) return false;
  if (!c->extra_probe_caller) return true;
  return c->extra_probe_caller == parse_state &&
    (st->extra_probe_caller || wb_ts_stack_after_extra(self->stack, version));
}

TS_SPEED_INLINE bool ts_parser__reuse_ext_scan_cache(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state,
  uint32_t start_byte,
  LexLoopState *st,
  bool *found_token
) {
  bool can_cache = ts_parser__can_cache_ext_scan(self);
  if (!can_cache && !self->table_cache.layout.extra_returns) {
    return false;
  }
  for (unsigned i = 0; i < 2u; i++) {
    const TSLexExtScanCache *c = &self->lexer.ext_scan_cache[i];
    if (!can_cache && !c->extra_probe_caller) continue;
    if (!ts_parser__ext_scan_cache_matches(self, version, parse_state, start_byte, st, c)) continue;
    *found_token = c->found_token;
    if (!c->found_token) return true;
    self->lexer.token_start_position = c->token_start;
    self->lexer.token_end_position = c->token_end;
    self->lexer.data.result_symbol = c->result_symbol;
    self->lexer.recovered_opener_end = c->recovered_opener_end;
    self->lexer.token_has_decode_error = false;
    st->new_scanner_state_id = c->new_scanner_state_id;
    st->external_scanner_state_changed = c->new_scanner_state_id != st->external_scanner_state_id;
    return true;
  }
  return false;
}

static uint32_t ts_parser__save_scanner_state(
  TSParser *self,
  uint32_t previous_id,
  const char *previous_state,
  uint32_t previous_len
) {
  uint32_t length = ts_parser__external_scanner_serialize(self);
  if (self->has_scanner_error || !length) return 0;
  const char *data = self->lexer.debug_buffer;
  if (length == previous_len && memcmp(previous_state, data, length) == 0) return previous_id;
  return scanner_state_table_intern(&self->scanner_states, data, length);
}

TS_SPEED_INLINE int ts_parser__run_ext_scan(
  TSParser *self,
  Length current_position,
  LexLoopState *st,
  bool *found_token
) {
  LOG(
    "lex_external state:%d, row:%u, column:%u",
    st->lex_mode.external_lex_state,
    current_position.extent.row,
    current_position.extent.column
  );
  bool can_cache = ts_parser__can_cache_ext_scan(self);
  ts_lexer_start_fast(&self->lexer);
  uint32_t previous_len;
  const char *previous_state = scanner_state_table_get(
    &self->scanner_states, st->external_scanner_state_id, &previous_len
  );
  ts_parser__external_scanner_deserialize(self, previous_state, previous_len);
  ts_lexer_begin_external_scan(&self->lexer);
  bool found = ts_parser__external_scanner_scan(self, st->lex_mode.external_lex_state);
  ts_lexer_end_external_scan(&self->lexer, current_position, found);
  if (self->has_scanner_error || self->exceeded_max_operations) return -1;
  ts_lexer_finish_fast(&self->lexer);
  if (found) {
    st->new_scanner_state_id = ts_parser__save_scanner_state(
      self, st->external_scanner_state_id, previous_state, previous_len
    );
    if (self->has_scanner_error) return -1;
    st->external_scanner_state_changed = st->new_scanner_state_id != st->external_scanner_state_id;
  }
  bool empty_probe = st->extra_probe_caller && found && self->lexer.token_end_position.bytes <= current_position.bytes;
  if (empty_probe || (can_cache && ts_parser__can_cache_ext_scan(self))) {
    self->lexer.ext_scan_cache[1] = self->lexer.ext_scan_cache[0];
    self->lexer.ext_scan_cache[0] = (TSLexExtScanCache){
      .token_start = self->lexer.token_start_position,
      .token_end = self->lexer.token_end_position,
      .start_byte = current_position.bytes,
      .recovered_opener_end = self->lexer.recovered_opener_end,
      .scanner_state_id = st->external_scanner_state_id,
      .new_scanner_state_id = found ? st->new_scanner_state_id : 0,
      .external_lex_state = st->lex_mode.external_lex_state,
      .extra_probe_caller = empty_probe ? st->extra_probe_caller : 0,
      .result_symbol = self->lexer.data.result_symbol,
      .found_token = found,
      .valid = true,
    };
  }
  *found_token = found;
  return 0;
}

TS_SPEED_INLINE bool ts_parser__accept_empty_ext_token(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state,
  const LexLoopState *st
) {
  TSSymbol symbol = self->language->external_scanner.symbol_map[self->lexer.data.result_symbol];
  bool unusable_eof = st->internal_eof && !ts_parser__eof_token_is_usable(self, version, symbol);
  bool is_extra = ts_table_cache_next_state(self->table_cache, self->language, parse_state, symbol) == parse_state;
  // Completing the input asks for such tokens right after a missing token, and bounds their number itself.
  bool can_repeat = !self->reserved_version_count && !wb_ts_stack_has_advanced_since_error(self->stack, version);
  if ((!st->external_scanner_state_changed || unusable_eof) && (st->error_mode || can_repeat || is_extra)) {
    LOG("ignore_empty_external_token symbol:%s", SYM_NAME(symbol));
    return false;
  }
  return true;
}

static inline bool ts_parser__can_cache_ext_scan(const TSParser *self) {
  return !self->lexer.logger.log &&
    !self->dot_graph_file &&
    !self->lexer.track_columns &&
    !self->lexer.has_operation_limit;
}

TS_SPEED_INLINE bool ts_parser__lex_internal_attempt(TSParser *self, LexLoopState *st) {
  if (st->internal_already_failed) {
    wb_ts_lexer_reset(&self->lexer, st->failed_internal_position);
    wb_ts_lexer_start(&self->lexer);
    self->lexer.token_start_position = st->failed_internal_token_start;
    self->lexer.column_data = st->failed_internal_column_data;
    st->internal_already_failed = false;
    return false;
  }
  LOG(
    "lex_internal state:%d, row:%u, column:%u",
    st->lex_mode.lex_state,
    self->lexer.current_position.extent.row,
    self->lexer.current_position.extent.column
  );
  ts_lexer_start_fast(&self->lexer);
  bool found = wb_ts_lexer_lex_table(&self->lexer, self->language->lex_table, st->lex_mode.lex_state);
  if (!self->exceeded_max_operations) ts_lexer_finish_fast(&self->lexer);
  return found;
}

// Recovery skips a lookahead it cannot use, and skipping an empty token would not move the parser
// forward. In the error state, an empty token at the end of input becomes the end of input, which
// the lex table returns only when no token completes there; elsewhere it is ignored, so that a
// character is skipped instead.
static inline bool ts_parser__resolve_empty_recovery_token(
  TSParser *self,
  TSStateId parse_state,
  const LexLoopState *st,
  bool found_token
) {
  if (
    !found_token ||
    parse_state != ERROR_STATE ||
    self->lexer.token_end_position.bytes > st->start_position.bytes ||
    self->lexer.data.result_symbol == ts_builtin_sym_end
  ) return found_token;
  LOG("ignore_empty_internal_token symbol:%s", SYM_NAME(self->lexer.data.result_symbol));
  if (
    self->lexer.current_position.bytes != st->start_position.bytes ||
    !self->lexer.data.eof(&self->lexer.data)
  ) return false;
  self->lexer.data.result_symbol = ts_builtin_sym_end;
  return true;
}

static inline bool ts_parser__can_accept_internal_token(
  TSParser *self,
  TSStateId parse_state,
  bool error_mode,
  bool found_token
) {
  if (!found_token) return false;
  if (error_mode || self->lexer.data.result_symbol != ts_builtin_sym_end) return true;
  return ts_table_cache_has_actions(self->table_cache, self->language, parse_state, ts_builtin_sym_end);
}

static inline void ts_parser__enter_lex_error_mode(
  TSParser *self,
  StackVersion version,
  bool found_token,
  LexLoopState *st
) {
  st->internal_eof = found_token && self->lexer.data.result_symbol == ts_builtin_sym_end;
  st->error_mode = true;
  st->lex_mode = ts_parser__lex_mode_for_extra_context(
    wb_ts_language_lex_mode_for_state(self->language, ERROR_STATE),
    wb_ts_stack_after_extra(self->stack, version)
  );
  wb_ts_lexer_reset(&self->lexer, st->start_position);
  st->retry_internal = st->lex_mode.external_lex_state != 0 &&
    !self->lexer.data.eof(&self->lexer.data);
  if (!st->retry_internal || self->language->keyword_capture_token == 0) return;
  for (unsigned i = 0; i < self->language->external_token_count; i++) {
    if (self->language->external_scanner.symbol_map[i] == self->language->keyword_capture_token) {
      st->retry_internal = false;
      break;
    }
  }
}

static inline void ts_parser__defer_failed_internal(TSParser *self, LexLoopState *st) {
  st->internal_already_failed = true;
  st->failed_internal_position = self->lexer.current_position;
  st->failed_internal_token_start = self->lexer.token_start_position;
  st->failed_internal_column_data = self->lexer.column_data;
  wb_ts_lexer_reset(&self->lexer, st->start_position);
}

static inline bool ts_parser__advance_skipped_error(TSParser *self, LexLoopState *st) {
  if (!st->skipped_error) {
    LOG("skip_unrecognized_character");
    st->skipped_error = true;
    // An ignored empty token can end before the lexing start, at the end of an earlier included
    // range; an error starting there would overlap the previous lookahead.
    st->error_start_position = self->lexer.token_start_position.bytes < st->start_position.bytes
      ? st->start_position
      : self->lexer.token_start_position;
    st->error_end_position = st->error_start_position;
    st->first_error_character = self->lexer.data.lookahead;
  }
  if (self->lexer.current_position.bytes == st->error_end_position.bytes) {
    if (self->lexer.data.eof(&self->lexer.data)) {
      self->lexer.data.result_symbol = ts_builtin_sym_error;
      return true;
    }
    self->lexer.data.advance(&self->lexer.data, false);
    if (self->exceeded_max_operations) return false;
  }
  st->error_end_position = self->lexer.current_position;
  return false;
}

TS_SPEED_INLINE LookaheadToken ts_parser__finish_lexed_token(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state,
  const LexLoopState *st,
  bool from_extra_probe
) {
  LookaheadToken result = {.parse_state = parse_state};
  if (st->skipped_error) {
    Length padding = length_sub(st->error_start_position, st->start_position);
    Length size = length_sub(st->error_end_position, st->error_start_position);
    result.subtree = wb_ts_subtree_new_error(
      &self->tree_pool, st->first_error_character, padding, size, self->language
    );
    LOG_LOOKAHEAD(
      SYM_NAME(ts_subtree_symbol(result.subtree)),
      ts_subtree_total_size(result.subtree).bytes
    );
    return result;
  }

  bool is_keyword = false;
  bool is_keyword_exact = false;
  TSSymbol result_symbol = self->lexer.data.result_symbol;
  bool has_decode_error =
    !st->found_external_token &&
    self->lexer.token_has_decode_error &&
    result_symbol != ts_builtin_sym_end;
  Length padding = length_sub(self->lexer.token_start_position, st->start_position);
  Length size = length_sub(self->lexer.token_end_position, self->lexer.token_start_position);

  if (st->found_external_token) {
    result_symbol = ts_lexer_token_includes_recovered_comment(&self->lexer)
      ? ts_builtin_sym_error
      : self->language->external_scanner.symbol_map[result_symbol];
  } else if (
    !has_decode_error &&
    result_symbol == self->language->keyword_capture_token &&
    result_symbol != 0
  ) {
    if (!ts_parser__resolve_keyword(
      self, version, parse_state, &result_symbol, &is_keyword, &is_keyword_exact, from_extra_probe
    )) {
      return NULL_LOOKAHEAD;
    }
  }

  result.subtree = has_decode_error
    ? ts_parser__new_decode_error_token(&self->tree_pool, result_symbol, padding, size, self->language)
    : wb_ts_subtree_new_leaf(
        &self->tree_pool,
        result_symbol,
        padding,
        size,
        st->found_external_token,
        st->found_external_token ? st->new_scanner_state_id : 0,
        self->language
      );
  if (result_symbol == ts_builtin_sym_error && st->found_external_token) {
    wb_ts_lexer_goto_dead_end(&self->lexer, self->lexer.token_start_position);
    ts_subtree_to_mut_unsafe(result.subtree).ptr->lookahead_char = self->lexer.data.lookahead;
  }
  result.is_keyword = is_keyword;
  result.is_keyword_exact = is_keyword_exact;
  result.has_external_scanner_state_change =
    st->found_external_token && st->external_scanner_state_changed;

  LOG_LOOKAHEAD(
    SYM_NAME(ts_subtree_symbol(result.subtree)),
    ts_subtree_total_size(result.subtree).bytes
  );
  return result;
}

TS_SPEED_INLINE bool ts_parser__resolve_keyword(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state,
  TSSymbol *symbol,
  bool *is_keyword,
  bool *is_keyword_exact,
  bool from_extra_probe
) {
  uint32_t end_byte = self->lexer.token_end_position.bytes;
  TSSymbol candidate = 0;
  if (!ts_parser__lookup_keyword(self, is_keyword, &candidate)) {
    ColumnCheckpoint end_column_checkpoint = self->lexer.end_column_checkpoint;
    wb_ts_lexer_reset(&self->lexer, self->lexer.token_start_position);
    wb_ts_lexer_start(&self->lexer);
    *is_keyword = wb_ts_lexer_lex_table(&self->lexer, self->language->keyword_lex_table, 0);
    if (self->exceeded_max_operations) return false;
    self->lexer.end_column_checkpoint = end_column_checkpoint;
    if (*is_keyword && self->lexer.token_end_position.bytes == end_byte) {
      candidate = self->lexer.data.result_symbol;
    }
  }
  if (candidate && (from_extra_probe || wb_ts_stack_after_extra(self->stack, version)) &&
      wb_ts_language_symbol_metadata(self->language, candidate).immediate) {
    candidate = 0;
  }
  *is_keyword_exact = candidate != 0;
  if (!candidate) return true;
  bool keyword_is_valid =
    ts_table_cache_has_actions(self->table_cache, self->language, parse_state, candidate) ||
    wb_ts_language_is_reserved_word(self->language, parse_state, candidate);
  if (!keyword_is_valid) {
    if (ts_table_cache_has_actions(self->table_cache, self->language, parse_state, *symbol)) return true;
    // Recovery inspects the caller's stack after the extra has returned.
    if (from_extra_probe) return false;
    if (!ts_parser__recovery_accepts_keyword(self, version, parse_state, candidate)) return true;
  }
  *is_keyword = keyword_is_valid;
  *symbol = candidate;
  return true;
}

static bool ts_parser__recovery_accepts_keyword(
  TSParser *self,
  StackVersion version,
  TSStateId parse_state,
  TSSymbol candidate
) {
  if (parse_state != ERROR_STATE) {
    wb_ts_stack_record_summary(self->stack, version, MAX_SUMMARY_DEPTH);
  }
  StackSummary *summary = wb_ts_stack_get_summary(self->stack, version);
  if (!summary) return false;
  for (unsigned i = 0; i < summary->size; i++) {
    TSStateId state = array_get(summary, i)->state;
    if (state != ERROR_STATE && ts_table_cache_has_actions(self->table_cache, self->language, state, candidate)) {
      return true;
    }
  }
  return false;
}

static Subtree ts_parser__new_decode_error_token(
  SubtreePool *pool,
  TSSymbol symbol,
  Length padding,
  Length size,
  const TSLanguage *language
) {
  Subtree unexpected = wb_ts_subtree_new_error(pool, TS_DECODE_ERROR, padding, size, language);
  SubtreeHeapData *error_data = wb_ts_subtree_pool_alloc_node(pool, 1);
  ((Subtree *)error_data)[-1] = unexpected;
  MutableSubtree error_node =
    wb_ts_subtree_finish_node(pool, error_data, ts_builtin_sym_error, 1, 0, language);
  SubtreeHeapData *token_data = wb_ts_subtree_pool_alloc_node(pool, 1);
  ((Subtree *)token_data)[-1] = ts_subtree_from_mut(error_node);
  MutableSubtree token_node = wb_ts_subtree_finish_node(pool, token_data, symbol, 1, 0, language);
  return ts_subtree_from_mut(token_node);
}

static void scanner_state_table_grow(ScannerStateTable *self);
static uint32_t scanner_state_bucket_find(
  const ScannerStateTable *self,
  uint32_t slot,
  uint64_t hash,
  const char *data,
  uint32_t length
);
static void scanner_state_bucket_insert(
  ScannerStateTable *self,
  uint32_t slot,
  uint32_t new_id
);
static int scanner_state_compare_key(
  const ScannerStateTable *self,
  uint32_t entry_id,
  uint64_t hash,
  const char *data,
  uint32_t length
);
static uint32_t scanner_state_aa_skew(ScannerStateEntry *entries, uint32_t node);
static uint32_t scanner_state_aa_split(ScannerStateEntry *entries, uint32_t node);
static uint64_t scanner_state_hash(uint64_t seed, const char *data, uint32_t length);
static uint64_t scanner_state_mix64(uint64_t x);
static inline uint64_t scanner_state_load_le64(const uint8_t *p);

static uint32_t scanner_state_table_intern(
  ScannerStateTable *self,
  const char *data,
  uint32_t length
) {
  if (length == 0) return 0;
  if (self->entries.size >= self->buckets.size) {
    scanner_state_table_grow(self);
  }
  uint64_t hash = scanner_state_hash(self->seed, data, length);
  uint32_t slot = (uint32_t)hash & (self->buckets.size - 1);
  uint32_t existing = scanner_state_bucket_find(self, slot, hash, data, length);
  if (existing) return existing;

  uint32_t offset = self->bytes.size;
  array_extend(&self->bytes, length, data);
  array_push(&self->entries, ((ScannerStateEntry) {
    .hash = hash,
    .offset = offset,
    .length = length,
    .left = 0,
    .right = 0,
    .level = 1,
  }));
  uint32_t new_id = self->entries.size;
  scanner_state_bucket_insert(self, slot, new_id);
  return new_id;
}

static void scanner_state_table_grow(ScannerStateTable *self) {
  if (self->buckets.size >= (1u << 30)) return;
  uint32_t old_size = self->buckets.size;
  uint32_t capacity = old_size ? old_size * 2 : 32;
  if (old_size > 0) {
    memset(self->buckets.contents, 0, old_size * sizeof(uint32_t));
  }
  array_grow_by(&self->buckets, capacity - old_size);
  uint32_t mask = capacity - 1;
  for (uint32_t i = 0; i < self->entries.size; i++) {
    ScannerStateEntry *entry = &self->entries.contents[i];
    entry->left = 0;
    entry->right = 0;
    entry->level = 1;
    scanner_state_bucket_insert(self, (uint32_t)entry->hash & mask, i + 1);
  }
}

static uint32_t scanner_state_bucket_find(
  const ScannerStateTable *self,
  uint32_t slot,
  uint64_t hash,
  const char *data,
  uint32_t length
) {
  uint32_t cur = self->buckets.contents[slot];
  while (cur) {
    int cmp = scanner_state_compare_key(self, cur, hash, data, length);
    if (cmp == 0) return cur;
    const ScannerStateEntry *entry = &self->entries.contents[cur - 1];
    cur = cmp < 0 ? entry->left : entry->right;
  }
  return 0;
}

static void scanner_state_bucket_insert(
  ScannerStateTable *self,
  uint32_t slot,
  uint32_t new_id
) {
  uint32_t root = self->buckets.contents[slot];
  if (!root) {
    self->buckets.contents[slot] = new_id;
    return;
  }
  ScannerStateEntry *entries = self->entries.contents;
  const ScannerStateEntry *target = &entries[new_id - 1];
  const char *target_data = self->bytes.contents + target->offset;
  uint32_t path[64];
  uint8_t go_right[64];
  uint32_t depth = 0;
  uint32_t cur = root;
  while (cur) {
    ts_assert(depth < 64);
    path[depth] = cur;
    bool right = scanner_state_compare_key(
      self, cur, target->hash, target_data, target->length
    ) > 0;
    go_right[depth] = (uint8_t)right;
    depth++;
    cur = right ? entries[cur - 1].right : entries[cur - 1].left;
  }
  uint32_t child = new_id;
  while (depth > 0) {
    uint32_t node = path[--depth];
    if (go_right[depth]) entries[node - 1].right = child;
    else entries[node - 1].left = child;
    child = scanner_state_aa_split(entries, scanner_state_aa_skew(entries, node));
  }
  self->buckets.contents[slot] = child;
}

static int scanner_state_compare_key(
  const ScannerStateTable *self,
  uint32_t entry_id,
  uint64_t hash,
  const char *data,
  uint32_t length
) {
  const ScannerStateEntry *entry = &self->entries.contents[entry_id - 1];
  if (hash != entry->hash) return hash < entry->hash ? -1 : 1;
  if (length != entry->length) return length < entry->length ? -1 : 1;
  return memcmp(data, self->bytes.contents + entry->offset, length);
}

static uint32_t scanner_state_aa_skew(ScannerStateEntry *entries, uint32_t node) {
  uint32_t left = entries[node - 1].left;
  if (left && entries[left - 1].level == entries[node - 1].level) {
    entries[node - 1].left = entries[left - 1].right;
    entries[left - 1].right = node;
    return left;
  }
  return node;
}

static uint32_t scanner_state_aa_split(ScannerStateEntry *entries, uint32_t node) {
  uint32_t right = entries[node - 1].right;
  if (right) {
    uint32_t right_right = entries[right - 1].right;
    if (right_right && entries[right_right - 1].level == entries[node - 1].level) {
      entries[node - 1].right = entries[right - 1].left;
      entries[right - 1].left = node;
      entries[right - 1].level++;
      return right;
    }
  }
  return node;
}

#define SIP_ROTL64(x, b) (((x) << (b)) | ((x) >> (64 - (b))))

#define SIP_ROUND(v0, v1, v2, v3) \
  do {                            \
    (v0) += (v1);                 \
    (v1) = SIP_ROTL64((v1), 13);  \
    (v1) ^= (v0);                 \
    (v0) = SIP_ROTL64((v0), 32);  \
    (v2) += (v3);                 \
    (v3) = SIP_ROTL64((v3), 16);  \
    (v3) ^= (v2);                 \
    (v0) += (v3);                 \
    (v3) = SIP_ROTL64((v3), 21);  \
    (v3) ^= (v0);                 \
    (v2) += (v1);                 \
    (v1) = SIP_ROTL64((v1), 17);  \
    (v1) ^= (v2);                 \
    (v2) = SIP_ROTL64((v2), 32);  \
  } while (0)

static uint64_t scanner_state_hash(uint64_t seed, const char *data, uint32_t length) {
  uint64_t k0 = seed;
  uint64_t k1 = scanner_state_mix64(seed ^ UINT64_C(0x646f72616e646f6d));
  uint64_t v0 = k0 ^ UINT64_C(0x736f6d6570736575);
  uint64_t v1 = k1 ^ UINT64_C(0x646f72616e646f6d);
  uint64_t v2 = k0 ^ UINT64_C(0x6c7967656e657261);
  uint64_t v3 = k1 ^ UINT64_C(0x7465646279746573);
  const uint8_t *bytes = (const uint8_t *)data;
  uint32_t full_len = length & ~7u;
  for (uint32_t i = 0; i < full_len; i += 8) {
    uint64_t m = scanner_state_load_le64(bytes + i);
    v3 ^= m;
    SIP_ROUND(v0, v1, v2, v3);
    v0 ^= m;
  }
  uint64_t tail = (uint64_t)length << 56;
  for (uint32_t i = full_len; i < length; i++) {
    tail |= (uint64_t)bytes[i] << ((i - full_len) * 8);
  }
  v3 ^= tail;
  SIP_ROUND(v0, v1, v2, v3);
  v0 ^= tail;
  v2 ^= 0xff;
  SIP_ROUND(v0, v1, v2, v3);
  SIP_ROUND(v0, v1, v2, v3);
  SIP_ROUND(v0, v1, v2, v3);
  return v0 ^ v1 ^ v2 ^ v3;
}

#undef SIP_ROUND
#undef SIP_ROTL64

static inline bool ts_parser__token_in_single_included_range(
  const Lexer *lexer,
  uint32_t start_byte,
  uint32_t end_byte
);

static inline bool ts_parser__lookup_keyword(
  TSParser *self,
  bool *is_keyword,
  TSSymbol *candidate
) {
  uint32_t start_byte = self->lexer.token_start_position.bytes;
  uint32_t end_byte = self->lexer.token_end_position.bytes;
  if (
    !self->language->keyword_lex_table ||
    self->lexer.logger.log ||
    !self->lexer.chunk ||
    start_byte < self->lexer.chunk_start ||
    end_byte < start_byte ||
    end_byte - self->lexer.chunk_start > self->lexer.chunk_size ||
    !ts_parser__token_in_single_included_range(&self->lexer, start_byte, end_byte)
  ) return false;

  const uint8_t *bytes =
    (const uint8_t *)self->lexer.chunk + (start_byte - self->lexer.chunk_start);
  TSLexKeywordResult kw = wb_ts_lexer_lookup_keyword(
    &self->lexer,
    self->language->keyword_lex_table,
    bytes,
    end_byte - start_byte,
    ts_lexer_encoding(&self->lexer)
  );
  if (!kw.handled) return false;
  *is_keyword = kw.is_keyword;
  *candidate = kw.candidate;
  return true;
}

static inline bool ts_parser__token_in_single_included_range(
  const Lexer *lexer,
  uint32_t start_byte,
  uint32_t end_byte
) {
  if (lexer->included_range_count == 1) {
    TSRange range = lexer->included_ranges[0];
    return start_byte >= range.start_byte && end_byte <= range.end_byte;
  }
  uint32_t low = 0, high = lexer->included_range_count;
  while (low < high) {
    uint32_t mid = low + (high - low) / 2;
    if (lexer->included_ranges[mid].end_byte < end_byte) low = mid + 1;
    else high = mid;
  }
  return low < lexer->included_range_count && start_byte >= lexer->included_ranges[low].start_byte;
}

static inline TSLexerMode ts_parser__lex_mode_for_extra_context(TSLexerMode mode, bool after_extra) {
  if (after_extra) {
    mode.lex_state = mode.lex_state_after_extra;
    mode.external_lex_state = mode.external_lex_state_after_extra;
  }
  return mode;
}

static bool ts_parser__token_shift_reduces_on(TSParser *self, TSStateId state, TSSymbol lookahead);

static bool ts_parser__eof_token_is_usable(
  TSParser *self,
  StackVersion version,
  TSSymbol lookahead
) {
  TSStateId current_state = wb_ts_stack_state(self->stack, version);
  if (ts_table_cache_has_actions(self->table_cache, self->language, current_state, lookahead)) return true;
  wb_ts_stack_record_summary(self->stack, version, MAX_SUMMARY_DEPTH);
  StackSummary *summary = wb_ts_stack_get_summary(self->stack, version);
  for (unsigned i = 0; i < summary->size; i++) {
    TSStateId state = array_get(summary, i)->state;
    if (state == ERROR_STATE) continue;
    TSStateId marker_state = ts_table_cache_next_state(self->table_cache, self->language, state, lookahead);
    if (marker_state != 0 && marker_state != state &&
        ts_table_cache_has_actions(self->table_cache, self->language, marker_state, ts_builtin_sym_end)) {
      return true;
    }
    if (ts_parser__token_shift_reduces_on(self, state, lookahead)) return true;
  }
  return false;
}

// Whether shifting some token from `state` reaches a state that reduces on `lookahead`.
static bool ts_parser__token_shift_reduces_on(TSParser *self, TSStateId state, TSSymbol lookahead) {
  LookaheadIterator iterator = ts_language_lookaheads(self->language, state);
  TSStateId next;
  while ((next = ts_lookahead_iterator__next_shift(&iterator))) {
    if (ts_language_has_reduce_action(self->language, next, lookahead)) return true;
  }
  return false;
}

TS_SPEED_INLINE LookaheadToken ts_parser__get_cached_token(
  TSParser *self,
  StackVersion version,
  TSStateId state,
  size_t position,
  uint32_t scanner_state_id,
  TableEntry *table_entry
) {
  TokenCache *cache = &self->token_cache;
  if (
    cache->byte_index == position &&
    cache->token.subtree.ptr &&
    cache->scanner_state_id == scanner_state_id &&
    cache->token.cache_kind != CachedExtraInternalFallback
  ) {
    ts_table_cache_entry(self->table_cache, self->language, state, ts_subtree_symbol(cache->token.subtree), table_entry);
    bool reusable = cache->token.cache_kind == CachedLookahead
      ? ts_parser__can_reuse_cached_token(self, version, state, cache->token, cache->after_extra, table_entry)
      : ts_parser__can_reuse_extra_cached_token(self, version, state);
    if (reusable) {
      wb_ts_subtree_retain(cache->token.subtree);
      return cache->token;
    }
  }
  return NULL_LOOKAHEAD;
}

// A token that an extra's end probe lexed for its caller can only be reused by that caller.
static inline bool ts_parser__can_reuse_extra_cached_token(TSParser *self, StackVersion version, TSStateId state) {
  return self->token_cache.token.parse_state == state && wb_ts_stack_after_extra(self->stack, version);
}

// Separate from ts_parser__get_cached_token, whose every call site inlines a copy: compilers stop inlining
// ts_parser__can_reuse_cached_token into the per-token copy once it has a second caller.
static TS_NOINLINE LookaheadToken ts_parser__get_extra_cached_token(
  TSParser *self,
  StackVersion version,
  TSStateId state,
  size_t position,
  uint32_t scanner_state_id,
  uint8_t cache_kind
) {
  TokenCache *cache = &self->token_cache;
  if (
    cache->token.cache_kind != cache_kind ||
    cache->byte_index != position ||
    !cache->token.subtree.ptr ||
    cache->scanner_state_id != scanner_state_id ||
    !ts_parser__can_reuse_extra_cached_token(self, version, state)
  ) return NULL_LOOKAHEAD;
  wb_ts_subtree_retain(cache->token.subtree);
  return cache->token;
}

static void ts_parser__set_cached_token(
  TSParser *self,
  uint32_t byte_index,
  uint32_t scanner_state_id,
  LookaheadToken token,
  bool after_extra
) {
  TokenCache *cache = &self->token_cache;
  if (token.subtree.bits != cache->token.subtree.bits) {
    if (token.subtree.ptr) wb_ts_subtree_retain(token.subtree);
    if (cache->token.subtree.ptr) wb_ts_subtree_release(&self->tree_pool, cache->token.subtree);
  }
  cache->token = token;
  cache->scanner_state_id = scanner_state_id;
  cache->byte_index = byte_index;
  cache->after_extra = after_extra;
}

static void ts_parser__clear_cached_token(TSParser *self) {
  if (self->token_cache.token.subtree.ptr) {
    wb_ts_subtree_release(&self->tree_pool, self->token_cache.token.subtree);
  }
  self->token_cache = (TokenCache) {.token = NULL_LOOKAHEAD};
}

// Determine if a given tree should be replaced by an alternative tree.
//
// The decision is based on the trees' error costs (if any), their dynamic precedence,
// and finally, as a default, by a recursive comparison of the trees' symbols.
static void ts_parser__log_tree_rank(TSParser *self, Subtree selected, Subtree alternative) {
  if (!self->lexer.logger.log && !self->dot_graph_file) {
    return;
  }
  TSNameRoleStore *store = self->tree_pool.role_store;
  TSRoleRank selected_rank = ts_subtree_dynamic_precedence(selected),
             other_rank = ts_subtree_dynamic_precedence(alternative);
  if (store) {
    TSRoleTuple winner = ts_rank_tuple(store, selected_rank), other = ts_rank_tuple(store, other_rank);
    if (winner.cost != other.cost) {
      LOG("select_fewer_role_mismatches symbol:%s, mismatches:%u, over_symbol:%s, other_mismatches:%u",
          TREE_NAME(selected), winner.cost, TREE_NAME(alternative), other.cost);
      return;
    }
    if (winner.capture_fallbacks != other.capture_fallbacks) {
      LOG("select_preferred_capture symbol:%s, fallbacks:%u, over_symbol:%s, other_fallbacks:%u",
          TREE_NAME(selected), winner.capture_fallbacks, TREE_NAME(alternative), other.capture_fallbacks);
      return;
    }
  }
  LOG("select_higher_precedence symbol:%s, prec:%" PRId32 ", over_symbol:%s, other_prec:%" PRId32,
      TREE_NAME(selected), ts_grammar_score(store, selected_rank), TREE_NAME(alternative),
      ts_grammar_score(store, other_rank));
}

static bool ts_parser__select_tree(TSParser *self, Subtree left, Subtree right) {
  if (!left.ptr) return true;
  if (!right.ptr) return false;

  if (ts_subtree_error_cost(right) < ts_subtree_error_cost(left)) {
    LOG("select_smaller_error symbol:%s, over_symbol:%s", TREE_NAME(right), TREE_NAME(left));
    return true;
  }

  if (ts_subtree_error_cost(left) < ts_subtree_error_cost(right)) {
    LOG("select_smaller_error symbol:%s, over_symbol:%s", TREE_NAME(left), TREE_NAME(right));
    return false;
  }

  TSRoleRank left_rank = ts_subtree_dynamic_precedence(left),
             right_rank = ts_subtree_dynamic_precedence(right);
  if (left_rank != right_rank) {
    bool prefer_right = ts_rank_better(self->tree_pool.role_store, right_rank, left_rank);
    ts_parser__log_tree_rank(self, prefer_right ? right : left, prefer_right ? left : right);
    return prefer_right;
  }

  // Completing the input tries the preferred reading first.
  if (ts_subtree_error_cost(left) > 0) return !self->reserved_version_count;

  int comparison = wb_ts_subtree_compare(left, right, &self->tree_pool);
  switch (comparison) {
    case -1:
      LOG("select_earlier symbol:%s, over_symbol:%s", TREE_NAME(left), TREE_NAME(right));
      return false;
      break;
    case 1:
      LOG("select_earlier symbol:%s, over_symbol:%s", TREE_NAME(right), TREE_NAME(left));
      return true;
    default:
      LOG("select_existing symbol:%s, over_symbol:%s", TREE_NAME(left), TREE_NAME(right));
      return false;
  }
}

typedef struct {
  const TableEntry *entry;
  uint32_t child_count;
} NameRoleConflict;

static void ts_name_roles_rank_reduction(TSParser *, StackVersion, MutableSubtree, const NameRoleConflict *);

static bool ts_parser__select_children(
  TSParser *self,
  Subtree left,
  const SubtreeArray *children, StackVersion version, const NameRoleConflict *role_conflict
) {
  array_assign(&self->scratch_trees, children);

  uint16_t production_id = role_conflict ? ts_subtree_production_id(left) : 0;
  MutableSubtree scratch_tree = wb_ts_subtree_init_scratch_node(&self->tree_pool, ts_subtree_symbol(left),
                                                                &self->scratch_trees, production_id, self->language);
  if (role_conflict) ts_name_roles_rank_reduction(self, version, scratch_tree, role_conflict);

  return ts_parser__select_tree(
    self,
    left,
    ts_subtree_from_mut(scratch_tree)
  );
}

#include "./name_roles.h"

TSRoleTuple wb_ts_rank_load(const TSNameRoleStore *store, TSRoleRank rank) {
  TSRoleTuple tuple;
  uint32_t size;
  const char *data = scanner_state_table_get(store, rank & 0x3fffffffu, &size);
  ts_assert(size == sizeof(tuple));
  memcpy(&tuple, data, sizeof(tuple));
  return tuple;
}
TSRoleRank wb_ts_rank_save(TSNameRoleStore *store, TSRoleTuple tuple) {
  return 0x80000000u | scanner_state_table_intern(store, (const char *)&tuple, sizeof(tuple));
}
TS_NOINLINE bool wb_ts_rank_better_tuple(const TSNameRoleStore *store, TSRoleRank a, TSRoleRank b) {
  TSRoleTuple left = ts_rank_tuple(store, a), right = ts_rank_tuple(store, b);
  if (left.cost != right.cost) return left.cost < right.cost;
  if (left.capture_fallbacks != right.capture_fallbacks) return left.capture_fallbacks < right.capture_fallbacks;
  return left.score > right.score;
}

TS_NOINLINE TSRoleRank wb_ts_rank_add_tuple(TSNameRoleStore *store, TSRoleRank a, TSRoleRank b) {
  TSRoleTuple left = ts_rank_tuple(store, a), right = ts_rank_tuple(store, b);
  uint64_t cost = (uint64_t)left.cost + right.cost;
  int64_t score = (int64_t)left.score + right.score;
  uint64_t fallbacks = (uint64_t)left.capture_fallbacks + right.capture_fallbacks;
  TSRoleTuple sum = {
    .capture_fallbacks = fallbacks > UINT32_MAX ? UINT32_MAX : (uint32_t)fallbacks,
    .cost = cost > UINT32_MAX ? UINT32_MAX : (uint32_t)cost,
    .score = score > INT32_MAX   ? INT32_MAX
             : score < INT32_MIN ? INT32_MIN
                                 : (int32_t)score,
  };
  if (!sum.cost && !sum.capture_fallbacks && !ts_rank_is_indirect((uint32_t)sum.score)) {
    return (uint32_t)sum.score;
  }
  return wb_ts_rank_save(store, sum);
}

static bool ts_parser__merge_into_versions_since(
  TSParser *self,
  StackVersion first,
  StackVersion version,
  StackVersion excluded
) {
  for (StackVersion i = first; i < version; i++) {
    if (i != excluded && wb_ts_stack_merge(self->stack, i, version)) return true;
  }
  return false;
}

static void ts_parser__shift(
  TSParser *self,
  StackVersion version,
  TSStateId state,
  Subtree lookahead,
  uint32_t action,
  bool fork
) {
  bool extra = (action & TS_PARSE_ACTION_EXTRA) != 0;
  TSStateId next_state;
  if (extra) {
    next_state = state;
    LOG("shift_extra state:%u", state);
  } else {
    next_state = ts_packed_shift_state(action);
    LOG("shift state:%u, from_state:%u", next_state, state);
  }

  StackVersion source = version;
  if (fork) {
    version = wb_ts_stack_copy_version(self->stack, version);
    wb_ts_stack_record_ambiguous_extra(self->stack);
    wb_ts_subtree_retain(lookahead);
  }
  if (action & TS_PARSE_ACTION_EXTRA_START) {
    wb_ts_stack_set_extra_context(self->stack, version, self->table_cache.layout.extra_returns ? (uint32_t)state + 1 : 1);
  }
  ts_assert(
    ts_subtree_child_count(lookahead) == 0 ||
    (ts_subtree_child_count(lookahead) == 1 &&
     ts_subtree_is_error(ts_subtree_children(lookahead)[0]))
  );
  Subtree subtree_to_push = lookahead;
  if (extra != ts_subtree_extra(lookahead)) {
    MutableSubtree result = wb_ts_subtree_make_mut(&self->tree_pool, lookahead);
    ts_subtree_set_extra(&result, extra);
    subtree_to_push = ts_subtree_from_mut(result);
  }

  if (TS_UNLIKELY(self->tree_pool.role_store) && !extra) {
    bool snapshot_role = (action & TS_PARSE_ACTION_ROLE_SNAPSHOT) != 0;
    subtree_to_push = ts_name_roles_shift_token(self, version, subtree_to_push, snapshot_role);
  }
  wb_ts_stack_push(self->stack, version, subtree_to_push, next_state);
  if (fork) ts_parser__merge_into_versions_since(self, self->reserved_version_count, version, source);
}

TS_SPEED_INLINE void ts_parser__confirm_incorporated_recovery(TSParser *self, StackVersion version, const SubtreeArray *children, bool normal_reduction);
static MutableSubtree ts_parser__build_slice_parent(
  TSParser *self, const StackSliceArray *pop, uint32_t *index,
  StackVersion slice_version, TSSymbol symbol, uint16_t production_id, const NameRoleConflict *role_conflict
);
TS_SPEED_INLINE void ts_parser__push_reduced_node(
  TSParser *self,
  StackVersion slice_version,
  TSSymbol symbol,
  MutableSubtree parent,
  bool is_extra,
  bool has_lookahead
);

typedef enum {
  ReductionSingleAction,
  ReductionMultipleActions,
  ReductionWithoutLookahead,
  ReductionRejectedExtraName,
} ReductionContext;

static bool ts_parser__reduce_in_place(TSParser *self, StackVersion version, ReduceAction action,
                                       const NameRoleConflict *role_conflict) {
  uint32_t child_count;
  SubtreeHeapData *data = wb_ts_stack_pop_count_in_place(
    self->stack, version, action.child_count, &child_count, &self->trailing_extras
  );
  if (!data) return false;
  SubtreeArray children = {.contents = (Subtree *)data - child_count, .size = child_count};
  ts_parser__confirm_incorporated_recovery(self, version, &children, true);
  MutableSubtree parent = wb_ts_subtree_finish_node(&self->tree_pool, data, action.symbol, child_count,
                                                    action.production_id, self->language);
  parent.ptr->dynamic_precedence =
    ts_rank_add(self->tree_pool.role_store, parent.ptr->dynamic_precedence, action.dynamic_precedence);
  if (role_conflict && (self->finished_tree.ptr || name_role_use_flags(self->language, action.symbol))) {
    ts_name_roles_rank_reduction(self, version, parent, role_conflict);
  }
  ts_parser__push_reduced_node(self, version, action.symbol, parent, action.is_extra, true);
  return true;
}

static bool ts_parser__make_reduction_room(TSParser *self, StackVersion count, StackVersion current) {
  if (self->reserved_version_count) return false;
  StackVersion discarded = wb_ts_stack_overflow_alternative(self->stack, count, current);
  if (discarded == STACK_VERSION_NONE) return false;
  ts_parser__log_version_limit(self, "reduce", discarded, true);
  // Pending reduction slices still refer to their version indices.
  wb_ts_stack_halt(self->stack, discarded);
  return true;
}

typedef struct {
  StackVersion version;
  bool accepted;
} ReductionResult;

static ReductionResult ts_parser__reduce_slices(TSParser *self, StackVersion version, ReduceAction action,
                                      ReductionContext context, const NameRoleConflict *ranking) {
  self->reduction_debt++;
  uint32_t initial_version_count = wb_ts_stack_version_count(self->stack);
  NameRoleGuard guard;
  bool rejected_name = context == ReductionRejectedExtraName;
  StackReductionStatus reduction_status = rejected_name
    ? (StackReductionStatus){.build_error = true}
    : name_role_reduction_filter(self, version, action, &guard);
  StackSliceArray pop = wb_ts_stack_pop_count_for_reduce(
    self->stack, version, action.child_count, MAX_VERSION_COUNT + MAX_VERSION_COUNT_OVERFLOW + self->reserved_version_count,
    &reduction_status
  );
  ts_parser__log_version_limit(self, "reduce_paths", version, reduction_status.was_truncated);
  uint32_t removed_version_count = 0;
  uint64_t version_limit = (uint64_t)MAX_VERSION_COUNT + MAX_VERSION_COUNT_OVERFLOW + self->reserved_version_count + wb_ts_stack_halted_version_count(self->stack);
  // The caller replaces the original version with a single-action reduction result.
  if (context == ReductionSingleAction) version_limit++;
  for (uint32_t i = 0; i < pop.size; i++) {
    StackSlice slice = *array_get(&pop, i);
    StackVersion slice_version = slice.version - removed_version_count;
    MutableSubtree parent = ts_parser__build_slice_parent(
      self, &pop, &i, slice_version, rejected_name ? ts_builtin_sym_error : action.symbol,
      rejected_name ? 0 : action.production_id, ranking
    );
    parent.ptr->dynamic_precedence =
      ts_rank_add(self->tree_pool.role_store, parent.ptr->dynamic_precedence, action.dynamic_precedence);
    ts_parser__push_reduced_node(self, slice_version, action.symbol, parent, action.is_extra, context != ReductionWithoutLookahead);

    if (ts_parser__merge_into_versions_since(self, self->reserved_version_count, slice_version, version)) {
      removed_version_count++;
      continue;
    }
    if (slice_version <= version_limit || wb_ts_stack_is_first_viable_version_in_state(
      self->stack, slice_version, MAX_VERSION_COUNT + MAX_VERSION_COUNT_OVERFLOW + self->reserved_version_count, self->performed_guard_repair, NULL
    )) continue;
    if (ts_parser__make_reduction_room(self, initial_version_count, version)) {
      version_limit++;
      continue;
    }
    ts_parser__log_version_limit(self, "reduce", slice_version, true);
    wb_ts_stack_remove_version(self->stack, slice_version);
    removed_version_count++;
  }

  return (ReductionResult){
    .version = wb_ts_stack_version_count(self->stack) > initial_version_count ? initial_version_count : STACK_VERSION_NONE,
    .accepted = pop.size > 0,
  };
}

// code-gauge-allow functionParameterCount -- each candidate needs the stack route, reduction production and competing roles associated with this action
static MutableSubtree ts_parser__build_slice_parent(
  TSParser *self,
  const StackSliceArray *pop,
  uint32_t *index,
  StackVersion slice_version,
  TSSymbol symbol,
  uint16_t production_id,
  const NameRoleConflict *role_conflict
) {
  StackSlice slice = *array_get(pop, *index);
  SubtreeArray children = slice.subtrees;
  if (slice.in_parent) {
    ts_assert(pop->size == 1 && symbol != ts_builtin_sym_error);
    array_clear(&self->trailing_extras);
  } else {
    wb_ts_subtree_array_remove_trailing_extras(&children, &self->trailing_extras);
  }
  ts_parser__confirm_incorporated_recovery(self, slice_version, &children, true);
  MutableSubtree parent = slice.in_parent
    ? wb_ts_subtree_finish_node(&self->tree_pool, (SubtreeHeapData *)(children.contents + children.size),
                                symbol, children.size, production_id, self->language)
    : wb_ts_subtree_new_node(&self->tree_pool, symbol, &children, production_id, self->language);
  if (role_conflict) ts_name_roles_rank_reduction(self, slice_version, parent, role_conflict);

  while (*index + 1 < pop->size) {
    StackSlice next_slice = *array_get(pop, *index + 1);
    if (next_slice.version != slice.version) break;
    (*index)++;

    SubtreeArray next_slice_children = next_slice.subtrees;
    wb_ts_subtree_array_remove_trailing_extras(&next_slice_children, &self->trailing_extras2);
    if (ts_parser__select_children(self, ts_subtree_from_mut(parent), &next_slice_children, slice_version, role_conflict)) {
      wb_ts_subtree_array_clear(&self->tree_pool, &self->trailing_extras);
      wb_ts_subtree_release(&self->tree_pool, ts_subtree_from_mut(parent));
      array_swap(&self->trailing_extras, &self->trailing_extras2);
      parent = wb_ts_subtree_new_node(&self->tree_pool, symbol, &next_slice_children, production_id, self->language);
      if (role_conflict) ts_name_roles_rank_reduction(self, slice_version, parent, role_conflict);
    } else {
      array_clear(&self->trailing_extras2);
      wb_ts_subtree_array_delete(&self->tree_pool, &next_slice.subtrees);
    }
  }
  return parent;
}

static TS_NOINLINE void ts_parser__apply_reduced_name_roles(
  TSParser *self, StackVersion slice_version, TSSymbol symbol, MutableSubtree parent, bool has_lookahead
) {
  if (wb_ts_stack_take_capture_fallback(self->stack, slice_version)) {
    TSRoleTuple rank = ts_rank_tuple(self->tree_pool.role_store, parent.ptr->dynamic_precedence);
    if (rank.capture_fallbacks < UINT32_MAX) rank.capture_fallbacks++;
    parent.ptr->dynamic_precedence = wb_ts_rank_save(self->tree_pool.role_store, rank);
  }
  if (self->tree_pool.has_promoted_identifiers) wb_ts_subtree_compact_identifiers(&self->tree_pool, parent);
  const uint16_t *op = name_role_ops(self->language, symbol);
  // A live scope capture always references an entry retained in subtree_values until reset.
  if ((op || self->name_roles->subtree_values.size) && !wb_ts_stack_extra_context(self->stack, slice_version)) {
    ts_name_roles_reduce(self, slice_version, parent, op, has_lookahead);
  }
}

TS_SPEED_INLINE void ts_parser__push_reduced_node(
  TSParser *self,
  StackVersion slice_version,
  TSSymbol symbol,
  MutableSubtree parent,
  bool is_extra,
  bool has_lookahead
) {
  TSStateId state = wb_ts_stack_state(self->stack, slice_version);
  TSStateId next_state = state;
  if (is_extra) {
    wb_ts_stack_restore_extra_context(self->stack, slice_version);
    ts_subtree_heap_set_flag(parent.ptr, SUBTREE_FLAG_EXTRA, true);
  } else {
    next_state = ts_table_cache_next_state(self->table_cache, self->language, state, symbol);
    if (TS_UNLIKELY(self->tree_pool.role_store)) {
      ts_parser__apply_reduced_name_roles(self, slice_version, symbol, parent, has_lookahead);
    }
  }
  wb_ts_stack_push(self->stack, slice_version, ts_subtree_from_mut(parent), next_state);
  for (uint32_t j = 0; j < self->trailing_extras.size; j++) {
    wb_ts_stack_push(self->stack, slice_version, *array_get(&self->trailing_extras, j), next_state);
  }
}

static TS_NOINLINE void ts_parser__confirm_recovered_children(
  TSParser *self,
  StackVersion version,
  const SubtreeArray *children,
  bool normal_reduction
) {
  for (uint32_t i = 0; i < children->size; i++) {
    Subtree child = *array_get(children, i);
    if (ts_subtree_missing(child)) {
      wb_ts_stack_set_unconfirmed_missing_token(self->stack, version, false);
    }
    // A recovered expression can reduce while its enclosing block remains unfinished.
    if (normal_reduction && wb_ts_stack_state(self->stack, version) == 1 && ts_subtree_error_cost(child) > 0) {
      wb_ts_stack_confirm_recovery(self->stack, version);
    }
  }
}

TS_SPEED_INLINE void ts_parser__confirm_incorporated_recovery(
  TSParser *self,
  StackVersion version,
  const SubtreeArray *children,
  bool normal_reduction
) {
  if (!wb_ts_stack_has_unconfirmed_missing_token(self->stack, version) &&
      !wb_ts_stack_unconfirmed_recovery(self->stack, version)) return;
  ts_parser__confirm_recovered_children(self, version, children, normal_reduction);
}

static void ts_parser__accept(
  TSParser *self,
  StackVersion version,
  Subtree lookahead
) {
  ts_assert(ts_subtree_is_eof(lookahead));
  ts_assert(self->accept_version == STACK_VERSION_NONE);
  wb_ts_stack_push(self->stack, version, lookahead, 1);
  self->accept_version = version;
  self->accept_index = 0;
  self->accept_collected = false;
}

static bool ts_parser__check_accept_progress(void *, unsigned);
static Subtree ts_parser__root_from_stack(TSParser *, SubtreeArray *);

static uint32_t ts_parser__completed_source_size(Subtree root) {
  uint32_t size = 0;
  SubtreeArray pending = array_new();
  array_push(&pending, root);
  while (pending.size) {
    Subtree tree = array_pop(&pending);
    if (!ts_subtree_child_count(tree)) continue;
    if (!ts_subtree_error_cost(tree) && ts_subtree_visible(tree) && ts_subtree_named(tree)) {
      size += ts_subtree_size(tree).bytes;
    } else {
      const Subtree *children = ts_subtree_children(tree);
      for (uint32_t i = 0; i < ts_subtree_child_count(tree); i++) {
        if (ts_subtree_child_count(children[i])) array_push(&pending, children[i]);
      }
    }
  }
  array_delete(&pending);
  return size;
}

static bool ts_parser__select_finished_tree(TSParser *self, Subtree root) {
  Subtree current = self->finished_tree;
  if (!current.ptr) return true;
  if (self->performed_guard_repair && ts_subtree_error_cost(current) && ts_subtree_error_cost(root)) {
    uint32_t current_size = ts_parser__completed_source_size(current);
    uint32_t root_size = ts_parser__completed_source_size(root);
    if (current_size != root_size) return root_size > current_size;
  }
  return ts_parser__select_tree(self, current, root);
}

static bool ts_parser__finish_accept(TSParser *self) {
  if (!self->accept_collected && !wb_ts_stack_pop_all(
    self->stack, self->accept_version, &self->accept_slices,
    ts_parser__check_accept_progress, self
  )) return false;
  self->accept_collected = true;
  while (self->accept_index < self->accept_slices.size) {
    StackSlice *slice = array_get(&self->accept_slices, self->accept_index);
    SubtreeArray trees = slice->subtrees;

    Subtree root = ts_parser__root_from_stack(self, &trees);

    slice->subtrees = (SubtreeArray) array_new();
    self->accept_index++;
    ts_assert(root.ptr);
    self->accept_count++;

    if (ts_parser__select_finished_tree(self, root)) {
      if (self->finished_tree.ptr) wb_ts_subtree_release(&self->tree_pool, self->finished_tree);
      self->finished_tree = root;
    } else {
      wb_ts_subtree_release(&self->tree_pool, root);
    }
    if (!ts_parser__check_accept_progress(self, trees.size)) return false;
  }

  wb_ts_stack_remove_version(self->stack, array_get(&self->accept_slices, 0)->version);
  wb_ts_stack_halt(self->stack, self->accept_version);
  self->accept_version = STACK_VERSION_NONE;
  self->accept_slices = (StackSliceArray) array_new();
  return true;
}

static Subtree ts_parser__root_from_stack(TSParser *self, SubtreeArray *trees) {
  for (uint32_t j = trees->size - 1; j + 1 > 0; j--) {
    Subtree tree = *array_get(trees, j);
    if (!ts_subtree_extra(tree)) {
      ts_assert(!ts_subtree_is_inline(tree));
      uint32_t child_count = ts_subtree_child_count(tree);
      const Subtree *children = ts_subtree_children(tree);
      for (uint32_t k = 0; k < child_count; k++) {
        wb_ts_subtree_retain(children[k]);
      }
      array_splice(trees, j, 1, child_count, children);
      Subtree root = ts_subtree_from_mut(wb_ts_subtree_new_node(
        &self->tree_pool,
        ts_subtree_symbol(tree),
        trees,
        ts_subtree_production_id(tree),
        self->language
      ));
      wb_ts_subtree_release(&self->tree_pool, tree);
      return root;
    }
  }
  return NULL_SUBTREE;
}

static bool ts_parser__process_candidate_recovery_actions(
  TSParser *self,
  const uint32_t *actions,
  uint32_t action_count
) {
  bool has_shift_action = false;
  for (uint32_t i = 0; i < action_count; i++) {
    uint32_t packed = actions[i];
    switch (packed & TS_PARSE_ACTION_TYPE_MASK) {
      case TSParseActionTypeShift:
      case TSParseActionTypeRecover:
        if (!(packed & TS_PARSE_ACTION_EXTRA)) has_shift_action = true;
        break;
      case TSParseActionTypeReduce:
      case TSParseActionTypeReduceExtra: {
        ReduceAction action = ts_language_reduce_action(self->language, self->table_cache.layout, packed);
        if (action.child_count > 0) ts_reduce_action_set_add(&self->reduce_actions, action);
        break;
      }
      case TSParseActionTypeAccept:
        // Only the end of input has this action, and accepting consumes it.
        has_shift_action = true;
        break;
      default:
        break;
    }
  }
  return has_shift_action;
}

static bool ts_parser__collect_recovery_actions(TSParser *self, TSStateId state, TSSymbol lookahead_symbol, bool any_lookahead);

// code-gauge-allow functionNcss -- Keep version selection and chain resets together so each retry has one owner.
// code-gauge-allow functionCognitiveComplexity -- Merging, shifting and retrying all mutate the same stack version indices.
// With `any_lookahead`, reduces as if any token other than the end of input could follow, and
// keeps every version, including those that can shift no token; otherwise only the versions that
// can consume `lookahead_symbol` survive. `reduction_limit` bounds the reductions in a row on one
// version and, with `any_lookahead`, also their total number.
static bool ts_parser__do_all_potential_reductions(
  TSParser *self,
  StackVersion starting_version,
  TSSymbol lookahead_symbol,
  bool any_lookahead,
  unsigned reduction_limit
) {
  uint32_t initial_version_count = wb_ts_stack_version_count(self->stack);

  bool can_shift_lookahead_symbol = false;
  StackVersion version = starting_version;
  unsigned chained_reduction_count = 0;
  unsigned reduction_count = 0;
  for (;;) {
    uint32_t version_count = wb_ts_stack_version_count(self->stack);
    if (version >= version_count) break;
    if (any_lookahead && reduction_count >= reduction_limit) break;

    if (ts_parser__merge_into_versions_since(self, initial_version_count, version, STACK_VERSION_NONE)) {
      chained_reduction_count = 0;
      continue;
    }

    TSStateId state = wb_ts_stack_state(self->stack, version);
    bool has_shift_action = ts_parser__collect_recovery_actions(self, state, lookahead_symbol, any_lookahead);

    StackVersion reduction_version = STACK_VERSION_NONE;
    reduction_count += self->reduce_actions.size;
    for (uint32_t j = 0; j < self->reduce_actions.size; j++) {
      ReduceAction action = *array_get(&self->reduce_actions, j);

      ReductionResult reduction = ts_parser__reduce_slices(
        self, version, action,
        any_lookahead ? ReductionWithoutLookahead : ReductionMultipleActions, NULL
      );
      if (reduction.version != STACK_VERSION_NONE) reduction_version = reduction.version;
    }

    if (has_shift_action) {
      can_shift_lookahead_symbol = true;
    } else if (reduction_version != STACK_VERSION_NONE && chained_reduction_count < reduction_limit) {
      wb_ts_stack_renumber_version(self->stack, reduction_version, version);
      chained_reduction_count++;
      continue;
    } else if (!any_lookahead) {
      wb_ts_stack_remove_version(self->stack, version);
      // Completing the input also needs the version that took the index of the removed one.
      if (self->reserved_version_count) {
        chained_reduction_count = 0;
        continue;
      }
    }

    chained_reduction_count = 0;
    if (version == starting_version) {
      // Completing the input also needs the versions split off while reducing the starting one.
      version = self->reserved_version_count ? initial_version_count : version_count;
    } else {
      version++;
    }
  }

  return can_shift_lookahead_symbol;
}

static bool ts_parser__collect_recovery_actions(
  TSParser *self,
  TSStateId state,
  TSSymbol lookahead_symbol,
  bool any_lookahead
) {
  array_clear(&self->reduce_actions);
  if (!any_lookahead) {
    TableEntry entry;
    ts_table_cache_entry(self->table_cache, self->language, state, lookahead_symbol, &entry);
    return ts_parser__process_candidate_recovery_actions(self, entry.actions, entry.action_count);
  }

  bool has_shift_action = false;
  LookaheadIterator iter = ts_language_lookaheads(self->language, state);
  const uint32_t *previous_actions = NULL;
  while (ts_lookahead_iterator__next(&iter)) {
    if (iter.symbol == ts_builtin_sym_end || iter.symbol >= self->language->token_count) continue;
    if (iter.actions == previous_actions) continue;
    previous_actions = iter.actions;
    if (ts_parser__process_candidate_recovery_actions(self, iter.actions, iter.action_count))
      has_shift_action = true;
  }

  // The iterator's visiting order depends on how the table encodes the state's row. Reductions are
  // applied sequentially and the last reduction version survives, so sort them into an order that
  // does not depend on the encoding.
  for (uint32_t j = 1; j < self->reduce_actions.size; j++) {
    ReduceAction key = self->reduce_actions.contents[j];
    int32_t k = (int32_t)j - 1;
    while (k >= 0 && ts_reduce_action_precedes(key, self->reduce_actions.contents[k])) {
      self->reduce_actions.contents[k + 1] = self->reduce_actions.contents[k];
      k--;
    }
    self->reduce_actions.contents[k + 1] = key;
  }
  return has_shift_action;
}

static void ts_parser__prepend_popped_error(
  TSParser *self,
  StackVersion version,
  SubtreeArray *subtrees
);

static bool ts_parser__recover_to_state(
  TSParser *self,
  StackVersion version,
  unsigned depth,
  TSStateId goal_state,
  bool rejected_guard
) {
  StackSliceArray pop = wb_ts_stack_pop_count(self->stack, version, depth);
  StackVersion previous_version = STACK_VERSION_NONE;

  for (unsigned i = 0; i < pop.size; i++) {
    StackSlice slice = *array_get(&pop, i);

    if (slice.version == previous_version) {
      wb_ts_subtree_array_delete(&self->tree_pool, &slice.subtrees);
      array_erase(&pop, i--);
      continue;
    }

    if (wb_ts_stack_state(self->stack, slice.version) != goal_state) {
      wb_ts_stack_halt(self->stack, slice.version);
      wb_ts_subtree_array_delete(&self->tree_pool, &slice.subtrees);
      array_erase(&pop, i--);
      continue;
    }

    ts_parser__prepend_popped_error(self, slice.version, &slice.subtrees);
    wb_ts_stack_restore_extra_context(self->stack, slice.version);
    wb_ts_subtree_array_remove_trailing_extras(&slice.subtrees, &self->trailing_extras);
    // A missing token inside an ERROR no longer opens a construct; keeping it unconfirmed
    // would alter how ambiguities in unrelated code that follows are resolved.
    ts_parser__confirm_incorporated_recovery(self, slice.version, &slice.subtrees, false);

    if (slice.subtrees.size > 0) {
      Subtree error = wb_ts_subtree_new_error_node(&self->tree_pool, &slice.subtrees, true, self->language);
      wb_ts_stack_push_recovery(self->stack, slice.version, error, goal_state, self->language);
      self->performed_guard_repair |= rejected_guard;
      wb_ts_stack_start_recovery(self->stack, slice.version, rejected_guard ? StackRecoveryRejectedGuard : StackRecoveryOrdinary);
    } else {
      array_delete(&slice.subtrees);
    }

    for (unsigned j = 0; j < self->trailing_extras.size; j++) {
      Subtree tree = *array_get(&self->trailing_extras, j);
      wb_ts_stack_push(self->stack, slice.version, tree, goal_state);
    }

    previous_version = slice.version;
  }

  return previous_version != STACK_VERSION_NONE;
}

static void ts_parser__prepend_popped_error(
  TSParser *self,
  StackVersion version,
  SubtreeArray *subtrees
) {
  SubtreeArray error_trees = wb_ts_stack_pop_error(self->stack, version);
  if (error_trees.size == 0) return;

  ts_assert(error_trees.size == 1);
  Subtree error_tree = *array_get(&error_trees, 0);
  uint32_t error_child_count = ts_subtree_child_count(error_tree);
  if (error_child_count > 0) {
    SubtreeArray nested = array_new();
    array_reserve(&nested, error_child_count);
    for (unsigned j = 0; j < error_child_count; j++) {
      Subtree child = ts_subtree_children(error_tree)[j];
      wb_ts_subtree_retain(child);
      array_push(&nested, child);
    }
    Subtree nested_error = ts_subtree_from_mut(wb_ts_subtree_new_node(
      &self->tree_pool, ts_builtin_sym_error_repeat, &nested, 0, self->language
    ));
    array_insert(subtrees, 0, nested_error);
  }
  wb_ts_subtree_array_delete(&self->tree_pool, &error_trees);
}

static bool ts_parser__recover_to_entry(
  TSParser *self, StackVersion version, StackSummaryEntry *entry, bool rejected_guard
) {
  if (ts_parser__recover_to_state(self, version, entry->depth, entry->state, rejected_guard)) return true;
  StackSummary current = wb_ts_stack_current_summary(self->stack, version, MAX_SUMMARY_DEPTH + 1);
  bool recovered = false;
  for (unsigned i = 0; i < current.size; i++) {
    StackSummaryEntry candidate = *array_get(&current, i);
    if (candidate.state == entry->state && candidate.position.bytes >= entry->position.bytes &&
        (!entry->has_root_subtree || candidate.has_root_subtree) && candidate.depth != entry->depth &&
        ts_parser__recover_to_state(self, version, candidate.depth, candidate.state, rejected_guard)) {
      entry->depth = candidate.depth;
      recovered = true;
      break;
    }
  }
  array_delete(&current);
  return recovered;
}

static bool ts_parser__state_finishes_root(TSParser *self, TSStateId state);

static bool ts_parser__has_guard_repair_peer(TSParser *self, StackVersion version) {
  for (StackVersion i = 0; i < wb_ts_stack_version_count(self->stack); i++) {
    if (i != version && wb_ts_stack_has_guard_repair(self->stack, i)) return true;
  }
  return false;
}

static void ts_parser__accept_incomplete(TSParser *self, StackVersion version, Subtree end) {
  SubtreeArray children = array_new();
  Subtree error = wb_ts_subtree_new_error_node(&self->tree_pool, &children, false, self->language);
  wb_ts_stack_push(self->stack, version, error, 1);
  ts_parser__accept(self, version, end);
}

static void ts_parser__recover(
  TSParser *self,
  StackVersion version,
  LookaheadToken lookahead,
  bool can_commit_keyword_recovery
) {
  bool did_recover = false;
  bool recovered_root = false;
  unsigned previous_version_count = wb_ts_stack_version_count(self->stack);
  Length position = wb_ts_stack_position(self->stack, version);
  StackSummary *summary = wb_ts_stack_get_summary(self->stack, version);
  unsigned node_count_since_error = wb_ts_stack_node_count_since_error(self->stack, version);
  unsigned current_error_cost = wb_ts_stack_error_cost(self->stack, version);

  if (summary && !ts_subtree_is_error(lookahead.subtree)) {
    TSSymbol symbol = ts_subtree_symbol(lookahead.subtree);
    unsigned guard_limit = wb_ts_stack_guard_recovery_limit(self->stack, version);
    unsigned recovery_pass_count = lookahead.is_keyword &&
      symbol != self->language->keyword_capture_token ? 2 : 1;
    for (unsigned recovery_pass = 0; recovery_pass < recovery_pass_count && !did_recover; recovery_pass++) {
      TSSymbol recovery_symbol = recovery_pass == 0 ? symbol : self->language->keyword_capture_token;
      StackSummaryEntry recovery_entry;
      bool found_entry = false;
      bool reached_prefix = false;
      for (unsigned i = 0; i < summary->size && !reached_prefix; i++) {
        StackSummaryEntry entry = *array_get(summary, i);
        if (guard_limit && entry.node_count >= guard_limit) continue;
        reached_prefix = entry.has_root_subtree && ts_parser__state_finishes_root(self, entry.state);

        if (entry.state == ERROR_STATE) continue;
        if (entry.position.bytes == position.bytes) continue;
        unsigned depth = entry.depth;
        if (node_count_since_error > 0) depth++;

        bool would_merge = false;
        for (unsigned j = 0; j < previous_version_count; j++) {
          if (
            wb_ts_stack_state(self->stack, j) == entry.state &&
            wb_ts_stack_position(self->stack, j).bytes == position.bytes
          ) {
            would_merge = true;
            break;
          }
        }
        // A peer that skipped a whole statement can reach the same state
        // and byte with a different prefix. Let the normal stack merge compare them.
        if (would_merge && !(self->performed_guard_repair && wb_ts_stack_unconfirmed_recovery(self->stack, version))) continue;

        if (ts_parser__should_prune_recovery(
          self, version, current_error_cost, entry.depth,
          position.bytes - entry.position.bytes,
          position.extent.row - entry.position.extent.row
        )) break;

        if (
          ts_table_cache_has_actions(self->table_cache, self->language, entry.state, recovery_symbol) &&
          (recovery_pass == 0 || (
            !ts_table_cache_has_actions(self->table_cache, self->language, entry.state, symbol) &&
            !wb_ts_language_is_reserved_word(self->language, entry.state, symbol)
          ))
        ) {
          entry.depth = depth;
          recovery_entry = entry;
          found_entry = true;
          break;
        } else if (recovery_pass == 0 && lookahead.is_keyword_exact) {
          reached_prefix = false;
        }
      }
      if (found_entry && ts_parser__recover_to_entry(self, version, &recovery_entry, lookahead.rejected_guard)) {
        did_recover = true;
        recovered_root = recovery_pass == 0 &&
          (recovery_entry.state == 1 || ts_parser__state_finishes_root(self, recovery_entry.state));
        LOG("recover_to_previous state:%u, depth:%u", recovery_entry.state, recovery_entry.depth);
        LOG_STACK();
      }
    }
  }

  for (unsigned i = previous_version_count; i < wb_ts_stack_version_count(self->stack); i++) {
    if (!wb_ts_stack_is_active(self->stack, i)) {
      LOG("removed paused version:%u", i);
      wb_ts_stack_remove_version(self->stack, i--);
      LOG_STACK();
    }
  }

  if (ts_subtree_is_eof(lookahead.subtree)) {
    LOG("recover_eof");
    ts_parser__accept_incomplete(self, version, lookahead.subtree);
    return;
  }

  if (did_recover && wb_ts_stack_version_count(self->stack) > MAX_VERSION_COUNT) {
    ts_parser__log_version_limit(self, "recover", version, true);
    wb_ts_stack_halt(self->stack, version);
    wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
    return;
  }

  if (
    did_recover &&
    (lookahead.has_external_scanner_state_change ||
     (can_commit_keyword_recovery && recovered_root && lookahead.is_keyword_exact &&
      ts_subtree_symbol(lookahead.subtree) != self->language->keyword_capture_token))
  ) {
    wb_ts_stack_halt(self->stack, version);
    wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
    return;
  }

  Length skipped = ts_subtree_total_size(lookahead.subtree);
  if (ts_parser__should_prune_recovery(
    self, version, current_error_cost, 1, skipped.bytes, skipped.extent.row
  )) {
    wb_ts_stack_halt(self->stack, version);
    wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
    return;
  }

  // If the current lookahead token is an extra token, mark it as extra. This means it won't
  // be counted in error cost calculations.
  unsigned n;
  const uint32_t *actions = ts_language_actions(self->language, 1, ts_subtree_symbol(lookahead.subtree), &n);
  if (n > 0 && (actions[n - 1] & TS_PARSE_ACTION_MASK) == SHIFT_EXTRA()) {
    MutableSubtree mutable_lookahead = wb_ts_subtree_make_mut(&self->tree_pool, lookahead.subtree);
    ts_subtree_set_extra(&mutable_lookahead, true);
    lookahead.subtree = ts_subtree_from_mut(mutable_lookahead);
  }

  // Wrap the lookahead token in an ERROR.
  LOG("skip_token symbol:%s", TREE_NAME(lookahead.subtree));
  SubtreeArray children = array_new();
  array_reserve(&children, 1);
  array_push(&children, lookahead.subtree);
  MutableSubtree error_repeat = wb_ts_subtree_new_node(
    &self->tree_pool,
    ts_builtin_sym_error_repeat,
    &children,
    0,
    self->language
  );

  // If other tokens have already been skipped, so there is already an ERROR at the top of the
  // stack, then pop that ERROR off the stack and wrap the two ERRORs together into one larger
  // ERROR.
  if (node_count_since_error > 0) {
    StackSliceArray pop = wb_ts_stack_pop_count(self->stack, version, 1);

    // TODO: Figure out how to make this condition occur.
    // See https://github.com/atom/atom/issues/18450#issuecomment-439579778
    // If multiple stack versions have merged at this point, just pick one of the errors
    // arbitrarily and discard the rest.
    if (pop.size > 1) {
      for (unsigned i = 1; i < pop.size; i++) {
        wb_ts_subtree_array_delete(&self->tree_pool, &array_get(&pop, i)->subtrees);
      }
      while (wb_ts_stack_version_count(self->stack) > array_get(&pop, 0)->version + 1) {
        wb_ts_stack_remove_version(self->stack, array_get(&pop, 0)->version + 1);
      }
    }

    wb_ts_stack_renumber_version(self->stack, array_get(&pop, 0)->version, version);
    array_push(&array_get(&pop, 0)->subtrees, ts_subtree_from_mut(error_repeat));
    error_repeat = wb_ts_subtree_new_node(
      &self->tree_pool,
      ts_builtin_sym_error_repeat,
      &array_get(&pop, 0)->subtrees,
      0,
      self->language
    );
  }

  wb_ts_stack_push(self->stack, version, ts_subtree_from_mut(error_repeat), ERROR_STATE);

  bool has_error = true;
  for (unsigned i = 0; i < wb_ts_stack_version_count(self->stack); i++) {
    ErrorStatus status = ts_parser__version_status(self, i);
    if (!status.is_in_error) {
      has_error = false;
      break;
    }
  }
  self->has_error = has_error;
}

static bool ts_parser__state_finishes_root(TSParser *self, TSStateId state) {
  TableEntry entry;
  ts_table_cache_entry(self->table_cache, self->language, state, ts_builtin_sym_end, &entry);
  for (unsigned i = 0; i < entry.action_count; i++) {
    uint32_t packed = entry.actions[i];
    uint32_t type = packed & TS_PARSE_ACTION_TYPE_MASK;
    if (type == TSParseActionTypeAccept) return true;
    if (type != TSParseActionTypeReduce) continue;
    ReduceAction action = ts_language_reduce_action(self->language, self->table_cache.layout, packed);
    if (action.child_count != 1) continue;
    TSStateId next_state = ts_table_cache_next_state(self->table_cache, self->language, 1, action.symbol);
    TableEntry next_entry;
    ts_table_cache_entry(self->table_cache, self->language, next_state, ts_builtin_sym_end, &next_entry);
    for (unsigned j = 0; j < next_entry.action_count; j++) {
      if ((next_entry.actions[j] & TS_PARSE_ACTION_TYPE_MASK) == TSParseActionTypeAccept) return true;
    }
  }
  return false;
}

typedef struct {
  TSSymbol symbol;
  TSStateId state;
} MissingToken;

static MissingToken ts_parser__next_missing_token(TSParser *self, LookaheadIterator *iter, uint32_t *cursor);
static MissingToken ts_parser__sole_missing_token(LookaheadIterator *iter);

static unsigned ts_parser__repeated_reduction_limit(
  TSParser *self,
  StackVersion version,
  unsigned progress,
  unsigned window
);

static bool ts_parser__insert_missing_token(
  TSParser *self,
  StackVersion version,
  TSSymbol lookahead,
  bool require_reduction,
  bool any_lookahead
);
static void ts_parser__push_missing_token(TSParser *self, StackVersion version, MissingToken token);

static bool ts_parser__missing_token_completes_recovery(TSParser *self, StackVersion version, StackVersion first_candidate);

typedef struct {
  const StackNode *node;
  TSStateId state;
} DryRunState;

typedef struct {
  TSSymbol lookahead;
  unsigned remaining_steps;
  DryRunState rejected[DRY_RUN_MEMO_SIZE];
} DryRun;

static bool ts_parser__dry_run_consumes_lookahead(TSParser *self, DryRun *run, const StackNode *node, TSStateId state);
static void ts_parser__push_dry_run_steps(TSParser *self, DryRunStep step);
static bool ts_parser__dry_run_state(TSParser *self, DryRun *run, const StackNode *node, TSStateId state);

typedef struct {
  unsigned error_cost;
  TSRoleRank dynamic_precedence;
} Completion;

static bool ts_parser__is_at_end(TSParser *self, Subtree lookahead, Length position);
static bool ts_parser__complete_input(TSParser *self, StackVersion version, Completion *completion);
static bool ts_parser__insert_only_missing_token(TSParser *self, StackVersion version);
static bool ts_parser__close_constructs(TSParser *self, StackVersion version);
static bool ts_parser__insert_last_missing_token(TSParser *self, StackVersion first);
static bool ts_parser__reaches_end(TSParser *self, StackVersion first);
static bool ts_parser__shift_empty_tokens(TSParser *self, StackVersion version, bool *reaches_end);
static bool ts_parser__shift_empty_token(TSParser *self, StackVersion version, bool *reaches_end);
static void ts_parser__insert_closing_tokens(TSParser *self, StackVersion version, StackVersion first_result);
static void ts_parser__add_ending_token(TSSymbol *symbols, unsigned *count, TSSymbol symbol);
static void ts_parser__insert_closing_token(
  TSParser *self,
  StackVersion version,
  StackVersion first_result,
  TSSymbol symbol,
  bool is_terminator
);
static bool ts_parser__terminator_helps(TSParser *self, StackVersion version);
static bool ts_parser__can_repeat(TSParser *self, const StackNode *head);
static bool ts_parser__was_closable(const TSParser *self, OpenConstruct construct);
static void ts_parser__collect_reachable_states(TSParser *self, const StackNode *head);
static void ts_parser__start_reductions(TSParser *self, ReachableState reachable);
static void ts_parser__add_reachable_state(TSParser *self, ReachableState reachable);
static MissingToken ts_parser__next_ending_token(
  TSParser *self,
  ReachableState reachable,
  LookaheadIterator *iter,
  OpenConstruct *closed_construct
);
static bool ts_parser__token_ends_construct(
  TSParser *self,
  ReachableState reachable,
  MissingToken token,
  OpenConstruct *closed_construct
);
static StateEnding ts_parser__state_ending(TSParser *self, MissingToken token);
static bool ts_parser__is_punctuation(const TSParser *self, TSSymbol symbol);
static const StackNode *ts_parser__start_after_opening_token(TSParser *self, ReachableState reachable, uint32_t child_count);
static bool ts_parser__state_reduces(TSParser *self, TSStateId state, ReduceAction expected);

static bool ts_parser__try_insert_missing_token(
  TSParser *self,
  StackVersion version,
  uint32_t previous_version_count,
  uint32_t version_count,
  Subtree lookahead
);

static void ts_parser__handle_error(
  TSParser *self,
  StackVersion version,
  LookaheadToken lookahead
) {
  Length position = wb_ts_stack_position(self->stack, version);
  // Missing tokens after which the input can end beat recovering from the error version, where
  // an ERROR around a short last token would cost less than the missing tokens.
  if (ts_parser__is_at_end(self, lookahead.subtree, position) && ts_parser__complete_input(self, version, NULL)) {
    wb_ts_stack_halt(self->stack, version);
    wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
    return;
  }

  uint32_t previous_version_count = wb_ts_stack_version_count(self->stack);

  // Perform any reductions that can happen in this state, regardless of the lookahead. After
  // skipping one or more invalid tokens, the parser might find a token that would have allowed
  // a reduction to take place.
  // Pausing at the error resets the node count of the version, so the token carries the count from before.
  unsigned progress = lookahead.node_count_since_error + wb_ts_stack_node_count_since_error(self->stack, version);
  ts_parser__do_all_potential_reductions(
    self, version, 0, true,
    ts_parser__repeated_reduction_limit(self, version, progress, MAX_REPEATED_REDUCTION_COUNT)
  );
  uint32_t version_count = wb_ts_stack_version_count(self->stack);
  bool did_insert_missing_token = ts_parser__try_insert_missing_token(
    self, version, previous_version_count, version_count, lookahead.subtree
  );

  bool restored_root = did_insert_missing_token && lookahead.is_keyword_exact &&
    ts_parser__missing_token_completes_recovery(self, version, version_count);
  for (StackVersion v = version; v < version_count;) {
    if (restored_root) {
      wb_ts_stack_halt(self->stack, v);
    } else {
      wb_ts_stack_push(self->stack, v, NULL_SUBTREE, ERROR_STATE);
    }
    v = (v == version) ? previous_version_count : v + 1;
  }
  if (restored_root) {
    wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
    return;
  }

  for (unsigned i = previous_version_count; i < version_count; i++) {
    bool did_merge = wb_ts_stack_merge(self->stack, version, previous_version_count);
    ts_assert(did_merge);
  }

  wb_ts_stack_record_summary(self->stack, version, MAX_SUMMARY_DEPTH);
  ts_parser__recover(self, version, lookahead, !did_insert_missing_token);

  LOG_STACK();
}

// An external scanner can end indentation or statements with empty tokens before the end of the input.
static bool ts_parser__is_at_end(TSParser *self, Subtree lookahead, Length position) {
  if (ts_subtree_is_eof(lookahead)) return true;
  if (ts_subtree_size(lookahead).bytes > 0) return false;
  wb_ts_lexer_reset(&self->lexer, position);
  ts_lexer_start_fast(&self->lexer);
  int32_t *next = &self->lexer.data.lookahead;
  while (*next == ' ' || (*next >= '\t' && *next <= '\r')) self->lexer.data.advance(&self->lexer.data, true);
  return self->lexer.data.eof(&self->lexer.data);
}

// Inserts missing tokens after the version so that the input can end, and appends the resulting versions. Leaves no trace
// if that is impossible, because partial repairs made about as many trees worse as better.
static bool ts_parser__complete_input(TSParser *self, StackVersion version, Completion *completion) {
  uint32_t count = wb_ts_stack_version_count(self->stack);
  uint32_t reduction_debt = self->reduction_debt;
  bool completes_input = ts_parser__insert_only_missing_token(self, version) || ts_parser__close_constructs(self, version);
  if (completes_input && completion) {
    StackVersion last = wb_ts_stack_version_count(self->stack) - 1;
    *completion = (Completion) {
      wb_ts_stack_error_cost(self->stack, last), wb_ts_stack_dynamic_precedence(self->stack, last)
    };
  }
  while (!completes_input && wb_ts_stack_version_count(self->stack) > count) {
    wb_ts_stack_remove_version(self->stack, count);
  }
  self->reduction_debt = reduction_debt;
  self->reserved_version_count = 0;
  return completes_input;
}

static bool ts_parser__insert_only_missing_token(TSParser *self, StackVersion version) {
  StackVersion first = wb_ts_stack_copy_version(self->stack, version);
  self->reserved_version_count = first;
  ts_parser__do_all_potential_reductions(self, first, 0, true, MAX_CHAINED_REDUCTION_COUNT);
  uint32_t end = wb_ts_stack_version_count(self->stack);
  self->reserved_version_count = end;
  bool did_insert = false;
  for (StackVersion v = first; v < end && !did_insert; v++) {
    did_insert = ts_parser__insert_missing_token(self, v, ts_builtin_sym_end, true, false);
  }
  for (StackVersion v = first; v < end; v++) wb_ts_stack_remove_version(self->stack, first);
  return did_insert;
}

// Closes the constructs that the end of the input leaves open. Every step inserts one token into each reading, so that the
// reading that needs the fewest tokens completes the input first.
static bool ts_parser__close_constructs(TSParser *self, StackVersion version) {
  StackVersion first = wb_ts_stack_copy_version(self->stack, version);
  for (unsigned inserted_count = 0;; inserted_count++) {
    if (ts_parser__reaches_end(self, first)) return true;
    uint32_t end = wb_ts_stack_version_count(self->stack);
    if (inserted_count == MAX_CLOSING_TOKEN_COUNT || end == first) return false;
    if (ts_parser__insert_last_missing_token(self, first)) return true;
    for (StackVersion v = first; v < end; v++) ts_parser__insert_closing_tokens(self, v, end);
    for (StackVersion v = first; v < end; v++) wb_ts_stack_remove_version(self->stack, first);
  }
}

// Completes the input with one more token after the first version that allows it, and removes the other versions.
static bool ts_parser__insert_last_missing_token(TSParser *self, StackVersion first) {
  uint32_t end = wb_ts_stack_version_count(self->stack);
  for (StackVersion v = first; v < end; v++) {
    if (!ts_parser__insert_only_missing_token(self, v)) continue;
    // The external scanner can still find an empty token there, such as one that starts a comment.
    Subtree token = ts_parser__lex(self, end, wb_ts_stack_state(self->stack, end)).subtree;
    bool is_end = token.ptr && ts_subtree_is_eof(token);
    if (token.ptr) wb_ts_subtree_release(&self->tree_pool, token);
    if (is_end) {
      for (StackVersion i = first; i < end; i++) wb_ts_stack_remove_version(self->stack, first);
      return true;
    }
    while (wb_ts_stack_version_count(self->stack) > end) wb_ts_stack_remove_version(self->stack, end);
  }
  return false;
}

// Lets each version shift the empty tokens that the external scanner finds at the end of the input, such as automatic
// semicolons. Once the input can end, keeps only the versions for that.
static bool ts_parser__reaches_end(TSParser *self, StackVersion first) {
  uint32_t end = wb_ts_stack_version_count(self->stack);
  for (StackVersion v = first; v < end; v++) {
    StackVersion copy = wb_ts_stack_copy_version(self->stack, v);
    bool reaches_end;
    bool did_shift = ts_parser__shift_empty_tokens(self, copy, &reaches_end);
    if (reaches_end) {
      for (StackVersion i = first; i < copy; i++) wb_ts_stack_remove_version(self->stack, first);
      return true;
    }
    if (did_shift) {
      wb_ts_stack_renumber_version(self->stack, copy, v);
    } else {
      wb_ts_stack_remove_version(self->stack, copy);
    }
  }
  return false;
}

// Shifts the empty tokens that the external scanner finds at the end of the input into the version, which must be the
// last one. Leaves further versions only if the input can end.
static bool ts_parser__shift_empty_tokens(TSParser *self, StackVersion version, bool *reaches_end) {
  unsigned count = 0;
  *reaches_end = false;
  while (count < MAX_CLOSING_TOKEN_COUNT && !*reaches_end && ts_parser__shift_empty_token(self, version, reaches_end)) count++;
  return count > 0;
}

// Replaces the version, which must be the last one, by the result of reducing it for its next token and shifting the token
// if that is empty. Leaves the version unchanged if it can do neither.
static bool ts_parser__shift_empty_token(TSParser *self, StackVersion version, bool *reaches_end) {
  StackVersion attempt = wb_ts_stack_copy_version(self->stack, version);
  self->reserved_version_count = attempt;
  Subtree token = ts_parser__lex(self, attempt, wb_ts_stack_state(self->stack, attempt)).subtree;
  bool is_end = token.ptr && ts_subtree_is_eof(token);
  bool did_shift = token.ptr && (is_end || ts_subtree_size(token).bytes == 0) && ts_parser__do_all_potential_reductions(
    self, attempt, ts_subtree_symbol(token), false, MAX_CHAINED_REDUCTION_COUNT
  );
  if (did_shift && !is_end) {
    TSStateId state = wb_ts_stack_state(self->stack, attempt);
    TSStateId next_state = ts_table_cache_next_state(self->table_cache, self->language, state, ts_subtree_symbol(token));
    did_shift = next_state && next_state != state;
    if (did_shift) {
      wb_ts_subtree_retain(token);
      wb_ts_stack_push(self->stack, attempt, token, next_state);
    }
  }
  if (token.ptr) wb_ts_subtree_release(&self->tree_pool, token);
  *reaches_end = did_shift && is_end;
  if (did_shift) wb_ts_stack_remove_version(self->stack, version);
  uint32_t kept_count = version + 1;
  while (!*reaches_end && wb_ts_stack_version_count(self->stack) > kept_count) {
    wb_ts_stack_remove_version(self->stack, kept_count);
  }
  return did_shift;
}

static void ts_parser__insert_closing_tokens(TSParser *self, StackVersion version, StackVersion first_result) {
  TSSymbol closers[MAX_ENDING_TOKEN_COUNT], terminators[MAX_ENDING_TOKEN_COUNT];
  unsigned closer_count = 0, terminator_count = 0;
  ts_parser__collect_reachable_states(self, wb_ts_stack_head_node(self->stack, version));
  array_clear(&self->closable_constructs);
  // A terminator in the states reached by the fewest reductions makes a bare name a label, so these states come last.
  for (uint32_t i = self->reachable_states.size; i-- > 0;) {
    ReachableState reachable = *array_get(&self->reachable_states, i);
    LookaheadIterator iter = ts_language_lookaheads(self->language, reachable.state);
    OpenConstruct closed_construct;
    MissingToken token;
    while ((token = ts_parser__next_ending_token(self, reachable, &iter, &closed_construct)).state) {
      if (closed_construct.node) {
        ts_parser__add_ending_token(closers, &closer_count, token.symbol);
        array_push(&self->closable_constructs, closed_construct);
      } else {
        ts_parser__add_ending_token(terminators, &terminator_count, token.symbol);
      }
    }
  }
  // Of two readings with equally many tokens, the earlier one wins. Ending a statement before the block around it makes
  // that a function body in C++, not an initializer.
  for (unsigned i = 0; i < terminator_count; i++) {
    ts_parser__insert_closing_token(self, version, first_result, terminators[i], true);
  }
  for (unsigned i = 0; i < closer_count; i++) {
    ts_parser__insert_closing_token(self, version, first_result, closers[i], false);
  }
}

static void ts_parser__add_ending_token(TSSymbol *symbols, unsigned *count, TSSymbol symbol) {
  for (unsigned i = 0; i < *count; i++) {
    if (symbols[i] == symbol) return;
  }
  if (*count < MAX_ENDING_TOKEN_COUNT) symbols[(*count)++] = symbol;
}

// Reduces a copy of the version for the token only, as if it were in the input.
static void ts_parser__insert_closing_token(
  TSParser *self,
  StackVersion version,
  StackVersion first_result,
  TSSymbol symbol,
  bool is_terminator
) {
  StackVersion v = wb_ts_stack_copy_version(self->stack, version);
  self->reserved_version_count = v;
  ts_parser__do_all_potential_reductions(self, v, symbol, false, MAX_CHAINED_REDUCTION_COUNT);
  while (v < wb_ts_stack_version_count(self->stack)) {
    TSStateId state = wb_ts_stack_state(self->stack, v);
    MissingToken token = {symbol, ts_table_cache_next_state(self->table_cache, self->language, state, symbol)};
    bool is_kept = token.state && v - first_result < MAX_CLOSED_READING_COUNT;
    if (is_kept) {
      ts_parser__push_missing_token(self, v, token);
      is_kept = !is_terminator || ts_parser__terminator_helps(self, v);
    }
    self->reserved_version_count = first_result;
    if (!is_kept) {
      wb_ts_stack_remove_version(self->stack, v);
    } else if (!ts_parser__merge_into_versions_since(self, self->reserved_version_count, v, STACK_VERSION_NONE)) {
      LOG("recover_with_missing symbol:%s, state:%u", SYM_NAME(symbol), token.state);
      v++;
    }
  }
}

// Whether the token on top of the version enables the end of the input or a closer for a construct that no closer could end
// before it. Otherwise, it only extends the content of a construct, such as `--` after an expression.
static bool ts_parser__terminator_helps(TSParser *self, StackVersion version) {
  const StackNode *head = wb_ts_stack_head_node(self->stack, version);
  ts_parser__collect_reachable_states(self, head);
  // A construct of one token is only needed where nothing can be closed yet, such as the statement after `if (a)`.
  if (*array_get(&self->state_endings, wb_ts_stack_node_state(head)) == StateEndingOnlyChild &&
      (self->closable_constructs.size > 0 || !ts_parser__can_repeat(self, head))) return false;
  for (uint32_t i = 0; i < self->reachable_states.size; i++) {
    ReachableState reachable = *array_get(&self->reachable_states, i);
    LookaheadIterator iter = ts_language_lookaheads(self->language, reachable.state);
    OpenConstruct closed_construct;
    MissingToken token;
    while ((token = ts_parser__next_ending_token(self, reachable, &iter, &closed_construct)).state) {
      if (closed_construct.node && !ts_parser__was_closable(self, closed_construct)) return true;
    }
  }
  Subtree token;
  DryRun dry_run = {.lookahead = ts_builtin_sym_end, .remaining_steps = MAX_DRY_RUN_STEPS};
  if (ts_parser__dry_run_consumes_lookahead(
    self, &dry_run, wb_ts_stack_node_predecessor(head, 0, &token), wb_ts_stack_node_state(head)
  )) return true;
  uint32_t count = wb_ts_stack_version_count(self->stack);
  bool reaches_end;
  ts_parser__shift_empty_tokens(self, wb_ts_stack_copy_version(self->stack, version), &reaches_end);
  while (wb_ts_stack_version_count(self->stack) > count) wb_ts_stack_remove_version(self->stack, count);
  return reaches_end;
}

// Whether the token on top of the stack can follow the construct that it ends, as an empty statement can follow another one.
static bool ts_parser__can_repeat(TSParser *self, const StackNode *head) {
  Subtree token;
  wb_ts_stack_node_predecessor(head, 0, &token);
  TSStateId state = wb_ts_stack_node_state(head);
  for (uint32_t i = 0; i < self->reachable_states.size; i++) {
    TSStateId reachable_state = array_get(&self->reachable_states, i)->state;
    if (ts_table_cache_next_state(self->table_cache, self->language, reachable_state, ts_subtree_symbol(token)) == state) return true;
  }
  return false;
}

static bool ts_parser__was_closable(const TSParser *self, OpenConstruct construct) {
  for (uint32_t i = 0; i < self->closable_constructs.size; i++) {
    const OpenConstruct *other = array_get(&self->closable_constructs, i);
    if (other->node == construct.node && other->symbol == construct.symbol) return true;
  }
  return false;
}

// Follows all reductions from the head in the parse table only, nearest states first.
static void ts_parser__collect_reachable_states(TSParser *self, const StackNode *head) {
  if (!self->reachable_state_slots.size) array_grow_by(&self->reachable_state_slots, MAX_REACHABLE_STATE_COUNT * 2);
  for (uint32_t i = 0; i < self->reachable_states.size; i++) {
    *array_get(&self->reachable_state_slots, array_get(&self->reachable_states, i)->slot) = 0;
  }
  array_clear(&self->reachable_states);
  ts_parser__add_reachable_state(self, (ReachableState) {head, wb_ts_stack_node_state(head), true, 0});
  unsigned remaining_steps = MAX_REACHABLE_STATE_COUNT - 1;
  for (uint32_t i = 0; i < self->reachable_states.size; i++) {
    ts_parser__start_reductions(self, *array_get(&self->reachable_states, i));
    for (; self->dry_run_steps.size > 0; remaining_steps--) {
      if (remaining_steps == 0) return;
      DryRunStep step = array_pop(&self->dry_run_steps);
      if (step.pop_count > 0) {
        ts_parser__push_dry_run_steps(self, step);
        continue;
      }
      TSStateId state = wb_ts_stack_node_state(step.node);
      state = ts_table_cache_next_state(self->table_cache, self->language, state, step.symbol);
      if (state) ts_parser__add_reachable_state(self, (ReachableState) {step.node, state, false, 0});
    }
  }
}

static void ts_parser__start_reductions(TSParser *self, ReachableState reachable) {
  ts_parser__collect_recovery_actions(self, reachable.state, 0, true);
  array_clear(&self->dry_run_steps);
  for (uint32_t i = 0; i < self->reduce_actions.size; i++) {
    ReduceAction action = *array_get(&self->reduce_actions, i);
    if (action.child_count == 0) continue;
    uint32_t pop_count = action.child_count - !reachable.is_head;
    array_push(&self->dry_run_steps, ((DryRunStep) {reachable.node, pop_count, action.symbol}));
  }
}

static void ts_parser__add_reachable_state(TSParser *self, ReachableState reachable) {
  uint32_t mask = MAX_REACHABLE_STATE_COUNT * 2 - 1;
  uint32_t slot = (uint32_t)(((uintptr_t)reachable.node >> 4) * 31 + reachable.state) & mask;
  for (;; slot = (slot + 1) & mask) {
    uint32_t index = *array_get(&self->reachable_state_slots, slot);
    if (!index) break;
    const ReachableState *other = array_get(&self->reachable_states, index - 1);
    if (other->node == reachable.node && other->state == reachable.state) return;
  }
  reachable.slot = slot;
  array_push(&self->reachable_states, reachable);
  *array_get(&self->reachable_state_slots, slot) = self->reachable_states.size;
}

static MissingToken ts_parser__next_ending_token(
  TSParser *self,
  ReachableState reachable,
  LookaheadIterator *iter,
  OpenConstruct *closed_construct
) {
  while (ts_lookahead_iterator__next(iter)) {
    if (iter->symbol == ts_builtin_sym_end || iter->symbol >= self->language->token_count) continue;
    MissingToken token = {
      iter->symbol, ts_table_cache_next_state(self->table_cache, self->language, reachable.state, iter->symbol)
    };
    if (token.state && token.state != reachable.state &&
        ts_parser__token_ends_construct(self, reachable, token, closed_construct)) return token;
  }
  return (MissingToken) {0};
}

// Whether the token can only be the last one of a construct, apart from optional tokens after it. Tells which construct
// it closes, if it always ends one that contains an opening token, such as the `[` of `b[1]`.
static bool ts_parser__token_ends_construct(
  TSParser *self,
  ReachableState reachable,
  MissingToken token,
  OpenConstruct *closed_construct
) {
  if (!self->state_endings.size) array_grow_by(&self->state_endings, self->language->state_count);
  uint8_t *ending = array_get(&self->state_endings, token.state);
  if (*ending == StateEndingUnknown) {
    *ending = ts_parser__state_ending(self, token);
  }
  if (*ending == StateEndingImpossible) return false;

  bool closes_all = true;
  uint32_t previous_child_count = 0;
  *closed_construct = (OpenConstruct) {0};
  ts_parser__collect_recovery_actions(self, token.state, 0, true);
  for (uint32_t i = 0; i < self->reduce_actions.size; i++) {
    ReduceAction action = *array_get(&self->reduce_actions, i);
    if (action.child_count-- == previous_child_count) continue;
    previous_child_count = action.child_count + 1;
    if (action.child_count > 0 && ts_parser__state_reduces(self, reachable.state, action)) return false;
    const StackNode *start = ts_parser__start_after_opening_token(self, reachable, action.child_count);
    closes_all &= start != NULL;
    *closed_construct = (OpenConstruct) {start, action.symbol};
  }
  if (!closes_all) closed_construct->node = NULL;
  return true;
}

static StateEnding ts_parser__state_ending(TSParser *self, MissingToken token) {
  // A token that can follow itself, such as a type modifier in C, extends a construct.
  if (ts_table_cache_next_state(self->table_cache, self->language, token.state, token.symbol)) return StateEndingImpossible;
  ts_parser__collect_recovery_actions(self, token.state, 0, true);
  StateEnding result = self->reduce_actions.size > 0 ? StateEndingPossible : StateEndingImpossible;
  for (uint32_t i = 0; i < self->reduce_actions.size; i++) {
    uint32_t child_count = array_get(&self->reduce_actions, i)->child_count;
    if (child_count == 0 || (child_count == 1 && !ts_parser__is_punctuation(self, token.symbol))) return StateEndingImpossible;
    if (child_count == 1) result = StateEndingOnlyChild;
  }
  return result;
}

// A keyword that is a construct by itself, such as `const`, is a modifier or a value. It never ends the construct around it.
static bool ts_parser__is_punctuation(const TSParser *self, TSSymbol symbol) {
  char c = SYM_NAME(symbol)[0];
  return !wb_ts_language_symbol_metadata(self->language, symbol).named && c > ' ' && c != '_' &&
    !(c >= '0' && c <= '9') && !(c >= 'A' && c <= 'Z') && !(c >= 'a' && c <= 'z');
}

// Returns the node below the children, or NULL if none of them is an opening token.
static const StackNode *ts_parser__start_after_opening_token(TSParser *self, ReachableState reachable, uint32_t child_count) {
  if (child_count == 0) return NULL;
  const StackNode *node = reachable.node;
  child_count -= !reachable.is_head;
  bool has_opening_token = false;
  for (unsigned step = 0; child_count > 0; step++) {
    Subtree subtree = NULL_SUBTREE;
    node = wb_ts_stack_node_predecessor(node, 0, &subtree);
    if (!node || !subtree.ptr || step == MAX_OPENING_TOKEN_DISTANCE) return NULL;
    if (ts_subtree_extra(subtree)) continue;
    child_count--;
    // A visible named token, such as an identifier, is content: `name :` is a label in PHP, not a bracketed construct.
    bool is_content = ts_subtree_visible(subtree) && ts_subtree_named(subtree);
    has_opening_token |= ts_subtree_symbol(subtree) < self->language->token_count && !is_content;
  }
  return has_opening_token ? node : NULL;
}

// A construct that can also end before its last token, such as a regex before its flags, does not need that token. The
// same holds for a repetition whose items form a construct without it, such as the type modifiers in C.
static bool ts_parser__state_reduces(TSParser *self, TSStateId state, ReduceAction expected) {
  TSSymbolMetadata metadata = wb_ts_language_symbol_metadata(self->language, expected.symbol);
  bool is_repetition = !metadata.visible && !metadata.named;
  LookaheadIterator iter = ts_language_lookaheads(self->language, state);
  while (ts_lookahead_iterator__next(&iter)) {
    if (iter.symbol >= self->language->token_count) continue;
    for (unsigned i = 0; i < iter.action_count; i++) {
      uint32_t packed = iter.actions[i];
      if ((packed & TS_PARSE_ACTION_TYPE_MASK) != TSParseActionTypeReduce) continue;
      ReduceAction action = ts_language_reduce_action(self->language, self->table_cache.layout, packed);
      if (action.child_count == expected.child_count && (is_repetition || action.symbol == expected.symbol)) return true;
    }
  }
  return false;
}

static bool ts_parser__try_insert_missing_token(
  TSParser *self,
  StackVersion version,
  uint32_t previous_version_count,
  uint32_t version_count,
  Subtree lookahead
) {
  // At the end of input, a missing token only needs some token to be able to follow it, so that
  // nested constructs are closed one missing token at a time.
  bool any_lookahead = ts_subtree_symbol(lookahead) == ts_builtin_sym_end;
  for (unsigned pass = 0; pass < 2; pass++) {
    for (StackVersion v = version; v < version_count;) {
      if (ts_parser__insert_missing_token(self, v, ts_subtree_symbol(lookahead), pass == 0, any_lookahead)) {
        return true;
      }
      v = (v == version) ? previous_version_count : v + 1;
    }
  }
  return false;
}

static bool ts_parser__missing_token_completes_recovery(
  TSParser *self,
  StackVersion version,
  StackVersion first_candidate
) {
  if (!wb_ts_stack_unconfirmed_recovery(self->stack, version)) return false;
  for (StackVersion v = first_candidate; v < wb_ts_stack_version_count(self->stack); v++) {
    if (wb_ts_stack_is_active(self->stack, v) &&
        ts_parser__state_finishes_root(self, wb_ts_stack_state(self->stack, v))) return true;
  }
  return false;
}

static bool ts_parser__insert_missing_token(
  TSParser *self,
  StackVersion version,
  TSSymbol lookahead,
  bool require_reduction,
  bool any_lookahead
) {
  TSStateId state = wb_ts_stack_state(self->stack, version);
  LookaheadIterator iter = ts_language_lookaheads(self->language, state);
  DryRun dry_run = {.lookahead = lookahead, .remaining_steps = MAX_DRY_RUN_STEPS};
  uint32_t cursor = 1;
  do {
    MissingToken token = require_reduction
      ? ts_parser__next_missing_token(self, &iter, &cursor)
      : ts_parser__sole_missing_token(&iter);
    if (!token.state) return false;
    TableEntry entry;
    ts_table_cache_entry(self->table_cache, self->language, token.state, lookahead, &entry);
    if (!entry.action_count || ts_table_entry_has_reduce_action(&entry) != require_reduction) continue;

    if (!any_lookahead && !ts_parser__dry_run_consumes_lookahead(
      self, &dry_run, wb_ts_stack_head_node(self->stack, version), token.state
    )) continue;

    StackVersion version_with_missing_tree = wb_ts_stack_copy_version(self->stack, version);
    ts_parser__push_missing_token(self, version_with_missing_tree, token);
    wb_ts_stack_set_unconfirmed_missing_token(self->stack, version_with_missing_tree, !require_reduction);

    if (ts_parser__do_all_potential_reductions(
      self, version_with_missing_tree,
      lookahead, any_lookahead,
      ts_parser__repeated_reduction_limit(
        self, version, wb_ts_stack_node_count_since_error(self->stack, version), MAX_SUMMARY_DEPTH
      )
    )) {
      LOG(
        "recover_with_missing symbol:%s, state:%u",
        SYM_NAME(token.symbol),
        wb_ts_stack_state(self->stack, version_with_missing_tree)
      );
      return true;
    }
    // The missing token did not help. Discard every version derived from it, including versions
    // that merged with one another, so that a failed attempt leaves no trace. Otherwise the zero-width
    // token survives, and recovery can insert it again and again at the same position.
    while (wb_ts_stack_version_count(self->stack) > version_with_missing_tree) {
      wb_ts_stack_remove_version(self->stack, version_with_missing_tree);
    }
  } while (require_reduction);
  return false;
}

static void ts_parser__push_missing_token(TSParser *self, StackVersion version, MissingToken token) {
  // In case the parser is currently outside of any included range, the lexer will
  // snap to the beginning of the next included range. The missing token's padding
  // must be assigned to position it within the next included range.
  Length position = wb_ts_stack_position(self->stack, version);
  wb_ts_lexer_reset(&self->lexer, position);
  wb_ts_lexer_mark_end(&self->lexer);
  Length padding = length_sub(self->lexer.token_end_position, position);
  Subtree missing_tree = wb_ts_subtree_new_missing_leaf(&self->tree_pool, token.symbol, padding, self->language);
  wb_ts_stack_push(self->stack, version, missing_tree, token.state);
}

// Follows the reductions for the lookahead in the parse table only, as if a token leading to `state` were on top of
// `node`, because building the reduced trees of every candidate token dominated error recovery. A false result is exact.
// A true one is not: it ignores name-role guards and version limits, and it stands for an exhausted budget.
static bool ts_parser__dry_run_consumes_lookahead(TSParser *self, DryRun *run, const StackNode *node, TSStateId state) {
  if (!run->remaining_steps) return true;
  array_clear(&self->dry_run_steps);
  bool consumed = ts_parser__dry_run_state(self, run, node, state);
  while (!consumed && self->dry_run_steps.size > 0) {
    DryRunStep step = array_pop(&self->dry_run_steps);
    if (run->remaining_steps-- == 1) {
      consumed = true;
    } else if (step.pop_count == 0) {
      TSStateId base_state = wb_ts_stack_node_state(step.node);
      state = ts_table_cache_next_state(self->table_cache, self->language, base_state, step.symbol);
      consumed = ts_parser__dry_run_state(self, run, step.node, state);
    } else {
      ts_parser__push_dry_run_steps(self, step);
    }
  }
  // States visited by an unfinished search are not rejected, and inserting the token can recycle their nodes.
  if (consumed) memset(run->rejected, 0, sizeof(run->rejected));
  return consumed;
}

static void ts_parser__push_dry_run_steps(TSParser *self, DryRunStep step) {
  Subtree subtree;
  const StackNode *predecessor;
  for (unsigned i = 0; (predecessor = wb_ts_stack_node_predecessor(step.node, i, &subtree)); i++) {
    bool is_extra = subtree.ptr && ts_subtree_extra(subtree);
    array_push(&self->dry_run_steps, ((DryRunStep) {predecessor, step.pop_count - !is_extra, step.symbol}));
  }
}

static bool ts_parser__dry_run_state(TSParser *self, DryRun *run, const StackNode *node, TSStateId state) {
  DryRunState *rejected = &run->rejected[(((uintptr_t)node >> 4) ^ state) % DRY_RUN_MEMO_SIZE];
  if (rejected->node == node && rejected->state == state) return false;
  *rejected = (DryRunState) {node, state};

  TableEntry entry;
  ts_table_cache_entry(self->table_cache, self->language, state, run->lookahead, &entry);
  for (unsigned i = 0; i < entry.action_count; i++) {
    uint32_t packed = entry.actions[i];
    switch (packed & TS_PARSE_ACTION_TYPE_MASK) {
      case TSParseActionTypeReduce: {
        ReduceAction action = ts_language_reduce_action(self->language, self->table_cache.layout, packed);
        if (action.child_count > 0) {
          array_push(&self->dry_run_steps, ((DryRunStep) {node, action.child_count - 1, action.symbol}));
        }
        break;
      }
      case TSParseActionTypeShift:
        if (!(packed & TS_PARSE_ACTION_EXTRA)) return true;
        break;
      default:
        return true;
    }
  }
  return false;
}

static unsigned ts_parser__repeated_reduction_limit(
  TSParser *self,
  StackVersion version,
  unsigned progress,
  unsigned window
) {
  // Every error can unwind the same nested prefix. Keep the full search for the first error, then
  // limit it to recent progress plus the window, so that the total stays linear in the input.
  if (!wb_ts_stack_error_cost(self->stack, version)) return MAX_CHAINED_REDUCTION_COUNT;
  if (progress >= MAX_CHAINED_REDUCTION_COUNT - window) return MAX_CHAINED_REDUCTION_COUNT;
  return window + progress;
}

static MissingToken ts_parser__next_missing_token(TSParser *self, LookaheadIterator *iter, uint32_t *cursor) {
  // The first successful insertion wins. Grouped rows need the numeric scan to preserve that order.
  if (ts_lookahead_iterator__is_ordered(iter)) {
    TSStateId next = ts_lookahead_iterator__next_shift(iter);
    return (MissingToken){iter->symbol, next};
  }
  while (*cursor < self->language->token_count) {
    TSSymbol symbol = (TSSymbol)(*cursor)++;
    TSStateId next = ts_table_cache_next_state(self->table_cache, self->language, iter->state, symbol);
    if (next && next != iter->state) return (MissingToken){symbol, next};
  }
  return (MissingToken){0};
}

static MissingToken ts_parser__sole_missing_token(LookaheadIterator *iter) {
  TSStateId next = ts_lookahead_iterator__next_shift(iter);
  if (!next || wb_ts_language_symbol_metadata(iter->language, iter->symbol).named) return (MissingToken){0};
  MissingToken result = {iter->symbol, next};
  if (ts_lookahead_iterator__next_shift(iter)) return (MissingToken){0};
  return result;
}

static bool ts_parser__check_progress(TSParser *self, Subtree *lookahead, const uint32_t *position, unsigned operations) {
  if (!ts_parser__check_lexer_progress(self, operations)) {
    if (lookahead && lookahead->ptr) {
      wb_ts_subtree_release(&self->tree_pool, *lookahead);
    }
    return false;
  }
  if (!self->parse_options.progress_callback) return true;
  self->operation_count += operations;
  if (self->operation_count >= OP_COUNT_PER_PARSER_CALLBACK_CHECK) {
    self->operation_count = 0;
  }
  if (position != NULL) {
    self->parse_state.current_byte_offset = *position;
    self->parse_state.has_error = self->has_error;
  }
  if (
    self->operation_count == 0 &&
    self->parse_options.progress_callback(&self->parse_state)
  ) {
    if (lookahead && lookahead->ptr) {
      wb_ts_subtree_release(&self->tree_pool, *lookahead);
    }
    return false;
  }
  return true;
}

static bool ts_parser__check_accept_progress(void *payload, unsigned operations) {
  TSParser *self = payload;
  uint32_t position = wb_ts_stack_position(self->stack, self->accept_version).bytes;
  return ts_parser__check_progress(self, NULL, &position, operations);
}

static void ts_parser__cache_extra_lookahead(
  TSParser *self,
  StackVersion version,
  TSStateId caller,
  const LexLoopState *st
) {
  if (caller == ERROR_STATE || (st->found_external_token && st->saw_empty_external)) return;
  if (!st->found_external_token && !ts_parser__can_accept_internal_token(self, caller, false, true)) return;
  LookaheadToken token = ts_parser__finish_lexed_token(self, version, caller, st, true);
  if (!token.subtree.ptr) return;
  // Keep both candidates when the probe rejected an empty token. The caller
  // rechecks the raw scanner result before using the completed internal token.
  token.cache_kind = st->saw_empty_external ? CachedExtraInternalFallback : CachedExtraLookahead;
  ts_parser__set_cached_token(self, st->start_position.bytes, st->external_scanner_state_id, token, true);
  wb_ts_subtree_release(&self->tree_pool, token.subtree);
}

// Kept out of line so that its copies of the lexer helpers stay out of ts_parser__advance.
static TS_NOINLINE bool ts_parser__extra_ends_at_eof(TSParser *self, StackVersion version, TSStateId eof_lex_state) {
  Length position = wb_ts_stack_position(self->stack, version);
  uint32_t context_id = wb_ts_stack_extra_context(self->stack, version);
  TSStateId caller = context_id ? (TSStateId)(context_id - 1) : 0;
  uint32_t scanner_state_id = wb_ts_stack_external_scanner_state_id(self->stack, version);
  if (!self->extra_eof.valid || self->extra_eof.byte != position.bytes ||
      self->extra_eof.context_id != context_id || self->extra_eof.scanner_state_id != scanner_state_id) {
    ts_lexer_reset_fast(&self->lexer, position);
    ColumnData column = self->lexer.column_data;
    ColumnData display_column = self->lexer.display_column_data;
    TSLexerMode mode = {.lex_state = eof_lex_state};
    if (context_id) {
      mode = ts_parser__lex_mode_for_extra_context(wb_ts_language_lex_mode_for_state(self->language, caller), true);
    }
    LexLoopState st = {
      .lex_mode = mode, .start_position = position, .external_scanner_state_id = scanner_state_id,
      .extra_probe_caller = caller,
    };
    int external = mode.external_lex_state ? ts_parser__try_lex_external(self, version, caller, &st) : 0;
    bool found = external > 0 || (external == 0 && ts_parser__lex_internal_attempt(self, &st));
    self->extra_eof.matched = found && !st.found_external_token && self->lexer.data.result_symbol == ts_builtin_sym_end;
    if (found && context_id && !self->exceeded_max_operations && !self->has_scanner_error) {
      ts_parser__cache_extra_lookahead(self, version, caller, &st);
    }
    // Keep separators in the caller's token padding, outside of the extra.
    ts_lexer_reset_fast(&self->lexer, position);
    self->lexer.column_data = column;
    self->lexer.display_column_data = display_column;
    self->extra_eof.byte = position.bytes;
    self->extra_eof.context_id = context_id;
    self->extra_eof.scanner_state_id = scanner_state_id;
    self->extra_eof.valid = true;
  }
  return self->extra_eof.matched;
}

// Kept out of line: inlined into ts_parser__advance, even behind its ABI check, it measurably slowed parsing.
static TS_NOINLINE void ts_parser__extra_return_entry(
  TSParser *self,
  StackVersion version,
  TSStateId state,
  TableEntry *entry
) {
  if (self->table_cache.layout.extra_returns) {
    TSLexerMode mode = wb_ts_language_lex_mode_for_state(self->language, state);
    if (mode.lex_state == UINT16_MAX && mode.extra_return_action
        && !ts_parser__extra_ends_at_eof(self, version, mode.extra_eof_lex_state)) {
      ts_language_decode_entry(self->language, self->table_cache.layout, mode.extra_return_action, entry);
      return;
    }
  }
  ts_table_cache_entry(self->table_cache, self->language, state, ts_builtin_sym_end, entry);
}

static TS_NOINLINE void ts_parser__recover_extra_names(
  TSParser *self, StackVersion version, TableEntry entry, ReductionResult *result
) {
  for (unsigned i = 0; i < entry.action_count; i++) {
    uint32_t packed = entry.actions[i];
    if ((packed & TS_PARSE_ACTION_TYPE_MASK) != TSParseActionTypeReduce) continue;
    ReduceAction action = ts_language_reduce_action(self->language, self->table_cache.layout, packed);
    if (!ts_parser__guarded_use(self, action)) continue;
    ReductionResult recovered = ts_parser__reduce_slices(self, version, action, ReductionRejectedExtraName, NULL);
    result->accepted |= recovered.accepted;
    if (recovered.version != STACK_VERSION_NONE) result->version = recovered.version;
  }
}

static bool ts_parser__recover_longer_token(TSParser *self, StackVersion version, Subtree prefix) {
  if (wb_ts_stack_version_count(self->stack) >= MAX_VERSION_COUNT) return true;
  LookaheadToken token = ts_parser__lex(self, version, ERROR_STATE);
  if (token.subtree.ptr) {
    if (!ts_subtree_is_error(token.subtree) && !ts_subtree_is_eof(token.subtree) &&
        ts_subtree_padding(token.subtree).bytes == ts_subtree_padding(prefix).bytes &&
        ts_subtree_size(token.subtree).bytes > ts_subtree_size(prefix).bytes) {
      StackVersion alternative = wb_ts_stack_copy_version(self->stack, version);
      // The full token starts a separate recovery. Inheriting the prefix repair's
      // rewind boundary could discard complete statements before this token.
      wb_ts_stack_start_recovery(self->stack, alternative, StackRecoveryGuardAlternative);
      ts_parser__handle_error(self, alternative, token);
    } else {
      wb_ts_subtree_release(&self->tree_pool, token.subtree);
    }
  }
  return !self->has_scanner_error && !self->exceeded_max_operations;
}

static void ts_parser__prepare_competing_recovery(TSParser *self, StackVersion version, Subtree token) {
  if (!self->performed_guard_repair || wb_ts_stack_version_count(self->stack) == 1) return;
  bool guarded_peer = ts_parser__has_guard_repair_peer(self, version);
  if (!guarded_peer && !ts_subtree_is_eof(token)) return;

  // Complete pending reductions before condensation compares bindings and recovery costs.
  StackVersion first_sibling = wb_ts_stack_version_count(self->stack);
  TSStateId initial_state = wb_ts_stack_state(self->stack, version);
  ts_parser__do_all_potential_reductions(self, version, 0, true, MAX_CHAINED_REDUCTION_COUNT);
  if (!guarded_peer) return;
  for (StackVersion i = first_sibling; i < wb_ts_stack_version_count(self->stack); i++) {
    if (!wb_ts_stack_unconfirmed_recovery(self->stack, i)) {
      wb_ts_stack_start_recovery(self->stack, i, StackRecoveryGuardAlternative);
    }
  }
  TSStateId reduced_state = wb_ts_stack_state(self->stack, version);
  if (initial_state != reduced_state ||
      (!wb_ts_stack_unconfirmed_recovery(self->stack, version) && ts_parser__state_finishes_root(self, reduced_state))) {
    wb_ts_stack_start_recovery(self->stack, version, StackRecoveryGuardAlternative);
  }
}

static bool ts_parser__advance(
  TSParser *self,
  StackVersion version
) {
  TSStateId state = wb_ts_stack_state(self->stack, version);
  uint32_t position = wb_ts_stack_position(self->stack, version).bytes;
  uint32_t scanner_state_id = wb_ts_stack_external_scanner_state_id(self->stack, version);

  TableEntry keyword_entry = {0};
  TableEntry table_entry = {.action_count = 0};
  LookaheadToken lookahead = ts_parser__get_cached_token(
    self, version, state, position, scanner_state_id, &table_entry
  );

  for (;;) {
    if (!lookahead.subtree.ptr) {
      lookahead = ts_parser__lex(self, version, state);
      if (self->has_scanner_error || self->exceeded_max_operations) return false;

      if (lookahead.subtree.ptr) {
        ts_table_cache_entry(self->table_cache, self->language, state, ts_subtree_symbol(lookahead.subtree), &table_entry);
        bool deterministic_shift =
          wb_ts_stack_version_count(self->stack) == 1 &&
          table_entry.action_count == 1 &&
          (table_entry.actions[0] & TS_PARSE_ACTION_TYPE_MASK) == TSParseActionTypeShift &&
          ts_subtree_total_bytes(lookahead.subtree) > 0;
        if (!deterministic_shift) {
          ts_parser__set_cached_token(
            self, position, scanner_state_id, lookahead, wb_ts_stack_after_extra(self->stack, version)
          );
        }
      } else {
        ts_parser__extra_return_entry(self, version, state, &table_entry);
        if (self->has_scanner_error || self->exceeded_max_operations) return false;
      }
    }

    if (!ts_parser__check_progress(self, &lookahead.subtree, &position, 1)) {
      return false;
    }

    bool handled = false;
    bool rejected_guard = false;
    StackVersion last_reduction_version = STACK_VERSION_NONE;
    bool rank_names = self->tree_pool.role_store && !wb_ts_stack_extra_context(self->stack, version);
    const uint32_t *next_action = table_entry.actions;
    for (uint32_t remaining = table_entry.action_count; remaining; remaining--) {
      uint32_t packed = *next_action++;
      switch (packed & TS_PARSE_ACTION_TYPE_MASK) {
        case TSParseActionTypeShift:
          if ((packed & TS_PARSE_ACTION_EXTRA_START) && wb_ts_stack_has_guard_repair(self->stack, version) &&
              !ts_parser__recover_longer_token(self, version, lookahead.subtree)) {
            wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
            return false;
          }
          // A speculative repair may disappear at the next token. Keep its guard at reduction
          // so successive errors cannot accumulate early repairs for the same unfinished path.
          if ((packed & TS_PARSE_ACTION_GUARDED_SHIFT) &&
              !wb_ts_stack_unconfirmed_recovery(self->stack, version) &&
              !ts_parser__guard_allows_shift(self, version, packed, lookahead.subtree)) {
            rejected_guard = true;
            break;
          }
          ts_parser__shift(self, version, state, lookahead.subtree, packed, remaining > 1);
          if (remaining == 1) return true;
          handled = true;
          break;

        case TSParseActionTypeReduce:
        case TSParseActionTypeReduceExtra: {
          ReduceAction action = ts_language_reduce_action(self->language, self->table_cache.layout, packed);
          ReductionContext context = table_entry.action_count > 1 ? ReductionMultipleActions : ReductionSingleAction;
          LOG("reduce sym:%s, child_count:%u, state:%u", SYM_NAME(action.symbol), action.child_count, state);
          NameRoleConflict conflict = {&table_entry, action.child_count};
          const NameRoleConflict *ranking =
            rank_names && !action.is_extra && name_role_reduction(self->language, table_entry, action) ? &conflict : NULL;
          bool guarded = ts_parser__guarded_use(self, action);
          if (!guarded && context == ReductionSingleAction && ts_parser__reduce_in_place(self, version, action, ranking)) {
            goto reduced;
          }
          ReductionResult reduction = ts_parser__reduce_slices(self, version, action, context, ranking);
          handled |= !guarded || reduction.accepted;
          if (reduction.version != STACK_VERSION_NONE) {
            last_reduction_version = reduction.version;
          }
          break;
        }

        case TSParseActionTypeAccept: {
          LOG("accept state:%u", state);
          ts_parser__accept(self, version, lookahead.subtree);
          return true;
        }

        case TSParseActionTypeRecover: {
          ts_parser__recover(self, version, lookahead, false);
          return true;
        }
      }
    }

    if (
      !handled && lookahead.is_keyword &&
      ts_subtree_symbol(lookahead.subtree) != self->language->keyword_capture_token &&
      !wb_ts_language_is_reserved_word(self->language, state, ts_subtree_symbol(lookahead.subtree))
    ) {
      TableEntry word_entry;
      ts_table_cache_entry(self->table_cache, self->language, state, self->language->keyword_capture_token, &word_entry);
      if (word_entry.action_count > 0) {
        keyword_entry = table_entry;
        table_entry = word_entry;
        LOG(
          "switch from_keyword:%s, to_word_token:%s",
          TREE_NAME(lookahead.subtree),
          SYM_NAME(self->language->keyword_capture_token)
        );

        MutableSubtree mutable_lookahead = wb_ts_subtree_make_mut(&self->tree_pool, lookahead.subtree);
        wb_ts_subtree_set_symbol(&self->tree_pool, &mutable_lookahead, self->language->keyword_capture_token, self->language);
        lookahead.subtree = ts_subtree_from_mut(mutable_lookahead);
        continue;
      }
    }

    if (!handled && self->tree_pool.role_store && wb_ts_stack_extra_context(self->stack, version)) {
      ReductionResult recovered = {.version = STACK_VERSION_NONE};
      if (keyword_entry.action_count && keyword_entry.actions != table_entry.actions) {
        ts_parser__recover_extra_names(self, version, keyword_entry, &recovered);
      }
      ts_parser__recover_extra_names(self, version, table_entry, &recovered);
      if (recovered.accepted && lookahead.subtree.ptr) {
        wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
        lookahead = NULL_LOOKAHEAD;
      }
      last_reduction_version = recovered.version;
      handled = recovered.accepted;
    }

    if (last_reduction_version != STACK_VERSION_NONE) {
      wb_ts_stack_renumber_version(self->stack, last_reduction_version, version);
      goto reduced;
    }

    if (handled) {
      if (lookahead.subtree.ptr) {
        wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
      }
      wb_ts_stack_halt(self->stack, version);
      return true;
    }

    if (!lookahead.subtree.ptr) {
      lookahead = ts_parser__lex(self, version, ERROR_STATE);
      if (!lookahead.subtree.ptr) return false;
    }

    if (state == ERROR_STATE) {
      ts_parser__recover(self, version, lookahead, false);
      return true;
    }

    LOG("detect_error lookahead:%s", TREE_NAME(lookahead.subtree));
    lookahead.rejected_guard = rejected_guard;
    ts_parser__prepare_competing_recovery(self, version, lookahead.subtree);
    wb_ts_stack_pause(self->stack, version, lookahead);
    return true;

reduced:
    keyword_entry.action_count = 0;
    LOG_STACK();
    state = wb_ts_stack_state(self->stack, version);

    if (!lookahead.subtree.ptr && self->token_cache.token.cache_kind == CachedExtraLookahead) {
      lookahead = ts_parser__get_extra_cached_token(self, version, state, position,
        wb_ts_stack_external_scanner_state_id(self->stack, version), CachedExtraLookahead);
    }
    if (lookahead.subtree.ptr) {
      ts_table_cache_entry(self->table_cache, self->language, state, ts_subtree_symbol(lookahead.subtree), &table_entry);
    }
  }
}

static bool ts_parser__compact_binding_versions(TSParser *self) {
  StackVersion count = wb_ts_stack_version_count(self->stack);
  if (count <= MAX_VERSION_COUNT || !self->tree_pool.role_store) return false;
  while (wb_ts_stack_version_count(self->stack) > MAX_VERSION_COUNT) {
    StackVersion discarded;
    if (!wb_ts_stack_merge_binding_alternatives(self->stack, &discarded)) break;
    ts_parser__log_version_limit(self, "condense", discarded, discarded != STACK_VERSION_NONE);
  }
  return wb_ts_stack_version_count(self->stack) < count;
}

static void ts_parser__prefer_completable_version(TSParser *self);
static bool ts_parser__try_complete_input(TSParser *self, StackVersion version, Completion *completion);
static bool ts_parser__completion_is_better(const TSParser *self, Completion a, Completion b);

static unsigned ts_parser__condense_stack(TSParser *self) {
  if (
    wb_ts_stack_version_count(self->stack) == 1 &&
    wb_ts_stack_is_active(self->stack, 0) &&
    !wb_ts_stack_unconfirmed_recovery(self->stack, 0)
  ) {
    return wb_ts_stack_state(self->stack, 0) == ERROR_STATE
      ? UINT_MAX
      : wb_ts_stack_error_cost(self->stack, 0);
  }

  for (StackVersion i = wb_ts_stack_version_count(self->stack); i-- > 0;) {
    if (wb_ts_stack_is_halted(self->stack, i)) wb_ts_stack_remove_version(self->stack, i);
  }

  bool made_changes = ts_parser__compact_binding_versions(self);
  unsigned min_error_cost = UINT_MAX;
  for (StackVersion i = 0; i < wb_ts_stack_version_count(self->stack); i++) {
    if (wb_ts_stack_unconfirmed_recovery(self->stack, i) &&
        wb_ts_stack_node_count_since_recovery(self->stack, i) > MAX_PROVISIONAL_RECOVERY_NODE_COUNT) {
      wb_ts_stack_confirm_recovery(self->stack, i);
    }

    // Keep track of the minimum error cost of any stack version so
    // that it can be returned.
    ErrorStatus status_i = ts_parser__version_status(self, i);
    if (!status_i.is_in_error && status_i.cost < min_error_cost) {
      min_error_cost = status_i.cost;
    }

    // Merge this version into an earlier one in the same state before comparing
    // it with the others. Otherwise, whether it survives would depend on the
    // versions compared first, since merging changes their node counts. After
    // this, no pair compared below can be merged.
    if (ts_parser__merge_into_versions_since(self, self->reserved_version_count, i, STACK_VERSION_NONE)) {
      made_changes = true;
      i--;
      continue;
    }

    // Examine each pair of stack versions, removing any versions that
    // are clearly worse than another version. Ensure that the versions
    // are ordered from most promising to least promising.
    for (StackVersion j = 0; j < i; j++) {
      ErrorStatus status_j = ts_parser__version_status(self, j);

      switch (ts_parser__compare_ranked_versions(self, status_j, status_i)) {
        case ErrorComparisonTakeLeft:
          made_changes = true;
          wb_ts_stack_remove_version(self->stack, i);
          i--;
          j = i;
          break;

        case ErrorComparisonPreferLeft:
        case ErrorComparisonNone:
          break;

        case ErrorComparisonPreferRight:
          made_changes = true;
          wb_ts_stack_swap_versions(self->stack, i, j);
          status_i = ts_parser__version_status(self, i);
          break;

        case ErrorComparisonTakeRight:
          made_changes = true;
          wb_ts_stack_remove_version(self->stack, j);
          i--;
          j--;
          break;
      }
    }
  }

  // Descending removal leaves indices of all still-unexamined heads stable.
  array_clear(&self->budget_choices);
  for (StackVersion i = wb_ts_stack_version_count(self->stack); i-- > MAX_VERSION_COUNT;) {
    if (wb_ts_stack_is_first_viable_version_in_state(
      self->stack, i, MAX_VERSION_COUNT + MAX_VERSION_COUNT_OVERFLOW, self->performed_guard_repair, &self->budget_choices
    )) continue;
    ts_parser__log_version_limit(self, "condense", i, true);
    wb_ts_stack_remove_version(self->stack, i);
    made_changes = true;
  }

  ts_parser__prefer_completable_version(self);

  // Resuming every paused path can absorb valid declarations into ERROR nodes. Dropping them
  // all can lose a declaration that only a paused path retained. Alongside active paths, normally
  // resume one provisional or cheaper repair. After a rejected guard, a second independent
  // repair can preserve a completed statement even when a cheaper skip has already resumed.
  if (wb_ts_stack_version_count(self->stack) > 0) {
    unsigned active_cost = UINT_MAX;
    bool has_active_version = false;
    bool resumed_paused_version = false;
    uint64_t first_recovery = 0;
    TSStateId first_recovery_state = ERROR_STATE;
    for (StackVersion i = 0, n = wb_ts_stack_version_count(self->stack); i < n; i++) {
      if (!wb_ts_stack_is_paused(self->stack, i)) {
        unsigned cost = wb_ts_stack_error_cost(self->stack, i);
        if (cost < active_cost) active_cost = cost;
        has_active_version = true;
        continue;
      }
      uint64_t generation = wb_ts_stack_unconfirmed_recovery(self->stack, i);
      TSStateId state = wb_ts_stack_state(self->stack, i);
      bool comparable_repair = !has_active_version || wb_ts_stack_has_guarded_history(self->stack, i);
      bool distinct_repair = first_recovery && generation && generation != first_recovery &&
        (first_recovery_state == ERROR_STATE || first_recovery_state == state);
      bool can_resume_recovery = distinct_repair || (!resumed_paused_version &&
        (generation || ts_parser__version_status(self, i).cost < active_cost));
      bool accept_limit = self->accept_count >= MAX_VERSION_COUNT;
      if ((has_active_version && !can_resume_recovery) || (accept_limit && !(self->performed_guard_repair && generation))) {
        ts_parser__log_version_limit(self, "accept", i, accept_limit);
        wb_ts_stack_remove_version(self->stack, i);
        made_changes = true;
        i--;
        n--;
        continue;
      }
      if (!resumed_paused_version && self->performed_guard_repair && comparable_repair) {
        first_recovery = generation;
        first_recovery_state = has_active_version ? state : ERROR_STATE;
      } else {
        first_recovery = 0;
      }
      LOG("resume version:%u", i);
      unsigned cost = wb_ts_stack_error_cost(self->stack, i);
      if (cost < min_error_cost) min_error_cost = cost;
      LookaheadToken lookahead = wb_ts_stack_resume(self->stack, i);
      if (accept_limit) {
        if (ts_subtree_is_eof(lookahead.subtree)) {
          ts_parser__accept_incomplete(self, i, lookahead.subtree);
        } else {
          wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
          wb_ts_stack_halt(self->stack, i);
        }
      } else {
        ts_parser__handle_error(self, i, lookahead);
      }
      if (self->accept_version != STACK_VERSION_NONE) {
        for (StackVersion j = i + 1; !self->performed_guard_repair && j < n; j++) {
          if (wb_ts_stack_is_paused(self->stack, j)) {
            wb_ts_stack_remove_version(self->stack, j--);
            n--;
          }
        }
        return min_error_cost;
      }
      resumed_paused_version = true;
      has_active_version = true;
    }
  }

  if (made_changes) {
    LOG("condense");
    LOG_STACK();
  }

  return min_error_cost;
}

// At the end of the input, one paused version is resumed, so puts the one first that missing tokens complete best.
static void ts_parser__prefer_completable_version(TSParser *self) {
  uint32_t count = wb_ts_stack_version_count(self->stack);
  if (count < 2) return;
  for (StackVersion v = 0; v < count; v++) {
    if (!wb_ts_stack_is_paused(self->stack, v)) return;
  }
  StackVersion best = STACK_VERSION_NONE;
  Completion best_completion = {0};
  unsigned min_error_cost = wb_ts_stack_error_cost(self->stack, 0);
  for (StackVersion v = 0; v < count; v++) {
    if (wb_ts_stack_error_cost(self->stack, v) > min_error_cost) continue;
    Completion completion;
    if (ts_parser__try_complete_input(self, v, &completion) && (best == STACK_VERSION_NONE || ts_parser__completion_is_better(self, completion, best_completion))) {
      best = v;
      best_completion = completion;
    }
  }
  if (best != STACK_VERSION_NONE) wb_ts_stack_swap_versions(self->stack, 0, best);
}

static bool ts_parser__try_complete_input(TSParser *self, StackVersion version, Completion *completion) {
  StackVersion copy = wb_ts_stack_copy_version(self->stack, version);
  // The copy borrows the lookahead from the paused version, which must stay paused to keep its progress.
  Subtree lookahead = wb_ts_stack_resume(self->stack, copy).subtree;
  bool completes_input = ts_parser__is_at_end(self, lookahead, wb_ts_stack_position(self->stack, copy)) &&
    ts_parser__complete_input(self, copy, completion);
  while (wb_ts_stack_version_count(self->stack) > copy) wb_ts_stack_remove_version(self->stack, copy);
  return completes_input;
}

static bool ts_parser__completion_is_better(const TSParser *self, Completion a, Completion b) {
  if (a.error_cost != b.error_cost) return a.error_cost < b.error_cost;
  return ts_rank_better(self->tree_pool.role_store, a.dynamic_precedence, b.dynamic_precedence);
}

static bool ts_parser__compress_subtree(TSParser *self, MutableSubtree tree) {
  if (ts_subtree_repeat_depth(ts_subtree_from_mut(tree)) == 0) return true;
  Subtree child1 = ts_subtree_children(tree)[0];
  Subtree child2 = ts_subtree_children(tree)[tree.ptr->child_count - 1];
  uint32_t left_depth = ts_subtree_repeat_depth(child1);
  uint32_t right_depth = ts_subtree_repeat_depth(child2);
  if (left_depth <= right_depth) return true;

  // A saturated height bounds this pass. The traversal visits any unbalanced
  // descendants after the upper portion has been compressed.
  unsigned limit = (left_depth - right_depth) / 2;
  while (limit > 0) {
    unsigned rotations =
      wb_ts_subtree_compress(&self->tree_pool, tree, limit, self->language, &self->tree_pool.tree_stack);
    limit = rotations / 2;
    unsigned operations = rotations >> 4 > 0 ? rotations >> 4 : 1;
    if (!ts_parser__check_progress(self, NULL, NULL, operations)) {
      return false;
    }
  }
  return true;
}

static inline bool ts_parser__needs_balancing(Subtree tree) {
  return
    !ts_subtree_is_inline(tree) &&
    ts_subtree_heap_flag(tree.ptr, SUBTREE_FLAG_UNBALANCED_REPEAT) &&
    ts_subtree_heap_ref_count(tree.ptr) == 1;
}

static bool ts_parser__balance_subtree(TSParser *self) {
  Subtree finished_tree = self->finished_tree;

  // If we haven't canceled balancing in progress before, then we want to clear the tree stack and
  // push the initial finished tree onto it. Otherwise, if we're resuming balancing after a
  // cancellation, we don't want to clear the tree stack.
  if (!self->canceled_balancing) {
    array_clear(&self->tree_pool.tree_stack);
    if (ts_parser__needs_balancing(finished_tree)) {
      array_push(&self->tree_pool.tree_stack, ts_subtree_to_mut_unsafe(finished_tree));
    }
  }

  while (self->tree_pool.tree_stack.size > 0) {
    if (!ts_parser__check_progress(self, NULL, NULL, 1)) {
      return false;
    }

    MutableSubtree tree = *array_get(&self->tree_pool.tree_stack,
      self->tree_pool.tree_stack.size - 1
    );

    if (!ts_parser__compress_subtree(self, tree)) {
      return false;
    }

    (void)array_pop(&self->tree_pool.tree_stack);

    for (uint32_t i = 0; i < tree.ptr->child_count; i++) {
      Subtree child = ts_subtree_children(tree)[i];
      if (ts_parser__needs_balancing(child)) {
        array_push(&self->tree_pool.tree_stack, ts_subtree_to_mut_unsafe(child));
      }
    }
  }

  return true;
}

static bool ts_parser_has_outstanding_parse(TSParser *self) {
  return (
    self->accept_version != STACK_VERSION_NONE ||
    self->canceled_balancing ||
    self->external_scanner_payload ||
    wb_ts_stack_state(self->stack, 0) != 1 ||
    wb_ts_stack_node_count_since_error(self->stack, 0) != 0
  );
}

// Parser - Public

static void scanner_state_table_reset(ScannerStateTable *self);

static void ts_parser__configure_name_roles(TSParser *self, const TSLanguage *language) {
  if (language && ts_language_has_name_roles(language)) {
    if (!self->name_roles) {
      self->name_roles = ts_calloc(1, sizeof(NameRolesWorkspace));
      self->name_roles->ranks.seed = self->scanner_states.seed;
      self->name_roles->scopes.seed = self->scanner_states.seed;
      self->name_roles->scope_pairs.seed = self->scanner_states.seed;
      self->name_roles->subtree_keys.seed = self->scanner_states.seed;
    }
    self->tree_pool.role_store = &self->name_roles->ranks;
  }
}

static void ts_parser__delete_name_roles(TSParser *self) {
  if (self->name_roles) {
    array_delete(&self->name_roles->ranks.bytes);
    array_delete(&self->name_roles->ranks.entries);
    array_delete(&self->name_roles->ranks.buckets);
    array_delete(&self->name_roles->scopes.bytes);
    array_delete(&self->name_roles->scopes.entries);
    array_delete(&self->name_roles->scopes.buckets);
    array_delete(&self->name_roles->maps.nodes);
    array_delete(&self->name_roles->maps.memo);
    array_delete(&self->name_roles->name_bytes);
    array_delete(&self->name_roles->scope_pairs.bytes);
    array_delete(&self->name_roles->scope_pairs.entries);
    array_delete(&self->name_roles->scope_pairs.buckets);
    array_delete(&self->name_roles->pair_results);
    array_delete(&self->name_roles->scope_join_path);
    array_delete(&self->name_roles->subtree_keys.bytes);
    array_delete(&self->name_roles->subtree_keys.entries);
    array_delete(&self->name_roles->subtree_keys.buckets);
    array_delete(&self->name_roles->subtree_values);
    array_delete(&self->name_roles->spine_nodes);
    ts_free(self->name_roles);
  }
}

static void ts_parser__clear_name_subtrees(TSParser *self) {
  NameRolesWorkspace *workspace = self->name_roles;
  if (!workspace || !workspace->subtree_values.size) return;
  for (uint32_t i = 0; i < workspace->subtree_values.size; i++) {
    wb_ts_subtree_release(&self->tree_pool, array_get(&workspace->subtree_values, i)->tree);
  }
  array_clear(&workspace->subtree_values);
  scanner_state_table_reset(&workspace->subtree_keys);
}

static void ts_parser__reset_name_roles(TSParser *self) {
  if (self->name_roles) {
    scanner_state_table_reset(&self->name_roles->scopes);
    scanner_state_table_reset(&self->name_roles->scope_pairs);
    array_clear(&self->name_roles->pair_results);
    memset(self->name_roles->cached_scopes, 0, sizeof(self->name_roles->cached_scopes));
    array_clear(&self->name_roles->maps.nodes);
    array_delete(&self->name_roles->maps.memo);
    self->name_roles->maps.memo_count = 0;
    scanner_state_table_reset(&self->name_roles->ranks);
    memset(self->name_roles->name_keys, 0, sizeof(self->name_roles->name_keys));
  }
}

TSParser *wb_ts_parser_new(void) {
  TSParser *self = ts_calloc(1, sizeof(TSParser));
  wb_ts_lexer_init(&self->lexer);
  wb_ts_lexer_set_progress_callback(&self->lexer, ts_parser__check_lexer_progress, self);
  array_init(&self->reduce_actions);
  array_reserve(&self->reduce_actions, 4);
  self->tree_pool = wb_ts_subtree_pool_new(32);
  self->stack = wb_ts_stack_new(&self->tree_pool, self, ts_name_roles_join, name_scope_prefers_capture, name_scope_shared_depth);
  self->scanner_states.seed = scanner_state_mix64(
    (uint64_t)(uintptr_t)self ^ UINT64_C(0x736f6d6570736575)
  );
  self->finished_tree = NULL_SUBTREE;
  self->dot_graph_file = NULL;
  self->language = NULL;
  self->has_scanner_error = false;
  self->has_error = false;
  self->performed_guard_repair = false;
  self->canceled_balancing = false;
  self->external_scanner_payload = NULL;
  self->operation_count = 0;
  self->accept_version = STACK_VERSION_NONE;
  self->token_cache = (TokenCache) {.token = NULL_LOOKAHEAD};
  return self;
}

void wb_ts_parser_delete(TSParser *self) {
  if (!self) return;

  wb_ts_parser_set_language(self, NULL);
  wb_ts_stack_delete(self->stack);
  if (self->reduce_actions.contents) {
    array_delete(&self->reduce_actions);
  }
  wb_ts_wasm_store_delete(self->wasm_store);
  wb_ts_lexer_delete(&self->lexer);
  ts_parser__clear_cached_token(self);
  wb_ts_subtree_pool_delete(&self->tree_pool);
  ts_parser__delete_name_roles(self);
  array_delete(&self->scanner_states.bytes);
  array_delete(&self->scanner_states.entries);
  array_delete(&self->scanner_states.buckets);
  array_delete(&self->trailing_extras);
  array_delete(&self->trailing_extras2);
  array_delete(&self->scratch_trees);
  array_delete(&self->budget_choices);
  array_delete(&self->dry_run_steps);
  array_delete(&self->reachable_states);
  array_delete(&self->reachable_state_slots);
  array_delete(&self->state_endings);
  array_delete(&self->closable_constructs);
  ts_free(self->table_cache.slots);
  ts_free(self);
}

void wb_ts_parser_abandon_after_alloc_failure(TSParser *self) {
  if (!self) return;
  ts_parser__external_scanner_destroy(self);
  wb_ts_language_delete(self->language);
}

void wb_ts_parser_set_max_operations(TSParser *self, uint64_t max_operations) {
  self->max_operations = max_operations;
}

uint64_t wb_ts_parser_last_parse_operations(const TSParser *self) {
  return self ? self->total_operation_count + self->lexer.advance_count / 64u : 0;
}

const TSLanguage *wb_ts_parser_language(const TSParser *self) {
  return self->language;
}

bool wb_ts_parser_set_language(TSParser *self, const TSLanguage *language) {
  if (self->language != language) {
    ts_table_cache_invalidate(&self->table_cache);
    array_clear(&self->state_endings);
  }
  wb_ts_parser_reset(self);
  wb_ts_language_delete(self->language);
  self->tree_pool.role_store = NULL;
  self->language = NULL;
  wb_ts_lexer_clear_cache(&self->lexer);

  if (language) {
    if (!ts_language_has_supported_abi(language)) return false;

    if (!wb_ts_language_is_parseable(language) || !wb_ts_language_name_roles_valid(language)) {
      return false;
    }

    if (wb_ts_language_is_wasm(language)) {
      if (
        !self->wasm_store ||
        !wb_ts_wasm_store_start(self->wasm_store, &self->lexer.data, language)
      ) return false;
    }

  }

  self->language = wb_ts_language_copy(language);
  wb_ts_stack_set_state_count(self->stack, language ? language->state_count : 0);
  ts_parser__configure_name_roles(self,language);
  if (language) self->table_cache.layout = ts_language_action_layout(language);
  return true;
}

// Allocate the table cache now if the parser has a language and no cache yet, and return the newly allocated
// cache, or NULL if none was allocated. `wb_ts_parser_parse` does this itself; the Wasm binding calls it at the start
// of a memory-limited parse to detach the new cache from that parse's budget before lending it.
void *wb_ts_parser_reserve_table_cache(TSParser *self) {
  if (self->table_cache.slots || !self->language) return NULL;
  self->table_cache.slots = ts_calloc(TABLE_CACHE_SLOT_COUNT, sizeof(*self->table_cache.slots));
  return self->table_cache.slots;
}

void wb_ts_parser_swap_table_cache(TSParser *self, TSParser *other) {
  uint32_t *slots = self->table_cache.slots;
  self->table_cache.slots = other->table_cache.slots;
  other->table_cache.slots = slots;
  if (self->language != other->language) {
    ts_table_cache_invalidate(&self->table_cache);
    ts_table_cache_invalidate(&other->table_cache);
  }
}

TSLogger wb_ts_parser_logger(const TSParser *self) {
  return self->lexer.logger;
}

void wb_ts_parser_set_logger(TSParser *self, TSLogger logger) {
  wb_ts_lexer_set_logger(&self->lexer, logger);
}

#ifdef __wasm__
void wb_ts_parser_print_dot_graphs(TSParser *self, int fd) {
  (void)self;
  (void)fd;
}
#else
void wb_ts_parser_print_dot_graphs(TSParser *self, int fd) {
  if (self->dot_graph_file) {
    fclose(self->dot_graph_file);
  }

  if (fd >= 0) {
    #ifdef _WIN32
    self->dot_graph_file = _fdopen(fd, "a");
    #else
    self->dot_graph_file = fdopen(fd, "a");
    #endif
  } else {
    self->dot_graph_file = NULL;
  }
}
#endif

bool wb_ts_parser_set_included_ranges(
  TSParser *self,
  const TSRange *ranges,
  uint32_t count
) {
  return wb_ts_lexer_set_included_ranges(&self->lexer, ranges, count);
}

const TSRange *wb_ts_parser_included_ranges(const TSParser *self, uint32_t *count) {
  return wb_ts_lexer_included_ranges(&self->lexer, count);
}

void wb_ts_parser_reset(TSParser *self) {
  ts_parser__external_scanner_destroy(self);
  if (self->wasm_store) {
    wb_ts_wasm_store_reset(self->wasm_store);
  }

  wb_ts_lexer_reset(&self->lexer, length_zero());
  wb_ts_stack_clear(self->stack);
  ts_parser__clear_cached_token(self);
  if (self->finished_tree.ptr) {
    wb_ts_subtree_release(&self->tree_pool, self->finished_tree);
    self->finished_tree = NULL_SUBTREE;
  }
  ts_parser__clear_name_subtrees(self);
  wb_ts_subtree_pool_clear(&self->tree_pool);
  scanner_state_table_reset(&self->scanner_states);
  ts_parser__reset_name_roles(self);
  self->accept_count = 0;
  self->accept_version = STACK_VERSION_NONE;
  self->accept_slices = (StackSliceArray) array_new();
  self->accept_from_condense = false;
  self->has_scanner_error = false;
  self->has_error = false;
  self->performed_guard_repair = false;
  self->canceled_balancing = false;
  self->exceeded_max_operations = false;
  self->max_operations = 0;
  self->lexer.advance_count = 0;
  self->parse_options = (TSParseOptions) {0};
  self->parse_state = (TSParseState) {0};
}

// Recovery can resume behind a version that has already halted. Chasing its old
// position lets forks accumulate across the remaining input before condensation.
static uint32_t ts_parser__live_frontier(TSParser *self, StackVersion count, uint32_t previous) {
  uint32_t furthest = 0;
  for (StackVersion i = 0; i < count && furthest < previous; i++) {
    if (!wb_ts_stack_is_active(self->stack, i)) continue;
    uint32_t position = wb_ts_stack_position(self->stack, i).bytes;
    if (position > furthest) furthest = position;
  }
  return furthest < previous ? furthest : previous;
}

static bool ts_parser__has_better_version_ahead(TSParser *self, StackVersion version) {
  unsigned cost = wb_ts_stack_error_cost(self->stack, version);
  if (cost == 0) return false;
  uint32_t position = wb_ts_stack_position(self->stack, version).bytes;
  for (StackVersion i = 0; i < version; i++) {
    if (wb_ts_stack_is_halted(self->stack, i) || wb_ts_stack_state(self->stack, i) == ERROR_STATE) continue;
    unsigned other_cost = wb_ts_stack_error_cost(self->stack, i);
    // An equivalent fork pauses at the same token, so the recovery that a pause adds to the cost is no difference.
    if (wb_ts_stack_is_paused(self->stack, i)) other_cost -= ERROR_COST_PER_RECOVERY;
    if (other_cost <= cost && wb_ts_stack_position(self->stack, i).bytes >= position) return true;
  }
  return false;
}

TSTree *wb_ts_parser_parse(
  TSParser *self,
  TSInput input
) {
  TSTree *result = NULL;
  self->total_operation_count = 0;
  self->reduction_debt = 0;
  self->exceeded_max_operations = false;
  self->lexer.advance_count = 0;
  self->lexer.has_operation_limit = self->max_operations != 0;
  if (!self->language || !input.read) {
    self->max_operations = 0;
    return NULL;
  }
  wb_ts_parser_reserve_table_cache(self);

  if (wb_ts_language_is_wasm(self->language)) {
    if (!self->wasm_store) {
      self->max_operations = 0;
      return NULL;
    }
    wb_ts_wasm_store_start(self->wasm_store, &self->lexer.data, self->language);
  }

  wb_ts_lexer_set_input(&self->lexer, input);
  self->extra_eof.valid = false;
  self->operation_count = 0;

  if (ts_parser_has_outstanding_parse(self)) {
    LOG("resume_parsing");
    if (self->canceled_balancing) goto balance;
  } else {
    ts_parser__external_scanner_create(self);
    if (self->has_scanner_error) goto exit;
    LOG("new_parse");
  }

  if (self->accept_version != STACK_VERSION_NONE) {
    if (!ts_parser__finish_accept(self)) {
      if (self->exceeded_max_operations) goto exit;
      return NULL;
    }
    if (self->accept_from_condense) {
      self->accept_from_condense = false;
      if (ts_parser__finished_cost_is_bound(self) && ts_subtree_error_cost(self->finished_tree) < self->accept_min_error_cost) {
        wb_ts_stack_clear(self->stack);
        goto balance;
      }
    }
  }

  uint32_t position = 0, last_position = 0, version_count = 0;
  do {
    StackVersion starting_version_count = wb_ts_stack_version_count(self->stack);
    last_position = ts_parser__live_frontier(self, starting_version_count, last_position);
    unsigned fork_count = 0;
    self->reduction_debt -= self->reduction_debt < MAX_REDUCTIONS_PER_PASS ? self->reduction_debt : MAX_REDUCTIONS_PER_PASS;
    for (
      StackVersion version = 0;
      version_count = wb_ts_stack_version_count(self->stack),
      version < version_count;
      version++
    ) {
      // A newly shifted fork at the frontier has already consumed its token for
      // this pass. Advancing it again can branch through nested extras before
      // the older versions reach condensation.
      if (version >= starting_version_count && last_position &&
          wb_ts_stack_position(self->stack, version).bytes >= last_position) continue;
      if (version >= starting_version_count &&
          (++fork_count > MAX_FORKS_PER_PASS || self->reduction_debt > MAX_REDUCTIONS_PER_PASS) &&
          ts_parser__has_better_version_ahead(self, version)) {
        wb_ts_stack_remove_version(self->stack, version--);
        continue;
      }
      while (wb_ts_stack_is_active(self->stack, version)) {
        if (wb_ts_stack_guard_recovery_waits(self->stack, version)) break;
        LOG(
          "process version:%u, version_count:%u, state:%d, row:%u, col:%u",
          version,
          wb_ts_stack_version_count(self->stack),
          wb_ts_stack_state(self->stack, version),
          wb_ts_stack_position(self->stack, version).extent.row,
          wb_ts_stack_position(self->stack, version).extent.column
        );

        if (!ts_parser__advance(self, version)) {
          if (self->has_scanner_error || self->exceeded_max_operations) goto exit;
          return NULL;
        }
        if (self->accept_version != STACK_VERSION_NONE && !ts_parser__finish_accept(self)) {
          if (self->exceeded_max_operations) goto exit;
          return NULL;
        }

        LOG_STACK();

        position = wb_ts_stack_position(self->stack, version).bytes;
        if (position > last_position || (version > 0 && position == last_position)) {
          last_position = position;
          // A lone active version with confirmed recovery has nothing to merge or compare.
          if (wb_ts_stack_version_count(self->stack) == 1 && !self->finished_tree.ptr &&
              !wb_ts_stack_unconfirmed_recovery(self->stack, version)) continue;
          break;
        }
      }
      // Left until condensation, dead and equivalent forks would be scanned again for every version created after them.
      if (fork_count > MAX_UNMERGED_FORKS_PER_PASS) {
        if (wb_ts_stack_is_halted(self->stack, version)) {
          wb_ts_stack_remove_version(self->stack, version--);
        } else if (wb_ts_stack_is_active(self->stack, version) &&
                   ts_parser__merge_into_versions_since(self, 0, version, STACK_VERSION_NONE)) {
          version--;
        }
      }
    }

    unsigned min_error_cost = ts_parser__condense_stack(self);
    if (self->has_scanner_error || self->exceeded_max_operations) goto exit;
    if (self->accept_version != STACK_VERSION_NONE) {
      self->accept_from_condense = true;
      self->accept_min_error_cost = min_error_cost;
      if (!ts_parser__finish_accept(self)) {
        if (self->exceeded_max_operations) goto exit;
        return NULL;
      }
      self->accept_from_condense = false;
    }

    // Clear stack references to the finished tree before balancing its subtrees in place.
    if (ts_parser__finished_cost_is_bound(self) && ts_subtree_error_cost(self->finished_tree) < min_error_cost) {
      wb_ts_stack_clear(self->stack);
      break;
    }
  } while (version_count != 0);

balance:
  ts_parser__clear_name_subtrees(self);
  ts_assert(self->finished_tree.ptr);
  if (!ts_parser__balance_subtree(self)) {
    if (self->exceeded_max_operations) goto exit;
    self->canceled_balancing = true;
    return NULL;
  }
  self->canceled_balancing = false;
  LOG("done");
  LOG_TREE(self->finished_tree);

  wb_ts_stack_clear(self->stack);
  ts_parser__clear_cached_token(self);
  TreeArenaSlab *arena = wb_ts_subtree_pool_take_arena(&self->tree_pool);
  result = wb_ts_tree_new(
    self->finished_tree,
    self->language,
    self->lexer.included_ranges,
    self->lexer.included_range_count,
    arena
  );
  self->finished_tree = NULL_SUBTREE;

exit:
  wb_ts_lexer_flush_operations(&self->lexer);
  wb_ts_parser_reset(self);
  return result;
}

TSTree *wb_ts_parser_parse_with_options(
  TSParser *self,
  TSInput input,
  TSParseOptions parse_options
) {
  self->parse_options = parse_options;
  self->parse_state.payload = parse_options.payload;
  TSTree *result = wb_ts_parser_parse(self, input);
  self->max_operations = 0;
  self->parse_options = (TSParseOptions) {0};
  return result;
}

TSTree *wb_ts_parser_parse_string(
  TSParser *self,
  const char *string,
  uint32_t length
) {
  return wb_ts_parser_parse_string_encoding(self, string, length, TSInputEncodingUTF8);
}

TSTree *wb_ts_parser_parse_string_encoding(
  TSParser *self,
  const char *string,
  uint32_t length,
  TSInputEncoding encoding
) {
  TSStringInput input = {string, length};
  return wb_ts_parser_parse(self, (TSInput) {
    &input,
    ts_string_input_read,
    encoding,
    NULL,
  });
}

void wb_ts_parser_set_wasm_store(TSParser *self, TSWasmStore *store) {
  if (self->language && wb_ts_language_is_wasm(self->language)) {
    // Copy the assigned language into the new store.
    const TSLanguage *copy = wb_ts_language_copy(self->language);
    wb_ts_parser_set_language(self, copy);
    wb_ts_language_delete(copy);
  }

  wb_ts_wasm_store_delete(self->wasm_store);
  self->wasm_store = store;
}

TSWasmStore *wb_ts_parser_take_wasm_store(TSParser *self) {
  if (self->language && wb_ts_language_is_wasm(self->language)) {
    wb_ts_parser_set_language(self, NULL);
  }

  TSWasmStore *result = self->wasm_store;
  self->wasm_store = NULL;
  return result;
}

static void scanner_state_table_reset(ScannerStateTable *self) {
  if (self->entries.size == 0 && self->buckets.size == 0) return;
  if (self->buckets.capacity > 2048 || self->bytes.capacity > 65536) {
    array_delete(&self->bytes);
    array_delete(&self->entries);
    array_delete(&self->buckets);
  } else {
    array_clear(&self->bytes);
    array_clear(&self->entries);
    array_clear(&self->buckets);
  }
  self->seed = scanner_state_mix64(self->seed + UINT64_C(0x9e3779b97f4a7c15));
}

static uint64_t scanner_state_mix64(uint64_t x) {
  x = (x ^ (x >> 30)) * UINT64_C(0xbf58476d1ce4e5b9);
  x = (x ^ (x >> 27)) * UINT64_C(0x94d049bb133111eb);
  return x ^ (x >> 31);
}

static inline uint64_t scanner_state_load_le64(const uint8_t *p) {
  return (uint64_t)p[0] |
    ((uint64_t)p[1] << 8) |
    ((uint64_t)p[2] << 16) |
    ((uint64_t)p[3] << 24) |
    ((uint64_t)p[4] << 32) |
    ((uint64_t)p[5] << 40) |
    ((uint64_t)p[6] << 48) |
    ((uint64_t)p[7] << 56);
}

#undef LOG
