// code-gauge-allow-file fileNcss -- The parser-private scope operations share the same name table and stack context.
#ifndef TREE_SITTER_NAME_ROLES_H_
#define TREE_SITTER_NAME_ROLES_H_

#include "./name_role_table.h"

#define NAME_SCOPE_PENDING ((uint32_t)1 << 31)
// A pending scope always has a nonzero table index in its remaining bits.
#define NAME_SCOPE_INCOMPATIBLE NAME_SCOPE_PENDING

// The next saved scope can move the borrowed record.
static const NameScope *name_scope_borrow(const TSParser *self, uint32_t id) {
  static const NameScope empty = {0};
  id &= ~NAME_SCOPE_PENDING;
  // This table interns only fixed-size NameScope values, so an id also locates its bytes.
  return id ? (const NameScope *)(const void *)self->name_roles->scopes.bytes.contents + (id - 1) : &empty;
}

static NameScope name_scope_load(const TSParser *self, uint32_t id) {
  return *name_scope_borrow(self, id);
}

static uint32_t name_scope_save(TSParser *self, NameScope scope) {
  if (!scope.names && !scope.file_names && !scope.parent && !scope.scope && !scope.pending_scope &&
      !scope.invalidated && !scope.captures && !scope.decisions) {
    return 0;
  }
  NameRolesWorkspace *workspace = self->name_roles;
  uint32_t slot = (scope.parent ^ scope.names ^ scope.pending ^ scope.invalidated ^ scope.file_names ^ scope.scope) & 15;
  uint32_t id = workspace->cached_scopes[slot];
  if (!id || memcmp(name_scope_borrow(self, id), &scope, sizeof(scope))) {
    id = scanner_state_table_lookup(&workspace->scopes, (const char *)&scope, sizeof(scope), true);
    workspace->cached_scopes[slot] = id;
  }
  return id | (scope.pending_scope ? NAME_SCOPE_PENDING : 0);
}

typedef struct {
  uint32_t scope;
  uint32_t names;
} NameHandoff;

static uint32_t name_scope_agreement(TSParser *self, ScopeJoinStep pair, uint32_t parent) {
  if (parent == NAME_SCOPE_INCOMPATIBLE) return parent;
  NameScope x = name_scope_load(self, pair.left), y = name_scope_load(self, pair.right);
  NameMapPool *maps = &self->name_roles->maps;
  NameScope joined = {
    .opening_byte = x.opening_byte == y.opening_byte ? x.opening_byte : 0,
    .parent = parent,
    .scope = x.scope,
    .closing_destination = x.closing_destination == y.closing_destination ? x.closing_destination : 0,
    .names = name_map_merge(maps, x.names, y.names, NameMapAgreement),
    .file_names = name_map_merge(maps, x.file_names, y.file_names, NameMapAgreement),
    .joined_file_names = name_map_merge(maps, x.joined_file_names, y.joined_file_names, NameMapAgreement),
    .transferred_names = name_map_merge(maps, x.transferred_names, y.transferred_names, NameMapAgreement),
    .collect_locals = x.collect_locals && y.collect_locals,
    .locals = name_map_merge(maps, x.locals, y.locals, NameMapLocalAlternatives),
    .entry_names = name_map_merge(maps, x.entry_names, y.entry_names, NameMapAgreement),
    .entry_locals = name_map_merge(maps, x.entry_locals, y.entry_locals, NameMapLocalAlternatives),
    .joined_locals = name_map_merge(maps, x.joined_locals, y.joined_locals, NameMapLocalAlternatives),
    .invalidated = name_map_merge(maps, x.invalidated, y.invalidated, NameMapOverlay),
    .transparent = x.transparent && y.transparent,
    .choice = x.choice && y.choice,
    .has_prior = x.has_prior || y.has_prior,
    .has_otherwise = x.has_otherwise && y.has_otherwise,
    .joined_names = name_map_merge(maps, x.joined_names, y.joined_names, NameMapAgreement),
    .joined_invalidated =
      name_map_merge(maps, x.joined_invalidated, y.joined_invalidated, NameMapOverlay),
    .captures = x.captures,
    .decisions = x.decisions,
    .deferred_fallbacks = x.deferred_fallbacks,
  };
  if (!memcmp(&x.parameter, &y.parameter, sizeof(x.parameter))) joined.parameter = x.parameter;
  if (x.pending_scope == y.pending_scope && x.pending_scope) {
    joined.pending = name_map_merge(maps, x.pending, y.pending, NameMapLocalAlternatives);
    joined.pending_scope = x.pending_scope;
  }
  if (!memcmp(&joined, &x, sizeof(x))) return pair.left;
  if (!memcmp(&joined, &y, sizeof(y))) return pair.right;
  return name_scope_save(self, joined);
}

static bool name_scope_same_bindings(NameMapPool *maps, const NameScope *x, const NameScope *y) {
  return x->collect_locals == y->collect_locals && x->transparent == y->transparent &&
    x->choice == y->choice && x->has_prior == y->has_prior && x->has_otherwise == y->has_otherwise &&
    name_map_equal(maps, x->file_names, y->file_names) &&
    name_map_equal(maps, x->joined_file_names, y->joined_file_names) &&
    name_map_equal(maps, x->names, y->names) && name_map_equal(maps, x->invalidated, y->invalidated) &&
    name_map_equal(maps, x->locals, y->locals) && name_map_equal(maps, x->pending, y->pending) &&
    name_map_equal(maps, x->entry_names, y->entry_names) && name_map_equal(maps, x->entry_locals, y->entry_locals) &&
    name_map_equal(maps, x->joined_names, y->joined_names) && name_map_equal(maps, x->joined_locals, y->joined_locals) &&
    name_map_equal(maps, x->joined_invalidated, y->joined_invalidated);
}

static uint32_t name_scope_pair_index(NameRolesWorkspace *workspace, uint32_t a, uint32_t b, uint32_t operation) {
  uint32_t pair[3] = {a < b ? a : b, a < b ? b : a, operation};
  uint32_t index = scanner_state_table_lookup(&workspace->scope_pairs, (const char *)pair, sizeof(pair), true) - 1;
  if (index == workspace->pair_results.size) array_push(&workspace->pair_results, UINT32_MAX);
  return index;
}

// Scope-pair entries also cache joins. UINT32_MAX is their uncomputed marker.
enum { ScopePairSharedDepth = StackRoleJoinRecovery + 1 };
#define NAME_SCOPE_EQUAL_DEPTH (UINT32_MAX - 1)

static uint32_t name_scope_entered_names(NameMapPool *maps, uint32_t visible, uint32_t entering) {
  return name_map_merge(maps, visible, entering, NameMapOverlay);
}

// code-gauge-allow functionCognitiveComplexity -- comparing the visible and transferred bindings together gives the depth for both ways to enter the scope
// code-gauge-allow functionNcss -- parent-pair caching shares the same descent and unwind
static uint32_t name_scope_shared_depth(void *payload, uint32_t a, uint32_t b) {
  TSParser *parser = payload;
  if (a == b) return UINT32_MAX;
  NameRolesWorkspace *workspace = parser->name_roles;
  array_clear(&workspace->scope_join_path);
  uint32_t depth = NAME_SCOPE_EQUAL_DEPTH;
  while (a != b) {
    const NameScope *x = name_scope_borrow(parser, a), *y = name_scope_borrow(parser, b);
    uint32_t names_x = x->names, names_y = y->names;
    if (workspace->alternatives.size) {
      names_x = name_map_visible(&workspace->maps, names_x, x->decisions);
      names_y = name_map_visible(&workspace->maps, names_y, y->decisions);
    }
    bool same_visible = name_map_equal(&workspace->maps, names_x, names_y);
    bool same_entered = same_visible;
    if (x->pending || y->pending) {
      uint32_t entered_x = name_scope_entered_names(&workspace->maps, names_x, x->pending);
      uint32_t entered_y = name_scope_entered_names(&workspace->maps, names_y, y->pending);
      same_entered = name_map_equal(&workspace->maps, entered_x, entered_y);
      if (same_entered && same_visible && x->pending_scope != y->pending_scope &&
          !name_map_equal(&workspace->maps, names_x, entered_x)) same_entered = false;
    }
    if (!name_map_equal(&workspace->maps, x->file_names, y->file_names) ||
        !name_map_equal(&workspace->maps, x->invalidated, y->invalidated)) same_entered = same_visible = false;
    if (!same_entered || !same_visible) {
      depth = same_entered || same_visible ? 1 : 0;
      break;
    }
    if (!name_map_equal(&workspace->maps, x->decisions, y->decisions) ||
        !name_map_equal(&workspace->maps, x->names, y->names)) {
      depth = 2;
      break;
    }
    uint32_t index = name_scope_pair_index(workspace, a, b, ScopePairSharedDepth);
    uint32_t cached = *array_get(&workspace->pair_results, index);
    if (cached != UINT32_MAX) {
      depth = cached;
      break;
    }
    array_push(&workspace->scope_join_path, ((ScopeJoinStep){a, b, index}));
    a = x->parent;
    b = y->parent;
  }
  while (workspace->scope_join_path.size) {
    ScopeJoinStep pair = array_pop(&workspace->scope_join_path);
    if (depth < NAME_SCOPE_EQUAL_DEPTH - 2) depth += 2;
    *array_get(&workspace->pair_results, pair.index) = depth;
  }
  return depth == NAME_SCOPE_EQUAL_DEPTH ? UINT32_MAX : depth;
}

