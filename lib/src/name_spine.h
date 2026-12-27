#ifndef TREE_SITTER_NAME_SPINE_H_
#define TREE_SITTER_NAME_SPINE_H_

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

static void name_spine_save(TSParser *self, uint64_t selector, uint32_t value, uint32_t wrapper_depth) {
  NameRolesWorkspace *workspace = self->name_roles;
  for (uint32_t i = 0; i < workspace->spine_nodes.size; i++) {
    uint32_t id = name_subtree_store(self, *array_get(&workspace->spine_nodes, i), selector, value);
    array_get(&workspace->subtree_values, id - 1)->is_wrapped = i < wrapper_depth;
  }
}

static const NameSubtreeValue *name_spine_cached(TSParser *, TSNode, TSFieldId);
static bool name_is_wrapper(const TSLanguage *, Subtree, Subtree);

static uint32_t name_spine_spelling(TSParser *self, TSNode node, TSFieldId field, bool create, bool *wrapped) {
  NameRolesWorkspace *workspace = self->name_roles;
  array_clear(&workspace->spine_nodes);
  uint32_t spelling = 0, wrapper_depth = 0;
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
      if (entry->is_wrapped) {
        *wrapped = true;
        wrapper_depth = workspace->spine_nodes.size;
      }
      cached = true;
      break;
    }
    node = wb_ts_node_unique_direct_field(node, field);
    if (!node.id) break;
    if (name_is_wrapper(self->language, tree, *(const Subtree *)node.id)) {
      *wrapped = true;
      wrapper_depth = workspace->spine_nodes.size;
    }
  }
  if (cached || workspace->spine_nodes.size >= NameSpineThreshold) {
    name_spine_save(self, field, spelling, wrapper_depth);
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

static bool name_is_single_identifier(const TSLanguage *, Subtree, uint32_t);

static bool name_is_wrapper(const TSLanguage *language, Subtree tree, Subtree declarator) {
  const Subtree *children = ts_subtree_children(tree);
  for (uint32_t i = 0; i < ts_subtree_child_count(tree); i++) {
    Subtree list = children[i];
    const uint16_t *op = name_role_ops(language, ts_subtree_symbol(list));
    for (; op && *op; op = name_role_next_op(op)) {
      if (*op == NameRoleCaptureScope && name_is_single_identifier(language, declarator, 0) &&
          name_is_single_identifier(language, list, 1)) return true;
    }
  }
  return false;
}

static bool name_is_single_identifier(const TSLanguage *language, Subtree tree, uint32_t delimiters) {
  while (ts_subtree_child_count(tree)) {
    const Subtree *children = ts_subtree_children(tree);
    uint32_t begin = delimiters, end = ts_subtree_child_count(tree) - delimiters;
    while (begin < end && ts_subtree_extra(children[begin])) begin++;
    while (begin < end && ts_subtree_extra(children[end - 1])) end--;
    if (end != begin + 1) return false;
    tree = children[begin];
    delimiters = 0;
  }
  return !delimiters && name_role_is_identifier(language, ts_subtree_symbol(tree));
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

#endif
