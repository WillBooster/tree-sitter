// code-gauge-allow-file fileNcss -- GLR graph-structured stack operations share private node and iterator types
#include "./alloc.h"
#include "./language.h"
#include "./subtree.h"
#include "./array.h"
#include "./stack.h"
#include "./length.h"
#include <assert.h>
#include <inttypes.h>
#include <stdio.h>

#define INITIAL_LINK_CAPACITY 4
#define MAX_SPARE_LINK_ARRAYS 3
#define MAX_SPARE_MERGE_FRAMES 8
#define LINK_DEDUPLICATION_THRESHOLD 8
#define MAX_PREFERRED_PATH_STEPS 8
#define MAX_PREFERRED_SUBTREE_NODES 32
#define INLINE_NODE_COUNT 24
// Inline nodes can return after the free list fills. Leave room for all of them.
#define NODE_POOL_TRIM_THRESHOLD (256 - INLINE_NODE_COUNT)
#define MAX_ITERATOR_COUNT 64
#define MAX_EXTRA_CHAIN_COUNT 64

#if defined _WIN32 && !defined __GNUC__
#define forceinline static __forceinline
#else
#define forceinline static inline __attribute__((always_inline))
#endif

_Static_assert(
  INITIAL_LINK_CAPACITY >= 2 && (INITIAL_LINK_CAPACITY & (INITIAL_LINK_CAPACITY - 1)) == 0,
  "Stack link capacity must grow from a power of two"
);

typedef struct {
  StackNode *node;
  Subtree subtree;
} StackLink;

struct StackNode {
  Length position;
  uint32_t ref_count;
  union {
    struct {
      unsigned error_cost;
      unsigned node_count;
    };
    // Only nodes with no remaining references can lend their counters to the release list.
    StackNode *next_pending;
  };
  TSRoleRank dynamic_precedence;
  uint32_t scanner_state_id;
  uint32_t extra_context_id;
  TSStateId state;
  uint8_t link_count;
  bool after_extra;
  union {
    StackLink inline_link;
    struct {
      StackLink *links;
      uint32_t count;
    } overflow;
    StackNode *next_free;
  };
};

#if TS_PTR_SIZE == 64
_Static_assert(sizeof(StackNode) == 56, "a single-link stack node must fit in 56 bytes");
#endif

forceinline unsigned stack_node_link_count(const StackNode *self) {
  return self->link_count == UINT8_MAX ? self->overflow.count : self->link_count;
}

forceinline StackLink *stack_node_links(StackNode *self) {
  return self->link_count > 1 ? self->overflow.links : &self->inline_link;
}

forceinline const StackLink *stack_node_links_const(const StackNode *self) {
  return self->link_count > 1 ? self->overflow.links : &self->inline_link;
}

typedef struct {
  StackNode *node;
  SubtreeArray subtrees;
  uint32_t subtree_count;
  uint32_t remaining_steps;
  TSRoleRank precedence;
  TSRoleRank total_precedence;
  uint32_t trimmed_count;
  uint32_t error_cost;
  uint32_t total_error_cost;
  uint32_t path;
} StackIterator;

typedef struct {
  StackNode *head;
  StackLink *spare_links[MAX_SPARE_LINK_ARRAYS];
  unsigned spare_count;
  unsigned size;
  StackNode nodes[INLINE_NODE_COUNT];
} StackNodePool;

typedef struct {
  StackNode *start;
  StackNode *end;
} ExtraChain;

typedef enum {
  StackStatusActive,
  StackStatusPaused,
  StackStatusHalted,
} StackStatus;

typedef struct {
  StackNode *node;
  StackSummary *summary;
  unsigned node_count_at_last_error;
  uint32_t extra_context_id;
  uint32_t name_role_context_id;
  uint32_t counted_reduction_position;
  LookaheadToken lookahead_when_paused;
  uint64_t unconfirmed_recovery;
  unsigned node_count_at_recovery;
  bool capture_fallback;
  uint8_t counted_reductions;
  bool has_unconfirmed_missing_token : 1;
  bool recovering_rejected_guard : 1;
  bool guarded_recovery_history : 1;
  uint8_t status;
} StackHead;

// Every parse step reads a stack head, and growing it past 64 bytes measurably slowed parsing.
_Static_assert(sizeof(StackHead) <= 64, "a stack head must fit in 64 bytes");

typedef struct {
  Subtree subtree;
  uint32_t previous;
} ReductionPath;
typedef Array(ReductionPath) ReductionPaths;
typedef struct {
  StackNode *node;
  uint32_t first;
  uint32_t last;
  TSRoleRank priority;
  uint32_t error_cost;
  bool selected;
} ReductionChoice;
typedef struct {
  uint32_t path;
  uint32_t length;
  TSRoleRank precedence;
  uint32_t error_cost;
  uint32_t next;
} ReductionCandidate;
typedef Array(ReductionCandidate) ReductionCandidates;
typedef Array(ReductionChoice) ReductionChoices;
typedef Array(uint32_t) ReductionSlots;

typedef struct {
  StackVersion version;
  uint32_t context, depth;
} BudgetCandidate;

typedef struct {
  StackNode *parent;
  StackLink existing;
  StackNode *source;
  unsigned next_link;
} StackLinkMerge;

struct Stack {
  uint32_t state_count;
  bool has_ambiguous_extras;
  Array(StackHead) heads;
  StackSliceArray slices;
  Array(StackIterator) iterators;
  Array(StackIterator) pop_all_iterators;
  StackSliceArray pop_all_slices;
  bool pop_all_started;
  StackNodePool node_pool;
  Array(StackLinkMerge) merge_path;
  StackNode *base_node;
  SubtreePool *subtree_pool;
  uint64_t recovery_generation;
  Array(ExtraChain) extra_chains;
  void *name_role_payload;
  StackNameRoleJoin join_name_roles;
  StackNameRoleCapturePreference prefers_capture;
  StackRoleSharedDepth shared_depth;
  StackPackCapture pack_capture;
  Array(BudgetCandidate) budget_candidates;
};

typedef unsigned StackAction;
enum {
  StackActionNone,
  StackActionStop = 1,
  StackActionPop = 2,
};

typedef StackAction (*StackCallback)(void *, const StackIterator *);

static void stack_node_retain(StackNode *self) {
  if (!self)
    return;
  ts_assert(self->ref_count > 0);
  self->ref_count++;
  ts_assert(self->ref_count != 0);
}

static void stack_node_recycle_links(StackNodePool *, StackNode *);
static inline void stack_node_recycle(StackNodePool *pool, StackNode *node);
static bool stack_node_is_inline(const StackNodePool *pool, const StackNode *node);

static void stack_node_release(
  StackNode *self,
  StackNodePool *pool,
  SubtreePool *subtree_pool
) {
  ts_assert(self->ref_count > 0);
  if (--self->ref_count > 0) return;

  self->next_pending = NULL;
  while (self) {
    StackNode *pending = self->next_pending;
    StackLink *links = stack_node_links(self);
    for (unsigned i = stack_node_link_count(self); i > 0; i--) {
      StackLink link = links[i - 1];
      if (link.subtree.ptr) wb_ts_subtree_release(subtree_pool, link.subtree);
      ts_assert(link.node->ref_count > 0);
      if (--link.node->ref_count == 0) {
        link.node->next_pending = pending;
        pending = link.node;
      }
    }
    if (self->link_count > 1) stack_node_recycle_links(pool, self);
    stack_node_recycle(pool, self);
    self = pending;
  }
}

static void stack_node_recycle_links(StackNodePool *pool, StackNode *node) {
  if (pool->spare_count < MAX_SPARE_LINK_ARRAYS && node->link_count <= INITIAL_LINK_CAPACITY) {
    pool->spare_links[pool->spare_count++] = node->overflow.links;
  } else {
    ts_free(node->overflow.links);
  }
}

static inline void stack_node_recycle(StackNodePool *pool, StackNode *node) {
  if (pool->size < NODE_POOL_TRIM_THRESHOLD || stack_node_is_inline(pool, node)) {
    node->next_free = pool->head;
    pool->head = node;
    pool->size++;
  } else {
    ts_free(node);
  }
}

static bool stack_node_is_inline(const StackNodePool *pool, const StackNode *node) {
  return (uintptr_t)node - (uintptr_t)pool->nodes < sizeof(pool->nodes);
}

forceinline uint32_t stack__subtree_node_count(Subtree subtree) {
  uint32_t count = ts_subtree_visible_descendant_count(subtree);
  if (ts_subtree_visible(subtree)) count++;

  // Count intermediate error nodes even though they are not visible,
  // because a stack version's node count is used to check whether it
  // has made any progress since the last time it encountered an error.
  if (ts_subtree_symbol(subtree) == ts_builtin_sym_error_repeat && !ts_subtree_extra(subtree)) count++;

  return count;
}

static StackNode *stack_node_alloc(StackNodePool *pool) {
  StackNode *node = pool->head;
  if (!node) return ts_malloc(sizeof(StackNode));
  pool->head = node->next_free;
  pool->size--;
  return node;
}

forceinline void stack_node_add_subtree(StackNode *, Subtree, TSNameRoleStore *);

forceinline StackNode *stack_node_new(StackNode *previous_node, Subtree subtree, TSStateId state, uint32_t extra_context_id,
                                      StackNodePool *pool, TSNameRoleStore *store) {
  StackNode *node = stack_node_alloc(pool);
  node->position = previous_node->position;
  node->ref_count = 1;
  node->error_cost = previous_node->error_cost;
  node->node_count = previous_node->node_count;
  node->dynamic_precedence = previous_node->dynamic_precedence;
  node->state = state;
  node->link_count = 1;
  node->after_extra = previous_node->after_extra;
  node->extra_context_id = extra_context_id;
  node->scanner_state_id = previous_node->scanner_state_id;
  node->inline_link = (StackLink) {.node = previous_node, .subtree = subtree};

  if (subtree.ptr) stack_node_add_subtree(node, subtree, store);
  return node;
}

forceinline void stack_node_add_subtree(StackNode *node, Subtree subtree, TSNameRoleStore *store) {
  Length size = ts_subtree_total_size(subtree);
  bool external = ts_subtree_has_external_tokens(subtree);
  if (external) node->scanner_state_id = ts_subtree_scanner_state_id(subtree);
  if (size.bytes || ts_subtree_extra(subtree) || external) {
    node->after_extra = ts_subtree_trailing_extra(subtree);
  }
  node->error_cost += ts_subtree_error_cost(subtree);
  node->position = length_add(node->position, size);
  if (ts_subtree_is_inline(subtree)) {
    node->node_count += ts_subtree_visible(subtree);
  } else {
    node->node_count += stack__subtree_node_count(subtree);
    node->dynamic_precedence =
      ts_rank_add(store, node->dynamic_precedence, ts_subtree_dynamic_precedence(subtree));
  }
}

static bool stack__subtree_matches(Subtree left, Subtree right);

static bool stack__subtree_is_equivalent(const TSLanguage *language, Subtree left, Subtree right) {
  if (!stack__subtree_matches(left, right)) return false;
  return left.bits == right.bits || (ts_subtree_error_cost(left) > 0 && ts_subtree_error_cost(right) > 0) ||
    wb_ts_subtree_unshared_child_count(left, language) == wb_ts_subtree_unshared_child_count(right, language);
}

forceinline bool stack__same_byte_lengths(Subtree left, Subtree right) {
  return ts_subtree_padding_bytes(left) == ts_subtree_padding_bytes(right) &&
    ts_subtree_size_bytes(left) == ts_subtree_size_bytes(right);
}

static bool stack__subtree_matches(Subtree left, Subtree right) {
  if (left.bits == right.bits) return true;
  if (!left.ptr || !right.ptr) return false;

  if (ts_subtree_symbol(left) != ts_subtree_symbol(right)) return false;

  if (ts_subtree_error_cost(left) > 0 && ts_subtree_error_cost(right) > 0) return true;

  return (
    stack__same_byte_lengths(left, right) &&
    ts_subtree_extra(left) == ts_subtree_extra(right) &&
    ts_subtree_trailing_extra(left) == ts_subtree_trailing_extra(right) &&
    ts_subtree_identifier_roles(left) == ts_subtree_identifier_roles(right) &&
    ts_subtree_scanner_state_id(left) == ts_subtree_scanner_state_id(right)
  );
}