static StackParameterChoice name_scope_parameter_preference(NameMapPool *, uint32_t, uint32_t, uint32_t, uint32_t);

static bool name_scope_adds_local(NameMapPool *, NameScope, NameScope);

static int name_scope_capture_preference(void *payload, uint32_t left, uint32_t right, int preferred) {
  TSParser *parser = payload;
  NameScope winner = name_scope_load(parser, preferred > 0 ? right : left);
  NameScope other = name_scope_load(parser, preferred > 0 ? left : right);
  NameMapPool *maps = &parser->name_roles->maps;
  if (!(winner.pending_scope >> 16) || winner.pending == other.pending) {
    return preferred && name_scope_adds_local(maps, winner, other) ? preferred : 0;
  }
  uint32_t pending = winner.pending;
  winner.pending = other.pending;
  if (memcmp(&winner, &other, sizeof(winner))) return 0;
  if (preferred) {
    StackParameterChoice choice = name_scope_parameter_preference(maps, pending, other.pending, other.invalidated, other.invalidated);
    return choice == StackParametersLeft ? preferred : 0;
  }
  uint32_t x = name_map_binding_count(maps, pending);
  uint32_t y = name_map_binding_count(maps, other.pending);
  return (x < y) - (x > y);
}

static bool name_scope_adds_local(NameMapPool *maps, NameScope winner, NameScope other) {
  if (!(winner.closing_destination >> 16) || !winner.collect_locals) return false;
  uint32_t key = name_map_added_key(maps, winner.locals, other.locals);
  if (!key || name_map_get(maps, other.invalidated, key)) return false;
  uint32_t role = name_map_get(maps, winner.locals, key);
  if (!name_map_equal(maps, winner.names, name_map_put(maps, other.names, key, role))) return false;
  winner.parameter = other.parameter;
  winner.locals = other.locals;
  winner.names = other.names;
  return !memcmp(&winner, &other, sizeof(winner));
}

static StackParameterChoice name_scope_parameter_preference(NameMapPool *maps, uint32_t left, uint32_t right,
                                           uint32_t protected_left, uint32_t protected_right) {
  uint32_t common = name_map_merge(maps, left, right, NameMapAgreement);
  bool left_subset = name_map_equal(maps, common, left);
  bool right_subset = name_map_equal(maps, common, right);
  uint32_t a = name_map_merge(maps, left, protected_left, NameMapRestrict);
  uint32_t b = name_map_merge(maps, right, protected_right, NameMapRestrict);
  if (!name_map_equal(maps, a, b) || (left_subset && right_subset)) return StackParametersNone;
  if (left_subset) return StackParametersRight;
  if (right_subset) return StackParametersLeft;
  if (!name_map_added_key(maps, left, common) || !name_map_added_key(maps, right, common)) return StackParametersNone;
  return StackParametersIncomparable;
}

static bool name_scope_needs_local_path(TSParser *self, uint32_t joined, uint32_t left, uint32_t right) {
  const NameScope *scope = name_scope_borrow(self, joined);
  if (!scope->collect_locals) return false;
  // Nested parameters can still refer to a typedef shadowed in just one enclosing path.
  return name_scope_borrow(self, scope->parent)->collect_locals ||
    !name_map_equal(&self->name_roles->maps, name_scope_borrow(self, left)->locals, name_scope_borrow(self, right)->locals);
}

static uint32_t name_scope_enclosing_names(const TSParser *, uint32_t);
static bool name_adds_later_parameter(NameMapPool *, const NameScope *, const NameScope *, uint32_t);
static bool name_parameters_both_unresolved(const TSNameRoleStore *, NameParameter, NameParameter);
static StackParameterChoice name_parameter_choice(TSParser *, const NameScope *, const NameScope *);
static bool name_prefers_unnamed(TSParser *, const NameScope *, const NameScope *);
static StackParameterChoice name_prefer_unshadowed(TSParser *, const NameScope *, const NameScope *, uint32_t);

enum { NameWrapperFresh = 1 };

static bool name_list_disputed(TSParser *self, uint32_t opening) {
  ScannerStateTable *lists = &self->name_roles->disputed_lists;
  return lists->entries.size && scanner_state_table_lookup(lists, (const char *)&opening, sizeof(opening), false);
}

static bool name_scope_compatible_parameters(TSParser *self, const NameScope *x, const NameScope *y, StackRolePreference *preference) {
  NameMapPool *maps = &self->name_roles->maps;
  if (!(x->closing_destination >> 16) || name_map_equal(maps, x->locals, y->locals)) return true;
  // Equal states inside a nested expression can belong to a call and a declarator in the enclosing scope.
  if (self->name_roles->scope_join_path.size) return false;
  uint32_t outer = name_scope_enclosing_names(self, x->parent);
  uint32_t through = name_map_get(maps, self->name_roles->wrapped_lists, x->opening_byte);
  if (through != 0 && through != NameWrapperFresh &&
      !name_adds_later_parameter(maps, x, y, through) && !name_adds_later_parameter(maps, y, x, through) &&
      !name_map_merge(maps, x->locals, outer, NameMapRestrict)) return false;
  if (name_parameters_both_unresolved(self->tree_pool.role_store, x->parameter, y->parameter)) return false;
  if (self->name_roles->list_pass == NameListsResolving && name_list_disputed(self, x->opening_byte)) return false;
  preference->parameters = name_scope_parameter_preference(maps, x->locals, y->locals,
    outer, name_scope_enclosing_names(self, y->parent));
  if (preference->parameters == StackParametersIncomparable) {
    preference->parameters = name_parameter_choice(self, x, y);
  } else if (preference->parameters == StackParametersNone && x->parent == y->parent && outer) {
    preference->parameters = name_prefer_unshadowed(self, x, y, outer);
  } else if (preference->parameters == StackParametersLeft && name_prefers_unnamed(self, x, y)) {
    preference->parameters = StackParametersRight;
  } else if (preference->parameters == StackParametersRight && name_prefers_unnamed(self, y, x)) {
    preference->parameters = StackParametersLeft;
  }
  return preference->parameters != StackParametersNone;
}

static uint32_t name_scope_enclosing_names(const TSParser *self, uint32_t parent) {
  const NameScope *scope = name_scope_borrow(self, parent);
  while (scope->collect_locals) scope = name_scope_borrow(self, scope->parent);
  return scope->names;
}

static bool name_adds_later_parameter(NameMapPool *maps, const NameScope *more, const NameScope *less, uint32_t through) {
  NameParameter parameter = more->parameter;
  return parameter.key && parameter.end_byte > through &&
         name_map_added_key(maps, more->locals, less->locals) == parameter.key;
}

static bool name_parameters_both_unresolved(const TSNameRoleStore *store, NameParameter a, NameParameter b) {
  if (!a.key || !b.key) return ts_rank_tuple(store, a.key ? a.rank : b.rank).score < 0;
  return a.end_byte == b.end_byte && a.key != b.key &&
         ts_rank_tuple(store, a.rank).score < 0 && ts_rank_tuple(store, b.rank).score < 0;
}

static StackParameterChoice name_parameter_choice(TSParser *self, const NameScope *x, const NameScope *y) {
  NameParameter a = x->parameter, b = y->parameter;
  if (a.end_byte != b.end_byte) return StackParametersNone;
  NameMapPool *maps = &self->name_roles->maps;
  if (!a.key || !b.key || a.rank == b.rank || name_map_get(maps, x->locals, b.key) || name_map_get(maps, y->locals, a.key)) {
    return StackParametersIncomparable;
  }
  const TSNameRoleStore *store = self->tree_pool.role_store;
  TSRoleTuple l = ts_rank_tuple(store, a.rank), r = ts_rank_tuple(store, b.rank);
  if ((l.cost || l.score < 0) && (r.cost || r.score < 0)) return StackParametersIncomparable;
  return ts_rank_better(store, a.rank, b.rank) ? StackParametersLeft : StackParametersRight;
}

