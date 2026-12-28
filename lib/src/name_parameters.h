#ifndef TREE_SITTER_NAME_PARAMETERS_H_
#define TREE_SITTER_NAME_PARAMETERS_H_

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

static StackParameterChoice name_resolve_parameter_choice(TSParser *, const NameScope *, const NameScope *, uint32_t, StackParameterChoice);
static uint32_t name_scope_enclosing_names(const TSParser *, uint32_t);
static bool name_parameters_both_unresolved(const TSNameRoleStore *, NameParameter, NameParameter);
static StackParameterChoice name_parameter_choice(TSParser *, const NameScope *, const NameScope *);
static bool name_prefers_unnamed(TSParser *, const NameScope *, const NameScope *);
static StackParameterChoice name_prefer_unshadowed(TSParser *, const NameScope *, const NameScope *, uint32_t);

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
  if (name_parameters_both_unresolved(self->tree_pool.role_store, x->parameter, y->parameter)) return false;
  uint32_t disputed = name_map_get(maps, self->name_roles->parameter_uses, x->opening_byte);
  if (disputed && !name_map_equal(maps, name_map_merge(maps, x->locals, disputed, NameMapRestrict),
                                  name_map_merge(maps, y->locals, disputed, NameMapRestrict))) return false;
  if (self->name_roles->list_pass == NameListsResolving && name_list_disputed(self, x->opening_byte)) return false;
  StackParameterChoice choice = name_scope_parameter_preference(maps, x->locals, y->locals,
    outer, name_scope_enclosing_names(self, y->parent));
  preference->parameters = name_resolve_parameter_choice(self, x, y, outer, choice);
  return preference->parameters != StackParametersNone;
}

static StackParameterChoice name_resolve_parameter_choice(TSParser *self, const NameScope *x, const NameScope *y,
                                                          uint32_t outer, StackParameterChoice choice) {
  switch (choice) {
    case StackParametersIncomparable:
      return name_parameter_choice(self, x, y);
    case StackParametersLeft:
      return name_prefers_unnamed(self, x, y) ? StackParametersRight : choice;
    case StackParametersRight:
      return name_prefers_unnamed(self, y, x) ? StackParametersLeft : choice;
    case StackParametersNone:
      return x->parent == y->parent && outer ? name_prefer_unshadowed(self, x, y, outer) : choice;
  }
  return StackParametersNone;
}

static uint32_t name_scope_enclosing_names(const TSParser *self, uint32_t parent) {
  const NameScope *scope = name_scope_borrow(self, parent);
  while (scope->collect_locals) scope = name_scope_borrow(self, scope->parent);
  return scope->names;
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

#endif