static void stack__invalidate_extra_chains(Stack *stack, const StackNode *node) {
  // A merge can change an ancestor shared by several stack versions.
  for (uint32_t i = 0; i < stack->extra_chains.size; i++) {
    ExtraChain chain = *array_get(&stack->extra_chains, i);
    if (node->position.bytes >= chain.end->position.bytes &&
        node->position.bytes <= chain.start->position.bytes) {
      stack_node_release(chain.start, &stack->node_pool, stack->subtree_pool);
      array_erase(&stack->extra_chains, i--);
    }
  }
}

typedef struct {
  const StackNode *existing;
  const StackNode *source;
} StackNodePair;

typedef struct {
  // A hash set of the pairs that several paths can reach. Merging a pair again changes nothing, but the number of paths
  // can double with every ambiguity below the merged heads.
  Array(StackNodePair) pair_slots;
  uint32_t pair_count;
} StackLinkMergeState;

static void stack_node_update_node_count(StackNode *self);
static void stack_node_expand_extra_groups(Stack *, StackNode *);
static void stack_node_add_one_link(Stack *, StackNode *, StackLink, StackLinkMergeState *);
static StackLink *stack_node_competing_link(StackNode *, StackLink, TSNameRoleStore *);
static TSRoleRank stack_link_rank(StackLink, TSNameRoleStore *);
static unsigned stack_link_node_count(StackLink);
static bool stack_node__try_merge_link(
  Stack *stack, StackNode *self, StackLink *existing_link, StackLink link, StackLinkMergeState *merge
);
static void stack_node_finish_merge(StackNode *, StackLink, SubtreePool *, bool);
static bool stack_node__can_merge_predecessors(const StackNode *left, const StackNode *right);
static bool stack_node__start_pair_merge(StackLinkMergeState *, const StackNode *existing, const StackNode *source);
static StackNodePair *stack_node__pair_slot(StackLinkMergeState *, StackNodePair);

static bool stack_node_same_continuation(const StackNode *left, const StackNode *right) {
  return left->state == right->state && left->extra_context_id == right->extra_context_id &&
    left->after_extra == right->after_extra && left->scanner_state_id == right->scanner_state_id;
}

static void stack_node_append_link(StackNodePool *pool, StackNode *node, StackLink link) {
  unsigned count = stack_node_link_count(node);
  StackLink *links = stack_node_links(node);
  if (count >= INITIAL_LINK_CAPACITY && (count & (count - 1)) == 0) {
    links = node->overflow.links = ts_realloc(links, 2 * count * sizeof(StackLink));
  } else if (count == 1) {
    links = pool->spare_count
      ? pool->spare_links[--pool->spare_count]
      : ts_malloc(INITIAL_LINK_CAPACITY * sizeof(StackLink));
    links[0] = node->inline_link;
    node->overflow.links = links;
  }
  links[count] = link;
  if (count + 1 < UINT8_MAX) {
    node->link_count++;
  } else {
    node->link_count = UINT8_MAX;
    node->overflow.count = count + 1;
  }
}

static void stack_node_add_link(Stack *stack, StackNode *self, StackLink link) {
  StackLinkMergeState merge = {0};
  for (;;) {
    stack_node_add_one_link(stack, self, link, &merge);
    while (stack->merge_path.size > 0) {
      StackLinkMerge *frame = array_back(&stack->merge_path);
      if (frame->next_link < stack_node_link_count(frame->source)) {
        self = frame->existing.node;
        link = stack_node_links_const(frame->source)[frame->next_link++];
        break;
      }
      stack_node_finish_merge(frame->parent, frame->existing, stack->subtree_pool, true);
      stack->merge_path.size--;
    }
    if (stack->merge_path.size == 0) break;
  }
  if (stack->merge_path.capacity > MAX_SPARE_MERGE_FRAMES) array_delete(&stack->merge_path);
  array_delete(&merge.pair_slots);
}

static void stack_node_add_one_link(
  Stack *stack, StackNode *self, StackLink link, StackLinkMergeState *merge
) {
  SubtreePool *subtree_pool = stack->subtree_pool;
  if (link.node == self) return;
  stack_node_expand_extra_groups(stack, self);

  StackLink *links = stack_node_links(self);
  for (unsigned i = 0; i < stack_node_link_count(self); i++) {
    if (stack_node__try_merge_link(stack, self, &links[i], link, merge)) return;
  }

  TSNameRoleStore *store = subtree_pool->role_store;
  StackLink *competitor = stack_node_competing_link(self, link, store);
  if (competitor && !ts_rank_better(store, stack_link_rank(link, store), stack_link_rank(*competitor, store))) return;
  stack_node_retain(link.node);
  if (link.subtree.ptr) wb_ts_subtree_retain(link.subtree);
  stack__invalidate_extra_chains(stack, self);
  if (competitor) {
    if (competitor->subtree.ptr) wb_ts_subtree_release(subtree_pool, competitor->subtree);
    stack_node_release(competitor->node, &stack->node_pool, subtree_pool);
    *competitor = link;
  } else {
    stack_node_append_link(&stack->node_pool, self, link);
    unsigned node_count = stack_link_node_count(link);
    if (node_count > self->node_count) self->node_count = node_count;
  }
  stack_node_finish_merge(self, link, subtree_pool, competitor != NULL);
}

static StackLink *stack_node_competing_link(StackNode *self, StackLink link, TSNameRoleStore *store) {
  unsigned count = stack_node_link_count(self);
  if (count < LINK_DEDUPLICATION_THRESHOLD) return NULL;
  StackLink *links = stack_node_links(self);
  StackLink *worst = NULL;
  for (unsigned i = 0; i < count; i++) {
    if (!stack_node_same_continuation(links[i].node, link.node)) continue;
    if (!worst || ts_rank_better(store, stack_link_rank(*worst, store), stack_link_rank(links[i], store))) {
      worst = &links[i];
    }
  }
  return worst;
}

static TSRoleRank stack_link_rank(StackLink link, TSNameRoleStore *store) {
  return ts_rank_add(store, link.node->dynamic_precedence,
                     link.subtree.ptr ? ts_subtree_dynamic_precedence(link.subtree) : 0);
}

static unsigned stack_link_node_count(StackLink link) {
  return link.node->node_count + (link.subtree.ptr ? stack__subtree_node_count(link.subtree) : 0);
}

static bool stack_node__try_merge_link(
  Stack *stack,
  StackNode *self,
  StackLink *existing_link,
  StackLink link,
  StackLinkMergeState *merge
) {
  SubtreePool *subtree_pool = stack->subtree_pool;
  if (!stack__subtree_is_equivalent(subtree_pool->language, existing_link->subtree, link.subtree)) return false;
  bool same_predecessor = existing_link->node == link.node;
  if (!same_predecessor && (
    !stack_node__can_merge_predecessors(existing_link->node, link.node) ||
    (subtree_pool->role_store && link.subtree.ptr &&
     ts_subtree_dynamic_precedence(link.subtree) != ts_subtree_dynamic_precedence(existing_link->subtree))
  )) {
    return false;
  }

  bool subtree_changed =
    link.subtree.ptr && ts_rank_better(subtree_pool->role_store, ts_subtree_dynamic_precedence(link.subtree),
                                       ts_subtree_dynamic_precedence(existing_link->subtree));
  if (subtree_changed) {
    wb_ts_subtree_retain(link.subtree);
    wb_ts_subtree_release(subtree_pool, existing_link->subtree);
    stack__invalidate_extra_chains(stack, self);
    existing_link->subtree = link.subtree;
  }
  if (!same_predecessor && stack_node__start_pair_merge(merge, existing_link->node, link.node)) {
    stack_node_expand_extra_groups(stack, link.node);
    array_push(&stack->merge_path, ((StackLinkMerge) {.parent = self, .existing = *existing_link, .source = link.node}));
  } else {
    stack_node_finish_merge(self, *existing_link, subtree_pool, subtree_changed || !same_predecessor);
  }
  return true;
}

static bool stack_node__start_pair_merge(StackLinkMergeState *merge, const StackNode *existing, const StackNode *source) {
  if (existing->ref_count == 1 && source->ref_count == 1) return true;
  uint32_t capacity = merge->pair_slots.size;
  if (merge->pair_count * 2 >= capacity) {
    StackLinkMergeState larger = {.pair_slots = array_new()};
    array_grow_by(&larger.pair_slots, capacity ? capacity * 2 : 16);
    for (uint32_t i = 0; i < capacity; i++) {
      StackNodePair pair = *array_get(&merge->pair_slots, i);
      if (pair.source) *stack_node__pair_slot(&larger, pair) = pair;
    }
    array_delete(&merge->pair_slots);
    merge->pair_slots = larger.pair_slots;
  }
  StackNodePair pair = {existing, source};
  StackNodePair *slot = stack_node__pair_slot(merge, pair);
  if (slot->source) return false;
  *slot = pair;
  merge->pair_count++;
  return true;
}

static StackNodePair *stack_node__pair_slot(StackLinkMergeState *merge, StackNodePair pair) {
  uint64_t hash = (uintptr_t)pair.existing * 0x9E3779B97F4A7C15u;
  hash = (hash ^ (hash >> 32) ^ (uintptr_t)pair.source) * 0x9E3779B97F4A7C15u;
  for (uint32_t index = (uint32_t)(hash >> 32);; index++) {
    StackNodePair *slot = array_get(&merge->pair_slots, index & (merge->pair_slots.size - 1));
    if (!slot->source || (slot->existing == pair.existing && slot->source == pair.source)) return slot;
  }
}

static void stack_node_finish_merge(StackNode *self, StackLink existing, SubtreePool *subtree_pool, bool changed) {
  if (changed) stack_node_update_node_count(self);
  TSRoleRank dynamic_precedence = stack_link_rank(existing, subtree_pool->role_store);
  if (ts_rank_better(subtree_pool->role_store, dynamic_precedence, self->dynamic_precedence)) {
    self->dynamic_precedence = dynamic_precedence;
  }
}

static bool stack_node__can_merge_predecessors(const StackNode *left, const StackNode *right) {
  return stack_node_same_continuation(left, right) &&
    left->position.bytes == right->position.bytes &&
    left->error_cost == right->error_cost;
}

static void stack_node_update_node_count(StackNode *self) {
  self->node_count = 0;
  const StackLink *links = stack_node_links_const(self);
  for (unsigned i = 0; i < stack_node_link_count(self); i++) {
    unsigned node_count = stack_link_node_count(links[i]);
    if (node_count > self->node_count) self->node_count = node_count;
  }
}

static void stack_head_delete(
  StackHead *self,
  StackNodePool *pool,
  SubtreePool *subtree_pool
) {
  if (self->node) {
    if (self->lookahead_when_paused.subtree.ptr) {
      wb_ts_subtree_release(subtree_pool, self->lookahead_when_paused.subtree);
    }
    if (self->summary) {
      array_delete(self->summary);
      ts_free(self->summary);
    }
    stack_node_release(self->node, pool, subtree_pool);
  }
}

static StackVersion ts_stack__add_version(
  Stack *self,
  StackVersion original_version,
  StackNode *node
) {
  const StackHead *original = array_get(&self->heads, original_version);
  StackHead head = {
    .node = node,
    .node_count_at_last_error = original->node_count_at_last_error,
    .extra_context_id = original->extra_context_id,
    .name_role_context_id = original->name_role_context_id,
    .capture_fallback = original->capture_fallback,
    .status = StackStatusActive,
    .lookahead_when_paused = NULL_LOOKAHEAD,
    .has_unconfirmed_missing_token = original->has_unconfirmed_missing_token,
    .unconfirmed_recovery = original->unconfirmed_recovery,
    .node_count_at_recovery = original->node_count_at_recovery,
    .recovering_rejected_guard = original->recovering_rejected_guard,
    .guarded_recovery_history = original->guarded_recovery_history,
    .counted_reduction_position = original->counted_reduction_position,
    .counted_reductions = original->counted_reductions,
  };
  array_push(&self->heads, head);
  stack_node_retain(node);
  return (StackVersion)(self->heads.size - 1);
}

static void ts_stack__add_slice(
  Stack *self,
  StackVersion original_version,
  StackNode *node,
  SubtreeArray *subtrees
) {
  for (uint32_t i = self->slices.size - 1; i + 1 > 0; i--) {
    StackVersion version = array_get(&self->slices, i)->version;
    if (array_get(&self->heads, version)->node == node) {
      StackSlice slice = {*subtrees, version, false};
      array_insert(&self->slices, i + 1, slice);
      return;
    }
  }

  StackVersion version = ts_stack__add_version(self, original_version, node);
  StackSlice slice = {*subtrees, version, false};
  array_push(&self->slices, slice);
}