static bool name_prefers_unnamed(TSParser *self, const NameScope *named, const NameScope *unnamed) {
  NameParameter a = named->parameter, b = unnamed->parameter;
  return a.key && !b.key && a.end_byte == b.end_byte &&
         ts_rank_better(self->tree_pool.role_store, b.rank, a.rank) &&
         name_map_added_key(&self->name_roles->maps, named->locals, unnamed->locals) == a.key;
}

static StackParameterChoice name_prefer_unshadowed(TSParser *self, const NameScope *x, const NameScope *y, uint32_t outer) {
  NameParameter a = x->parameter, b = y->parameter;
  if (!a.key || !b.key || a.key == b.key || a.end_byte != b.end_byte) return StackParametersNone;
  NameMapPool *maps = &self->name_roles->maps;
  bool left_shadows = name_map_get(maps, outer, a.key) != 0;
  if (left_shadows == (name_map_get(maps, outer, b.key) != 0)) return StackParametersNone;
  const TSNameRoleStore *store = self->tree_pool.role_store;
  TSRoleTuple shadow = ts_rank_tuple(store, left_shadows ? a.rank : b.rank);
  TSRoleTuple fresh = ts_rank_tuple(store, left_shadows ? b.rank : a.rank);
  if (shadow.score >= 0 || fresh.score < 0 || fresh.cost) return StackParametersNone;
  uint32_t common = name_map_merge(maps, x->locals, y->locals, NameMapAgreement);
  if (name_map_added_key(maps, x->locals, common) != a.key ||
      name_map_added_key(maps, y->locals, common) != b.key) return StackParametersNone;
  return left_shadows ? StackParametersRight : StackParametersLeft;
}

// code-gauge-allow functionCognitiveComplexity -- ancestor agreement and cached parent-pair results are resolved on the same iterative path
// code-gauge-allow functionNcss -- the descent and unwind must share exact scope-pair identities
static bool ts_name_roles_join(void *payload, uint32_t *left, uint32_t right, StackRoleJoinMode mode, StackRolePreference *preference) {
  bool require_same_scopes = mode != StackRoleJoinRecovery;
  uint32_t a = *left, b = right;
  TSParser *self = payload;
  array_clear(&self->name_roles->scope_join_path);
  uint32_t parent;
  NameRolesWorkspace *workspace = self->name_roles;
  if (require_same_scopes && !name_map_equal(&workspace->maps, name_scope_borrow(self, a)->captures,
                                            name_scope_borrow(self, b)->captures)) return false;
  // Recovery can repeatedly join the same unequal ancestor pair while moving through unmatched delimiters.
  for (;;) {
    if (a == b) {
      parent = a;
      break;
    }
    const NameScope *x = name_scope_borrow(self, a), *y = name_scope_borrow(self, b);
    bool different_handoff = require_same_scopes && (
      !name_map_equal(&workspace->maps, x->decisions, y->decisions) ||
      x->closing_destination != y->closing_destination || x->pending_scope != y->pending_scope ||
      (mode == StackRoleJoinAgreement && !name_scope_compatible_parameters(self, x, y, preference)) ||
      !name_map_equal(&workspace->maps, x->transferred_names, y->transferred_names) ||
      (x->pending_scope && !name_map_equal(&workspace->maps, x->pending, y->pending))
    );
    if (require_same_scopes && (x->scope != y->scope || different_handoff || x->opening_byte != y->opening_byte ||
        (mode == StackRoleJoinExact && !name_scope_same_bindings(&workspace->maps, x, y)))) {
      parent = NAME_SCOPE_INCOMPATIBLE;
      break;
    }
    uint32_t index = name_scope_pair_index(workspace, a, b, mode);
    uint32_t cached = *array_get(&workspace->pair_results, index);
    if (cached != UINT32_MAX) {
      parent = cached;
      break;
    }
    if (x->scope != y->scope) {
      parent = name_scope_save(self, (NameScope){
        .file_names = name_map_merge(&workspace->maps, x->file_names, y->file_names, NameMapAgreement),
        .invalidated = name_map_merge(&workspace->maps, x->invalidated, y->invalidated, NameMapOverlay),
      });
      *array_get(&workspace->pair_results, index) = parent;
      break;
    }
    array_push(&workspace->scope_join_path, ((ScopeJoinStep){a, b, index}));
    a = x->parent;
    b = y->parent;
  }
  while (workspace->scope_join_path.size) {
    ScopeJoinStep pair = array_pop(&workspace->scope_join_path);
    parent = name_scope_agreement(self, pair, parent);
    *array_get(&workspace->pair_results, pair.index) = parent;
  }
  if (parent == NAME_SCOPE_INCOMPATIBLE) return false;
  preference->local = mode == StackRoleJoinAgreement && !preference->parameters &&
    name_scope_needs_local_path(self, parent, *left, right);
  *left = parent;
  return true;
}

static uint32_t name_role_key(TSParser *self, Length start, uint32_t size, bool create) {
  if (!size) {
    return 0;
  }
  uint32_t slot = start.bytes % 16;
  if (self->name_roles->name_keys[slot].start == start.bytes &&
      self->name_roles->name_keys[slot].size == size) {
    return self->name_roles->name_keys[slot].key;
  }
  const char *text = wb_ts_lexer_identifier_bytes(&self->lexer, start, size, &self->name_roles->name_bytes);
  if (!text) {
    return 0;
  }
  uint32_t key = scanner_state_table_lookup(&self->scanner_states, text, size, create);
  if (key) {
    self->name_roles->name_keys[slot].start = start.bytes;
    self->name_roles->name_keys[slot].size = size;
    self->name_roles->name_keys[slot].key = key;
  }
  return key;
}

static const uint16_t *name_role_ops(const TSLanguage *language, TSSymbol sym) {
  uint32_t count = language->symbol_count + language->alias_count;
  if (sym >= count) {
    return NULL;
  }
  uint16_t offset = language->name_roles[count + sym];
  return offset ? language->name_roles + 2 * count + offset - 1 : NULL;
}

static bool name_scope_has_owner(TSParser *self, StackVersion version, const uint16_t *owners) {
  TSStateId state = wb_ts_stack_state(self->stack, version);
  for (uint16_t i = 0; i < owners[0]; i++) {
    if (ts_table_cache_next_state(self->table_cache, self->language, state, owners[i + 1])) {
      return true;
    }
  }
  return false;
}

static uint32_t name_scope_end_choice(NameMapPool *pool, const NameScope *scope, uint32_t joined,
                                      uint32_t current, uint32_t entry, NameMapMerge mode) {
  uint32_t result = scope->has_prior ? name_map_merge(pool, joined, current, mode) : current;
  return scope->has_otherwise ? result : name_map_merge(pool, result, entry, mode);
}

static void name_scope_close(TSParser *self, NameScope *scope, uint16_t kind) {
  if (scope->scope != kind) return;
  NameMapPool *maps = &self->name_roles->maps;
  NameScope outer = name_scope_load(self, scope->parent);
  outer.captures = scope->captures;
  outer.decisions = scope->decisions;
  outer.deferred_fallbacks = scope->deferred_fallbacks;
  outer.file_names = scope->choice
    ? name_scope_end_choice(maps, scope, scope->joined_file_names, scope->file_names, outer.file_names, NameMapFileAgreement)
    : scope->file_names;
  uint32_t locals = scope->locals;
  if (scope->choice) {
    outer.names = name_scope_end_choice(maps, scope, scope->joined_names, scope->names, scope->entry_names, NameMapAgreement);
    locals = name_scope_end_choice(maps, scope, scope->joined_locals, locals, scope->entry_locals, NameMapLocalAlternatives);
    outer.invalidated = name_map_merge(maps, scope->joined_invalidated, scope->invalidated, NameMapOverlay);
  } else {
    if (scope->transparent) outer.names = scope->names;
    outer.invalidated = scope->invalidated;
  }
  if (outer.collect_locals && (scope->choice || scope->transparent)) {
    outer.locals = scope->closing_destination ? name_map_merge(maps, outer.locals, locals, NameMapOverlay) : locals;
  }
  if (scope->closing_destination) {
    outer.pending = locals;
    outer.pending_scope = scope->closing_destination;
  }
  *scope = outer;
}

static const uint16_t *name_role_next_op(const uint16_t *op) {
  if (*op == NameRoleBind || *op == NameRoleFileBind) return op + 4;
  if (*op == NameRoleCaptureScope) return op + 3;
  if (*op == NameRolePublishScope) return op + 5;
  if (*op != NameRoleOpen) {
    return op + 2;
  }
  const uint16_t *owners = op + 4;
  const uint16_t *transparent = owners + 1 + *owners;
  const uint16_t *transfer = transparent + 1 + *transparent;
  return transfer + 1 + *transfer;
}

