#ifndef TREE_SITTER_NAME_ROLES_H_
#define TREE_SITTER_NAME_ROLES_H_

#include "./name_role_table.h"

#define NAME_SCOPE_PENDING ((uint32_t)1 << 31)

static uint32_t name_role_intern(TSParser *self, const void *data, uint32_t size) {
  return scanner_state_table_intern(&self->scanner_states, data, size);
}

static NameScope name_scope_load(const TSParser *self, uint32_t id) {
  id &= ~NAME_SCOPE_PENDING;
  if (!id) {
    return (NameScope){0};
  }
  // This table interns only fixed-size NameScope values, so an id also locates its bytes.
  NameScope scope;
  memcpy(&scope, self->name_roles->scopes.bytes.contents + (size_t)(id - 1) * sizeof(scope), sizeof(scope));
  return scope;
}

static uint32_t name_scope_save(TSParser *self, NameScope scope) {
  if (!scope.names && !scope.parent && !scope.scope && !scope.pending && !scope.invalidated) {
    return 0;
  }
  NameRolesWorkspace *workspace = self->name_roles;
  uint32_t slot = (scope.parent ^ scope.names ^ scope.pending ^ scope.invalidated ^ scope.scope) & 15;
  uint32_t id = workspace->cached_scopes[slot];
  NameScope cached = name_scope_load(self, id);
  if (!id || memcmp(&cached, &scope, sizeof(scope))) {
    id = scanner_state_table_intern(&workspace->scopes, (const char *)&scope, sizeof(scope));
    workspace->cached_scopes[slot] = id;
  }
  return id | (scope.pending_scope ? NAME_SCOPE_PENDING : 0);
}