// code-gauge-allow functionCognitiveComplexity -- walks single-link extra chains while consulting and updating the bounded LRU cache
static StackNode *stack__skip_extra_chains(Stack *self, StackNode *node) {
  StackNode *start = node;
  uint32_t cached_index = UINT32_MAX;
  unsigned steps = 0;
  while (node->link_count == 1 && node->inline_link.subtree.ptr &&
         ts_subtree_extra(node->inline_link.subtree) && node->state == node->inline_link.node->state) {
    for (uint32_t i = 0; i < self->extra_chains.size; i++) {
      ExtraChain chain = *array_get(&self->extra_chains, i);
      if (node == chain.start) {
        cached_index = i;
        node = chain.end;
        break;
      }
    }
    if (cached_index != UINT32_MAX) break;
    node = node->inline_link.node;
    steps++;
  }
  // Single links do not save traversal and can evict useful directive chains.
  if (steps > 1 || cached_index != UINT32_MAX) {
    stack_node_retain(start);
    if (cached_index == UINT32_MAX && self->extra_chains.size == MAX_EXTRA_CHAIN_COUNT) {
      cached_index = 0;
    }
    if (cached_index != UINT32_MAX) {
      stack_node_release(array_get(&self->extra_chains, cached_index)->start, &self->node_pool, self->subtree_pool);
      array_erase(&self->extra_chains, cached_index);
    }
    array_push(&self->extra_chains, ((ExtraChain) {.start = start, .end = node}));
  }
  return node;
}

// code-gauge-allow functionCognitiveComplexity -- open-addressed hash table resize and candidate grouping stay inline on the hot pop path
static void stack__record_reduction(TSNameRoleStore *store, ReductionChoices *groups,
                                    ReductionCandidates *candidates, const StackIterator *iterator,
                                    ReductionSlots *slots) {
  TSRoleRank priority = ts_rank_add(store, iterator->node->dynamic_precedence, iterator->total_precedence);
  uint32_t error_cost = iterator->node->error_cost + iterator->total_error_cost;
  uint32_t candidate = candidates->size;
  array_push(candidates, ((ReductionCandidate) {
    iterator->path, iterator->trimmed_count, iterator->precedence, iterator->error_cost, UINT32_MAX
  }));
  if (groups->size * 2 >= slots->size) {
    uint32_t capacity = slots->size ? slots->size * 2 : 16;
    array_grow_by(slots, capacity - slots->size);
    memset(slots->contents, 0, capacity * sizeof(uint32_t));
    for (uint32_t i = 0; i < groups->size; i++) {
      uint32_t slot = ((uintptr_t)array_get(groups, i)->node >> 4) & (capacity - 1);
      while (*array_get(slots, slot)) slot = (slot + 1) & (capacity - 1);
      *array_get(slots, slot) = i + 1;
    }
  }
  uint32_t slot = ((uintptr_t)iterator->node >> 4) & (slots->size - 1);
  while (*array_get(slots, slot)) {
    ReductionChoice *group = array_get(groups, *array_get(slots, slot) - 1);
    if (group->node == iterator->node) {
      array_get(candidates, group->last)->next = candidate;
      group->last = candidate;
      if (error_cost < group->error_cost) {
        group->error_cost = error_cost;
        group->priority = priority;
      } else if (error_cost == group->error_cost && ts_rank_better(store, priority, group->priority)) {
        group->priority = priority;
      }
      return;
    }
    slot = (slot + 1) & (slots->size - 1);
  }
  array_push(groups, ((ReductionChoice) {iterator->node, candidate, candidate, priority, error_cost, false}));
  *array_get(slots, slot) = groups->size;
}

static SubtreeArray stack__materialize_reduction(
  Stack *, const ReductionPaths *, const ReductionCandidates *, const ReductionChoice *
);

static void stack__skip_idle_steps(Stack *);

typedef struct {
  StackProgressCallback callback;
  void *payload;
  bool canceled;
} StackIterationProgress;

static bool stack__prefer_reduction(TSNameRoleStore *store, const ReductionChoice *candidate, const ReductionChoice *other) {
  return candidate->error_cost < other->error_cost ||
    (candidate->error_cost == other->error_cost && ts_rank_better(store, candidate->priority, other->priority));
}

static void stack__select_distinct_continuations(ReductionChoices *choices, TSNameRoleStore *store, ReductionSlots slots) {
  ts_assert(slots.size > choices->size);
  memset(slots.contents, 0, slots.size * sizeof(*slots.contents));
  for (uint32_t i = 0; i < choices->size; i++) {
    ReductionChoice *choice = array_get(choices, i);
    const StackNode *node = choice->node;
    if (node->state == ERROR_STATE) continue;
    uint32_t hash = ((node->extra_context_id * 2654435761u + node->state) * 2u + node->after_extra) ^ node->scanner_state_id;
    uint32_t index = hash & (slots.size - 1);
    while (*array_get(&slots, index)) {
      ReductionChoice *best = array_get(choices, *array_get(&slots, index) - 1);
      if (stack_node_same_continuation(node, best->node)) break;
      index = (index + 1) & (slots.size - 1);
    }
    uint32_t *slot = array_get(&slots, index);
    if (!*slot || stack__prefer_reduction(store, choice, array_get(choices, *slot - 1))) *slot = i + 1;
  }
  for (uint32_t i = 0; i < slots.size; i++) {
    uint32_t slot = *array_get(&slots, i);
    if (slot) array_get(choices, slot - 1)->selected = true;
  }
}

static bool stack__select_reductions(ReductionChoices *winners, uint32_t max_reductions,
                                     TSNameRoleStore *store, ReductionSlots slots) {
  if (winners->size <= max_reductions) return false;
  for (uint32_t selected = 0; selected < max_reductions; selected++) {
    uint32_t best = UINT32_MAX;
    for (uint32_t i = 0; i < winners->size; i++) {
      ReductionChoice *group = array_get(winners, i);
      if (!group->selected && (best == UINT32_MAX || stack__prefer_reduction(store, group, array_get(winners, best)))) {
        best = i;
      }
    }
    array_get(winners, best)->selected = true;
  }
  stack__select_distinct_continuations(winners, store, slots);
  uint32_t retained = 0;
  for (uint32_t i = 0; i < winners->size; i++) {
    if (array_get(winners, i)->selected) {
      *array_get(winners, retained) = *array_get(winners, i);
      retained++;
    }
  }
  bool truncated = retained < winners->size;
  winners->size = retained;
  return truncated;
}

static bool stack__needs_iterator(const Stack *self, const StackNode *node) {
  if (self->iterators.size - MAX_ITERATOR_COUNT >= self->state_count || node->state == ERROR_STATE) return false;
  for (uint32_t i = 0; i < self->iterators.size; i++) {
    if (stack_node_same_continuation(array_get(&self->iterators, i)->node, node)) return false;
  }
  return true;
}

// code-gauge-allow functionParameterCount -- traversal configuration and optional reduction and progress hooks
static StackSliceArray stack__iter(
  Stack *self,
  StackVersion version,
  StackCallback callback,
  void *payload,
  int goal_subtree_count,
  uint32_t max_reductions,
  StackReductionStatus *reduction_status,
  StackIterationProgress *progress
) {
  StackHead *head = array_get(&self->heads, version);
  bool compact = max_reductions && reduction_status && self->has_ambiguous_extras;
  // The original head pins every borrowed path until the selected arrays retain it.
  uint32_t pop_count = 0;
  bool invalid_path = false;
  ReductionPaths paths = array_new();
  ReductionChoices winners = array_new();
  ReductionCandidates candidates = array_new();
  ReductionSlots slots = array_new();
  bool include_subtrees = goal_subtree_count >= 0;
  bool stop_after_error_path = progress && head->node->error_cost > 0;
  if (!progress || !self->pop_all_started) {
    array_clear(&self->slices);
    array_clear(&self->iterators);
    StackIterator new_iterator = {
      .node = head->node,
      .subtrees = array_new(),
      .subtree_count = 0,
      .path = UINT32_MAX,
    };
    if (include_subtrees && !compact && goal_subtree_count > 0) {
      new_iterator.subtrees = wb_ts_subtree_array_new(self->subtree_pool, (uint32_t)goal_subtree_count);
    }
    array_push(&self->iterators, new_iterator);
  }

  while (self->iterators.size > 0) {
    if (progress && progress->callback && !progress->callback(progress->payload, self->iterators.size)) {
      ts_assert(!compact);
      progress->canceled = true;
      break;
    }
    stack__skip_idle_steps(self);
    self->subtree_pool->work += self->iterators.size;
    // Coalescing bounds summary-only traversal. The order-dependent summary callback
    // can change candidate selection when duplicate visits are removed.
    if (!include_subtrees) {
      for (uint32_t i = 0; i < self->iterators.size; i++) {
        for (uint32_t j = i + 1; j < self->iterators.size; j++) {
          StackIterator *left = array_get(&self->iterators, i);
          StackIterator *right = array_get(&self->iterators, j);
          if (left->node == right->node && left->subtree_count == right->subtree_count && left->remaining_steps == right->remaining_steps) {
            array_delete(&right->subtrees);
            array_erase(&self->iterators, j--);
          }
        }
      }
    }
    for (uint32_t i = 0, size = self->iterators.size; i < size; i++) {
      StackIterator *iterator = array_get(&self->iterators, i);
      if (iterator->remaining_steps) {
        iterator->remaining_steps--;
        continue;
      }
      StackNode *node = iterator->node;

      StackAction action = callback(payload, iterator);
      // Keep competing paths in breadth-first order: their first position wins.
      if (!include_subtrees && self->iterators.size == 1 && action == StackActionNone) {
        node = stack__skip_extra_chains(self, node);
        iterator->node = node;
      }
      bool should_pop = action & StackActionPop;
      bool should_stop = action & StackActionStop || node->link_count == 0;

      if (should_pop && reduction_status && reduction_status->accept) {
        Subtree first = NULL_SUBTREE;
        if (compact && iterator->path != UINT32_MAX) first = array_get(&paths, iterator->path)->subtree;
        else if (iterator->subtrees.size) first = *array_back(&iterator->subtrees);
        should_pop = first.ptr && reduction_status->accept(reduction_status->payload, first, node->position);
      }
      if (should_pop) pop_count++;
      if (should_pop && compact) {
        stack__record_reduction(self->subtree_pool->role_store, &winners, &candidates, iterator, &slots);
      } else if (should_pop) {
        SubtreeArray subtrees = iterator->subtrees;
        if (!should_stop) {
          subtrees = wb_ts_subtree_array_copy(self->subtree_pool, subtrees);
        }
        wb_ts_subtree_array_reverse(&subtrees);
        ts_stack__add_slice(
          self,
          version,
          node,
          &subtrees
        );
      }

      if (should_stop) {
        if (!should_pop) {
          wb_ts_subtree_array_delete(self->subtree_pool, &iterator->subtrees);
        }
        array_erase(&self->iterators, i);
        i--, size--;
        continue;
      }

      const StackLink *links = stack_node_links_const(node);
      uint32_t link_count = stack_node_link_count(node);
      for (uint32_t j = 1; j <= link_count; j++) {
        StackIterator *next_iterator;
        uint32_t link_index = j == link_count ? 0 : j;
        StackLink link = links[link_index];
        if (j == link_count) {
          next_iterator = array_get(&self->iterators, i);
        } else {
          if (self->iterators.size >= MAX_ITERATOR_COUNT &&
              (!max_reductions || !stack__needs_iterator(self, link.node))) continue;
          StackIterator current_iterator = *array_get(&self->iterators, i);
          array_push(&self->iterators, current_iterator);
          next_iterator = array_back(&self->iterators);
          if (!compact) {
            next_iterator->subtrees = wb_ts_subtree_array_copy(self->subtree_pool, next_iterator->subtrees);
          }
        }

        next_iterator->node = link.node;
        next_iterator->remaining_steps = ts_subtree_stack_link_count(link.subtree) - 1;
        if (link.subtree.ptr) {
          if (include_subtrees) {
            if (compact) {
              next_iterator->total_precedence =
                ts_rank_add(self->subtree_pool->role_store, next_iterator->total_precedence,
                            ts_subtree_dynamic_precedence(link.subtree));
              next_iterator->total_error_cost += ts_subtree_error_cost(link.subtree);
            }
            if (compact && (next_iterator->subtree_count > 0 || !ts_subtree_extra(link.subtree))) {
              next_iterator->precedence =
                ts_rank_add(self->subtree_pool->role_store, next_iterator->precedence,
                            ts_subtree_dynamic_precedence(link.subtree));
              uint32_t error_cost = ts_subtree_error_cost(link.subtree);
              if (ts_subtree_symbol(link.subtree) == ts_builtin_sym_error_repeat && !ts_subtree_extra(link.subtree)) {
                uint32_t extent_cost = ts_subtree__error_extent_cost(self->subtree_pool, ts_subtree_size(link.subtree));
                error_cost -= extent_cost;
                next_iterator->total_error_cost -= extent_cost;
              }
              next_iterator->error_cost += error_cost;
              next_iterator->trimmed_count++;
            }
            if (compact) {
              array_push(&paths, ((ReductionPath) {link.subtree, next_iterator->path}));
              next_iterator->path = paths.size - 1;
            } else {
              array_push(&next_iterator->subtrees, link.subtree);
              wb_ts_subtree_retain(link.subtree);
            }
          }

          if (!ts_subtree_extra(link.subtree)) {
            next_iterator->subtree_count++;
          }
        } else {
          if (compact) invalid_path = true;
          next_iterator->subtree_count++;
        }
      }
    }
    if (stop_after_error_path && self->slices.size > 0) {
      // Every path in this accepted error version is invalid; retaining all of them can use quadratic memory.
      for (uint32_t i = 0; i < self->iterators.size; i++) {
        wb_ts_subtree_array_delete(self->subtree_pool, &array_get(&self->iterators, i)->subtrees);
      }
      array_clear(&self->iterators);
      break;
    }
  }

  if (compact && !invalid_path) {
    reduction_status->was_truncated = stack__select_reductions(&winners, max_reductions, self->subtree_pool->role_store, slots);
    for (uint32_t i = 0; i < winners.size; i++) {
      ReductionChoice group = *array_get(&winners, i);
      SubtreeArray subtrees = stack__materialize_reduction(self, &paths, &candidates, &group);
      StackVersion slice_version = ts_stack__add_version(self, version, group.node);
      array_push(&self->slices, ((StackSlice) {subtrees, slice_version, false}));
    }
  }

  if (compact) {
    array_delete(&slots);
    array_delete(&paths);
    array_delete(&winners);
    array_delete(&candidates);
    if (invalid_path) {
      StackSliceArray result = stack__iter(self, version, callback, payload, goal_subtree_count, 0, reduction_status, NULL);
      reduction_status->has_multiple_paths = result.size > 1;
      return result;
    }
  }
  if (reduction_status) reduction_status->has_multiple_paths = pop_count > 1;
  return self->slices;
}