// Whether reducing to `symbol` can change which names are visible before the next token is shifted. Published scopes
// become visible only with that shift.
static bool name_role_rebinds(const TSLanguage *language, TSSymbol symbol) {
  const uint16_t *op = name_role_ops(language, symbol);
  for (; op && *op; op = name_role_next_op(op)) {
    if (*op == NameRoleBind || *op == NameRoleFileBind || *op == NameRoleClose) return true;
  }
  return false;
}

static uint32_t name_scope_destination(TSParser *self, StackVersion version, const uint16_t *op,
                                       const uint16_t *contexts) {
  if (!op[3]) return 0;
  if (op[2] & 2) return ((uint32_t)op[1] << 16) | op[3];
  if (*contexts && !name_scope_has_owner(self, version, contexts)) return 0;
  return op[3];
}

static void name_scope_open(TSParser *self, StackVersion version, NameScope *scope, const uint16_t *op,
                            NameHandoff pending) {
  const uint16_t *owners = op + 4;
  if (*owners && !name_scope_has_owner(self, version, owners)) {
    return;
  }
  const uint16_t *transparent = owners + 1 + *owners;
  const uint16_t *transfer = transparent + 1 + *transparent;
  uint16_t kind = op[1];
  bool choice = (op[2] & 1) != 0;
  bool expose = name_scope_has_owner(self, version, transparent);
  uint32_t destination = name_scope_destination(self, version, op, transfer);
  bool share_locals = scope->collect_locals && (choice || expose) && !destination;
  uint32_t entering = pending.scope == kind ? pending.names : 0;
  uint32_t names = name_scope_entered_names(&self->name_roles->maps, scope->names, entering);
  uint32_t locals = name_map_merge(&self->name_roles->maps, share_locals ? scope->locals : 0, entering, NameMapOverlay);
  bool track_opening = (destination >> 16) || wb_ts_stack_version_count(self->stack) > 1;
  uint32_t opening_byte = track_opening ? wb_ts_stack_position(self->stack, version).bytes : 0;
  *scope = (NameScope){
    .parent = name_scope_save(self, *scope),
    .opening_byte = opening_byte,
    .scope = kind,
    .choice = choice,
    .transparent = expose,
    .closing_destination = destination,
    .transferred_names = entering,
    .decisions = scope->decisions,
    .deferred_fallbacks = scope->deferred_fallbacks,
    .collect_locals = destination || share_locals,
    .file_names = scope->file_names,
    .names = names,
    .locals = destination || share_locals ? locals : 0,
    .entry_names = choice ? names : 0,
    .entry_locals = choice && (destination || share_locals) ? locals : 0,
    .invalidated = scope->invalidated,
    .captures = scope->captures,
  };
}

static void name_scope_branch(TSParser *self, NameScope *scope, bool otherwise) {
  NameMapPool *pool = &self->name_roles->maps;
  scope->joined_file_names = scope->has_prior
    ? name_map_merge(pool, scope->joined_file_names, scope->file_names, NameMapFileAgreement) : scope->file_names;
  scope->joined_names =
    scope->has_prior ? name_map_merge(pool, scope->joined_names, scope->names, NameMapAgreement) : scope->names;
  scope->joined_locals =
    scope->has_prior ? name_map_merge(pool, scope->joined_locals, scope->locals, NameMapLocalAlternatives) : scope->locals;
  scope->joined_invalidated = name_map_merge(pool, scope->joined_invalidated, scope->invalidated, NameMapOverlay);
  scope->has_prior = true;
  scope->has_otherwise |= otherwise;
  NameScope original = name_scope_load(self, scope->parent);
  scope->file_names = original.file_names;
  scope->names = scope->entry_names;
  scope->locals = scope->entry_locals;
  scope->invalidated = original.invalidated;
}

static TS_NOINLINE void ts_name_roles_shift(TSParser *self, StackVersion version, uint32_t *id,
                                            const uint16_t *op) {
  NameScope scope = name_scope_load(self, *id);
  NameHandoff pending = {scope.pending_scope, scope.pending};
  scope.pending_scope = 0;
  scope.pending = 0;
  if (op) {
    switch (*op) {
      case NameRoleOpen:
        name_scope_open(self, version, &scope, op, pending);
        break;
      case NameRoleClose:
        name_scope_close(self, &scope, op[1]);
        break;
      case NameRoleReset:
      case NameRoleOtherwise:
        if (op[1] == scope.scope) name_scope_branch(self, &scope, *op == NameRoleOtherwise);
        break;
    }
  }
  *id = name_scope_save(self, scope);
}

typedef struct {
  NameScope scope;
  uint16_t role;
  uint16_t next;
  bool only_when_bound;
  bool repeated_parameter;
} NameBinding;

static bool name_role_is_identifier(const TSLanguage *language, TSSymbol symbol) {
  symbol = wb_ts_language_public_symbol(language, symbol);
  return symbol < language->symbol_count + language->alias_count &&
         (language->name_roles[symbol] & NameRoleIdentifier);
}

static uint32_t name_role_leaf_spelling(TSParser *self, Subtree child, TSSymbol alias, Length start, bool create) {
  if (ts_subtree_child_count(child) || ts_subtree_error_cost(child)) return 0;
  if (!name_role_is_identifier(self->language, alias ? alias : ts_subtree_symbol(child))) return 0;
  Length size = ts_subtree_size(child);
  return size.extent.row ? 0 : name_role_key(self, start, size.bytes, create);
}

static uint32_t name_role_identifier(TSParser *self, TSNode node, bool create) {
  Length start = {.bytes = wb_ts_node_start_byte(node), .extent = wb_ts_node_start_point(node)};
  return name_role_leaf_spelling(self, *(const Subtree *)node.id, (TSSymbol)node.context[3], start, create);
}

static void name_role_bind_file(TSParser *self, uint32_t key, NameBinding *binding, uint16_t group) {
  NameMapPool *maps = &self->name_roles->maps;
  uint32_t names = binding->scope.file_names;
  if (!key || (binding->only_when_bound && !name_map_get(maps, names, key))) return;
  binding->scope.file_names = binding->role
    ? name_map_put(maps, names, key, ((uint32_t)group << 16) | binding->role) : name_map_remove(maps, names, key);
}

static void name_record_wrapper(TSParser *, const NameScope *, uint32_t, uint32_t, uint32_t);
static uint16_t name_check_parameter_reuse(TSParser *, const NameScope *, uint32_t, bool);

static void name_role_bind(TSParser *self, uint32_t key, NameBinding *binding, uint32_t wrapper_end) {
  if (!key) return;
  NameRolesWorkspace *workspace = self->name_roles;
  NameMapPool *maps = &workspace->maps;
  NameScope *scope = &binding->scope;
  if (binding->only_when_bound && (!name_map_get(maps, scope->names, key) ||
                                   name_map_get(maps, scope->invalidated, key))) return;
  if (!binding->role) {
    scope->invalidated = name_map_put(maps, scope->invalidated, key, 1);
    return;
  }
  if (binding->next) {
    if (scope->pending_scope != binding->next) scope->pending = 0;
    scope->pending_scope = binding->next;
    scope->pending = name_map_put(maps, scope->pending, key, binding->role);
    return;
  }
  uint32_t before = scope->names;
  scope->names = name_map_put(maps, before, key, binding->role);
  if (!scope->collect_locals) return;
  if (wrapper_end) name_record_wrapper(self, scope, before, key, wrapper_end);
  uint16_t shadowed = name_check_parameter_reuse(self, scope, key, false);
  binding->repeated_parameter |= shadowed && shadowed != binding->role;
  scope->locals = before == scope->locals ? scope->names : name_map_put(maps, scope->locals, key, binding->role);
}

static void name_record_wrapper(TSParser *self, const NameScope *scope, uint32_t before, uint32_t key, uint32_t end) {
  NameRolesWorkspace *workspace = self->name_roles;
  NameMapPool *maps = &workspace->maps;
  uint32_t through = name_map_get(maps, workspace->wrapped_lists, scope->opening_byte);
  if (through >= end) return;
  if (!through && ts_rank_tuple(self->tree_pool.role_store, scope->parameter.rank).score < 0) {
    through = UINT32_MAX;
  } else if (through > NameWrapperFresh || name_map_get(maps, before, key) ||
             name_map_get(maps, scope->file_names, key) || name_map_get(maps, scope->invalidated, key)) {
    through = end;
  } else {
    through = NameWrapperFresh;
  }
  workspace->wrapped_lists = name_map_put(maps, workspace->wrapped_lists, scope->opening_byte, through);
}

