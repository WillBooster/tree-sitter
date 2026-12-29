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
#include "./format.h"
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

#define LOG(...)                                          \
  if (self->lexer.logger.log || self->dot_graph_file) {    \
    ts_parser__log_message(self, __VA_ARGS__);             \
  }

#define LOG_LOOKAHEAD(tree)                              \
  if (self->lexer.logger.log || self->dot_graph_file) {   \
    ts_parser__log_lookahead(self, tree);                 \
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

#define INITIAL_EMPTY_EXT_TOKENS (8 * TREE_SITTER_SERIALIZATION_BUFFER_SIZE)
#define EMPTY_EXT_TOKENS_PER_BYTE 4
#define MAX_VERSION_COUNT_OVERFLOW 4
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
// Bounds the code units that recovery reads after the last token of the input. It closes nested constructs one at a
// time, and a scanner can read all trailing whitespace again for each of them.
static const uint32_t MAX_END_SCAN_CODE_UNITS = 1 << 20;
#define DRY_RUN_MEMO_INITIAL_SIZE 16
#define DRY_RUN_MEMO_SIZE 1024
// A version that closes a long nested construct in vain, while another version continues it, would build all its trees at
// every token. Shorter chains are cheaper to build than to check.
static const unsigned MIN_REDUCTIONS_BEFORE_DRY_RUN = 16;
// Bounds that check. An exhausted budget only means that the trees are built.
static const unsigned MAX_UNWINDING_DRY_RUN_STEPS = 65536;
// A step takes about a sixteenth of the time of a reduction that builds its tree.
static const unsigned DRY_RUN_STEPS_PER_OPERATION = 16;
static const unsigned MAX_COST_DIFFERENCE = 18 * ERROR_COST_PER_SKIPPED_TREE;
// A recovery stays provisional, which protects it and its competitors from pruning, until an error-containing reduction
// reaches the root. Inside a construct spanning the rest of the file (a C++ namespace, a C include guard), that happens
// only at EOF, so every competing recovery path stays alive and the parse takes about twice as long. A recovery whose
// version has pushed this many more nodes counts as confirmed; on the C and C++ example corpora, smaller bounds leave
// more C files with additional ERROR nodes.
static const unsigned MAX_PROVISIONAL_RECOVERY_NODE_COUNT = 300;
// The example corpora of the WillBooster grammars and files broken on purpose need at most 11 units of work per
// byte of UTF-8.
static const unsigned WORK_BUDGET_PER_CODE_UNIT = 32;
static const unsigned INITIAL_WORK_BUDGET = 20000;
// Extending the budget at every token would take 0.6 % more instructions.
static const unsigned WORK_BUDGET_STEP = 128;
// Bounds the reductions at one position of a version that contains errors, while the parse exceeds its work budget and
// another version can continue. Zero-width tokens do not end the count, because a grammar can close every level of a
// nested construct with one.
static const unsigned MAX_REDUCTION_COUNT_OVER_BUDGET = 64;
static const unsigned OP_COUNT_PER_PARSER_CALLBACK_CHECK = 100;

typedef struct {
  uint32_t hash;
  uint32_t offset;
  uint32_t left;
  uint32_t right;
  uint32_t level;
} ScannerStateEntry;

typedef struct ScannerStateTable {
  Array(char) bytes;
  Array(ScannerStateEntry) entries;
  Array(uint32_t) buckets;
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
  uint32_t key;
  uint32_t end_byte;
  TSRoleRank rank;
} NameParameter;

typedef struct {
  NameParameter parameter;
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
  uint32_t deferred_fallbacks;
  uint32_t decisions;  // Spelling to selected capture. This survives the closing brace until reduction.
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

_Static_assert(sizeof(NameScope) == 96, "interned scope records must have no padding");

typedef struct {
  uint32_t left, right, index;
} ScopeJoinStep;

typedef struct {
  StackCapture trees;
  uint32_t previous;
  uint32_t inherited;
  uint32_t fallbacks;
} NameCapture;

typedef struct {
  Array(NameCapture) alternatives;
  uint32_t parameter_uses;
  uint32_t reused_names;
  ScannerStateTable disputed_lists;
  enum { NameListsInitial, NameListsPending, NameListsResolving } list_pass;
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

typedef struct {
  const StackNode *node;
  uint32_t generation;
  TSStateId state;
  bool rebinds_names;
} DryRunState;

// The states that reject a dry run's lookahead. An entry of an earlier generation is an empty slot. A full memo starts
// over instead of evicting single entries, because those depend on the hash of a node's address, and through the step
// budget the tree would too.
typedef struct {
  DryRunState *entries;
  uint32_t generation;
  uint16_t capacity;
  uint16_t size;
} DryRunMemo;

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
  uint32_t end_scan_code_units;
  uint32_t budgeted_position;
  uint32_t budgeted_range_index;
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
  uint32_t empty_ext_token_byte;
  uint64_t empty_ext_tokens_left;
  uint64_t operation_count;
  uint64_t total_operation_count;
  uint64_t max_operations;
  StackVersion accept_version;
  StackSliceArray accept_slices;
  uint32_t accept_index;
  bool accept_collected;
  bool accept_from_condense;
  // Where a version resumed with pending reductions must perform them. UINT32_MAX if there is none.
  uint32_t pending_reductions_byte;
  unsigned accept_min_error_cost;
  TSParseOptions parse_options;
  TSParseState parse_state;
  bool has_scanner_error;
  bool canceled_balancing;
  bool exceeded_max_operations;
  bool has_error;
  bool performed_guard_repair;
  uint32_t reduction_debt;
  TableCache table_cache;
  NameRolesWorkspace *name_roles;
  DryRunMemo dry_run_memo;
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

static void ts_parser__log(TSParser *);

static TS_FORMAT_ATTRIBUTE(2) void ts_parser__log_message(TSParser *self, const char *format, ...) {
  va_list args;
  va_start(args, format);
  wb_ts_format_args(self->lexer.debug_buffer, sizeof(self->lexer.debug_buffer), format, args);
  va_end(args);
  ts_parser__log(self);
}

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

static void ts_parser__log_lookahead(TSParser *self, Subtree tree) {
  const char *symbol = TREE_NAME(tree);
  uint32_t size = ts_subtree_total_bytes(tree);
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
  wb_ts_format(buf + off, capacity - off, ", size:%u", (unsigned)size);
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

static TSRoleRank name_scope_version_rank(TSParser *, StackVersion, TSRoleRank);

static ErrorStatus ts_parser__version_status(
  TSParser *self,
  StackVersion version
) {
  unsigned cost = wb_ts_stack_error_cost(self->stack, version);
  bool is_paused = wb_ts_stack_is_paused(self->stack, version);
  if (is_paused) cost += ERROR_COST_PER_SKIPPED_TREE;
  TSRoleRank rank = wb_ts_stack_dynamic_precedence(self->stack, version);
  if (self->tree_pool.role_store && self->name_roles->alternatives.size) rank = name_scope_version_rank(self, version, rank);
  return (ErrorStatus) {
    .cost = cost,
    .node_count = wb_ts_stack_node_count_since_error(self->stack, version),
    .dynamic_precedence = rank,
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
    (skipped_bytes >> self->tree_pool.code_unit_shift) * ERROR_COST_PER_SKIPPED_CODE_UNIT +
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

static uint32_t scanner_state_table_lookup(
  ScannerStateTable *self,
  const char *data,
  uint32_t length,
  bool create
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
  uint32_t offset = self->entries.contents[id - 1].offset;
  uint32_t end = id < self->entries.size ? self->entries.contents[id].offset : self->bytes.size;
  *length = end - offset;
  return self->bytes.contents + offset;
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
  bool is_immediate = wb_ts_language_symbol_metadata(self->language, leaf_symbol) & TS_SYMBOL_METADATA_IMMEDIATE;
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

  if (ts_subtree_size_bytes(cached.subtree) == 0 && leaf_symbol != ts_builtin_sym_end) return false;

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
  Length error_token_end_position;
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
static bool ts_parser__reuse_error_skip(TSParser *, LexLoopState *);
static Subtree ts_parser__finish_skipped_error(TSParser *, const LexLoopState *);
static inline TSLexErrorSkip ts_parser__error_skip(const LexLoopState *);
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
  return scanner_state_table_lookup(&self->scanner_states, data, length, true);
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
  if ((!st->external_scanner_state_changed || unusable_eof) &&
      (st->error_mode || !wb_ts_stack_has_advanced_since_error(self->stack, version) || is_extra)) {
    LOG("ignore_empty_external_token symbol:%s", SYM_NAME(symbol));
    return false;
  }
  if (!self->empty_ext_tokens_left) {
    LOG("limit_empty_external_tokens symbol:%s", SYM_NAME(symbol));
    return false;
  }
  self->empty_ext_tokens_left--;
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
    st->error_start_position = self->lexer.token_start_position;
    st->error_end_position = st->error_start_position;
    st->error_token_end_position = st->error_start_position;
    st->first_error_character = self->lexer.data.lookahead;
    array_clear(&self->lexer.error_skips.attempts);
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
  st->error_token_end_position = wb_ts_lexer_current_end(&self->lexer);
  return ts_parser__reuse_error_skip(self, st);
}

// Ends the current skip where an earlier one ended that tried to find a token at the same position. Without this, each
// version that recovers inside a long run of such text reads the rest of the run again.
static bool ts_parser__reuse_error_skip(TSParser *self, LexLoopState *st) {
  if (st->internal_eof) return false;
  TSLexErrorSkips *skips = &self->lexer.error_skips;
  uint32_t position = st->error_end_position.bytes;
  TSLexErrorSkip skip = ts_parser__error_skip(st);
  uint32_t index = wb_ts_lexer_find_error_skip(skips, position, &skip);
  if (index == UINT32_MAX) {
    if (skips->attempts.size == 0 || position - *array_back(&skips->attempts) >= TS_LEX_ERROR_ATTEMPT_DISTANCE) {
      array_push(&skips->attempts, position);
    }
    return false;
  }
  st->error_token_end_position = array_get(&skips->skips, index)->end;
  wb_ts_lexer_record_error_attempts(skips, index);
  return true;
}

static inline TSLexErrorSkip ts_parser__error_skip(const LexLoopState *st) {
  return (TSLexErrorSkip){
    .end = st->error_token_end_position,
    .scanner_state_id = st->external_scanner_state_id,
    .lex_state = st->lex_mode.lex_state,
    .external_lex_state = st->lex_mode.external_lex_state,
  };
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
    result.subtree = ts_parser__finish_skipped_error(self, st);
    LOG_LOOKAHEAD(result.subtree);
    return result;
  }

  bool is_keyword = false;
  bool is_keyword_exact = false;
  TSSymbol result_symbol = self->lexer.data.result_symbol;
  bool has_decode_error =
    !st->found_external_token &&
    self->lexer.token_has_decode_error &&
    result_symbol != ts_builtin_sym_end;
  // An empty token at the start of an included range ends at the end of the previous range.
  if (TS_UNLIKELY(self->lexer.token_end_position.bytes < self->lexer.token_start_position.bytes)) {
    self->lexer.token_start_position = self->lexer.token_end_position;
  }
  Length padding = length_sub(self->lexer.token_start_position, st->start_position);
  Length size = length_sub(self->lexer.token_end_position, self->lexer.token_start_position);

  if (st->found_external_token) {
    result_symbol = ts_lexer_token_includes_recovered_comment(&self->lexer)
      ? ts_builtin_sym_error
      : self->language->external_scanner.symbol_map[result_symbol];
  } else if (
    !has_decode_error &&
    result_symbol == self->language->keyword_capture_token &&
    result_symbol != 0 &&
    !ts_parser__resolve_keyword(
      self, version, parse_state, &result_symbol, &is_keyword, &is_keyword_exact, from_extra_probe
    )
  ) {
    return NULL_LOOKAHEAD;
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

  LOG_LOOKAHEAD(result.subtree);
  return result;
}

static Subtree ts_parser__finish_skipped_error(TSParser *self, const LexLoopState *st) {
  TSLexErrorSkips *skips = &self->lexer.error_skips;
  if (skips->attempts.size) {
    array_push(&skips->skips, ts_parser__error_skip(st));
    wb_ts_lexer_record_error_attempts(skips, skips->skips.size - 1);
  }
  Length padding = length_sub(st->error_start_position, st->start_position);
  Length size = length_sub(st->error_token_end_position, st->error_start_position);
  return wb_ts_subtree_new_error(&self->tree_pool, st->first_error_character, padding, size, self->language);
}

// code-gauge-allow functionParameterCount -- Keyword resolution updates the token and two match flags in the caller's lexer state.
// code-gauge-allow functionCognitiveComplexity -- Both lookup paths share the same precedence and recovery checks on each word.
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
      (wb_ts_language_symbol_metadata(self->language, candidate) & TS_SYMBOL_METADATA_IMMEDIATE)) {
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
static void scanner_state_bucket_insert(ScannerStateTable *self, uint32_t new_id);
static int scanner_state_compare_key(
  const ScannerStateTable *self,
  uint32_t entry_id,
  uint32_t hash,
  const char *data,
  uint32_t length
);
static uint32_t scanner_state_aa_skew(ScannerStateEntry *entries, uint32_t node);
static uint32_t scanner_state_aa_split(ScannerStateEntry *entries, uint32_t node);
static uint32_t scanner_state_hash(const char *data, uint32_t length);

static uint32_t scanner_state_table_lookup(
  ScannerStateTable *self,
  const char *data,
  uint32_t length,
  bool create
) {
  if (!length || (!create && !self->buckets.size)) return 0;
  uint32_t hash = scanner_state_hash(data, length);
  if (self->buckets.size) {
    uint32_t slot = hash & (self->buckets.size - 1);
    uint32_t id = self->buckets.contents[slot];
    while (id) {
      int cmp = scanner_state_compare_key(self, id, hash, data, length);
      if (!cmp) return id;
      const ScannerStateEntry *entry = &self->entries.contents[id - 1];
      id = cmp < 0 ? entry->left : entry->right;
    }
    if (!create) return 0;
  }
  if (self->entries.size >= self->buckets.size) scanner_state_table_grow(self);

  uint32_t offset = self->bytes.size;
  array_extend(&self->bytes, length, data);
  array_push(&self->entries, ((ScannerStateEntry) {
    .hash = hash,
    .offset = offset,
    .left = 0,
    .right = 0,
    .level = 1,
  }));
  uint32_t new_id = self->entries.size;
  scanner_state_bucket_insert(self, new_id);
  return new_id;
}

static void scanner_state_table_grow(ScannerStateTable *self) {
  if (self->buckets.size >= (1u << 30)) return;
  uint32_t old_size = self->buckets.size;
  uint32_t capacity = old_size ? old_size * 2 : 32;
  array_clear(&self->buckets);
  array_grow_by(&self->buckets, capacity);
  for (uint32_t i = 0; i < self->entries.size; i++) {
    ScannerStateEntry *entry = &self->entries.contents[i];
    entry->left = 0;
    entry->right = 0;
    entry->level = 1;
    scanner_state_bucket_insert(self, i + 1);
  }
}

static void scanner_state_bucket_insert(ScannerStateTable *self, uint32_t new_id) {
  ScannerStateEntry *entries = self->entries.contents;
  const ScannerStateEntry *target = &entries[new_id - 1];
  uint32_t slot = target->hash & (self->buckets.size - 1);
  uint32_t root = self->buckets.contents[slot];
  if (!root) {
    self->buckets.contents[slot] = new_id;
    return;
  }
  uint32_t length;
  const char *target_data = scanner_state_table_get(self, new_id, &length);
  uint32_t path[64];
  uint8_t go_right[64];
  uint32_t depth = 0;
  uint32_t cur = root;
  while (cur) {
    ts_assert(depth < 64);
    path[depth] = cur;
    bool right = scanner_state_compare_key(
      self, cur, target->hash, target_data, length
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
  uint32_t hash,
  const char *data,
  uint32_t length
) {
  const ScannerStateEntry *entry = &self->entries.contents[entry_id - 1];
  if (hash != entry->hash) return hash < entry->hash ? -1 : 1;
  uint32_t entry_length;
  const char *entry_data = scanner_state_table_get(self, entry_id, &entry_length);
  if (length != entry_length) return length < entry_length ? -1 : 1;
  return memcmp(data, entry_data, length);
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

// Colliding states share a balanced tree, so this only has to spread ordinary states over the buckets.
static uint32_t scanner_state_hash(const char *data, uint32_t length) {
  uint64_t hash = length;
  while (length > 0) {
    uint32_t size = length < sizeof(uint64_t) ? length : (uint32_t)sizeof(uint64_t);
    uint64_t word = 0;
    memcpy(&word, data, size);
    hash = (hash ^ word) * UINT64_C(0x9e3779b97f4a7c15);
    hash ^= hash >> 32;
    data += size;
    length -= size;
  }
  // Without another round, the upper bytes of the last word would hardly reach the low bits that select the bucket.
  hash *= UINT64_C(0x9e3779b97f4a7c15);
  return (uint32_t)(hash ^ (hash >> 32));
}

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

  if (ts_subtree_error_cost(left) > 0) return true;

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

  bool select = ts_parser__select_tree(
    self,
    left,
    ts_subtree_from_mut(scratch_tree)
  );
  wb_ts_subtree_recycle_lengths(&self->tree_pool, scratch_tree.ptr);
  return select;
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
  return 0x80000000u | scanner_state_table_lookup(store, (const char *)&tuple, sizeof(tuple), true);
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
  if (fork) wb_ts_stack_merge_into_earlier_version(self->stack, version, source);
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
  name_scope_materialize(self, version, parent);
  parent.ptr->dynamic_precedence =
    ts_rank_add(self->tree_pool.role_store, parent.ptr->dynamic_precedence, action.dynamic_precedence);
  if (role_conflict && (self->finished_tree.ptr || name_role_use_flags(self->language, action.symbol))) {
    ts_name_roles_rank_reduction(self, version, parent, role_conflict);
  }
  ts_parser__push_reduced_node(self, version, action.symbol, parent, action.is_extra, true);
  return true;
}

static bool ts_parser__make_reduction_room(TSParser *self, StackVersion count, StackVersion current) {
  StackVersion discarded = wb_ts_stack_overflow_alternative(self->stack, count, current);
  if (discarded == STACK_VERSION_NONE) return false;
  ts_parser__log_version_limit(self, "reduce", discarded, true);
  // Pending reduction slices still refer to their version indices.
  wb_ts_stack_halt(self->stack, discarded);
  return true;
}

static bool ts_parser__is_within_version_limit(const TSParser *self, StackVersion version, uint64_t limit) {
  return version <= limit || version <= limit + wb_ts_stack_halted_version_count(self->stack);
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
    self->stack, version, action.child_count, MAX_VERSION_COUNT + MAX_VERSION_COUNT_OVERFLOW,
    &reduction_status
  );
  ts_parser__log_version_limit(self, "reduce_paths", version, reduction_status.was_truncated);
  uint32_t removed_version_count = 0;
  // The caller replaces the original version with a single-action reduction result.
  uint64_t version_limit = (uint64_t)MAX_VERSION_COUNT + MAX_VERSION_COUNT_OVERFLOW + (context == ReductionSingleAction);
  for (uint32_t i = 0; i < pop.size; i++) {
    StackSlice slice = *array_get(&pop, i);
    StackVersion slice_version = slice.version - removed_version_count;
    MutableSubtree parent = ts_parser__build_slice_parent(
      self, &pop, &i, slice_version, rejected_name ? ts_builtin_sym_error : action.symbol,
      rejected_name ? 0 : action.production_id, ranking
    );
    name_scope_materialize(self, slice_version, parent);
    parent.ptr->dynamic_precedence =
      ts_rank_add(self->tree_pool.role_store, parent.ptr->dynamic_precedence, action.dynamic_precedence);
    ts_parser__push_reduced_node(self, slice_version, action.symbol, parent, action.is_extra, context != ReductionWithoutLookahead);

    if (wb_ts_stack_merge_into_earlier_version(self->stack, slice_version, version)) {
      removed_version_count++;
      continue;
    }
    if (ts_parser__is_within_version_limit(self, slice_version, version_limit) || wb_ts_stack_is_first_viable_version_in_state(
      self->stack, slice_version, MAX_VERSION_COUNT + MAX_VERSION_COUNT_OVERFLOW, self->performed_guard_repair, NULL
    )) continue;
    if (ts_parser__make_reduction_room(self, initial_version_count, version)) continue;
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
      wb_ts_stack_confirm_missing_token(self->stack, version);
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
      size += ts_subtree_size_bytes(tree);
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

    bool merged = false;
    for (StackVersion j = initial_version_count; j < version; j++) {
      if (wb_ts_stack_merge(self->stack, j, version)) {
        merged = true;
        break;
      }
    }
    if (merged) {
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
    }

    chained_reduction_count = 0;
    if (version == starting_version) {
      version = initial_version_count;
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
    ts_lookahead_iterator__skip_action_group(&iter);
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
  SubtreeArray children = wb_ts_subtree_array_new(&self->tree_pool, 1);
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

typedef enum {
  FollowedByLookahead,
  // The empty token, such as an automatic semicolon, that the external scanner returns at the end of input in the state
  // after the missing token.
  FollowedByTerminator,
  // Prefers a missing token that closes a construct to one that only forms one, such as the `;` of an empty statement.
  FollowedByAnyTokenAfterClosing,
  FollowedByAnyToken,
} MissingTokenFollower;

static bool ts_parser__insert_missing_token(
  TSParser *self,
  StackVersion version,
  Subtree lookahead,
  Length position,
  bool require_reduction,
  MissingTokenFollower follower
);

static bool ts_parser__missing_token_completes_recovery(TSParser *self, StackVersion version, StackVersion first_candidate);

typedef struct {
  TSSymbol lookahead;
  unsigned remaining_steps;
  // Shifting the lookahead on top of this node does not count, because the missing token would only start a construct.
  const StackNode *incomplete_node;
  // With a token, guarded shifts of it are checked against the names that `version` binds.
  Subtree guarded_token;
  StackVersion version;
  bool rebinds_names;
} DryRun;

static void ts_dry_run_memo_grow(DryRunMemo *memo);
static DryRunState *ts_dry_run_memo_slot(DryRunMemo *memo, const DryRunState *key);
static void ts_dry_run_memo_clear(DryRunMemo *self);
static bool ts_parser__dry_run_consumes_lookahead(TSParser *self, DryRun *run, const StackNode *node, TSStateId state, bool from_node);
static bool ts_parser__dry_run_state(TSParser *self, DryRun *run, const StackNode *node, TSStateId state);
static bool ts_parser__dry_run_actions(TSParser *self, DryRun *run, const StackNode *node, TSStateId state, bool from_node);

static bool ts_parser__insert_missing_token_completing_input(
  TSParser *self,
  StackVersion version,
  uint32_t previous_version_count,
  uint32_t version_count,
  Subtree lookahead,
  Length position
);

static bool ts_parser__try_insert_missing_token(
  TSParser *self,
  StackVersion version,
  uint32_t previous_version_count,
  uint32_t version_count,
  Subtree lookahead,
  bool at_end
);

// Performs any reductions that can happen in this state, regardless of the lookahead. After
// skipping one or more invalid tokens, the parser might find a token that would have allowed
// a reduction to take place.
static void ts_parser__reduce_before_recovery(TSParser *self, StackVersion version, const LookaheadToken *lookahead) {
  // Pausing at the error resets the node count of the version, so the token carries the count from before.
  unsigned progress = lookahead->node_count_since_error + wb_ts_stack_node_count_since_error(self->stack, version);
  ts_parser__do_all_potential_reductions(
    self, version, 0, true,
    ts_parser__repeated_reduction_limit(self, version, progress, MAX_REPEATED_REDUCTION_COUNT)
  );
}

// An external scanner can return an empty token, such as a dedent, before the whitespace at the end of input.
static bool ts_parser__is_at_end(TSParser *self, Subtree lookahead, Length position) {
  if (ts_subtree_symbol(lookahead) == ts_builtin_sym_end) return true;
  if (!ts_subtree_has_external_tokens(lookahead) || ts_subtree_size_bytes(lookahead)) return false;
  if (self->end_scan_code_units >= MAX_END_SCAN_CODE_UNITS) return false;
  TSLexer *lexer = &self->lexer.data;
  Length token_position = length_add(position, ts_subtree_padding(lookahead));
  wb_ts_lexer_goto_dead_end(&self->lexer, token_position);
  while (!lexer->eof(lexer) && (lexer->lookahead == ' ' || (lexer->lookahead >= '\t' && lexer->lookahead <= '\r'))) {
    lexer->advance(lexer, true);
  }
  self->end_scan_code_units +=
    (self->lexer.current_position.bytes - token_position.bytes) >> self->tree_pool.code_unit_shift;
  return lexer->eof(lexer);
}

static void ts_parser__handle_error(
  TSParser *self,
  StackVersion version,
  LookaheadToken lookahead
) {
  uint32_t previous_version_count = wb_ts_stack_version_count(self->stack);

  ts_parser__reduce_before_recovery(self, version, &lookahead);
  uint32_t version_count = wb_ts_stack_version_count(self->stack);
  Length position = wb_ts_stack_position(self->stack, version);

  // A missing token after which the input can end beats recovering from the error version, where
  // an ERROR around a short last token would cost less than the missing token.
  bool at_end = ts_parser__is_at_end(self, lookahead.subtree, position);
  bool completes_input = at_end &&
    ts_parser__insert_missing_token_completing_input(
      self, version, previous_version_count, version_count, lookahead.subtree, position
    );
  bool did_insert_missing_token = completes_input || ts_parser__try_insert_missing_token(
    self, version, previous_version_count, version_count, lookahead.subtree, at_end
  );

  bool restored_root = completes_input || (did_insert_missing_token && lookahead.is_keyword_exact &&
    ts_parser__missing_token_completes_recovery(self, version, version_count));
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

static bool ts_parser__insert_missing_token_completing_input(
  TSParser *self,
  StackVersion version,
  uint32_t previous_version_count,
  uint32_t version_count,
  Subtree lookahead,
  Length position
) {
  for (MissingTokenFollower follower = FollowedByLookahead; follower <= FollowedByTerminator; follower++) {
    for (StackVersion v = version; v < version_count;) {
      if (ts_parser__insert_missing_token(self, v, lookahead, position, true, follower)) return true;
      v = (v == version) ? previous_version_count : v + 1;
    }
  }
  return false;
}

// code-gauge-allow functionCognitiveComplexity -- keep the priority of completion passes across competing versions in one place
static bool ts_parser__try_insert_missing_token(
  TSParser *self,
  StackVersion version,
  uint32_t previous_version_count,
  uint32_t version_count,
  Subtree lookahead,
  bool at_end
) {
  // A reduction can absorb a missing token and return to an earlier state with no
  // zero-width link left in the stack. Only nested completion at EOF can repeat.
  bool inserted_here = wb_ts_stack_inserted_missing_token_here(self->stack, version);
  if (inserted_here && !at_end) return false;
  Length position = wb_ts_stack_position(self->stack, version);
  MissingTokenFollower follower = at_end ? FollowedByAnyTokenAfterClosing : FollowedByLookahead;
  // The last pass is for an unfinished construct that needs one of the tokens that the first pass skips, such as the
  // body of `if (a)`. After another missing token, it would add useless statements instead of closing constructs.
  unsigned pass_count = at_end && !inserted_here ? 3 : 2;
  for (unsigned pass = 0; pass < pass_count; pass++) {
    if (pass == 2) follower = FollowedByAnyToken;
    for (StackVersion v = version; v < version_count;) {
      if (ts_parser__insert_missing_token(self, v, lookahead, position, pass != 1, follower)) return true;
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

static TSSymbol ts_parser__empty_token_at_end(TSParser *self, StackVersion version, TSStateId state);
static bool ts_parser__only_starts_construct(TSParser *self, TSSymbol symbol, const TableEntry *entry);
static bool ts_parser__reduce_after_missing_token(
  TSParser *self, StackVersion version, StackVersion version_with_missing_tree, TSSymbol lookahead, bool any_lookahead
);

// code-gauge-allow functionCognitiveComplexity -- the ordered token search shares lookahead and dry-run state across candidates
// code-gauge-allow functionNcss -- keep speculative version creation and cleanup together
static bool ts_parser__insert_missing_token(
  TSParser *self,
  StackVersion version,
  Subtree lookahead,
  Length position,
  bool require_reduction,
  MissingTokenFollower follower
) {
  TSStateId state = wb_ts_stack_state(self->stack, version);
  LookaheadIterator iter = ts_language_lookaheads(self->language, state);
  DryRun dry_run = {.lookahead = ts_subtree_symbol(lookahead), .remaining_steps = MAX_DRY_RUN_STEPS};
  ts_dry_run_memo_clear(&self->dry_run_memo);
  bool any_lookahead = follower >= FollowedByAnyTokenAfterClosing;
  uint32_t cursor = 1;
  do {
    MissingToken token = require_reduction
      ? ts_parser__next_missing_token(self, &iter, &cursor)
      : ts_parser__sole_missing_token(&iter);
    if (!token.state) return false;
    if (follower == FollowedByTerminator) {
      TSSymbol terminator = ts_parser__empty_token_at_end(self, version, token.state);
      if (!terminator) continue;
      if (terminator != dry_run.lookahead) ts_dry_run_memo_clear(&self->dry_run_memo);
      dry_run.lookahead = terminator;
      dry_run.incomplete_node = wb_ts_stack_head_node(self->stack, version);
    }
    TableEntry entry;
    ts_table_cache_entry(self->table_cache, self->language, token.state, dry_run.lookahead, &entry);
    if (!entry.action_count || ts_table_entry_has_reduce_action(&entry) != require_reduction) continue;
    if (follower == FollowedByAnyTokenAfterClosing && ts_parser__only_starts_construct(self, token.symbol, &entry)) continue;

    if (!any_lookahead && !ts_parser__dry_run_consumes_lookahead(
      self, &dry_run, wb_ts_stack_head_node(self->stack, version), token.state, false
    )) continue;

    // In case the parser is currently outside of any included range, the lexer will
    // snap to the beginning of the next included range. The missing token's padding
    // must be assigned to position it within the next included range.
    wb_ts_lexer_reset(&self->lexer, position);
    wb_ts_lexer_mark_end(&self->lexer);
    Length padding = length_sub(self->lexer.token_end_position, position);

    StackVersion version_with_missing_tree = wb_ts_stack_copy_version(self->stack, version);
    Subtree missing_tree = wb_ts_subtree_new_missing_leaf(
      &self->tree_pool, token.symbol, padding, self->language
    );
    wb_ts_stack_push(
      self->stack, version_with_missing_tree,
      missing_tree, token.state
    );
    wb_ts_stack_record_missing_token(self->stack, version_with_missing_tree, !require_reduction);

    if (ts_parser__reduce_after_missing_token(
      self, version, version_with_missing_tree, dry_run.lookahead, any_lookahead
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

static TSSymbol ts_parser__empty_token_at_end(TSParser *self, StackVersion version, TSStateId state) {
  // Like the lexer, fall back to the tokens that are valid during recovery.
  TSStateId lex_states[] = {state, ERROR_STATE};
  for (unsigned i = 0; i < 2; i++) {
    TSLexerMode lex_mode = wb_ts_language_lex_mode_for_state(self->language, lex_states[i]);
    if (lex_mode.lex_state == (uint16_t)-1 || self->end_scan_code_units >= MAX_END_SCAN_CODE_UNITS) return 0;
    LexLoopState st;
    ts_parser__init_lex_loop(self, version, lex_states[i], lex_mode, &st);
    if (!st.lex_mode.external_lex_state) continue;
    wb_ts_lexer_reset(&self->lexer, st.start_position);
    bool found_token = false;
    if (ts_parser__run_ext_scan(self, st.start_position, &st, &found_token) < 0) return 0;
    self->end_scan_code_units +=
      (self->lexer.current_position.bytes - st.start_position.bytes) >> self->tree_pool.code_unit_shift;
    if (!found_token) continue;
    // An empty token can follow skipped whitespace.
    bool is_empty = self->lexer.token_end_position.bytes <= self->lexer.token_start_position.bytes;
    bool has_advanced = self->lexer.token_end_position.bytes > st.start_position.bytes;
    if (!has_advanced && !ts_parser__accept_empty_ext_token(self, version, state, &st)) continue;
    TSSymbol symbol = self->language->external_scanner.symbol_map[self->lexer.data.result_symbol];
    bool is_extra = ts_table_cache_next_state(self->table_cache, self->language, state, symbol) == state;
    return is_empty && !is_extra ? symbol : 0;
  }
  return 0;
}

// An anonymous token that is reduced alone, such as the `;` of an empty statement, closes nothing. A named one can be
// the value that an unfinished construct needs.
static bool ts_parser__only_starts_construct(TSParser *self, TSSymbol symbol, const TableEntry *entry) {
  if (wb_ts_language_symbol_metadata(self->language, symbol) & TS_SYMBOL_METADATA_NAMED) return false;
  for (unsigned i = 0; i < entry->action_count; i++) {
    uint32_t packed = entry->actions[i];
    if ((packed & TS_PARSE_ACTION_TYPE_MASK) != TSParseActionTypeReduce) continue;
    if (ts_language_reduce_action(self->language, self->table_cache.layout, packed).child_count > 1) return false;
  }
  return true;
}

static bool ts_parser__reduce_after_missing_token(
  TSParser *self, StackVersion version, StackVersion version_with_missing_tree, TSSymbol lookahead, bool any_lookahead
) {
  if (!ts_parser__do_all_potential_reductions(
    self, version_with_missing_tree, lookahead, any_lookahead,
    ts_parser__repeated_reduction_limit(
      self, version, wb_ts_stack_node_count_since_error(self->stack, version), MAX_SUMMARY_DEPTH
    )
  )) return false;
  for (StackVersion v = version_with_missing_tree; v < wb_ts_stack_version_count(self->stack); v++) {
    if (!wb_ts_stack_was_in_state_at_position(
      self->stack, version, wb_ts_stack_state(self->stack, v), MAX_SUMMARY_DEPTH
    )) return true;
  }
  return false;
}

// Follows the reductions for the lookahead in the parse table only, from `node` in its own `state`, or else as if a token
// leading to `state` were on top of `node`, because building the reduced trees of every candidate token dominated error
// recovery. A false result is exact. A true one is not: it ignores version limits and name-role guards (except for a
// guarded token whose binding no reduction can have changed), and it stands for an exhausted budget.
static bool ts_parser__dry_run_consumes_lookahead(TSParser *self, DryRun *run, const StackNode *node, TSStateId state, bool from_node) {
  if (!run->remaining_steps) return true;
  array_clear(&self->dry_run_steps);
  bool consumed = from_node
    ? ts_parser__dry_run_actions(self, run, node, state, true)
    : ts_parser__dry_run_state(self, run, node, state);
  while (!consumed && self->dry_run_steps.size > 0) {
    DryRunStep step = array_pop(&self->dry_run_steps);
    if (run->remaining_steps-- == 1) {
      consumed = true;
    } else if (step.pop_count == 0) {
      TSStateId base_state = wb_ts_stack_node_state(step.node);
      state = ts_table_cache_next_state(self->table_cache, self->language, base_state, step.symbol);
      consumed = ts_parser__dry_run_state(self, run, step.node, state);
    } else {
      bool is_extra;
      const StackNode *predecessor;
      for (unsigned i = 0; (predecessor = wb_ts_stack_node_predecessor(step.node, i, &is_extra)); i++) {
        array_push(&self->dry_run_steps, ((DryRunStep) {predecessor, step.pop_count - !is_extra, step.symbol}));
      }
    }
  }
  // States visited by an unfinished search are not rejected, and inserting the token can recycle their nodes.
  if (consumed) ts_dry_run_memo_clear(&self->dry_run_memo);
  return consumed;
}

static bool ts_parser__dry_run_state(TSParser *self, DryRun *run, const StackNode *node, TSStateId state) {
  DryRunMemo *memo = &self->dry_run_memo;
  if (memo->size == memo->capacity * 3 / 4) {
    if (memo->capacity == DRY_RUN_MEMO_SIZE) ts_dry_run_memo_clear(memo);
    else ts_dry_run_memo_grow(memo);
  }
  DryRunState key = {node, memo->generation, state, run->rebinds_names};
  DryRunState *entry = ts_dry_run_memo_slot(memo, &key);
  if (entry->generation == memo->generation) return false;
  *entry = key;
  memo->size++;
  return ts_parser__dry_run_actions(self, run, node, state, false);
}

static void ts_dry_run_memo_grow(DryRunMemo *memo) {
  DryRunState *old = memo->entries;
  uint32_t capacity = memo->capacity;
  memo->capacity = capacity ? DRY_RUN_MEMO_SIZE : DRY_RUN_MEMO_INITIAL_SIZE;
  memo->entries = ts_calloc(memo->capacity, sizeof(*memo->entries));
  for (uint32_t i = 0; i < capacity; i++) {
    if (old[i].generation == memo->generation) {
      *ts_dry_run_memo_slot(memo, &old[i]) = old[i];
    }
  }
  ts_free(old);
}

static DryRunState *ts_dry_run_memo_slot(DryRunMemo *memo, const DryRunState *key) {
  uint32_t slot = ((uint32_t)((uintptr_t)key->node >> 4) ^ key->state) * 0x9E3779B1u >> 16;
  DryRunState *entry;
  while ((entry = &memo->entries[slot++ & (memo->capacity - 1)])->generation == memo->generation) {
    if (entry->node == key->node && entry->state == key->state && entry->rebinds_names == key->rebinds_names) break;
  }
  return entry;
}

static bool ts_parser__dry_run_actions(TSParser *self, DryRun *run, const StackNode *node, TSStateId state, bool from_node) {
  TableEntry entry;
  ts_table_cache_entry(self->table_cache, self->language, state, run->lookahead, &entry);
  for (unsigned i = 0; i < entry.action_count; i++) {
    uint32_t packed = entry.actions[i];
    switch (packed & TS_PARSE_ACTION_TYPE_MASK) {
      case TSParseActionTypeReduce: {
        ReduceAction action = ts_language_reduce_action(self->language, self->table_cache.layout, packed);
        if (run->guarded_token.ptr && name_role_rebinds(self->language, action.symbol)) run->rebinds_names = true;
        if (action.child_count > 0) {
          array_push(&self->dry_run_steps, ((DryRunStep) {node, action.child_count - !from_node, action.symbol}));
        }
        break;
      }
      case TSParseActionTypeShift:
        if ((packed & TS_PARSE_ACTION_EXTRA) || node == run->incomplete_node) break;
        if (
          (packed & TS_PARSE_ACTION_GUARDED_SHIFT) && run->guarded_token.ptr && !run->rebinds_names &&
          !ts_parser__guard_allows_shift(self, run->version, packed, run->guarded_token)
        ) break;
        return true;
      default:
        return true;
    }
  }
  return false;
}

static void ts_dry_run_memo_clear(DryRunMemo *self) {
  self->size = 0;
  if (++self->generation) return;
  if (self->entries) memset(self->entries, 0, self->capacity * sizeof(*self->entries));
  self->generation = 1;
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
  if (!ts_lookahead_iterator__is_grouped(iter)) {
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
  if (!next || (wb_ts_language_symbol_metadata(iter->language, iter->symbol) & TS_SYMBOL_METADATA_NAMED)) {
    return (MissingToken){0};
  }
  MissingToken result = {iter->symbol, next};
  if (ts_lookahead_iterator__next_shift(iter)) return (MissingToken){0};
  return result;
}

TS_SPEED_INLINE bool ts_parser__check_progress(TSParser *self, Subtree *lookahead, const uint32_t *position, unsigned operations) {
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
        ts_subtree_padding_bytes(token.subtree) == ts_subtree_padding_bytes(prefix) &&
        ts_subtree_size_bytes(token.subtree) > ts_subtree_size_bytes(prefix)) {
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

static bool ts_parser__unwinds_in_vain(TSParser *self, StackVersion version, Subtree lookahead, unsigned *operations);
static bool ts_parser__is_dispensable_over_budget(TSParser *self, StackVersion version);

static bool ts_parser__advance(
  TSParser *self,
  StackVersion version
) {
  unsigned reduction_count = 0;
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
        bool empty = ts_subtree_total_bytes(lookahead.subtree) == 0;
        bool deterministic_shift =
          wb_ts_stack_version_count(self->stack) == 1 &&
          table_entry.action_count == 1 &&
          (table_entry.actions[0] & TS_PARSE_ACTION_TYPE_MASK) == TSParseActionTypeShift &&
          !empty;
        // Reusing an empty external token would bypass the bound on their number.
        bool is_empty_external = empty && ts_subtree_has_external_tokens(lookahead.subtree);
        if (!deterministic_shift && !is_empty_external) {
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
          if (rank_names && self->name_roles->alternatives.size) {
            name_scope_expand_shift(self, version, packed, lookahead.subtree);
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
          if (ranking && action.child_count == 1 && self->name_roles->alternatives.size) {
            name_scope_expand_reduction(self, version, action);
          }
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

    reduction_count++;
    if (ts_parser__is_dispensable_over_budget(self, version) &&
        wb_ts_stack_count_reduction(self->stack, version) >= MAX_REDUCTION_COUNT_OVER_BUDGET) {
      if (lookahead.subtree.ptr) wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
      wb_ts_stack_halt(self->stack, version);
      return true;
    }

    // A keyword that does not fit can still be parsed as a word.
    if (
      reduction_count == MIN_REDUCTIONS_BEFORE_DRY_RUN && lookahead.subtree.ptr && !lookahead.is_keyword
    ) {
      unsigned operations = 0;
      bool in_vain = ts_parser__unwinds_in_vain(self, version, lookahead.subtree, &operations);
      if (!ts_parser__check_progress(self, &lookahead.subtree, &position, operations)) return false;
      if (in_vain) {
        LOG("detect_error lookahead:%s", TREE_NAME(lookahead.subtree));
        lookahead.has_pending_reductions = true;
        wb_ts_stack_pause(self->stack, version, lookahead);
        return true;
      }
    }

    if (!lookahead.subtree.ptr && self->token_cache.token.cache_kind == CachedExtraLookahead) {
      lookahead = ts_parser__get_extra_cached_token(self, version, state, position,
        wb_ts_stack_external_scanner_state_id(self->stack, version), CachedExtraLookahead);
    }
    if (lookahead.subtree.ptr) {
      ts_table_cache_entry(self->table_cache, self->language, state, ts_subtree_symbol(lookahead.subtree), &table_entry);
    }
  }
}

static bool ts_parser__is_dispensable_over_budget(TSParser *self, StackVersion version) {
  if (!ts_subtree_pool_exceeds_work_budget(&self->tree_pool) || !wb_ts_stack_error_cost(self->stack, version)) return false;
  for (StackVersion i = 0; i < wb_ts_stack_version_count(self->stack); i++) {
    if (i != version && wb_ts_stack_is_active(self->stack, i)) return true;
  }
  return false;
}

// Pausing before the reductions differs from pausing after them only if the version is resumed. Outside of an unconfirmed
// recovery, that requires that every version at least as good as this one fails.
static bool ts_parser__unwinds_in_vain(TSParser *self, StackVersion version, Subtree lookahead, unsigned *operations) {
  if (
    self->performed_guard_repair || wb_ts_stack_extra_context(self->stack, version) ||
    wb_ts_stack_unconfirmed_recovery(self->stack, version)
  ) return false;
  unsigned cost = wb_ts_stack_error_cost(self->stack, version);
  uint32_t position = wb_ts_stack_position(self->stack, version).bytes;
  bool has_rival = false;
  for (StackVersion i = 0; i < wb_ts_stack_version_count(self->stack) && !has_rival; i++) {
    has_rival = i != version && wb_ts_stack_is_active(self->stack, i) &&
      wb_ts_stack_state(self->stack, i) != ERROR_STATE &&
      wb_ts_stack_error_cost(self->stack, i) <= cost &&
      wb_ts_stack_position(self->stack, i).bytes >= position;
  }
  if (!has_rival || position == self->pending_reductions_byte) return false;

  uint64_t max_steps = MAX_UNWINDING_DRY_RUN_STEPS;
  if (self->max_operations) {
    uint64_t remaining_operations = self->max_operations - self->total_operation_count;
    if (remaining_operations < max_steps / DRY_RUN_STEPS_PER_OPERATION) {
      max_steps = remaining_operations * DRY_RUN_STEPS_PER_OPERATION;
    }
  }
  DryRun run = {
    .lookahead = ts_subtree_symbol(lookahead),
    .remaining_steps = (unsigned)max_steps,
    .guarded_token = self->tree_pool.role_store ? lookahead : NULL_SUBTREE,
    .version = version,
  };
  ts_dry_run_memo_clear(&self->dry_run_memo);
  const StackNode *node = wb_ts_stack_head_node(self->stack, version);
  bool consumed = ts_parser__dry_run_consumes_lookahead(self, &run, node, wb_ts_stack_node_state(node), true);
  *operations = ((unsigned)max_steps - run.remaining_steps) / DRY_RUN_STEPS_PER_OPERATION;
  return !consumed;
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

// Recovering the first of several paused versions can accept an ERROR tree before the others are resumed, although a
// missing token would complete the input for one of them.
static bool ts_parser__complete_paused_version(TSParser *self, StackVersion first) {
  uint32_t paused_count = wb_ts_stack_version_count(self->stack);
  for (StackVersion i = first; i < paused_count; i++) {
    if (!wb_ts_stack_is_paused(self->stack, i)) continue;
    StackVersion version = wb_ts_stack_copy_version(self->stack, i);
    LookaheadToken lookahead = wb_ts_stack_resume(self->stack, version);
    Length position = wb_ts_stack_position(self->stack, version);
    if (ts_parser__is_at_end(self, lookahead.subtree, position)) {
      ts_parser__reduce_before_recovery(self, version, &lookahead);
      uint32_t version_count = wb_ts_stack_version_count(self->stack);
      bool is_completed = ts_parser__insert_missing_token_completing_input(
        self, version, version + 1, version_count, lookahead.subtree, position
      );
      if (is_completed) {
        for (StackVersion v = version_count; v-- > first;) wb_ts_stack_remove_version(self->stack, v);
        return true;
      }
    }
    while (wb_ts_stack_version_count(self->stack) > version) {
      wb_ts_stack_remove_version(self->stack, wb_ts_stack_version_count(self->stack) - 1);
    }
  }
  return false;
}

static bool ts_parser__prune_versions(TSParser *self);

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
    self->tree_pool.work += i;
    if (wb_ts_stack_merge_into_earlier_version(self->stack, i, STACK_VERSION_NONE)) {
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

  if (ts_parser__prune_versions(self)) made_changes = true;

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
      unsigned cost = wb_ts_stack_error_cost(self->stack, i);
      if (cost < min_error_cost) min_error_cost = cost;
      if (!has_active_version && i + 1 < n && ts_parser__complete_paused_version(self, i)) return min_error_cost;
      LOG("resume version:%u", i);
      LookaheadToken lookahead = wb_ts_stack_resume(self->stack, i);
      if (accept_limit) {
        if (ts_subtree_is_eof(lookahead.subtree)) {
          ts_parser__accept_incomplete(self, i, lookahead.subtree);
        } else {
          wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
          wb_ts_stack_halt(self->stack, i);
        }
      } else if (lookahead.has_pending_reductions) {
        // Error handling limits its reductions, so recovery could miss the outer states. Advance the version again, to
        // pause it after all reductions.
        self->pending_reductions_byte = wb_ts_stack_position(self->stack, i).bytes;
        wb_ts_subtree_release(&self->tree_pool, lookahead.subtree);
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

static bool ts_parser__prune_versions(TSParser *self) {
  bool made_changes = false;
  // Descending removal leaves indices of all still-unexamined heads stable.
  array_clear(&self->budget_choices);
  for (StackVersion i = wb_ts_stack_version_count(self->stack); i-- > 1;) {
    bool is_affordable = !ts_subtree_pool_exceeds_work_budget(&self->tree_pool) || !wb_ts_stack_error_cost(self->stack, i);
    if (is_affordable && (i < MAX_VERSION_COUNT || wb_ts_stack_is_first_viable_version_in_state(
      self->stack, i, MAX_VERSION_COUNT + MAX_VERSION_COUNT_OVERFLOW, self->performed_guard_repair, &self->budget_choices
    ))) continue;
    if (is_affordable) {
      ts_parser__log_version_limit(self, "condense", i, true);
    } else {
      LOG("work_budget version:%u", i);
    }
    wb_ts_stack_remove_version(self->stack, i);
    made_changes = true;
  }
  return made_changes;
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

static bool ts_parser__find_disputed_lists(TSParser *self) {
  NameRolesWorkspace *workspace = self->name_roles;
  if (!self->canceled_balancing) {
    array_clear(&workspace->spine_nodes);
    array_push(&workspace->spine_nodes, wb_ts_node_new(NULL, &self->finished_tree, length_zero(), 0));
  }
  while (workspace->spine_nodes.size) {
    if (!ts_parser__check_progress(self, NULL, NULL, 1)) return false;
    TSNode node = array_pop(&workspace->spine_nodes);
    Subtree tree = *(const Subtree *)node.id;
    if (name_role_ops(self->language, ts_subtree_symbol(tree))) name_confirm_dispute(self, node);
    const Subtree *children = ts_subtree_children(tree);
    for (uint32_t i = 0; i < ts_subtree_child_count(tree); i++) {
      if (ts_subtree_child_count(children[i])) {
        array_push(&workspace->spine_nodes, wb_ts_node_new(NULL, &children[i], length_zero(), 0));
      }
    }
  }
  self->canceled_balancing = false;
  return true;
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
static void scanner_state_table_delete(ScannerStateTable *self);

static void ts_parser__configure_name_roles(TSParser *self, const TSLanguage *language) {
  if (language && ts_language_has_name_roles(language)) {
    if (!self->name_roles) {
      self->name_roles = ts_calloc(1, sizeof(NameRolesWorkspace));
    }
    self->tree_pool.role_store = &self->name_roles->ranks;
  }
}

static void ts_parser__delete_name_roles(TSParser *self) {
  if (self->name_roles) {
    array_delete(&self->name_roles->alternatives);
    scanner_state_table_delete(&self->name_roles->ranks);
    scanner_state_table_delete(&self->name_roles->disputed_lists);
    scanner_state_table_delete(&self->name_roles->scopes);
    array_delete(&self->name_roles->maps.nodes);
    array_delete(&self->name_roles->maps.memo);
    array_delete(&self->name_roles->name_bytes);
    scanner_state_table_delete(&self->name_roles->scope_pairs);
    array_delete(&self->name_roles->pair_results);
    array_delete(&self->name_roles->scope_join_path);
    scanner_state_table_delete(&self->name_roles->subtree_keys);
    array_delete(&self->name_roles->subtree_values);
    array_delete(&self->name_roles->spine_nodes);
    ts_free(self->name_roles);
  }
}

static void ts_parser__clear_name_subtrees(TSParser *self) {
  NameRolesWorkspace *workspace = self->name_roles;
  if (!workspace) return;
  for (uint32_t i = 0; i < workspace->alternatives.size; i++) {
    StackCapture trees = array_get(&workspace->alternatives, i)->trees;
    wb_ts_subtree_release(&self->tree_pool, trees.fallback);
  }
  array_clear(&workspace->alternatives);
  if (!workspace->subtree_values.size) return;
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
    self->name_roles->parameter_uses = 0;
    self->name_roles->reused_names = 0;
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
  self->stack = wb_ts_stack_new(&self->tree_pool, self, ts_name_roles_join, name_scope_capture_preference, name_scope_shared_depth, name_scope_pack_capture);
  self->accept_version = STACK_VERSION_NONE;
  return self;
}

void wb_ts_parser_delete(TSParser *self) {
  if (!self) return;

  wb_ts_parser_reset(self);
  wb_ts_stack_delete(self->stack);
  array_delete(&self->reduce_actions);
  wb_ts_language_delete(self->language);
  wb_ts_wasm_store_delete(self->wasm_store);
  wb_ts_lexer_delete(&self->lexer);
  wb_ts_subtree_pool_delete(&self->tree_pool);
  ts_parser__delete_name_roles(self);
  scanner_state_table_delete(&self->scanner_states);
  array_delete(&self->trailing_extras);
  array_delete(&self->trailing_extras2);
  array_delete(&self->scratch_trees);
  array_delete(&self->budget_choices);
  array_delete(&self->dry_run_steps);
  ts_free(self->dry_run_memo.entries);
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
  if (self->language != language) ts_table_cache_invalidate(&self->table_cache);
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
  self->tree_pool.language = self->language;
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

static bool ts_parser__finish_tree(TSParser *self) {
  NameRolesWorkspace *workspace = self->name_roles;
  if (workspace && workspace->list_pass == NameListsPending) {
    if (!ts_parser__find_disputed_lists(self)) return false;
    if (workspace->disputed_lists.entries.size) return true;
    workspace->list_pass = NameListsInitial;
  }
  ts_parser__clear_name_subtrees(self);
  return ts_parser__balance_subtree(self);
}

static void ts_parser__reset_pass(TSParser *self);

void wb_ts_parser_reset(TSParser *self) {
  ts_parser__reset_pass(self);
  if (self->name_roles) {
    scanner_state_table_reset(&self->name_roles->disputed_lists);
    self->name_roles->list_pass = NameListsInitial;
  }

  self->exceeded_max_operations = false;
  self->max_operations = 0;
  self->lexer.advance_count = 0;
  self->parse_options = (TSParseOptions) {0};
  self->parse_state = (TSParseState) {0};
}

static void ts_parser__reset_pass(TSParser *self) {
  ts_parser__external_scanner_destroy(self);
  if (self->wasm_store) {
    wb_ts_wasm_store_reset(self->wasm_store);
  }

  wb_ts_lexer_clear_dead_ends(&self->lexer);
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
  self->empty_ext_tokens_left = INITIAL_EMPTY_EXT_TOKENS;
  self->empty_ext_token_byte = 0;
  self->accept_version = STACK_VERSION_NONE;
  self->accept_slices = (StackSliceArray) array_new();
  self->accept_from_condense = false;
  self->has_scanner_error = false;
  self->has_error = false;
  self->performed_guard_repair = false;
  self->canceled_balancing = false;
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

static inline void ts_parser__extend_empty_token_budget(TSParser *self, uint32_t position);
static void ts_parser__extend_work_budget(TSParser *self, uint32_t position);

TSTree *wb_ts_parser_parse(
  TSParser *self,
  TSInput input
) {
  TSTree *result = NULL;
  self->total_operation_count = 0;
  self->exceeded_max_operations = false;
  self->lexer.advance_count = 0;
  self->lexer.has_operation_limit = self->max_operations != 0;
  if (!self->language || !input.read) {
    self->max_operations = 0;
    return NULL;
  }
  wb_ts_parser_reserve_table_cache(self);
  self->operation_count = 0;

parse:
  self->reduction_debt = 0;
  if (wb_ts_language_is_wasm(self->language)) {
    if (!self->wasm_store) {
      self->max_operations = 0;
      return NULL;
    }
    wb_ts_wasm_store_start(self->wasm_store, &self->lexer.data, self->language);
  }

  wb_ts_lexer_set_input(&self->lexer, input);
  self->extra_eof.valid = false;

  if (ts_parser_has_outstanding_parse(self)) {
    LOG("resume_parsing");
    if (self->canceled_balancing) goto balance;
  } else {
    self->tree_pool.code_unit_shift = ts_lexer_code_unit_shift(&self->lexer);
    self->tree_pool.work = 0;
    self->tree_pool.work_budget = INITIAL_WORK_BUDGET;
    self->budgeted_position = 0;
    self->budgeted_range_index = 0;
    self->pending_reductions_byte = UINT32_MAX;
    self->end_scan_code_units = 0;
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
        if (position > self->empty_ext_token_byte) ts_parser__extend_empty_token_budget(self, position);
        uint32_t budget_step = WORK_BUDGET_STEP << self->tree_pool.code_unit_shift;
        if (position > self->budgeted_position + budget_step) ts_parser__extend_work_budget(self, position);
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
                   wb_ts_stack_merge_into_earlier_version(self->stack, version, STACK_VERSION_NONE)) {
          version--;
        }
      }
    }

    unsigned min_error_cost = ts_parser__condense_stack(self);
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
  ts_assert(self->finished_tree.ptr);
  if (!ts_parser__finish_tree(self)) {
    if (self->exceeded_max_operations) goto exit;
    self->canceled_balancing = true;
    return NULL;
  }
  if (self->name_roles && self->name_roles->list_pass == NameListsPending) {
    self->name_roles->list_pass = NameListsResolving;
    ts_parser__reset_pass(self);
    goto parse;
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

// Layout blocks and HTML elements can all close at one byte. Each new furthest position
// funds an opening token and a later close. A single long token or skipped range can
// refill the initial reserve but must not fund an arbitrarily long run of empty tokens.
static inline void ts_parser__extend_empty_token_budget(TSParser *self, uint32_t position) {
  uint64_t refill = (uint64_t)EMPTY_EXT_TOKENS_PER_BYTE * (position - self->empty_ext_token_byte);
  uint64_t room = 2;
  if (self->empty_ext_tokens_left < INITIAL_EMPTY_EXT_TOKENS) {
    room += INITIAL_EMPTY_EXT_TOKENS - self->empty_ext_tokens_left;
  }
  self->empty_ext_tokens_left += refill < room ? refill : room;
  self->empty_ext_token_byte = position;
}

static void ts_parser__extend_work_budget(TSParser *self, uint32_t position) {
  for (; self->budgeted_range_index < self->lexer.included_range_count; self->budgeted_range_index++) {
    TSRange range = self->lexer.included_ranges[self->budgeted_range_index];
    uint32_t start = range.start_byte > self->budgeted_position ? range.start_byte : self->budgeted_position;
    uint32_t end = range.end_byte < position ? range.end_byte : position;
    if (end > start) {
      uint32_t code_units = (end - start) >> self->tree_pool.code_unit_shift;
      self->tree_pool.work_budget += (uint64_t)WORK_BUDGET_PER_CODE_UNIT * code_units;
    }
    if (range.end_byte > position) break;
  }
  self->budgeted_position = position;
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
  if (self->buckets.size > 2048 || self->bytes.size > 65536) {
    scanner_state_table_delete(self);
  } else {
    array_clear(&self->bytes);
    array_clear(&self->entries);
    array_clear(&self->buckets);
  }
}

static void scanner_state_table_delete(ScannerStateTable *self) {
  array_delete(&self->bytes);
  array_delete(&self->entries);
  array_delete(&self->buckets);
}

#undef LOG