// code-gauge-allow functionCognitiveComplexity -- compares reduction candidates by error cost, precedence, length, and subtree order
// code-gauge-allow functionNcss -- candidate winner selection and reversed path materialization share local path indices
static SubtreeArray stack__materialize_reduction(
  Stack *self,
  const ReductionPaths *paths,
  const ReductionCandidates *candidates,
  const ReductionChoice *group
) {
  SubtreeArray subtrees = array_new();
  uint32_t first = group->first;
  ReductionCandidate winner = *array_get(candidates, first);
  for (uint32_t i = winner.next; i != UINT32_MAX;) {
    ReductionCandidate candidate = *array_get(candidates, i);
    bool replace;
    if (candidate.error_cost != winner.error_cost) {
      replace = candidate.error_cost < winner.error_cost;
    } else if (candidate.precedence != winner.precedence) {
      replace = ts_rank_better(self->subtree_pool->role_store, candidate.precedence, winner.precedence);
    } else if (candidate.error_cost > 0) {
      replace = true;
    } else if (candidate.length != winner.length) {
      replace = candidate.length < winner.length;
    } else {
      uint32_t left = winner.path, right = candidate.path;
      int comparison = 0;
      for (uint32_t j = 0; j < winner.length && !comparison; j++) {
        ReductionPath a = *array_get(paths, left);
        ReductionPath b = *array_get(paths, right);
        if (a.subtree.bits != b.subtree.bits) {
          comparison = wb_ts_subtree_compare(a.subtree, b.subtree, self->subtree_pool);
        }
        left = a.previous;
        right = b.previous;
      }
      replace = comparison > 0;
    }
    if (replace) winner = candidate;
    i = candidate.next;
  }
  uint32_t path_index = winner.path;
  while (path_index != UINT32_MAX) {
    ReductionPath path = *array_get(paths, path_index);
    array_push(&subtrees, path.subtree);
    wb_ts_subtree_retain(path.subtree);
    path_index = path.previous;
  }
  return subtrees;
}

static void stack__clear_pop_all(Stack *self) {
  for (uint32_t i = 0; i < self->pop_all_iterators.size; i++) {
    wb_ts_subtree_array_delete(self->subtree_pool, &array_get(&self->pop_all_iterators, i)->subtrees);
  }
  array_clear(&self->pop_all_iterators);
  for (uint32_t i = 0; i < self->pop_all_slices.size; i++) {
    wb_ts_subtree_array_delete(self->subtree_pool, &array_get(&self->pop_all_slices, i)->subtrees);
  }
  array_clear(&self->pop_all_slices);
  self->pop_all_started = false;
}

Stack *wb_ts_stack_new(SubtreePool *subtree_pool, void *payload, StackNameRoleJoin join_name_roles,
                       StackNameRoleCapturePreference prefers_capture, StackRoleSharedDepth shared_depth, StackPackCapture pack_capture) {
  Stack *self = ts_calloc(1, sizeof(Stack));
  array_reserve(&self->heads, 4);

  self->subtree_pool = subtree_pool;
  self->name_role_payload = payload;
  self->join_name_roles = join_name_roles;
  self->prefers_capture = prefers_capture;
  self->shared_depth = shared_depth;
  self->pack_capture = pack_capture;
  self->base_node = &self->node_pool.nodes[0];
  self->base_node->ref_count = 1;
  self->base_node->state = 1;
  for (unsigned i = 1; i < INLINE_NODE_COUNT; i++) {
    stack_node_recycle(&self->node_pool, &self->node_pool.nodes[i]);
  }
  wb_ts_stack_clear(self);

  return self;
}

void wb_ts_stack_delete(Stack *self) {
  stack__clear_pop_all(self);
  array_delete(&self->pop_all_iterators);
  array_delete(&self->pop_all_slices);
  for (uint32_t i = 0; i < self->extra_chains.size; i++) {
    stack_node_release(array_get(&self->extra_chains, i)->start, &self->node_pool, self->subtree_pool);
  }
  array_delete(&self->extra_chains);
  array_delete(&self->slices);
  array_delete(&self->iterators);
  stack_node_release(self->base_node, &self->node_pool, self->subtree_pool);
  for (uint32_t i = 0; i < self->heads.size; i++) {
    stack_head_delete(array_get(&self->heads, i), &self->node_pool, self->subtree_pool);
  }
  array_delete(&self->heads);
  array_delete(&self->budget_candidates);
  array_delete(&self->merge_path);
  while (self->node_pool.spare_count) ts_free(self->node_pool.spare_links[--self->node_pool.spare_count]);
  while (self->node_pool.head) {
    StackNode *node = self->node_pool.head;
    self->node_pool.head = node->next_free;
    if (!stack_node_is_inline(&self->node_pool, node)) ts_free(node);
  }
  ts_free(self);
}

uint32_t wb_ts_stack_version_count(const Stack *self) {
  return self->heads.size;
}

uint32_t wb_ts_stack_halted_version_count(Stack *self) {
  uint32_t count = 0;
  for (uint32_t i = 0; i < self->heads.size; i++) {
    StackHead *head = array_get(&self->heads, i);
    if (head->status == StackStatusHalted) {
      count++;
    }
  }
  return count;
}

TSStateId wb_ts_stack_state(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->node->state;
}

Length wb_ts_stack_position(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->node->position;
}

const StackNode *wb_ts_stack_head_node(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->node;
}

TSStateId wb_ts_stack_node_state(const StackNode *node) {
  return node->state;
}

static bool stack_node__was_in_state_after_error(
  const StackNode *node, TSStateId state, bool after_error, unsigned *remaining_visits
) {
  if (after_error && node->state == state) return true;
  const StackLink *links = stack_node_links_const(node);
  for (unsigned i = 0, n = stack_node_link_count(node); i < n && *remaining_visits; i++) {
    StackLink link = links[i];
    if (link.node->position.bytes != node->position.bytes) continue;
    (*remaining_visits)--;
    bool crossed_error = after_error || (link.subtree.ptr && ts_subtree_error_cost(link.subtree) > 0);
    if (stack_node__was_in_state_after_error(link.node, state, crossed_error, remaining_visits)) return true;
  }
  return false;
}

bool wb_ts_stack_was_in_state_at_position(const Stack *self, StackVersion version, TSStateId state, unsigned max_visits) {
  return stack_node__was_in_state_after_error(array_get(&self->heads, version)->node, state, false, &max_visits);
}

const StackNode *wb_ts_stack_node_predecessor(const StackNode *node, unsigned index, bool *is_extra) {
  if (index >= stack_node_link_count(node)) return NULL;
  const StackLink *link = &stack_node_links_const(node)[index];
  *is_extra = link->subtree.ptr && ts_subtree_extra(link->subtree);
  return link->node;
}

static Subtree stack__trailing_visible(Subtree tree) {
  if (ts_subtree_visible(tree)) return tree;
  for (unsigned depth = 0; depth < MAX_PREFERRED_PATH_STEPS && ts_subtree_child_count(tree); depth++) {
    tree = ts_subtree_children(tree)[ts_subtree_child_count(tree) - 1];
    if (ts_subtree_visible(tree)) return ts_subtree_named(tree) ? tree : NULL_SUBTREE;
  }
  return NULL_SUBTREE;
}

static bool stack__shared_predecessor(const StackNode *node, StackPredecessor *result);

bool wb_ts_stack_predecessor(const Stack *self, StackVersion version, StackPredecessor *result) {
  const StackNode *node = array_get(&self->heads, version)->node;
  *result = (StackPredecessor){0};
  while (node->link_count == 1) {
    const StackLink *link = stack_node_links_const(node);
    if (!link->subtree.ptr) return true;
    if (!ts_subtree_extra(link->subtree)) {
      if (stack__trailing_visible(link->subtree).ptr) result->symbol = ts_subtree_symbol(link->subtree);
      return true;
    }
    node = link->node;
  }
  return stack__shared_predecessor(node, result);
}

static bool stack__shared_predecessor(const StackNode *node, StackPredecessor *result) {
  unsigned count = stack_node_link_count(node);
  if (count > MAX_PREFERRED_PATH_STEPS) return false;
  const StackLink *links = stack_node_links_const(node);
  for (unsigned i = 0; i < count; i++) {
    Subtree tree = links[i].subtree;
    if (!tree.ptr || ts_subtree_extra(tree)) return false;
    Subtree trailing = stack__trailing_visible(tree);
    if (!trailing.ptr) return false;
    Length start = length_sub(node->position, ts_subtree_size(trailing));
    TSSymbol symbol = ts_subtree_symbol(trailing);
    if (i && (result->symbol != symbol || result->start.bytes != start.bytes)) return false;
    *result = (StackPredecessor){symbol, trailing, node, start};
  }
  return true;
}

bool wb_ts_stack_predecessor_link(const StackPredecessor *previous, unsigned index, Subtree *tree, TSStateId *state) {
  const StackNode *node = previous->shared_node;
  if (!node || index >= stack_node_link_count(node)) return false;
  const StackLink *link = &stack_node_links_const(node)[index];
  *tree = link->subtree;
  *state = link->node->state;
  return true;
}

bool wb_ts_stack_after_extra(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->node->after_extra;
}

bool wb_ts_stack_take_capture_fallback(Stack *stack, StackVersion version) {
  StackHead *head = array_get(&stack->heads, version);
  bool fallback = head->capture_fallback;
  head->capture_fallback = false;
  return fallback;
}

uint32_t *wb_ts_stack_name_roles(Stack *stack, StackVersion version) {
  return &array_get(&stack->heads, version)->name_role_context_id;
}

uint32_t wb_ts_stack_extra_context(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->extra_context_id;
}

void wb_ts_stack_set_extra_context(Stack *self, StackVersion version, uint32_t context) {
  array_get(&self->heads, version)->extra_context_id = context;
}

void wb_ts_stack_restore_extra_context(Stack *self, StackVersion version) {
  StackHead *head = array_get(&self->heads, version);
  head->extra_context_id = head->node->extra_context_id;
}