static uint16_t name_check_parameter_reuse(TSParser *self, const NameScope *scope, uint32_t key, bool leading_use) {
  NameRolesWorkspace *workspace = self->name_roles;
  NameMapPool *maps = &workspace->maps;
  if (!(scope->closing_destination >> 16) || !key || !name_map_get(maps, scope->locals, key)) return 0;
  uint32_t names = name_scope_enclosing_names(self, scope->parent);
  uint16_t role = name_map_role(name_map_lookup(maps, names, key), name_map_get(maps, scope->decisions, key));
  if (role && role != NAME_MAP_BOUND_WITHOUT_ROLE && !name_map_get(maps, scope->invalidated, key)) return role;
  if (leading_use && workspace->list_pass != NameListsResolving) {
    uint32_t keys = name_map_get(maps, workspace->reused_names, scope->opening_byte);
    keys = name_map_put(maps, keys, key, 1);
    workspace->reused_names = name_map_put(maps, workspace->reused_names, scope->opening_byte, keys);
  }
  return 0;
}

enum { NameSpineThreshold = 32 };

static uint32_t name_subtree_index(TSParser *self, TSNode node, uint64_t selector, bool save) {
  Subtree tree = *(const Subtree *)node.id;
  uint64_t key[] = {tree.bits, ((uint64_t)node.context[3] << 32) | wb_ts_node_start_byte(node), selector};
  ScannerStateTable *table = &self->name_roles->subtree_keys;
  return scanner_state_table_lookup(table, (const char *)key, sizeof(key), save);
}

static uint32_t name_subtree_store(TSParser *self, TSNode node, uint64_t selector, uint32_t value) {
  NameRolesWorkspace *workspace = self->name_roles;
  uint32_t id = name_subtree_index(self, node, selector, true);
  if (id <= workspace->subtree_values.size) return id;
  Subtree tree = *(const Subtree *)node.id;
  // Keep cache keys unique when the subtree pool recycles discarded alternatives.
  wb_ts_subtree_retain(tree);
  array_push(&workspace->subtree_values, ((NameSubtreeValue){.tree = tree, .value = value}));
  return id;
}

static void name_spine_save(TSParser *self, uint64_t selector, uint32_t value, uint32_t capture_depth) {
  NameRolesWorkspace *workspace = self->name_roles;
  for (uint32_t i = 0; i < workspace->spine_nodes.size; i++) {
    uint32_t id = name_subtree_store(self, *array_get(&workspace->spine_nodes, i), selector, value);
    array_get(&workspace->subtree_values, id - 1)->has_capture = i < capture_depth;
  }
}

static const NameSubtreeValue *name_spine_cached(TSParser *, TSNode, TSFieldId);
static bool name_has_capture_child(const TSLanguage *, Subtree);

static uint32_t name_spine_spelling(TSParser *self, TSNode node, TSFieldId field, bool create, bool *wrapped) {
  NameRolesWorkspace *workspace = self->name_roles;
  array_clear(&workspace->spine_nodes);
  uint32_t spelling = 0, capture_depth = 0;
  bool cached = false;
  for (;;) {
    Subtree tree = *(const Subtree *)node.id;
    if (!ts_subtree_child_count(tree)) {
      spelling = name_role_identifier(self, node, create || workspace->spine_nodes.size);
      break;
    }
    const NameSubtreeValue *entry = name_spine_cached(self, node, field);
    if (entry) {
      spelling = entry->value;
      if (entry->has_capture) {
        *wrapped = true;
        capture_depth = workspace->spine_nodes.size;
      }
      cached = true;
      break;
    }
    if (name_has_capture_child(self->language, tree)) {
      *wrapped = true;
      capture_depth = workspace->spine_nodes.size;
    }
    node = wb_ts_node_unique_direct_field(node, field);
    if (!node.id) break;
  }
  if (cached || workspace->spine_nodes.size >= NameSpineThreshold) {
    name_spine_save(self, field, spelling, capture_depth);
  }
  return spelling;
}

static const NameSubtreeValue *name_spine_cached(TSParser *self, TSNode node, TSFieldId field) {
  if (ts_subtree_size_bytes(*(const Subtree *)node.id) < NameSpineThreshold) return NULL;
  NameRolesWorkspace *workspace = self->name_roles;
  uint32_t id = name_subtree_index(self, node, field, false);
  if (id) return array_get(&workspace->subtree_values, id - 1);
  array_push(&workspace->spine_nodes, node);
  return NULL;
}

static bool name_has_capture_child(const TSLanguage *language, Subtree tree) {
  const Subtree *children = ts_subtree_children(tree);
  for (uint32_t i = 0; i < ts_subtree_child_count(tree); i++) {
    const uint16_t *op = name_role_ops(language, ts_subtree_symbol(children[i]));
    for (; op && *op; op = name_role_next_op(op)) {
      if (*op == NameRoleCaptureScope) return true;
    }
  }
  return false;
}

static uint64_t name_scope_attachment(uint16_t instruction, uint16_t kind) {
  return ((uint64_t)instruction << 32) | kind;
}

static uint32_t name_inner_scope(TSParser *self, TSNode node, TSFieldId field, uint64_t selector) {
  NameRolesWorkspace *workspace = self->name_roles;
  array_clear(&workspace->spine_nodes);
  uint32_t result = 0;
  while ((node = wb_ts_node_unique_direct_field(node, field)).id) {
    node.context[3] = 0;
    uint32_t id = name_subtree_index(self, node, selector, false);
    if (id) {
      result = array_get(&workspace->subtree_values, id - 1)->value;
      break;
    }
    if (ts_subtree_size_bytes(*(const Subtree *)node.id) >= NameSpineThreshold) {
      array_push(&workspace->spine_nodes, node);
    }
  }
  if (workspace->spine_nodes.size >= NameSpineThreshold) name_spine_save(self, selector, result, 0);
  return result;
}

#define NAME_DISPUTED_LIST (UINT64_MAX - 1)

static void name_transfer_scope(TSParser *self, TSNode node, uint32_t opening, NameScope *scope, const uint16_t *op) {
  uint64_t source = name_scope_attachment(NameRoleCaptureScope, op[1]);
  if (*op == NameRoleCaptureScope) {
    if (scope->pending_scope == (((uint32_t)op[1] << 16) | op[2])) {
      NameRolesWorkspace *workspace = self->name_roles;
      uint32_t keys = name_map_get(&workspace->maps, workspace->reused_names, opening);
      if (keys && name_map_merge(&workspace->maps, scope->pending, keys, NameMapRestrict)) {
        name_subtree_store(self, wb_ts_node_new(NULL, node.id, length_zero(), 0), NAME_DISPUTED_LIST, opening);
        workspace->list_pass = NameListsPending;
      }
      uint32_t id = name_subtree_store(self, node, source, scope->pending);
      scope->captures = name_map_put(&self->name_roles->maps, scope->captures, id, 1);
      scope->pending = 0;
      scope->pending_scope = 0;
    }
    return;
  }
  uint64_t owner = name_scope_attachment(NameRolePublishScope, op[1]);
  uint32_t source_id = name_inner_scope(self, node, op[4], owner);
  if (!source_id) {
    TSNode child = wb_ts_node_unique_direct_field(node, op[3]);
    if (!child.id) return;
    child.context[3] = 0;
    source_id = name_subtree_index(self, child, source, false);
    if (!source_id) return;
  }
  uint32_t captured = array_get(&self->name_roles->subtree_values, source_id - 1)->value;
  scope->captures = name_map_remove(&self->name_roles->maps, scope->captures, source_id);
  scope->pending = scope->pending_scope == op[2]
    ? name_map_merge(&self->name_roles->maps, captured, scope->pending, NameMapOverlay)
    : captured;
  scope->pending_scope = op[2];
  name_subtree_store(self, node, owner, source_id);
}

// code-gauge-allow functionCognitiveComplexity -- each consumed child can carry several capture instructions
static void name_retire_consumed_captures(TSParser *self, TSNode node, NameScope *scope) {
  if (!scope->captures) return;
  Subtree parent = *(const Subtree *)node.id;
  const Subtree *children = ts_subtree_children(parent);
  Length position = {.bytes = wb_ts_node_start_byte(node), .extent = wb_ts_node_start_point(node)};
  for (uint32_t i = 0; i < ts_subtree_child_count(parent); i++) {
    Subtree child = children[i];
    if (i) position = length_add(position, ts_subtree_padding(child));
    const uint16_t *op = name_role_ops(self->language, ts_subtree_symbol(child));
    if (op && !ts_subtree_extra(child)) {
      TSNode child_node = wb_ts_node_new(node.tree, &children[i], position, 0);
      for (; *op; op = name_role_next_op(op)) {
        if (*op != NameRoleCaptureScope) continue;
        uint32_t id = name_subtree_index(self, child_node, name_scope_attachment(*op, op[1]), false);
        if (id) scope->captures = name_map_remove(&self->name_roles->maps, scope->captures, id);
      }
    }
    position = length_add(position, ts_subtree_size(child));
  }
}