// code-gauge-allow functionCognitiveComplexity -- ancestor agreement and cached parent-pair results are resolved on the same iterative path
// code-gauge-allow functionNcss -- the descent and unwind must share exact scope-pair identities
static uint32_t ts_name_roles_join(void *payload, uint32_t a, uint32_t b) {
  TSParser *self = payload;
  array_clear(&self->name_roles->scope_join_path);
  uint32_t parent;
  NameRolesWorkspace *workspace = self->name_roles;
  // Recovery can repeatedly join the same unequal ancestor pair while moving through unmatched delimiters.
  for (;;) {
    if (a == b) {
      parent = a;
      break;
    }
    uint32_t pair[2] = {a < b ? a : b, a < b ? b : a};
    uint32_t index =
      scanner_state_table_intern(&workspace->scope_pairs, (const char *)pair, sizeof(pair)) - 1;
    if (index < workspace->pair_results.size) {
      uint32_t cached = *array_get(&workspace->pair_results, index);
      if (cached != UINT32_MAX) {
        parent = cached;
        break;
      }
    } else {
      array_push(&workspace->pair_results, UINT32_MAX);
    }
    NameScope x = name_scope_load(self, a), y = name_scope_load(self, b);
    if (x.scope != y.scope) {
      parent = name_scope_save(self, (NameScope){.invalidated = name_map_merge(
                                                   &workspace->maps, x.invalidated, y.invalidated, true)});
      *array_get(&workspace->pair_results, index) = parent;
      break;
    }
    array_push(&workspace->scope_join_path, ((ScopeJoinStep){a, b, index}));
    a = x.parent;
    b = y.parent;
  }
  while (workspace->scope_join_path.size) {
    ScopeJoinStep pair = array_pop(&workspace->scope_join_path);
    NameScope x = name_scope_load(self, pair.left), y = name_scope_load(self, pair.right);
    NameScope joined = {
      .parent = parent,
      .scope = x.scope,
      .names = name_map_merge(&self->name_roles->maps, x.names, y.names, false),
      .invalidated = name_map_merge(&self->name_roles->maps, x.invalidated, y.invalidated, true),
      .transparent = x.transparent && y.transparent,
      .choice = x.choice && y.choice,
      .has_prior = x.has_prior || y.has_prior,
      .has_otherwise = x.has_otherwise && y.has_otherwise,
      .joined_names = name_map_merge(&self->name_roles->maps, x.joined_names, y.joined_names, false),
      .joined_invalidated =
        name_map_merge(&self->name_roles->maps, x.joined_invalidated, y.joined_invalidated, true),
    };
    if (x.pending_scope == y.pending_scope && x.pending_scope) {
      joined.pending = name_map_merge(&self->name_roles->maps, x.pending, y.pending, false);
      joined.pending_scope = joined.pending ? x.pending_scope : 0;
    }
    if (!memcmp(&joined, &x, sizeof(x))) {
      parent = pair.left;
    } else if (!memcmp(&joined, &y, sizeof(y))) {
      parent = pair.right;
    } else {
      parent = name_scope_save(self, joined);
    }
    *array_get(&workspace->pair_results, pair.index) = parent;
  }
  return parent;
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
  uint32_t key = 0;
  if (create) {
    key = name_role_intern(self, text, size);
  } else if (self->scanner_states.buckets.size) {
    uint64_t hash = scanner_state_hash(self->scanner_states.seed, text, size);
    uint32_t bucket = (uint32_t)hash & (self->scanner_states.buckets.size - 1);
    key = scanner_state_bucket_find(&self->scanner_states, bucket, hash, text, size);
  }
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

static void name_scope_close(TSParser *self, NameScope *scope, uint16_t kind) {
  if (scope->scope != kind) {
    return;
  }
  NameScope outer = name_scope_load(self, scope->parent);
  if (scope->choice) {
    uint32_t names = scope->has_prior
                       ? name_map_merge(&self->name_roles->maps, scope->joined_names, scope->names, false)
                       : scope->names;
    outer.names =
      scope->has_otherwise ? names : name_map_merge(&self->name_roles->maps, outer.names, names, false);
    outer.invalidated =
      name_map_merge(&self->name_roles->maps, scope->joined_invalidated, scope->invalidated, true);
  } else {
    if (scope->transparent) {
      outer.names = scope->names;
    }
    outer.invalidated = scope->invalidated;
  }
  *scope = outer;
}

static const uint16_t *name_role_next_op(const uint16_t *op) {
  if (*op == NameRoleBind) {
    return op + 4 + op[3];
  }
  if (*op != NameRoleOpen) {
    return op + 2;
  }
  const uint16_t *owners = op + 3;
  const uint16_t *transparent = owners + 1 + *owners;
  return transparent + 1 + *transparent;
}

static void name_scope_open(TSParser *self, StackVersion version, NameScope *scope, const uint16_t *op,
                            uint32_t pending, uint16_t next) {
  const uint16_t *owners = op + 3;
  if (*owners && !name_scope_has_owner(self, version, owners)) {
    return;
  }
  const uint16_t *transparent = owners + 1 + *owners;
  uint16_t kind = op[1];
  uint32_t names = next == kind ? pending : scope->names;
  *scope = (NameScope){
    .parent = name_scope_save(self, *scope),
    .scope = kind,
    .choice = op[2] != 0,
    .names = names,
    .invalidated = scope->invalidated,
    .transparent = name_scope_has_owner(self, version, transparent),
  };
}

static void name_scope_branch(TSParser *self, NameScope *scope, bool otherwise) {
  NameMapPool *pool = &self->name_roles->maps;
  scope->joined_names =
    scope->has_prior ? name_map_merge(pool, scope->joined_names, scope->names, false) : scope->names;
  scope->joined_invalidated = name_map_merge(pool, scope->joined_invalidated, scope->invalidated, true);
  scope->has_prior = true;
  scope->has_otherwise |= otherwise;
  NameScope original = name_scope_load(self, scope->parent);
  scope->names = original.names;
  scope->invalidated = original.invalidated;
}

static TS_NOINLINE void ts_name_roles_shift(TSParser *self, StackVersion version, uint32_t *id,
                                            const uint16_t *op) {
  NameScope scope = name_scope_load(self, *id);
  uint16_t next = scope.pending_scope, initial = scope.scope;
  uint32_t pending = scope.pending;
  scope.pending_scope = 0;
  scope.pending = 0;
  for (; op && *op; op = name_role_next_op(op)) {
    if (*op == NameRoleOpen) {
      name_scope_open(self, version, &scope, op, pending, next);
    }
    if (op[1] != initial || scope.scope != initial) {
      continue;
    }
    if (*op == NameRoleClose) {
      name_scope_close(self, &scope, initial);
    }
    if (*op == NameRoleReset || *op == NameRoleOtherwise) {
      name_scope_branch(self, &scope, *op == NameRoleOtherwise);
    }
  }
  *id = name_scope_save(self, scope);
}

typedef struct {
  NameScope scope;
  uint16_t role;
  uint16_t next;
  bool only_when_bound;
} NameBinding;

static uint32_t name_role_identifier(TSParser *self, TSNode node, bool create) {
  uint16_t sym = wb_ts_node_symbol(node);
  if (sym >= self->language->symbol_count + self->language->alias_count ||
      !(self->language->name_roles[sym] & NameRoleIdentifier) ||
      ts_subtree_child_count(*(const Subtree *)node.id)) {
    return 0;
  }
  Length start = {wb_ts_node_start_byte(node), wb_ts_node_start_point(node)};
  if (start.extent.row != wb_ts_node_end_point(node).row) {
    return 0;
  }
  return name_role_key(self, start, wb_ts_node_end_byte(node) - start.bytes, create);
}

static void name_role_bind(TSParser *self, uint32_t key, NameBinding *binding) {
  if (!key) {
    return;
  }
  if (binding->only_when_bound && (!name_map_get(&self->name_roles->maps, binding->scope.names, key) ||
                                   name_map_get(&self->name_roles->maps, binding->scope.invalidated, key))) {
    return;
  }
  if (!binding->role) {
    binding->scope.invalidated = name_map_put(&self->name_roles->maps, binding->scope.invalidated, key, 1);
  } else if (binding->next) {
    if (binding->scope.pending_scope != binding->next) {
      binding->scope.pending = binding->scope.names;
    }
    binding->scope.pending_scope = binding->next;
    binding->scope.pending =
      name_map_put(&self->name_roles->maps, binding->scope.pending, key, binding->role);
  } else {
    binding->scope.names = name_map_put(&self->name_roles->maps, binding->scope.names, key, binding->role);
  }
}

static bool name_role_children(TSParser *self, NameProjection child, TSFieldId field) {
  NameRolesWorkspace *workspace = self->name_roles;
  wb_ts_node_project_children(self, child.node, field, UINT32_MAX, &workspace->projected_children);
  for (uint32_t i = 0; i < workspace->projected_children.size; i++) {
    child.node = *array_get(&workspace->projected_children, i);
    array_push(&workspace->projections, child);
  }
  return workspace->projected_children.size > 0;
}

static uint32_t name_projection_index(TSParser *self, TSNode node, uint64_t selector, bool save) {
  Subtree tree = *(const Subtree *)node.id;
  uint64_t key[] = {tree.bits, ((uint64_t)node.context[3] << 32) | wb_ts_node_start_byte(node),
                    selector};
  ScannerStateTable *keys = &self->name_roles->projection_keys;
  if (save) return scanner_state_table_intern(keys, (const char *)&key, sizeof(key));
  if (!keys->buckets.size) return 0;
  uint64_t hash = scanner_state_hash(keys->seed, (const char *)&key, sizeof(key));
  return scanner_state_bucket_find(keys, (uint32_t)hash & (keys->buckets.size - 1), hash,
                                   (const char *)&key, sizeof(key));
}

static void name_projection_save(TSParser *self, TSNode node, uint64_t selector, NameProjectionResult result) {
  NameRolesWorkspace *workspace = self->name_roles;
  uint32_t id = name_projection_index(self, node, selector, true);
  if (id > workspace->projection_results.size) {
    // The cached endpoint's child slot belongs to this retained subtree.
    result.tree = *(const Subtree *)node.id;
    wb_ts_subtree_retain(result.tree);
    array_push(&workspace->projection_results, result);
  }
}

static uint64_t name_hidden_projection(TSFieldId field, TSFieldId inherited) {
  return ((uint64_t)1 << 32) | ((uint32_t)inherited << 16) | field;
}

bool wb_ts_parser_cached_field(TSParser *self, TSNode node, TSFieldId field, TSFieldId inherited, TSNode *endpoint) {
  uint32_t id = name_projection_index(self, node, name_hidden_projection(field, inherited), false);
  if (!id) return false;
  *endpoint = array_get(&self->name_roles->projection_results, id - 1)->endpoint;
  endpoint->tree = node.tree;
  return true;
}

void wb_ts_parser_cache_field(TSParser *self, TSNode node, TSFieldId field, TSFieldId inherited, TSNode endpoint) {
  name_projection_save(self, node, name_hidden_projection(field, inherited), (NameProjectionResult){.endpoint = endpoint});
}

static void name_spine_save(TSParser *self, TSFieldId field, uint32_t spelling) {
  NameRolesWorkspace *workspace = self->name_roles;
  for (uint32_t i = 0; i < workspace->spine_nodes.size; i++) {
    name_projection_save(self, *array_get(&workspace->spine_nodes, i), field, (NameProjectionResult){.spelling = spelling});
  }
}

static uint32_t name_spine_spelling(TSParser *self, TSNode node, TSFieldId field, bool create) {
  NameRolesWorkspace *workspace = self->name_roles;
  array_clear(&workspace->spine_nodes);
  uint32_t spelling = 0;
  bool cached = false;
  for (;;) {
    Subtree tree = *(const Subtree *)node.id;
    if (!ts_subtree_child_count(tree)) {
      spelling = name_role_identifier(self, node, create || workspace->spine_nodes.size);
      break;
    }
    if (ts_subtree_size(tree).bytes >= TS_NAME_PROJECTION_THRESHOLD) {
      uint32_t id = name_projection_index(self, node, field, false);
      if (id) {
        spelling = array_get(&workspace->projection_results, id - 1)->spelling;
        cached = true;
        break;
      }
      array_push(&workspace->spine_nodes, node);
    }
    wb_ts_node_project_children(self, node, field, 2, &workspace->projected_children);
    if (workspace->projected_children.size != 1) break;
    node = workspace->projected_children.contents[0];
  }
  if (cached || workspace->spine_nodes.size >= TS_NAME_PROJECTION_THRESHOLD) {
    name_spine_save(self, field, spelling);
  }
  return spelling;
}

static void name_role_project(TSParser *self, TSNode root, const uint16_t *path, uint16_t length,
                              NameBinding *binding) {
  NameRolesWorkspace *workspace = self->name_roles;
  array_push(&workspace->projections, ((NameProjection){.node = root, .step = path, .remaining = length}));
  while (workspace->projections.size) {
    NameProjection item = array_pop(&workspace->projections);
    if (!item.remaining) {
      bool create = !binding->only_when_bound;
      uint32_t spelling = item.spine ? name_spine_spelling(self, item.node, item.spine, create)
                                     : name_role_identifier(self, item.node, create);
      name_role_bind(self, spelling, binding);
      continue;
    }
    uint16_t step = *item.step;
    TSFieldId field = step & NameRoleValueMask;
    NameProjection next = {.node = item.node, .step = item.step + 1, .remaining = item.remaining - 1,
                           .spine = (step & NameRoleIdentifier) ? field : 0};
    if (!name_role_children(self, next, field) && next.spine) {
      array_push(&workspace->projections, next);
    }
  }
}

static TS_NOINLINE void ts_name_roles_reduce(TSParser *self, StackVersion version, MutableSubtree parent,
                                             const uint16_t *op) {
  uint32_t *id = wb_ts_stack_name_roles(self->stack, version);
  NameScope original = name_scope_load(self, *id);
  NameBinding binding = {.scope = original};
  TSTree tree = {.language = self->language, .root = ts_subtree_from_mut(parent)};
  Length start = length_add(wb_ts_stack_position(self->stack, version), ts_subtree_padding(tree.root));
  TSNode node = wb_ts_node_new(&tree, &tree.root, start, 0);
  uint16_t initial = binding.scope.scope;
  for (; *op; op = name_role_next_op(op)) {
    if (*op == NameRoleClose && op[1] == initial) {
      name_scope_close(self, &binding.scope, initial);
    }
    if (*op != NameRoleBind || ts_subtree_error_cost(tree.root)) {
      continue;
    }
    binding.role = op[1] & NameRoleValueMask;
    binding.only_when_bound = (op[1] & NameRoleRequireBinding) != 0;
    binding.next = op[2];
    name_role_project(self, node, op + 4, op[3], &binding);
  }
  if (memcmp(&original, &binding.scope, sizeof(original))) {
    *id = name_scope_save(self, binding.scope);
  }
}

static const uint16_t *name_role_site(const TSLanguage *language, TableEntry entry) {
  const uint16_t *table = language->name_roles;
  uint32_t length = language->name_role_word_count;
  uint32_t count = table[length - 1];
  const uint16_t *sites = table + length - 2 - 2 * count;
  uint16_t offset = (uint16_t)(entry.actions - language->parse_actions);
  uint32_t low = 0, high = count;
  while (low < high) {
    uint32_t middle = low + (high - low) / 2;
    if (sites[2 * middle] < offset) {
      low = middle + 1;
    } else {
      high = middle;
    }
  }
  if (low == count || sites[2 * low] != offset) {
    return NULL;
  }
  return table + 2 * (language->symbol_count + language->alias_count) + table[length - 2] +
         sites[2 * low + 1];
}

static TS_NOINLINE void ts_name_roles_rank_reduction(
  TSParser *self, StackVersion version, MutableSubtree parent, const uint16_t *roles
) {
  uint16_t use = self->language->name_roles[parent.ptr->symbol] & NameRoleValueMask;
  if (!use) return;
  Length start=wb_ts_stack_position(self->stack,version);
  const Subtree *children=ts_subtree_children(parent);
  for (uint32_t i=0;i<parent.ptr->child_count;i++) {
    Subtree child=children[i];
    if (ts_subtree_extra(child)) {
      start=length_add(start,ts_subtree_total_size(child));
      continue;
    }
    TSSymbol symbol=ts_subtree_symbol(child);
    Length size=ts_subtree_size(child);
    if (ts_subtree_child_count(child) || ts_subtree_error_cost(child) || size.extent.row ||
        symbol>=self->language->symbol_count || !(self->language->name_roles[symbol]&NameRoleIdentifier)) return;
    start=length_add(start,ts_subtree_padding(child));
    uint32_t key=name_role_key(self,start,size.bytes,false);
    if (!key) return;
    NameScope scope=name_scope_load(self,*wb_ts_stack_name_roles(self->stack,version));
    uint16_t known=name_map_get(&self->name_roles->maps,scope.names,key);
    if (!known || known==use || name_map_get(&self->name_roles->maps,scope.invalidated,key)) return;
    for (uint16_t j=0;j<roles[0];j++) {
      if (roles[j+1]==known) {
        TSRoleRank mismatch=wb_ts_rank_save(self->tree_pool.role_store,(TSRoleTuple){1,0});
        parent.ptr->dynamic_precedence=ts_rank_add(self->tree_pool.role_store,parent.ptr->dynamic_precedence,mismatch);
        break;
      }
    }
    return;
  }
}

#endif