uint32_t wb_ts_stack_external_scanner_state_id(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->node->scanner_state_id;
}

unsigned wb_ts_stack_error_cost(const Stack *self, StackVersion version) {
  StackHead *head = array_get(&self->heads, version);
  unsigned result = head->node->error_cost;
  if (
    head->status == StackStatusPaused ||
    (head->node->state == ERROR_STATE &&
     (head->node->link_count == 0 || !stack_node_links_const(head->node)[0].subtree.ptr))) {
    result += ERROR_COST_PER_RECOVERY;
  }
  return result;
}

uint64_t wb_ts_stack_unconfirmed_recovery(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->unconfirmed_recovery;
}

bool wb_ts_stack_has_guarded_history(const Stack *self, StackVersion version) {
  const StackHead *head = array_get(&self->heads, version);
  return head->unconfirmed_recovery && head->guarded_recovery_history;
}

void wb_ts_stack_start_recovery(Stack *self, StackVersion version, StackRecoveryCause cause) {
  StackHead *head = array_get(&self->heads, version);
  head->guarded_recovery_history = cause != StackRecoveryOrdinary || wb_ts_stack_has_guarded_history(self, version);
  head->unconfirmed_recovery = ++self->recovery_generation;
  head->recovering_rejected_guard = cause == StackRecoveryRejectedGuard;
  head->node_count_at_recovery = head->node->node_count;
}

void wb_ts_stack_confirm_recovery(Stack *self, StackVersion version) {
  StackHead *head = array_get(&self->heads, version);
  head->unconfirmed_recovery = 0;
}

unsigned wb_ts_stack_node_count_since_recovery(const Stack *self, StackVersion version) {
  const StackHead *head = array_get(&self->heads, version);
  return head->node->node_count > head->node_count_at_recovery
    ? head->node->node_count - head->node_count_at_recovery
    : 0;
}

bool wb_ts_stack_has_unconfirmed_missing_token(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->has_unconfirmed_missing_token;
}

void wb_ts_stack_set_unconfirmed_missing_token(Stack *self, StackVersion version, bool value) {
  array_get(&self->heads, version)->has_unconfirmed_missing_token = value;
}

unsigned wb_ts_stack_node_count_since_error(const Stack *self, StackVersion version) {
  StackHead *head = array_get(&self->heads, version);
  if (head->node->node_count < head->node_count_at_last_error) {
    head->node_count_at_last_error = head->node->node_count;
  }
  return head->node->node_count - head->node_count_at_last_error;
}

void wb_ts_stack_push_recovery(
  Stack *self, StackVersion version, Subtree subtree, TSStateId state,
  const TSLanguage *language
) {
  ts_assert(ts_subtree_is_error(subtree) && ts_subtree_extra(subtree));
  StackHead *head = array_get(&self->heads, version);
  StackNode *node = head->node;
  Subtree prefix = NULL_SUBTREE;
  unsigned extra_count = 0;
  while (node->state == state && node->link_count == 1 &&
         node->inline_link.node->state == state &&
         node->inline_link.subtree.ptr && ts_subtree_extra(node->inline_link.subtree)) {
    Subtree extra = node->inline_link.subtree;
    wb_ts_subtree_retain(extra);
    prefix = prefix.ptr ? wb_ts_subtree_new_extra_group(self->subtree_pool, extra, prefix, language) : extra;
    node = node->inline_link.node;
    extra_count++;
  }
  if (extra_count > 1) {
    StackLink old_link = head->node->inline_link;
    stack_node_retain(node);
    head->node->inline_link = (StackLink) {.node = node, .subtree = prefix};
    wb_ts_subtree_release(self->subtree_pool, old_link.subtree);
    stack_node_release(old_link.node, &self->node_pool, self->subtree_pool);
  } else if (prefix.ptr) {
    wb_ts_subtree_release(self->subtree_pool, prefix);
  }
  wb_ts_stack_push(self, version, subtree, state);
}

void wb_ts_stack_push(
  Stack *self,
  StackVersion version,
  Subtree subtree,
  TSStateId state
) {
  StackHead *head = array_get(&self->heads, version);
  StackNode *new_node =
    stack_node_new(head->node, subtree, state, head->extra_context_id, &self->node_pool, self->subtree_pool->role_store);
  if (!subtree.ptr) head->node_count_at_last_error = new_node->node_count;
  head->node = new_node;
}

unsigned wb_ts_stack_count_reduction(Stack *self, StackVersion version) {
  StackHead *head = array_get(&self->heads, version);
  uint32_t position = head->node->position.bytes;
  if (position != head->counted_reduction_position) {
    head->counted_reduction_position = position;
    head->counted_reductions = 0;
  }
  if (head->counted_reductions < UINT8_MAX) head->counted_reductions++;
  return head->counted_reductions;
}

void wb_ts_stack_record_ambiguous_extra(Stack *self) {
  self->has_ambiguous_extras = true;
}

forceinline StackAction pop_count_callback(void *payload, const StackIterator *iterator) {
  return iterator->subtree_count == *(unsigned *)payload
    ? StackActionPop | StackActionStop
    : StackActionNone;
}

static StackSlice stack__allocate_slice(Stack *, StackNode *, uint32_t, bool);

static bool stack__pop_count_on_single_path(
  Stack *self, StackVersion version, uint32_t count, bool allocate_parent
) {
  StackNode *head_node = array_get(&self->heads, version)->node;
  uint32_t link_steps = 0;
  uint32_t total_subtrees = 0;
  for (const StackNode *scan = head_node; count > 0; scan = scan->inline_link.node, link_steps++) {
    if (scan->link_count > 1) return false;
    if (scan->link_count == 0) {
      array_clear(&self->slices);
      array_clear(&self->iterators);
      return true;
    }
    Subtree subtree = scan->inline_link.subtree;
    total_subtrees += subtree.ptr != NULL;
    count -= !subtree.ptr || !ts_subtree_extra(subtree);
  }

  array_clear(&self->slices);
  array_clear(&self->iterators);
  StackSlice slice = stack__allocate_slice(self, head_node, total_subtrees, allocate_parent);
  StackNode *node = head_node;
  for (uint32_t i = total_subtrees; link_steps > 0; link_steps--, node = node->inline_link.node) {
    Subtree subtree = node->inline_link.subtree;
    if (!subtree.ptr) continue;
    slice.subtrees.contents[--i] = subtree;
    wb_ts_subtree_retain(subtree);
  }
  slice.version = ts_stack__add_version(self, version, node);
  array_push(&self->slices, slice);
  return true;
}

static StackSlice stack__allocate_slice(Stack *self, StackNode *head, uint32_t count, bool allocate_parent) {
  StackSlice slice = {0};
  if (!count) return slice;
  // Trailing extras leave the slice before the parent is built, changing its arena allocation size.
  Subtree last = head->inline_link.subtree;
  if (allocate_parent && last.ptr && !ts_subtree_extra(last)) {
    SubtreeHeapData *parent = wb_ts_subtree_pool_alloc_node(self->subtree_pool, count);
    slice.subtrees.contents = (Subtree *)parent - count;
    slice.in_parent = true;
  } else {
    slice.subtrees = wb_ts_subtree_array_new(self->subtree_pool, count);
  }
  slice.subtrees.size = count;
  return slice;
}

StackSliceArray wb_ts_stack_pop_count(Stack *self, StackVersion version, uint32_t count) {
  if (stack__pop_count_on_single_path(self, version, count, false)) return self->slices;
  return stack__iter(self, version, pop_count_callback, &count, (int)count, 0, NULL, NULL);
}

StackSliceArray wb_ts_stack_pop_count_for_reduce(
  Stack *self,
  StackVersion version,
  uint32_t count,
  uint32_t max_reductions,
  StackReductionStatus *reduction_status
) {
  // On a single path, compacting ambiguous extras has only one candidate to select, so the result is the same.
  return !reduction_status->accept &&
    stack__pop_count_on_single_path(self, version, count, !reduction_status->build_error)
    ? self->slices
    : stack__iter(self, version, pop_count_callback, &count, (int)count, max_reductions, reduction_status, NULL);
}

static StackNode *stack__recycle_popped_links(Stack *self, StackNode *node, Subtree *dest, uint32_t count);

// Pops `count` non-extra subtrees in place when every popped StackNode is uniquely owned,
// writing children directly into a newly allocated TreeArena node buffer.
SubtreeHeapData *wb_ts_stack_pop_count_in_place(
  Stack *self,
  StackVersion version,
  uint32_t count,
  uint32_t *out_child_count,
  SubtreeArray *trailing_extras
) {
  if (self->heads.size != 1 || self->pop_all_started) return NULL;
  StackHead *head = array_get(&self->heads, version);
  uint32_t trailing_count = 0;
  uint32_t child_count = 0;
  for (const StackNode *scan = head->node; count > 0; scan = scan->inline_link.node) {
    if (scan->link_count != 1 || scan->ref_count != 1) return NULL;
    Subtree subtree = scan->inline_link.subtree;
    if (!subtree.ptr) return NULL;
    bool is_extra = ts_subtree_extra(subtree);
    bool before_children = child_count == 0 && is_extra;
    trailing_count += before_children;
    child_count += !before_children;
    count -= !is_extra;
  }

  array_clear(trailing_extras);
  if (trailing_count > 0) {
    array_reserve(trailing_extras, trailing_count);
    trailing_extras->size = trailing_count;
  }

  SubtreeHeapData *data = wb_ts_subtree_pool_alloc_node(self->subtree_pool, child_count);
  Subtree *children = (Subtree *)data - child_count;
  StackNode *node = stack__recycle_popped_links(self, head->node, trailing_extras->contents, trailing_count);
  head->node = stack__recycle_popped_links(self, node, children, child_count);
  *out_child_count = child_count;
  return data;
}

static StackNode *stack__recycle_popped_links(
  Stack *self,
  StackNode *node,
  Subtree *dest,
  uint32_t count
) {
  for (uint32_t i = count; i > 0; i--) {
    StackLink link = node->inline_link;
    dest[i - 1] = link.subtree;
    stack_node_recycle(&self->node_pool, node);
    node = link.node;
  }
  return node;
}

forceinline StackAction pop_error_callback(void *payload, const StackIterator *iterator) {
  if (iterator->subtrees.size == 0) return StackActionNone;
  bool *found_error = payload;
  if (*found_error || !ts_subtree_is_error(*array_get(&iterator->subtrees, 0))) return StackActionStop;
  *found_error = true;
  return StackActionPop | StackActionStop;
}

SubtreeArray wb_ts_stack_pop_error(Stack *self, StackVersion version) {
  StackNode *node = array_get(&self->heads, version)->node;
  stack_node_expand_extra_groups(self, node);
  const StackLink *links = stack_node_links_const(node);
  for (unsigned i = 0; i < stack_node_link_count(node); i++) {
    if (links[i].subtree.ptr && ts_subtree_is_error(links[i].subtree)) {
      bool found_error = false;
      StackSliceArray pop = stack__iter(self, version, pop_error_callback, &found_error, 1, 0, NULL, NULL);
      if (pop.size > 0) {
        ts_assert(pop.size == 1);
        wb_ts_stack_renumber_version(self, array_get(&pop, 0)->version, version);
        return array_get(&pop, 0)->subtrees;
      }
      break;
    }
  }
  return (SubtreeArray) {.size = 0};
}

forceinline StackAction pop_all_callback(void *payload, const StackIterator *iterator) {
  (void)payload;
  return iterator->node->link_count == 0 ? StackActionPop : StackActionNone;
}

bool wb_ts_stack_pop_all(
  Stack *self,
  StackVersion version,
  StackSliceArray *result,
  StackProgressCallback callback,
  void *payload
) {
  array_swap(&self->iterators, &self->pop_all_iterators);
  array_swap(&self->slices, &self->pop_all_slices);
  StackIterationProgress progress = {
    .callback = callback,
    .payload = payload,
  };
  *result = stack__iter(self, version, pop_all_callback, NULL, 0, 0, NULL, &progress);
  self->pop_all_started = progress.canceled;
  array_swap(&self->iterators, &self->pop_all_iterators);
  array_swap(&self->slices, &self->pop_all_slices);
  return !progress.canceled;
}

typedef struct {
  Stack *stack;
  StackSummary *summary;
  unsigned max_depth;
  unsigned guard_node_limit;
} SummarizeStackSession;