static void name_role_apply_binding(TSParser *self, TSNode node, const uint16_t *op, NameBinding *binding) {
  binding->role = op[1] & NameRoleValueMask;
  binding->only_when_bound = (op[1] & NameRoleRequireBinding) != 0;
  TSFieldId field = op[3] & NameRoleValueMask;
  TSNode child = wb_ts_node_unique_direct_field(node, field);
  if (!child.id) return;
  bool nested = (op[3] & NameRoleRepeatField) && ts_subtree_child_count(*(const Subtree *)child.id);
  bool wrapped = false;
  uint32_t key = nested ? name_spine_spelling(self, child, field, !binding->only_when_bound, &wrapped)
                        : name_role_identifier(self, child, !binding->only_when_bound);
  if (*op == NameRoleFileBind) {
    name_role_bind_file(self, key, binding, op[2]);
  } else {
    binding->next = op[2];
    name_role_bind(self, key, binding, wrapped ? wb_ts_node_end_byte(node) : 0);
  }
}

static void name_role_add_mismatch(TSParser *, MutableSubtree);
static bool name_check_parameter_use(TSParser *, const NameScope *, Subtree, Length);

// code-gauge-allow functionCognitiveComplexity -- scope events and bindings share the same reduction context
static TS_NOINLINE void ts_name_roles_reduce(TSParser *self, StackVersion version, MutableSubtree parent,
                                             const uint16_t *op, bool has_lookahead) {
  uint32_t *id = wb_ts_stack_name_roles(self->stack, version);
  if (!op && !name_scope_borrow(self, *id)->captures) return;
  NameScope original = name_scope_load(self, *id);
  NameBinding binding = {.scope = original};
  TSTree tree = {.language = self->language, .root = ts_subtree_from_mut(parent)};
  Length position = wb_ts_stack_position(self->stack, version);
  Length start = length_add(position, ts_subtree_padding(tree.root));
  TSNode node = wb_ts_node_new(&tree, &tree.root, start, 0);
  bool annotated = false;
  for (; op && *op; op = name_role_next_op(op)) {
    if (*op == NameRoleClose && op[1] == original.scope) {
      name_scope_close(self, &binding.scope, original.scope);
    }
    if (!has_lookahead || ts_subtree_error_cost(tree.root)) continue;
    if (*op == NameRoleCaptureScope || *op == NameRolePublishScope) {
      name_transfer_scope(self, node, position.bytes, &binding.scope, op);
      continue;
    }
    if (*op == NameRoleBind) annotated = name_check_parameter_use(self, &original, tree.root, start);
    if (*op == NameRoleBind || *op == NameRoleFileBind) name_role_apply_binding(self, node, op, &binding);
  }
  if ((annotated || binding.scope.locals != original.locals) && binding.scope.closing_destination >> 16) {
    binding.scope.parameter = (NameParameter){
      .key = name_map_added_key(&self->name_roles->maps, binding.scope.locals, original.locals),
      .end_byte = start.bytes + ts_subtree_size_bytes(tree.root),
      .rank = ts_subtree_dynamic_precedence(tree.root),
    };
  }
  if (binding.repeated_parameter) name_role_add_mismatch(self, parent);
  name_retire_consumed_captures(self, node, &binding.scope);
  if (memcmp(&original, &binding.scope, sizeof(original))) {
    *id = name_scope_save(self, binding.scope);
  }
}

static bool name_check_parameter_use(TSParser *self, const NameScope *scope, Subtree tree, Length start) {
  if (!(scope->closing_destination >> 16) || (!scope->locals && !scope->file_names)) return false;
  TSRoleTuple rank = ts_rank_tuple(self->tree_pool.role_store, ts_subtree_dynamic_precedence(tree));
  while (ts_subtree_child_count(tree)) tree = ts_subtree_children(tree)[0];
  uint32_t key = name_role_leaf_spelling(self, tree, 0, start, false);
  name_check_parameter_reuse(self, scope, key, true);
  return key && !rank.cost && rank.score > 0 && name_map_get(&self->name_roles->maps, scope->file_names, key);
}

static bool name_role_site(const TSLanguage *language, TableEntry entry) {
  const uint16_t *table = language->name_roles;
  uint32_t length = language->name_role_word_count;
  uint32_t count = table[length - 1];
  const uint16_t *sites = table + length - 1 - count;
  uint16_t offset = (uint16_t)(entry.actions - language->parse_actions);
  uint32_t low = 0, high = count;
  while (low < high) {
    uint32_t middle = low + (high - low) / 2;
    if (sites[middle] < offset) {
      low = middle + 1;
    } else {
      high = middle;
    }
  }
  return low < count && sites[low] == offset;
}

static uint16_t name_role_use_flags(const TSLanguage *language, TSSymbol symbol) {
  const uint16_t *op = name_role_ops(language, symbol);
  return op && *op == NameRoleUse ? op[1] : 0;
}

static bool name_role_reduction(const TSLanguage *language, TableEntry entry, ReduceAction action) {
  if (!(language->name_roles[action.symbol] & NameRoleValueMask)) return false;
  uint16_t count = action.child_count;
  return count == 1 || (count > 1 && (entry.action_count > 1 || (name_role_use_flags(language, action.symbol) & NameRoleUseRequired)) && name_role_site(language, entry));
}

#define NAME_CAPTURE_SPELLING UINT64_MAX

static uint32_t name_scope_capture_key(NameMapPool *, NameScope, NameScope, uint32_t);
static uint32_t name_scope_inherit(NameRolesWorkspace *, NameCapture *, NameMapNode, uint32_t);

static uint32_t name_scope_pack_capture(void *payload, uint32_t named, uint32_t unnamed, StackCapture pair) {
  TSParser *self = payload;
  NameRolesWorkspace *workspace = self->name_roles;
  NameMapPool *maps = &workspace->maps;
  NameScope x = name_scope_load(self, named), y = name_scope_load(self, unnamed);
  uint32_t key = name_scope_capture_key(maps, x, y, pair.opening);
  if (!key) return 0;
  uint32_t bound = name_map_get(maps, x.transferred_names, key);
  NameMapNode outer = name_map_lookup(maps, y.names, key);
  NameCapture capture = {.trees = pair, .fallbacks = 1, .inherited = name_map_get(maps, x.decisions, key)};
  uint32_t fallback = name_scope_inherit(workspace, &capture, outer, bound);
  if (!fallback) return 0;
  if (fallback == bound) return named;
  name_subtree_store(self, wb_ts_node_new(NULL, &pair.preferred, length_zero(), 0), NAME_CAPTURE_SPELLING, key);
  wb_ts_subtree_retain(pair.fallback);
  array_push(&workspace->alternatives, capture);
  x.names = name_map_bind(maps, x.names, key, bound | (fallback << 16), workspace->alternatives.size);
  return name_scope_save(self, x);
}

static uint32_t name_scope_inherit(NameRolesWorkspace *workspace, NameCapture *capture, NameMapNode outer,
                                   uint32_t bound) {
  uint32_t role = (uint16_t)outer.child[0], previous = outer.child[1];
  if (!previous) return role;
  if ((capture->inherited & ~NAME_CAPTURE_NAMED) == previous) return name_map_role(outer, capture->inherited);
  if (role != bound) return 0;
  // Inheriting the typedef excludes every intervening capture of this spelling.
  capture->previous = previous;
  capture->fallbacks += array_get(&workspace->alternatives, previous - 1)->fallbacks;
  return outer.child[0] >> 16;
}

static uint32_t name_scope_capture_key(NameMapPool *maps, NameScope x, NameScope y, uint32_t opening) {
  if (!x.transferred_names || x.opening_byte != opening || x.parent != y.parent) return 0;
  uint32_t key = name_map_added_key(maps, x.transferred_names, y.transferred_names);
  if (!key || name_map_get(maps, x.invalidated, key)) return 0;
  uint32_t bound = name_map_get(maps, x.transferred_names, key);
  if (!name_map_equal(maps, x.names, name_map_put(maps, y.names, key, bound))) return 0;
  y.names = x.names;
  y.transferred_names = x.transferred_names;
  return memcmp(&x, &y, sizeof(x)) ? 0 : key;
}

static void name_scope_expand(TSParser *, StackVersion, uint32_t);

