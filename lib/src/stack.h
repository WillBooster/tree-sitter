#ifndef TREE_SITTER_PARSE_STACK_H_
#define TREE_SITTER_PARSE_STACK_H_

#ifdef __cplusplus
extern "C" {
#endif

#include "./array.h"
#include "./subtree.h"
#include <stdio.h>

typedef struct Stack Stack;

typedef unsigned StackVersion;
#define STACK_VERSION_NONE ((StackVersion)-1)

typedef struct {
  SubtreeArray subtrees;
  StackVersion version;
  bool in_parent;
} StackSlice;
typedef Array(StackSlice) StackSliceArray;

typedef struct {
  Length position;
  unsigned depth;
  TSStateId state;
  bool has_root_subtree;
  unsigned node_count;
} StackSummaryEntry;
typedef Array(StackSummaryEntry) StackSummary;

typedef enum { StackRoleJoinExact, StackRoleJoinAgreement, StackRoleJoinRecovery } StackRoleJoinMode;
typedef enum {
  StackParametersNone,
  StackParametersLeft,
  StackParametersRight,
  StackParametersIncomparable,
} StackParameterChoice;
typedef struct {
  StackParameterChoice parameters;
  bool local;
} StackRolePreference;
typedef bool (*StackNameRoleJoin)(void *, uint32_t *, uint32_t, StackRoleJoinMode, StackRolePreference *);
typedef int (*StackNameRoleCapturePreference)(void *, uint32_t, uint32_t, int);
typedef struct {
  Subtree preferred, fallback;
  uint32_t opening;
} StackCapture;
typedef uint32_t (*StackPackCapture)(void *, uint32_t, uint32_t, StackCapture);
Subtree wb_ts_stack_reduction_leaf(const Stack *, StackVersion, Length *);
typedef uint32_t (*StackRoleSharedDepth)(void *, uint32_t, uint32_t);
Stack *wb_ts_stack_new(SubtreePool *, void *, StackNameRoleJoin, StackNameRoleCapturePreference, StackRoleSharedDepth, StackPackCapture);

// Release the memory reserved for a given stack.
void wb_ts_stack_delete(Stack *self);

// Get the stack's current number of versions.
uint32_t wb_ts_stack_version_count(const Stack *self);

// Get the stack's current number of halted versions.
uint32_t wb_ts_stack_halted_version_count(Stack *self);

// Count a reduction of the given version, and get how many were counted since its position last changed, up to
// UINT8_MAX.
unsigned wb_ts_stack_count_reduction(Stack *self, StackVersion version);

// Get the state at the top of the given version of the stack. If the stack is
// empty, this returns the initial state, 1.
TSStateId wb_ts_stack_state(const Stack *self, StackVersion version);

typedef struct StackNode StackNode;

typedef struct {
  TSSymbol symbol;
  Subtree shared_leaf;
  const StackNode *shared_node;
  Length start;
} StackPredecessor;

const StackNode *wb_ts_stack_head_node(const Stack *self, StackVersion version);
TSStateId wb_ts_stack_node_state(const StackNode *node);

// Whether a node below the head of the version, at the same byte position and below a subtree that contains an error or
// a missing token, is in the given state. At most `max_visits` nodes are visited.
bool wb_ts_stack_was_in_state_at_position(const Stack *self, StackVersion version, TSStateId state, unsigned max_visits);

// Get the node below the given link, or NULL after the last link.
const StackNode *wb_ts_stack_node_predecessor(const StackNode *node, unsigned index, bool *is_extra);

bool wb_ts_stack_predecessor(const Stack *self, StackVersion version, StackPredecessor *result);
bool wb_ts_stack_predecessor_link(const StackPredecessor *, unsigned, Subtree *, TSStateId *);
bool wb_ts_stack_after_extra(const Stack *self, StackVersion version);

bool wb_ts_stack_take_capture_fallback(Stack *, StackVersion);
uint32_t *wb_ts_stack_name_roles(Stack *, StackVersion);
uint32_t wb_ts_stack_extra_context(const Stack *self, StackVersion version);
void wb_ts_stack_restore_extra_context(Stack *self, StackVersion version);
void wb_ts_stack_set_extra_context(Stack *self, StackVersion version, uint32_t context);

uint32_t wb_ts_stack_external_scanner_state_id(const Stack *self, StackVersion version);

// Get the position of the given version of the stack within the document.
Length wb_ts_stack_position(const Stack *, StackVersion);

void wb_ts_stack_push_recovery(Stack *self, StackVersion version, Subtree subtree, TSStateId state, const TSLanguage *language);

// Push a tree and state onto the given version of the stack.
//
// This transfers ownership of the tree to the Stack. Callers that
// need to retain ownership of the tree for their own purposes should
// first retain the tree.
void wb_ts_stack_push(Stack *self, StackVersion version, Subtree subtree, TSStateId state);

void wb_ts_stack_record_ambiguous_extra(Stack *self);

// Pop the given number of entries from the given version of the stack. This
// operation can increase the number of stack versions by revealing multiple
// versions which had previously been merged. It returns an array that
// specifies the index of each revealed version and the trees that were
// removed from that version.
StackSliceArray wb_ts_stack_pop_count(Stack *self, StackVersion version, uint32_t count);

typedef struct {
  bool (*accept)(void *, Subtree, Length);
  void *payload;
  bool has_multiple_paths;
  bool was_truncated;
  bool build_error;
} StackReductionStatus;

StackSliceArray wb_ts_stack_pop_count_for_reduce(
  Stack *self,
  StackVersion version,
  uint32_t count,
  uint32_t max_reductions,
  StackReductionStatus *status
);

SubtreeHeapData *wb_ts_stack_pop_count_in_place(
  Stack *self,
  StackVersion version,
  uint32_t count,
  uint32_t *child_count,
  SubtreeArray *trailing_extras
);

// Remove an error at the top of the given version of the stack.
SubtreeArray wb_ts_stack_pop_error(Stack *self, StackVersion version);

/** Return false to pause the walk before its next traversal round. */
typedef bool (*StackProgressCallback)(void *payload, unsigned operations);

/**
 * Return false when paused; call again with the same version and unchanged stack
 * to resume. On true, result borrows Stack-owned slice storage. Clear each
 * subtrees entry after transferring its ownership; reset/delete releases entries
 * left unconsumed.
 */
bool wb_ts_stack_pop_all(
  Stack *self,
  StackVersion version,
  StackSliceArray *result,
  StackProgressCallback progress,
  void *payload
);

// Get the maximum number of tree nodes reachable from this version of the stack
// since the last error was detected.
unsigned wb_ts_stack_node_count_since_error(const Stack *self, StackVersion version);

// A nonzero generation identifying the error recovery this version resumed from, until the parser
// confirms the recovery; zero otherwise. Setting it assigns a fresh generation, copies inherit it,
// and merging with a confirmed version clears it.
uint64_t wb_ts_stack_unconfirmed_recovery(const Stack *self, StackVersion version);

bool wb_ts_stack_has_guarded_history(const Stack *self, StackVersion version);
typedef enum {
  StackRecoveryOrdinary,
  StackRecoveryRejectedGuard,
  StackRecoveryGuardAlternative,
} StackRecoveryCause;
void wb_ts_stack_start_recovery(Stack *self, StackVersion version, StackRecoveryCause cause);
void wb_ts_stack_confirm_recovery(Stack *self, StackVersion version);

// Get the number of tree nodes reachable from this version beyond those reachable when its
// unconfirmed recovery started.
unsigned wb_ts_stack_node_count_since_recovery(const Stack *self, StackVersion version);

// Whether the version holds a missing token that error recovery inserted although the lookahead
// is then shifted rather than reduced, and that neither a reduction nor an ERROR has incorporated
// yet.
bool wb_ts_stack_has_unconfirmed_missing_token(const Stack *self, StackVersion version);

void wb_ts_stack_confirm_missing_token(Stack *self, StackVersion version);
bool wb_ts_stack_inserted_missing_token_here(const Stack *self, StackVersion version);
void wb_ts_stack_record_missing_token(Stack *self, StackVersion version, bool unconfirmed);

TSRoleRank wb_ts_stack_dynamic_precedence(Stack *self, StackVersion version);

bool wb_ts_stack_has_advanced_since_error(const Stack *self, StackVersion version);

bool wb_ts_stack_has_guard_repair(const Stack *self, StackVersion version);
bool wb_ts_stack_guard_recovery_waits(const Stack *self, StackVersion version);
unsigned wb_ts_stack_guard_recovery_limit(const Stack *self, StackVersion version);

// The caller owns the returned array.
StackSummary wb_ts_stack_current_summary(Stack *self, StackVersion version, unsigned max_depth);

void wb_ts_stack_record_summary(Stack *self, StackVersion version, unsigned max_depth);

// Borrowed until the stack or its recorded summary changes.
StackSummary *wb_ts_stack_get_summary(Stack *self, StackVersion version);

// Get the total cost of all errors on the given version of the stack.
unsigned wb_ts_stack_error_cost(const Stack *self, StackVersion version);

// Merge the given two stack versions if possible, returning true
// if they were successfully merged and false otherwise.
bool wb_ts_stack_merge(Stack *self, StackVersion version1, StackVersion version2);

// Merge the given version into the first earlier version other than `excluded` that it can merge with.
bool wb_ts_stack_merge_into_earlier_version(Stack *self, StackVersion version, StackVersion excluded);
typedef Array(uint8_t) StackBudgetChoices;
bool wb_ts_stack_is_first_viable_version_in_state(Stack *, StackVersion, unsigned role_limit, bool compare_recoveries, StackBudgetChoices *);
StackVersion wb_ts_stack_overflow_alternative(Stack *self, StackVersion count, StackVersion current);
bool wb_ts_stack_merge_binding_alternatives(Stack *self, StackVersion *discarded);

// Determine whether the given two stack versions can be merged.
bool wb_ts_stack_can_merge(Stack *self, StackVersion version1, StackVersion version2);

LookaheadToken wb_ts_stack_resume(Stack *self, StackVersion version);

void wb_ts_stack_pause(Stack *self, StackVersion version, LookaheadToken lookahead);

void wb_ts_stack_halt(Stack *self, StackVersion version);

bool wb_ts_stack_is_active(const Stack *self, StackVersion version);

bool wb_ts_stack_is_paused(const Stack *self, StackVersion version);

bool wb_ts_stack_is_halted(const Stack *self, StackVersion version);

void wb_ts_stack_renumber_version(Stack *self, StackVersion v1, StackVersion v2);

void wb_ts_stack_swap_versions(Stack *, StackVersion v1, StackVersion v2);

StackVersion wb_ts_stack_copy_version(Stack *self, StackVersion version);

// Remove the given version from the stack.
void wb_ts_stack_remove_version(Stack *self, StackVersion version);

void wb_ts_stack_clear(Stack *self);
void wb_ts_stack_set_state_count(Stack *self, uint32_t state_count);

bool wb_ts_stack_print_dot_graph(Stack *self, const TSLanguage *language, FILE *f);

#ifdef __cplusplus
}
#endif

#endif  // TREE_SITTER_PARSE_STACK_H_