forceinline StackAction summarize_stack_callback(void *payload, const StackIterator *iterator) {
  SummarizeStackSession *session = payload;
  TSStateId state = iterator->node->state;
  unsigned depth = iterator->subtree_count;
  if (depth > session->max_depth) return StackActionStop;
  // Retrying inside a failed repair can consume a statement that another stack is already parsing.
  if (session->guard_node_limit && iterator->node->node_count >= session->guard_node_limit) return StackActionNone;
  for (unsigned i = session->summary->size - 1; i + 1 > 0; i--) {
    StackSummaryEntry entry = *array_get(session->summary, i);
    if (entry.depth < depth) break;
    if (entry.depth == depth && entry.state == state) return StackActionNone;
  }
  bool has_root_subtree = false;
  StackNode *node = stack__skip_extra_chains(session->stack, iterator->node);
  const StackLink *links = stack_node_links_const(node);
  for (unsigned i = 0; i < stack_node_link_count(node); i++) {
    StackLink link = links[i];
    if (link.subtree.ptr && link.node->state == 1 &&
        ts_subtree_has_completed_prefix(link.subtree)) {
      has_root_subtree = true;
    }
  }
  array_push(session->summary, ((StackSummaryEntry) {
    .position = iterator->node->position,
    .depth = depth,
    .state = state,
    .has_root_subtree = has_root_subtree,
    .node_count = iterator->node->node_count,
  }));
  return StackActionNone;
}

void wb_ts_stack_record_summary(Stack *self, StackVersion version, unsigned max_depth) {
  StackSummary summary = wb_ts_stack_current_summary(self, version, max_depth);
  StackHead *head = array_get(&self->heads, version);
  if (head->summary) {
    array_delete(head->summary);
  } else {
    head->summary = ts_malloc(sizeof(StackSummary));
  }
  *head->summary = summary;
}

bool wb_ts_stack_has_guard_repair(const Stack *self, StackVersion version) {
  const StackHead *head = array_get(&self->heads, version);
  return head->unconfirmed_recovery && head->recovering_rejected_guard;
}

static inline bool stack_head_is_recovery_peer(const StackHead *head, const StackHead *other) {
  return other->status == StackStatusActive && other->node->state != ERROR_STATE &&
    other->unconfirmed_recovery != head->unconfirmed_recovery;
}

bool wb_ts_stack_guard_recovery_waits(const Stack *self, StackVersion version) {
  const StackHead *head = array_get(&self->heads, version);
  if (head->node->state != ERROR_STATE || !head->recovering_rejected_guard || !head->unconfirmed_recovery) return false;
  for (unsigned i = 0; i < self->heads.size; i++) {
    const StackHead *other = array_get(&self->heads, i);
    if (stack_head_is_recovery_peer(head, other) &&
        other->node->position.bytes < head->node->position.bytes) return true;
  }
  return false;
}

unsigned wb_ts_stack_guard_recovery_limit(const Stack *self, StackVersion version) {
  const StackHead *head = array_get(&self->heads, version);
  if (!head->recovering_rejected_guard || !head->unconfirmed_recovery) return 0;
  for (unsigned i = 0; i < self->heads.size; i++) {
    const StackHead *other = array_get(&self->heads, i);
    if (stack_head_is_recovery_peer(head, other) &&
        other->node->position.bytes >= head->node->position.bytes) return head->node_count_at_recovery;
  }
  return 0;
}

StackSummary wb_ts_stack_current_summary(Stack *self, StackVersion version, unsigned max_depth) {
  StackSummary summary = array_new();
  SummarizeStackSession session = {
    .stack = self,
    .summary = &summary,
    .max_depth = max_depth,
    .guard_node_limit = wb_ts_stack_guard_recovery_limit(self, version),
  };
  stack__iter(self, version, summarize_stack_callback, &session, -1, 0, NULL, NULL);
  return summary;
}

StackSummary *wb_ts_stack_get_summary(Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->summary;
}

TSRoleRank wb_ts_stack_dynamic_precedence(Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->node->dynamic_precedence;
}

bool wb_ts_stack_has_advanced_since_error(const Stack *self, StackVersion version) {
  const StackHead *head = array_get(&self->heads, version);
  const StackNode *node = head->node;
  if (node->error_cost == 0) return true;
  while (node) {
    if (node->link_count > 0) {
      const StackLink *links = stack_node_links_const(node);
      Subtree subtree = links[0].subtree;
      if (subtree.ptr) {
        if (ts_subtree_total_bytes(subtree) > 0) {
          return true;
        } else if (
          node->node_count > head->node_count_at_last_error &&
          ts_subtree_error_cost(subtree) == 0
        ) {
          node = links[0].node;
          continue;
        }
      }
    }
    break;
  }
  return false;
}

void wb_ts_stack_remove_version(Stack *self, StackVersion version) {
  stack_head_delete(array_get(&self->heads, version), &self->node_pool, self->subtree_pool);
  array_erase(&self->heads, version);
}

void wb_ts_stack_renumber_version(Stack *self, StackVersion v1, StackVersion v2) {
  if (v1 == v2) return;
  ts_assert(v2 < v1);
  ts_assert((uint32_t)v1 < self->heads.size);
  StackHead *source_head = array_get(&self->heads, v1);
  StackHead *target_head = array_get(&self->heads, v2);
  if (target_head->summary && !source_head->summary) {
    source_head->summary = target_head->summary;
    target_head->summary = NULL;
  }
  stack_head_delete(target_head, &self->node_pool, self->subtree_pool);
  *target_head = *source_head;
  array_erase(&self->heads, v1);
}

void wb_ts_stack_swap_versions(Stack *self, StackVersion v1, StackVersion v2) {
  StackHead temporary_head = *array_get(&self->heads, v1);
  *array_get(&self->heads, v1) = *array_get(&self->heads, v2);
  *array_get(&self->heads, v2) = temporary_head;
}

StackVersion wb_ts_stack_copy_version(Stack *self, StackVersion version) {
  ts_assert(version < self->heads.size);
  StackHead version_head = *array_get(&self->heads, version);
  array_push(&self->heads, version_head);
  StackHead *head = array_back(&self->heads);
  stack_node_retain(head->node);
  head->summary = NULL;
  return self->heads.size - 1;
}

static bool stack__completed_role_links(const StackHead *left, const StackHead *right, StackCapture *pair) {
  const StackNode *a = left->node, *b = right->node;
  if (left->unconfirmed_recovery || right->unconfirmed_recovery ||
      left->has_unconfirmed_missing_token || right->has_unconfirmed_missing_token || a->error_cost) return false;
  if (a->link_count != 1 || b->link_count != 1) return false;
  StackLink x = a->inline_link, y = b->inline_link;
  // A merge after shifting the lookahead sees the competing completed constituent one link down.
  if (x.subtree.ptr && y.subtree.ptr && !ts_subtree_child_count(x.subtree) &&
      !ts_subtree_child_count(y.subtree) && stack__subtree_matches(x.subtree, y.subtree)) {
    a = x.node;
    b = y.node;
    if (a == b || a->link_count != 1 || b->link_count != 1 || !stack_node__can_merge_predecessors(a, b)) return false;
    x = a->inline_link;
    y = b->inline_link;
    pair->opening = a->position.bytes;
  }
  Subtree first = x.subtree, second = y.subtree;
  if (x.node != y.node || !first.ptr || !second.ptr || !ts_subtree_child_count(first) || !ts_subtree_child_count(second)) return false;
  if (ts_subtree_error_cost(first) || ts_subtree_error_cost(second) || ts_subtree_extra(first) || ts_subtree_extra(second)) return false;
  if (ts_subtree_symbol(first) != ts_subtree_symbol(second) ||
      ts_subtree_padding(first).bytes != ts_subtree_padding(second).bytes ||
      ts_subtree_size(first).bytes != ts_subtree_size(second).bytes) return false;
  pair->preferred = first;
  pair->fallback = second;
  return true;
}

static int stack__preferred_completed_role_path(const Stack *stack, const StackHead *left, const StackHead *right) {
  StackCapture pair = {0};
  if (!stack__completed_role_links(left, right, &pair)) return 0;
  const TSNameRoleStore *store = stack->subtree_pool->role_store;
  TSRoleRank first = ts_subtree_dynamic_precedence(pair.preferred), second = ts_subtree_dynamic_precedence(pair.fallback);
  if (first == second) return 0;
  TSRoleTuple l = ts_rank_tuple(store, first), r = ts_rank_tuple(store, second);
  if (l.cost != r.cost || l.capture_fallbacks != r.capture_fallbacks) return 0;
  if (ts_rank_better(store, second, first)) return 1;
  return ts_rank_better(store, first, second) ? -1 : 0;
}

static bool stack__same_small_subtree(Subtree a, Subtree b);
static bool stack__best_completed_rank(const Stack *stack, const StackNode *node, StackNode *predecessor,
                                       Subtree reference, TSRoleRank *best);

// code-gauge-allow functionCognitiveComplexity -- compare bounded common suffixes before their completed alternatives
static int stack__preferred_budget_path(const Stack *stack, const StackHead *left, const StackHead *right, bool prefer_local_path) {
  const StackNode *a = left->node, *b = right->node;
  const TSNameRoleStore *store = stack->subtree_pool->role_store;
  TSRoleTuple l = ts_rank_tuple(store, a->dynamic_precedence), r = ts_rank_tuple(store, b->dynamic_precedence);
  if (l.cost != r.cost ? prefer_local_path : l.capture_fallbacks != r.capture_fallbacks) {
    return ts_rank_better(store, a->dynamic_precedence, b->dynamic_precedence) ? -1 : 1;
  }
  if (left->unconfirmed_recovery || right->unconfirmed_recovery ||
      left->has_unconfirmed_missing_token || right->has_unconfirmed_missing_token || a->error_cost) return 0;
  for (unsigned depth = 0; depth < MAX_PREFERRED_PATH_STEPS; depth++) {
    if (!a->link_count || !b->link_count) return 0;
    const StackLink *x = stack_node_links_const(a), *y = stack_node_links_const(b);
    if (a->link_count == 1 && b->link_count == 1 && stack__same_small_subtree(x[0].subtree, y[0].subtree)) {
      a = x[0].node; b = y[0].node;
      if (a == b || !stack_node__can_merge_predecessors(a, b)) return 0;
      continue;
    }
    if (!x[0].subtree.ptr || !ts_subtree_child_count(x[0].subtree)) return 0;
    Subtree reference = x[0].subtree;
    TSRoleRank best[2];
    if (!stack__best_completed_rank(stack, a, x[0].node, reference, &best[0]) ||
        !stack__best_completed_rank(stack, b, x[0].node, reference, &best[1])) return 0;
    if (ts_rank_tuple(store, best[0]).cost != ts_rank_tuple(store, best[1]).cost) return 0;
    if (ts_rank_better(store, best[1], best[0])) return 1;
    return ts_rank_better(store, best[0], best[1]) ? -1 : 0;
  }
  return 0;
}

static bool stack__same_list_boundary(Subtree tree, Subtree reference) {
  if (!ts_subtree_repeat_depth(tree) && !ts_subtree_repeat_depth(reference)) return true;
  if (ts_subtree_symbol(tree) != ts_subtree_symbol(reference) ||
      ts_subtree_child_count(tree) != 2 || ts_subtree_child_count(reference) != 2) return false;
  // The surrounding spans already match. The last item must also start at the same byte.
  return ts_subtree_total_bytes(ts_subtree_children(tree)[1]) ==
    ts_subtree_total_bytes(ts_subtree_children(reference)[1]);
}

static bool stack__best_completed_rank(const Stack *stack, const StackNode *node, StackNode *predecessor,
                                       Subtree reference, TSRoleRank *best) {
  const StackLink *links = stack_node_links_const(node);
  for (unsigned i = 0; i < stack_node_link_count(node); i++) {
    Subtree tree = links[i].subtree;
    if (links[i].node != predecessor || !tree.ptr || !ts_subtree_child_count(tree) ||
        ts_subtree_error_cost(tree) || ts_subtree_extra(tree) || !stack__same_list_boundary(tree, reference) ||
        !stack__same_byte_lengths(tree, reference)) return false;
    TSRoleRank rank = ts_subtree_dynamic_precedence(tree);
    if (!i || ts_rank_better(stack->subtree_pool->role_store, rank, *best)) *best = rank;
  }
  return true;
}