static void name_scope_expand_shift(TSParser *self, StackVersion version, uint32_t action, Subtree token) {
  if (!(action & (TS_PARSE_ACTION_GUARDED_SHIFT | TS_PARSE_ACTION_ROLE_SNAPSHOT)) ||
      (action & TS_PARSE_ACTION_FILE_ROLE_ONLY) || !token.ptr || ts_subtree_child_count(token)) return;
  Length start = length_add(wb_ts_stack_position(self->stack, version), ts_subtree_padding(token));
  name_scope_expand(self, version, name_role_key(self, start, ts_subtree_size(token).bytes, false));
}

static void name_scope_expand_reduction(TSParser *self, StackVersion version, ReduceAction action) {
  if (name_role_use_flags(self->language, action.symbol) & NameRoleUseFile) return;
  Length start = {0};
  Subtree token = wb_ts_stack_reduction_leaf(self->stack, version, &start);
  if (!token.ptr) return;
  TSSymbol alias = ts_language_alias_at(self->language, action.production_id, 0);
  name_scope_expand(self, version, name_role_leaf_spelling(self, token, alias, start, false));
}

static void name_scope_expand(TSParser *self, StackVersion version, uint32_t key) {
  if (!key) return;
  NameRolesWorkspace *workspace = self->name_roles;
  NameScope scope = name_scope_load(self, *wb_ts_stack_name_roles(self->stack, version));
  NameMapPool *maps = &workspace->maps;
  uint32_t id = name_map_lookup(maps, scope.names, key).child[1];
  if (!id) return;
  NameCapture capture = *array_get(&workspace->alternatives, id - 1);
  if ((name_map_get(maps, scope.decisions, key) & ~NAME_CAPTURE_NAMED) == id) return;
  NameScope fallback = scope;
  fallback.deferred_fallbacks += capture.fallbacks;
  scope.decisions = name_map_put(maps, scope.decisions, key, id | NAME_CAPTURE_NAMED);
  fallback.decisions = name_map_put(maps, fallback.decisions, key, id);
  StackVersion alternate = wb_ts_stack_copy_version(self->stack, version);
  *wb_ts_stack_name_roles(self->stack, version) = name_scope_save(self, scope);
  *wb_ts_stack_name_roles(self->stack, alternate) = name_scope_save(self, fallback);
}

static bool name_scope_resolve_child(TSParser *, NameScope *, Subtree *);

static void name_scope_materialize(TSParser *self, StackVersion version, MutableSubtree parent) {
  NameRolesWorkspace *workspace = self->name_roles;
  if (!workspace || !workspace->alternatives.size) return;
  uint32_t *context = wb_ts_stack_name_roles(self->stack, version);
  NameScope scope = name_scope_load(self, *context);
  if (!scope.decisions) return;
  Subtree *children = ts_subtree_children(parent);
  bool replaced = false;
  for (uint32_t i = 0; i < parent.ptr->child_count; i++) {
    replaced |= name_scope_resolve_child(self, &scope, &children[i]);
  }
  if (replaced) wb_ts_subtree_summarize_children(&self->tree_pool, parent, self->language);
  if (scope.decisions != name_scope_borrow(self, *context)->decisions) *context = name_scope_save(self, scope);
}

static bool name_scope_resolve_child(TSParser *self, NameScope *scope, Subtree *child) {
  if (!ts_subtree_child_count(*child)) return false;
  TSNode node = wb_ts_node_new(NULL, child, length_zero(), 0);
  uint32_t index = name_subtree_index(self, node, NAME_CAPTURE_SPELLING, false);
  if (!index) return false;
  NameRolesWorkspace *workspace = self->name_roles;
  uint32_t key = array_get(&workspace->subtree_values, index - 1)->value;
  uint32_t id = name_map_get(&workspace->maps, scope->decisions, key);
  if (!id) return false;
  NameCapture capture = *array_get(&workspace->alternatives, (id & ~NAME_CAPTURE_NAMED) - 1);
  if (child->bits != capture.trees.preferred.bits) return false;
  uint32_t restored = capture.previous && !(id & NAME_CAPTURE_NAMED) ? capture.previous : capture.inherited;
  scope->decisions = restored ? name_map_put(&workspace->maps, scope->decisions, key, restored)
                              : name_map_remove(&workspace->maps, scope->decisions, key);
  if (id & NAME_CAPTURE_NAMED) return false;
  scope->deferred_fallbacks--;
  wb_ts_subtree_retain(capture.trees.fallback);
  wb_ts_subtree_release(&self->tree_pool, *child);
  *child = capture.trees.fallback;
  return true;
}

static TSRoleRank name_scope_version_rank(TSParser *self, StackVersion version, TSRoleRank rank) {
  uint32_t context = *wb_ts_stack_name_roles(self->stack, version);
  // The selected declarator contributes its own penalty only once the function reduces.
  uint32_t count = name_scope_borrow(self, context)->deferred_fallbacks;
  if (!count) return rank;
  TSNameRoleStore *store = self->tree_pool.role_store;
  TSRoleTuple tuple = ts_rank_tuple(store, rank);
  tuple.capture_fallbacks = count > UINT32_MAX - tuple.capture_fallbacks ? UINT32_MAX : tuple.capture_fallbacks + count;
  return wb_ts_rank_save(store, tuple);
}

static uint32_t name_roles_at_leaf(TSParser *self, uint32_t context, Subtree child, Length start) {
  const NameScope *scope = name_scope_borrow(self, context);
  if ((!scope->names && !scope->file_names) || ts_subtree_error_cost(child)) return 0;
  Length size = ts_subtree_size(child);
  if (size.extent.row) return 0;
  uint32_t key = name_role_key(self, start, size.bytes, false);
  if (!key) return 0;
  NameMapPool *maps = &self->name_roles->maps;
  uint16_t local = scope->names && name_map_get(maps, scope->invalidated, key)
    ? NAME_MAP_BOUND_WITHOUT_ROLE : name_map_role(name_map_lookup(maps, scope->names, key), name_map_get(maps, scope->decisions, key));
  return (name_map_get(maps, scope->file_names, key) << 16) | local;
}

static uint16_t name_role_for_use(uint32_t roles, uint16_t flags) {
  return (uint16_t)((flags & NameRoleUseFile) ? roles >> 16 : roles);
}

static bool ts_parser__guarded_use(TSParser *self, ReduceAction action) {
  return self->tree_pool.role_store && action.child_count == 1 && !action.is_extra &&
    (name_role_use_flags(self->language, action.symbol) & NameRoleUseGuarded);
}

typedef struct {
  TSParser *parser;
  uint32_t context;
  TSSymbol alias;
  uint16_t flags;
  uint16_t role;
} NameRoleGuard;

static bool name_role_matches_guard(void *payload, Subtree child, Length start) {
  const NameRoleGuard *guard = payload;
  TSSymbol symbol = guard->alias ? guard->alias : ts_subtree_symbol(child);
  if (ts_subtree_extra(child) || ts_subtree_child_count(child) || !name_role_is_identifier(guard->parser->language, symbol)) return false;
  start = length_add(start, ts_subtree_padding(child));
  uint32_t roles = name_roles_at_leaf(guard->parser, guard->context, child, start);
  return name_role_for_use(roles, guard->flags) == guard->role;
}

static StackReductionStatus name_role_reduction_filter(
  TSParser *self, StackVersion version, ReduceAction action, NameRoleGuard *guard
) {
  if (!ts_parser__guarded_use(self, action)) return (StackReductionStatus){0};
  *guard = (NameRoleGuard){
    .parser = self,
    .context = *wb_ts_stack_name_roles(self->stack, version),
    .alias = ts_language_alias_at(self->language, action.production_id, 0),
    .flags = name_role_use_flags(self->language, action.symbol),
    .role = self->language->name_roles[action.symbol] & NameRoleValueMask,
  };
  return (StackReductionStatus){.accept = name_role_matches_guard, .payload = guard};
}

static TS_NOINLINE bool ts_parser__guard_allows_shift(
  TSParser *self, StackVersion version, uint32_t action, Subtree token
) {
  // A scope operation on the shifted token can change the binding before reduction.
  if (!token.ptr || ts_subtree_child_count(token) || ts_subtree_extra(token) ||
      wb_ts_stack_extra_context(self->stack, version) ||
      name_role_ops(self->language, ts_subtree_symbol(token))) return true;

  LookaheadIterator it = ts_language_lookaheads(self->language, ts_packed_shift_state(action));
  while (ts_lookahead_iterator__next(&it)) {
    if (it.symbol >= self->language->token_count) continue;
    for (unsigned i = 0; i < it.action_count; i++) {
      uint32_t next = it.actions[i];
      if ((next & TS_PARSE_ACTION_TYPE_MASK) != TSParseActionTypeReduce) continue;
      NameRoleGuard guard;
      ReduceAction reduce = ts_language_reduce_action(self->language, self->table_cache.layout, next);
      StackReductionStatus filter = name_role_reduction_filter(self, version, reduce, &guard);
      return !filter.accept || filter.accept(filter.payload, token, wb_ts_stack_position(self->stack, version));
    }
  }
  return true;
}