static bool stack__same_small_subtree(Subtree a, Subtree b) {
  Subtree left[MAX_PREFERRED_SUBTREE_NODES] = {a}, right[MAX_PREFERRED_SUBTREE_NODES] = {b};
  unsigned pending = 1, visited = 0;
  while (pending) {
    a = left[--pending]; b = right[pending];
    if (!a.ptr || !b.ptr) return false;
    if (a.bits == b.bits) continue;
    if (++visited > MAX_PREFERRED_SUBTREE_NODES || !stack__subtree_matches(a, b) || ts_subtree_error_cost(a) || ts_subtree_error_cost(b) ||
        ts_subtree_production_id(a) != ts_subtree_production_id(b) ||
        ts_subtree_dynamic_precedence(a) != ts_subtree_dynamic_precedence(b)) return false;
    uint32_t count = ts_subtree_child_count(a);
    if (count != ts_subtree_child_count(b) || count > MAX_PREFERRED_SUBTREE_NODES - pending) return false;
    for (uint32_t i = 0; i < count; i++) {
      left[pending] = ts_subtree_children(a)[i];
      right[pending++] = ts_subtree_children(b)[i];
    }
  }
  return true;
}

static bool stack__same_lexical_context(const StackHead *left, const StackHead *right) {
  return left->node->after_extra == right->node->after_extra &&
    left->node->scanner_state_id == right->node->scanner_state_id && left->extra_context_id == right->extra_context_id;
}

static bool stack__same_parse_state(const StackHead *head1, const StackHead *head2) {
  return
    head1->status == StackStatusActive &&
    head2->status == StackStatusActive &&
    head1->node->state == head2->node->state &&
    head1->node->position.bytes == head2->node->position.bytes &&
    head1->node->error_cost == head2->node->error_cost &&
    stack__same_lexical_context(head1, head2);
}

typedef struct {
  uint32_t role_context;
  int preferred;
} StackMerge;

static bool stack__both_parameter_paths_penalized(const Stack *, const StackNode *, const StackNode *);
static int stack__preferred_parameters(const Stack *, const StackNode *, const StackNode *, StackParameterChoice);

static bool stack__prepare_merge(Stack *self, StackHead *head1, StackHead *head2, StackMerge *merge, StackRoleJoinMode mode) {
  *merge = (StackMerge){.role_context = head1->name_role_context_id};
  if (!stack__same_parse_state(head1, head2)) return false;
  if (mode == StackRoleJoinExact && head1->capture_fallback != head2->capture_fallback) return false;
  if (merge->role_context == head2->name_role_context_id) return true;
  bool clean = head1->node->state != ERROR_STATE && !head1->node->error_cost;
  merge->preferred = stack__preferred_completed_role_path(self, head1, head2);
  StackRolePreference preference = {0};
  if (!self->join_name_roles(self->name_role_payload, &merge->role_context, head2->name_role_context_id,
                             clean ? mode : StackRoleJoinRecovery, &preference)) return false;
  if (preference.parameters && stack__both_parameter_paths_penalized(self, head1->node, head2->node)) return false;
  if (merge->preferred || mode != StackRoleJoinAgreement || !clean) return true;
  if (preference.parameters) {
    merge->preferred = stack__preferred_parameters(self, head1->node, head2->node, preference.parameters);
    return merge->preferred != 0;
  }
  merge->preferred = stack__preferred_budget_path(self, head1, head2, preference.local);
  return true;
}

static bool stack__both_parameter_paths_penalized(const Stack *stack, const StackNode *a, const StackNode *b) {
  const TSNameRoleStore *store = stack->subtree_pool->role_store;
  TSRoleTuple l = ts_rank_tuple(store, a->dynamic_precedence), r = ts_rank_tuple(store, b->dynamic_precedence);
  // A capture fallback inherits its penalty from an earlier choice, including outside a callback.
  return l.score < 0 && r.score < 0 && !l.capture_fallbacks && !r.capture_fallbacks;
}

static bool stack__has_unpenalized_link(const TSNameRoleStore *, const StackNode *);

static int stack__preferred_parameters(const Stack *stack, const StackNode *a, const StackNode *b,
                                       StackParameterChoice choice) {
  if (a->link_count != 1 || b->link_count != 1 ||
      !stack_node__can_merge_predecessors(a->inline_link.node, b->inline_link.node)) return 0;
  if (choice == StackParametersRight) return 1;
  if (choice == StackParametersLeft || a->dynamic_precedence == b->dynamic_precedence) return -1;
  const TSNameRoleStore *store = stack->subtree_pool->role_store;
  int preferred = ts_rank_better(store, b->dynamic_precedence, a->dynamic_precedence) ? 1 : -1;
  // A later use can reveal which identifier is a type when both competing declarations are penalized.
  for (unsigned depth = 0; depth < MAX_PREFERRED_PATH_STEPS; depth++) {
    if (a->link_count != 1 || b->link_count != 1 ||
        !stack__same_small_subtree(a->inline_link.subtree, b->inline_link.subtree)) break;
    a = a->inline_link.node;
    b = b->inline_link.node;
  }
  return stack__has_unpenalized_link(store, a) || stack__has_unpenalized_link(store, b) ? preferred : 0;
}

static bool stack__has_unpenalized_link(const TSNameRoleStore *store, const StackNode *node) {
  const StackLink *links = stack_node_links_const(node);
  for (unsigned i = 0; i < stack_node_link_count(node); i++) {
    Subtree tree = links[i].subtree;
    if (tree.ptr && ts_grammar_score(store, ts_subtree_dynamic_precedence(tree)) >= 0) return true;
  }
  return false;
}

bool wb_ts_stack_can_merge(Stack *self, StackVersion version1, StackVersion version2) {
  StackMerge merge;
  return stack__prepare_merge(self, array_get(&self->heads, version1), array_get(&self->heads, version2), &merge, StackRoleJoinExact);
}

static bool stack__merge_prepared(Stack *self, StackVersion version1, StackVersion version2,
                                  StackMerge merge, StackVersion *discarded) {
  StackHead *head1 = array_get(&self->heads, version1);
  StackHead *head2 = array_get(&self->heads, version2);
  if (merge.preferred || (head1->node->error_cost && ts_subtree_pool_exceeds_work_budget(self->subtree_pool))) {
    if (discarded) *discarded = merge.preferred > 0 ? version1 : version2;
    if (merge.preferred > 0) wb_ts_stack_swap_versions(self, version1, version2);
    wb_ts_stack_remove_version(self, version2);
    return true;
  }
  head1->name_role_context_id = merge.role_context;
  head1->capture_fallback &= head2->capture_fallback;
  stack_node_expand_extra_groups(self, head1->node);
  stack_node_expand_extra_groups(self, head2->node);
  head1->guarded_recovery_history |= wb_ts_stack_has_guarded_history(self, version2);
  head1->recovering_rejected_guard &= head2->recovering_rejected_guard &&
    head1->unconfirmed_recovery == head2->unconfirmed_recovery;
  if (!head2->unconfirmed_recovery) head1->unconfirmed_recovery = 0;
  const StackLink *links2 = stack_node_links_const(head2->node);
  for (uint32_t i = 0; i < stack_node_link_count(head2->node); i++) {
    stack_node_add_link(self, head1->node, links2[i]);
  }
  if (head1->node->state == ERROR_STATE) {
    head1->node_count_at_last_error = head1->node->node_count;
  }
  if (discarded) *discarded = version2;
  wb_ts_stack_remove_version(self, version2);
  return true;
}

Subtree wb_ts_stack_reduction_leaf(const Stack *self, StackVersion version, Length *start) {
  const StackNode *node = array_get(&self->heads, version)->node;
  while (node->link_count == 1) {
    StackLink link = node->inline_link;
    if (!link.subtree.ptr) break;
    if (!ts_subtree_extra(link.subtree)) {
      *start = length_sub(node->position, ts_subtree_size(link.subtree));
      return link.subtree;
    }
    node = link.node;
  }
  return NULL_SUBTREE;
}

static bool stack__pack_capture(Stack *self, StackHead *left, StackHead *right, StackMerge *merge) {
  StackCapture pair = {0};
  if (!self->subtree_pool->role_store || left->name_role_context_id == right->name_role_context_id ||
      left->node->state == ERROR_STATE || !stack__same_parse_state(left, right) ||
      !stack__completed_role_links(left, right, &pair) || !pair.opening) return false;
  const TSNameRoleStore *store = self->subtree_pool->role_store;
  TSRoleTuple a = ts_rank_tuple(store, ts_subtree_dynamic_precedence(pair.preferred));
  TSRoleTuple b = ts_rank_tuple(store, ts_subtree_dynamic_precedence(pair.fallback));
  if (a.cost != b.cost || a.capture_fallbacks == b.capture_fallbacks) return false;
  bool reverse = a.capture_fallbacks > b.capture_fallbacks;
  uint32_t delta = reverse ? a.capture_fallbacks - b.capture_fallbacks : b.capture_fallbacks - a.capture_fallbacks;
  if (delta != 1) return false;
  StackHead *winner = reverse ? right : left, *alternative = reverse ? left : right;
  if (reverse) {
    Subtree first = pair.preferred;
    pair.preferred = pair.fallback;
    pair.fallback = first;
  }
  uint32_t context = self->pack_capture(self->name_role_payload, winner->name_role_context_id,
                                        alternative->name_role_context_id, pair);
  if (!context) return false;
  winner->name_role_context_id = context;
  merge->preferred = reverse ? 1 : -1;
  return true;
}

bool wb_ts_stack_merge(Stack *self, StackVersion version1, StackVersion version2) {
  StackHead *left = array_get(&self->heads, version1), *right = array_get(&self->heads, version2);
  StackMerge merge;
  if (!stack__prepare_merge(self, left, right, &merge, StackRoleJoinExact) &&
      !stack__pack_capture(self, left, right, &merge)) {
    if (merge.preferred && left->node->state != ERROR_STATE) {
      StackHead *winner = merge.preferred > 0 ? right : left;
      StackHead *alternative = merge.preferred > 0 ? left : right;
      if (self->prefers_capture(self->name_role_payload, winner->name_role_context_id, alternative->name_role_context_id)) {
        alternative->capture_fallback = true;
      }
    }
    return false;
  }
  return stack__merge_prepared(self, version1, version2, merge, NULL);
}

bool wb_ts_stack_merge_into_earlier_version(Stack *self, StackVersion version, StackVersion excluded) {
  const StackHead *head = array_get(&self->heads, version);
  if (head->status != StackStatusActive) return false;
  TSStateId state = head->node->state;
  uint32_t position = head->node->position.bytes;
  for (StackVersion i = 0; i < version; i++) {
    const StackNode *node = array_get(&self->heads, i)->node;
    if (node->state != state || node->position.bytes != position || i == excluded) continue;
    if (wb_ts_stack_merge(self, i, version)) return true;
  }
  return false;
}

static bool stack__is_viable_budget_head(const StackHead *head) {
  return head->status == StackStatusActive && head->node->state != ERROR_STATE && !head->has_unconfirmed_missing_token;
}

static bool stack__is_clean_budget_head(const StackHead *head) {
  return stack__is_viable_budget_head(head) && !head->node->error_cost && !head->unconfirmed_recovery;
}

static uint32_t stack__most_distinct_environment(Stack *self, uint32_t selected) {
  uint32_t best = UINT32_MAX, best_depth = UINT32_MAX;
  for (uint32_t i = 0; i < self->budget_candidates.size; i++) {
    BudgetCandidate *candidate = array_get(&self->budget_candidates, i);
    if (candidate->depth == UINT32_MAX) continue;
    uint32_t depth = self->shared_depth(self->name_role_payload, selected, candidate->context);
    if (depth > candidate->depth) candidate->depth = depth;
    if (candidate->depth < best_depth) {
      best = i;
      best_depth = candidate->depth;
    }
  }
  return best;
}

static uint32_t stack__seed_budget_environments(Stack *self, unsigned limit) {
  uint32_t best = 0;
  // These histories already qualify by rank. Spend the separate allowance on
  // environments those histories do not represent.
  for (unsigned i = 0; i < limit; i++) {
    best = stack__most_distinct_environment(self, array_get(&self->budget_candidates, i)->context);
    if (best == UINT32_MAX) break;
  }
  return best;
}

enum { BudgetUnseen, BudgetDiscard, BudgetKeep };