static bool name_role_has_unbound_alternative(TSParser *self, StackVersion version, Subtree child, Length start, uint16_t flags) {
  uint32_t end = start.bytes + ts_subtree_size_bytes(child);
  for (StackVersion i = 0, n = wb_ts_stack_version_count(self->stack); i < n; i++) {
    if (i != version && wb_ts_stack_is_active(self->stack, i) &&
        wb_ts_stack_position(self->stack, i).bytes == end &&
        !name_role_for_use(name_roles_at_leaf(self, *wb_ts_stack_name_roles(self->stack, i), child, start), flags)) return true;
  }
  return false;
}

static bool name_role_has_rival(TSParser *self, const NameRoleConflict *conflict, TSSymbol raw,
                                uint16_t use, uint16_t required_role) {
  const TableEntry *entry = conflict->entry;
  for (uint32_t i = 0; i < entry->action_count; i++) {
    uint32_t packed = entry->actions[i];
    if ((packed & TS_PARSE_ACTION_TYPE_MASK) != TSParseActionTypeReduce) continue;
    ReduceAction action = ts_language_reduce_action(self->language, self->table_cache.layout, packed);
    if (action.child_count != conflict->child_count) continue;
    uint16_t role = self->language->name_roles[action.symbol] & NameRoleValueMask;
    if (!role || role == use || (required_role && role != required_role)) continue;
    TSSymbol alias = ts_language_alias_at(self->language, action.production_id, 0);
    if (name_role_is_identifier(self->language, alias ? alias : raw)) return true;
  }
  return false;
}

static TSStateId name_role_trailing_state(TSParser *self, Subtree tree, TSStateId state) {
  // Only a file role that can reduce before the current token competes with the local binding.
  unsigned remaining = 32;
  while (ts_subtree_child_count(tree)) {
    unsigned count = ts_subtree_child_count(tree);
    if (count > remaining || ts_subtree_error_cost(tree)) return 0;
    remaining -= count;
    const Subtree *children = ts_subtree_children(tree);
    for (unsigned i = 0; i + 1 < count; i++) {
      if (ts_subtree_extra(children[i])) continue;
      state = ts_table_cache_next_state(self->table_cache, self->language, state, ts_subtree_symbol(children[i]));
      if (!state) return 0;
    }
    tree = children[count - 1];
  }
  return ts_table_cache_next_state(self->table_cache, self->language, state, ts_subtree_symbol(tree));
}

static bool name_role_file_rival(TSParser *self, const StackPredecessor *previous, TSSymbol raw, uint16_t known, uint16_t file_role) {
  Subtree tree;
  TSStateId state;
  for (unsigned i = 0; wb_ts_stack_predecessor_link(previous, i, &tree, &state); i++) {
    TSStateId next = name_role_trailing_state(self, tree, state);
    if (!next) continue;
    TableEntry entry;
    ts_table_cache_entry(self->table_cache, self->language, next, raw, &entry);
    NameRoleConflict conflict = {.entry = &entry, .child_count = 1};
    if (name_role_has_rival(self, &conflict, previous->symbol, known, file_role)) return true;
  }
  return false;
}

static bool name_role_can_shadow(TSParser *self, StackVersion version, uint16_t known, uint16_t flags, TSSymbol raw) {
  uint32_t context = *wb_ts_stack_name_roles(self->stack, version);
  if (!name_scope_borrow(self, context)->collect_locals) return false;
  StackPredecessor previous;
  if (!wb_ts_stack_predecessor(self->stack, version, &previous)) return true;
  if (!previous.symbol) return false;
  if (name_role_is_identifier(self->language, previous.symbol)) {
    // A shared identifier can be a prefix macro or an established type introducing a parameter.
    if (!previous.shared_leaf.ptr || ts_subtree_child_count(previous.shared_leaf)) return false;
    uint32_t roles = name_roles_at_leaf(self, context, previous.shared_leaf, previous.start);
    if (!roles) return true;
    uint16_t file_role = roles >> 16;
    if (!file_role || (flags & NameRoleUseFile)) return name_role_for_use(roles, flags) == known;
    return !name_role_file_rival(self, &previous, raw, known, file_role);
  }
  const uint16_t *op = name_role_ops(self->language, previous.symbol);
  return !op || *op != NameRoleOpen;
}

static bool name_role_contradicts_use(TSParser *self, StackVersion version, Subtree child, Length leaf,
                                      const NameRoleConflict *conflict, TSSymbol symbol) {
  uint16_t use = self->language->name_roles[symbol] & NameRoleValueMask;
  uint16_t flags = name_role_use_flags(self->language, symbol);
  bool snapshot = conflict->child_count > 1;
  uint32_t roles = snapshot ? ts_subtree_identifier_roles(child)
    : name_roles_at_leaf(self, *wb_ts_stack_name_roles(self->stack, version), child, leaf);
  uint16_t known = name_role_for_use(roles, flags);
  if (flags & NameRoleUseRequired) return known != use;
  if (!known || known == NAME_MAP_BOUND_WITHOUT_ROLE || known == use) return false;
  if (snapshot) return name_role_has_rival(self, conflict, ts_subtree_symbol(child), use, 0);
  if (name_role_has_rival(self, conflict, ts_subtree_symbol(child), use, known)) return true;
  if (name_role_can_shadow(self, version, known, flags, ts_subtree_symbol(child))) return false;
  return !name_role_has_unbound_alternative(self, version, child, leaf, flags);
}

static bool name_role_contradicts_reduction(TSParser *self, StackVersion version, MutableSubtree parent,
                                            const NameRoleConflict *conflict) {
  Length start = wb_ts_stack_position(self->stack, version);
  const Subtree *children = ts_subtree_children(parent);
  for (uint32_t i = 0; i < parent.ptr->child_count; i++) {
    Subtree child = children[i];
    if (ts_subtree_extra(child)) {
      start = length_add(start, ts_subtree_total_size(child));
      continue;
    }
    TSSymbol raw = ts_subtree_symbol(child);
    TSSymbol alias = ts_language_alias_at(self->language, parent.ptr->production_id, 0);
    if (ts_subtree_child_count(child) || !name_role_is_identifier(self->language, alias ? alias : raw)) return false;
    Length leaf = length_add(start, ts_subtree_padding(child));
    return name_role_contradicts_use(self, version, child, leaf, conflict, parent.ptr->symbol);
  }
  return false;
}

static TS_NOINLINE void ts_name_roles_rank_reduction(TSParser *self, StackVersion version,
                                                     MutableSubtree parent, const NameRoleConflict *conflict) {
  if (name_role_contradicts_reduction(self, version, parent, conflict)) name_role_add_mismatch(self, parent);
}

static void name_role_add_mismatch(TSParser *self, MutableSubtree parent) {
  TSRoleRank mismatch = wb_ts_rank_save(self->tree_pool.role_store, (TSRoleTuple){.cost = 1});
  parent.ptr->dynamic_precedence = ts_rank_add(self->tree_pool.role_store, parent.ptr->dynamic_precedence, mismatch);
}

static Subtree ts_name_roles_shift_token(TSParser *self, StackVersion version, Subtree token, bool snapshot) {
  if (wb_ts_stack_extra_context(self->stack, version)) return token;
  const TSSymbol symbol = ts_subtree_symbol(token);
  uint32_t *id = wb_ts_stack_name_roles(self->stack, version);
  const uint16_t snapshot_identifier = 1;
  if (snapshot && *id && (self->language->name_roles[symbol] & snapshot_identifier) && !ts_subtree_child_count(token)) {
    Length start = length_add(wb_ts_stack_position(self->stack, version), ts_subtree_padding(token));
    uint32_t roles = name_roles_at_leaf(self, *id, token, start);
    roles &= ~(NAME_MAP_BOUND_WITHOUT_ROLE | (NAME_MAP_BOUND_WITHOUT_ROLE << 16));
    if (roles) token = wb_ts_subtree_set_identifier_roles(&self->tree_pool, token, roles);
  }
  const uint16_t *op = name_role_ops(self->language, symbol);
  if (op || (*id & NAME_SCOPE_PENDING)) ts_name_roles_shift(self, version, id, op);
  return token;
}
#endif