static bool stack__new_budget_environment(Stack *self, StackVersion version, unsigned limit, StackBudgetChoices *choices) {
  if (choices) {
    if (!choices->size) array_grow_by(choices, self->heads.size);
    uint8_t choice = *array_get(choices, version);
    if (choice != BudgetUnseen) return choice == BudgetKeep;
  }
  const StackHead *head = array_get(&self->heads, version);
  array_clear(&self->budget_candidates);
  for (StackVersion i = 0; i < self->heads.size; i++) {
    const StackHead *other = array_get(&self->heads, i);
    if (other->node->state != head->node->state || other->node->error_cost > head->node->error_cost ||
        !stack__is_viable_budget_head(other) || !stack__same_lexical_context(head, other)) continue;
    array_push(&self->budget_candidates, ((BudgetCandidate){i, other->name_role_context_id, 0}));
    if (choices) *array_get(choices, i) = BudgetDiscard;
  }
  uint32_t best = stack__seed_budget_environments(self, limit);
  for (unsigned n = 0; n < limit && best != UINT32_MAX; n++) {
    BudgetCandidate winner = *array_get(&self->budget_candidates, best);
    if (choices) *array_get(choices, winner.version) = BudgetKeep;
    else if (winner.version == version) return true;
    best = stack__most_distinct_environment(self, winner.context);
  }
  return choices && *array_get(choices, version) == BudgetKeep;
}

bool wb_ts_stack_is_first_viable_version_in_state(
  Stack *self, StackVersion version, unsigned role_limit, bool compare_recoveries, StackBudgetChoices *choices
) {
  const StackHead *head = array_get(&self->heads, version);
  if (!stack__is_viable_budget_head(head)) return false;
  bool retain_role_histories = stack__is_clean_budget_head(head);
  StackVersion count = head->node->error_cost ? self->heads.size : version;
  uint32_t earlier_in_state = 0, earlier_in_lexical_context = 0;
  for (StackVersion i = 0; i < count; i++) {
    const StackHead *other = array_get(&self->heads, i);
    if (other->node->state != head->node->state || !stack__is_viable_budget_head(other)) continue;
    if (i < version && ++earlier_in_state >= self->state_count) return false;
    if (!stack__same_lexical_context(head, other)) continue;
    if (i < version && other->node->error_cost <= head->node->error_cost) earlier_in_lexical_context++;
    if (compare_recoveries && head->unconfirmed_recovery &&
        head->unconfirmed_recovery != other->unconfirmed_recovery) continue;
    if (retain_role_histories && head->name_role_context_id != other->name_role_context_id) continue;
    if (other->node->error_cost < head->node->error_cost ||
        (i < version && other->node->error_cost == head->node->error_cost)) return false;
  }
  return earlier_in_lexical_context < role_limit ||
    (retain_role_histories && stack__new_budget_environment(self, version, role_limit, choices));
}

// code-gauge-allow functionCognitiveComplexity -- a reduction can retire only one compatible existing head while its own slice indices remain live
StackVersion wb_ts_stack_overflow_alternative(Stack *self, StackVersion count, StackVersion current) {
  if (!self->subtree_pool->role_store) return STACK_VERSION_NONE;
  for (StackVersion i = count; i-- > 1;) {
    StackHead *later = array_get(&self->heads, i);
    if (i == current || !stack__is_clean_budget_head(later)) continue;
    for (StackVersion j = 0; j < i; j++) {
      StackHead *earlier = array_get(&self->heads, j);
      StackMerge merge;
      if (!stack__is_clean_budget_head(earlier) ||
          !stack__prepare_merge(self, earlier, later, &merge, StackRoleJoinAgreement)) continue;
      StackVersion loser = merge.preferred > 0 ? j : i;
      if (loser != current) return loser;
    }
  }
  return STACK_VERSION_NONE;
}

bool wb_ts_stack_merge_binding_alternatives(Stack *self, StackVersion *discarded) {
  if (!self->subtree_pool->role_store) return false;
  StackVersion count = wb_ts_stack_version_count(self);
  StackVersion left = STACK_VERSION_NONE, right = STACK_VERSION_NONE;
  StackMerge fallback = {0};
  for (StackVersion i = 1; i < count; i++) {
    for (StackVersion j = 0; j < i; j++) {
      StackHead *a = array_get(&self->heads, j), *b = array_get(&self->heads, i);
      StackMerge merge;
      if (!stack__prepare_merge(self, a, b, &merge, StackRoleJoinAgreement)) continue;
      if (merge.preferred) return stack__merge_prepared(self, j, i, merge, discarded);
      if (left == STACK_VERSION_NONE) {
        left = j;
        right = i;
        fallback = merge;
      }
    }
  }
  if (left == STACK_VERSION_NONE) return false;
  if (wb_ts_stack_merge(self, left, right)) {
    *discarded = STACK_VERSION_NONE;
    return true;
  }
  return stack__merge_prepared(self, left, right, fallback, discarded);
}

void wb_ts_stack_halt(Stack *self, StackVersion version) {
  array_get(&self->heads, version)->status = StackStatusHalted;
}

void wb_ts_stack_pause(Stack *self, StackVersion version, LookaheadToken lookahead) {
  StackHead *head = array_get(&self->heads, version);
  head->status = StackStatusPaused;
  unsigned node_count = wb_ts_stack_node_count_since_error(self, version);
  lookahead.node_count_since_error = node_count < UINT16_MAX ? node_count : UINT16_MAX;
  head->lookahead_when_paused = lookahead;
  head->node_count_at_last_error = head->node->node_count;
}

bool wb_ts_stack_is_active(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->status == StackStatusActive;
}

bool wb_ts_stack_is_halted(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->status == StackStatusHalted;
}

bool wb_ts_stack_is_paused(const Stack *self, StackVersion version) {
  return array_get(&self->heads, version)->status == StackStatusPaused;
}

LookaheadToken wb_ts_stack_resume(Stack *self, StackVersion version) {
  StackHead *head = array_get(&self->heads, version);
  ts_assert(head->status == StackStatusPaused);
  LookaheadToken result = head->lookahead_when_paused;
  head->status = StackStatusActive;
  head->lookahead_when_paused = NULL_LOOKAHEAD;
  return result;
}

void wb_ts_stack_set_state_count(Stack *self, uint32_t state_count) {
  self->state_count = state_count;
}

void wb_ts_stack_clear(Stack *self) {
  stack__clear_pop_all(self);
  self->has_ambiguous_extras = false;
  for (uint32_t i = 0; i < self->extra_chains.size; i++) {
    stack_node_release(array_get(&self->extra_chains, i)->start, &self->node_pool, self->subtree_pool);
  }
  array_clear(&self->extra_chains);
  stack_node_retain(self->base_node);
  for (uint32_t i = 0; i < self->heads.size; i++) {
    stack_head_delete(array_get(&self->heads, i), &self->node_pool, self->subtree_pool);
  }
  array_clear(&self->heads);
  self->recovery_generation = 0;
  array_push(&self->heads, ((StackHead) {
    .node = self->base_node,
    .status = StackStatusActive,
    .lookahead_when_paused = NULL_LOOKAHEAD,
  }));
}

bool wb_ts_stack_print_dot_graph(Stack *self, const TSLanguage *language, FILE *f) {
  array_reserve(&self->iterators, 32);
  if (!f) f = stderr;

  fprintf(f, "digraph stack {\n");
  fprintf(f, "rankdir=\"RL\";\n");
  fprintf(f, "edge [arrowhead=none]\n");

  Array(StackNode *) visited_nodes = array_new();

  array_clear(&self->iterators);
  for (uint32_t i = 0; i < self->heads.size; i++) {
    StackHead *head = array_get(&self->heads, i);
    if (head->status == StackStatusHalted) continue;

    fprintf(f, "node_head_%u [shape=none, label=\"\"]\n", i);
    fprintf(f, "node_head_%u -> node_%p [", i, (void *)head->node);

    if (head->status == StackStatusPaused) {
      fprintf(f, "color=red ");
    }
    fprintf(f,
      "label=%u, fontcolor=blue, weight=10000, labeltooltip=\"node_count: %u\nerror_cost: %u",
      i,
      wb_ts_stack_node_count_since_error(self, i),
      wb_ts_stack_error_cost(self, i)
    );

    if (head->summary) {
      fprintf(f, "\nsummary:");
      for (uint32_t j = 0; j < head->summary->size; j++) fprintf(f, " %u", array_get(head->summary, j)->state);
    }

    if (head->node->scanner_state_id != 0) {
      fprintf(f, "\nexternal_scanner_state_id: %u", head->node->scanner_state_id);
    }

    fprintf(f, "\"]\n");
    array_push(&self->iterators, ((StackIterator) {
      .node = head->node
    }));
  }

  bool all_iterators_done = false;
  while (!all_iterators_done) {
    all_iterators_done = true;

    for (uint32_t i = 0; i < self->iterators.size; i++) {
      StackIterator iterator = *array_get(&self->iterators, i);
      StackNode *node = iterator.node;

      for (uint32_t j = 0; j < visited_nodes.size; j++) {
        if (*array_get(&visited_nodes, j) == node) {
          node = NULL;
          break;
        }
      }

      if (!node) continue;
      all_iterators_done = false;

      const StackLink *links = stack_node_links_const(node);
      fprintf(f, "node_%p [", (void *)node);
      if (node->state == ERROR_STATE) {
        fprintf(f, "label=\"?\"");
      } else if (
        node->link_count == 1 &&
        links[0].subtree.ptr &&
        ts_subtree_extra(links[0].subtree)
      ) {
        fprintf(f, "shape=point margin=0 label=\"\"");
      } else {
        fprintf(f, "label=\"%d\"", node->state);
      }

      fprintf(f, " tooltip=\"position: %u,%u\nnode_count:%u\nerror_cost: %u\ndynamic_precedence: %d\"];\n",
              node->position.extent.row + 1, node->position.extent.column, node->node_count, node->error_cost,
              ts_grammar_score(self->subtree_pool->role_store, node->dynamic_precedence));

      for (unsigned j = 0; j < stack_node_link_count(node); j++) {
        StackLink link = links[j];
        fprintf(f, "node_%p -> node_%p [", (void *)node, (void *)link.node);
        if (link.subtree.ptr && ts_subtree_extra(link.subtree)) fprintf(f, "fontcolor=gray ");

        if (!link.subtree.ptr) {
          fprintf(f, "color=red");
        } else {
          fprintf(f, "label=\"");
          bool quoted = ts_subtree_visible(link.subtree) && !ts_subtree_named(link.subtree);
          if (quoted) fprintf(f, "'");
          ts_language_write_symbol_as_dot_string(language, f, ts_subtree_symbol(link.subtree));
          if (quoted) fprintf(f, "'");
          fprintf(f, "\"");
          fprintf(
            f, "labeltooltip=\"error_cost: %u\ndynamic_precedence: %" PRId32 "\"",
            ts_subtree_error_cost(link.subtree),
            ts_grammar_score(self->subtree_pool->role_store, ts_subtree_dynamic_precedence(link.subtree)));
        }

        fprintf(f, "];\n");

        StackIterator *next_iterator;
        if (j == 0) {
          next_iterator = array_get(&self->iterators, i);
        } else {
          array_push(&self->iterators, iterator);
          next_iterator = array_back(&self->iterators);
        }
        next_iterator->node = link.node;
      }

      array_push(&visited_nodes, node);
    }
  }

  fprintf(f, "}\n");

  array_delete(&visited_nodes);
  return true;
}

#undef forceinline

static void stack_node_expand_extra_groups(Stack *stack, StackNode *node) {
  StackLink *links = stack_node_links(node);
  for (unsigned i = 0; i < stack_node_link_count(node); i++) {
    StackLink *link = &links[i];
    while (ts_subtree_stack_link_count(link->subtree) > 1) {
      ts_assert(ts_subtree_child_count(link->subtree) == 2);
      ts_assert(link->node->state == node->state);
      stack->subtree_pool->work++;
      stack__invalidate_extra_chains(stack, node);
      Subtree group = link->subtree;
      const Subtree *children = ts_subtree_children(group);
      wb_ts_subtree_retain(children[0]);
      wb_ts_subtree_retain(children[1]);
      link->node = stack_node_new(link->node, children[0], node->state, link->node->extra_context_id,
                                  &stack->node_pool, stack->subtree_pool->role_store);
      link->subtree = children[1];
      wb_ts_subtree_release(stack->subtree_pool, group);
    }
  }
}

static void stack__skip_idle_steps(Stack *self) {
  uint32_t skip = UINT32_MAX;
  for (uint32_t i = 0; i < self->iterators.size; i++) {
    uint32_t steps = array_get(&self->iterators, i)->remaining_steps;
    if (steps < skip) skip = steps;
  }
  if (skip) {
    for (uint32_t i = 0; i < self->iterators.size; i++) {
      array_get(&self->iterators, i)->remaining_steps -= skip;
    }
  }
}
