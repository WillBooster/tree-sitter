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

static void name_spine_save(TSParser *self, uint64_t selector, uint32_t value, uint32_t wrapper_depth, uint32_t wrapped) {
  NameRolesWorkspace *workspace = self->name_roles;
  for (uint32_t i = 0; i < workspace->spine_nodes.size; i++) {
    uint32_t id = name_subtree_store(self, *array_get(&workspace->spine_nodes, i), selector, value);
    array_get(&workspace->subtree_values, id - 1)->wrapper_argument = i < wrapper_depth ? wrapped : 0;
  }
}

static const NameSubtreeValue *name_spine_cached(TSParser *, TSNode, TSFieldId);
static uint32_t name_wrapper_key(TSParser *, TSNode, Subtree);

static uint32_t name_spine_spelling(TSParser *self, TSNode node, TSFieldId field, bool create, uint32_t *wrapped) {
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
      if (entry->wrapper_argument) {
        *wrapped = entry->wrapper_argument;
        wrapper_depth = workspace->spine_nodes.size;
      }
      cached = true;
      break;
    }
    TSNode parent = node;
    node = wb_ts_node_unique_direct_field(node, field);
    if (!node.id) break;
    uint32_t argument = name_wrapper_key(self, parent, *(const Subtree *)node.id);
    if (argument) {
      *wrapped = argument;
      wrapper_depth = workspace->spine_nodes.size;
    }
  }
  if (cached || workspace->spine_nodes.size >= NameSpineThreshold) {
    name_spine_save(self, field, spelling, wrapper_depth, *wrapped);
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

static uint32_t name_wrapper_argument(TSParser *, const TSTree *, Subtree, Length);
static bool name_is_abstract_suffix(const TSTree *, Subtree);

static uint32_t name_wrapper_key(TSParser *self, TSNode parent, Subtree declarator) {
  Subtree tree = *(const Subtree *)parent.id;
  const Subtree *children = ts_subtree_children(tree);
  Length position = {.bytes = wb_ts_node_start_byte(parent), .extent = wb_ts_node_start_point(parent)};
  for (uint32_t i = 0; i < ts_subtree_child_count(tree); i++) {
    Subtree list = children[i];
    if (i) position = length_add(position, ts_subtree_padding(list));
    const uint16_t *op = name_role_ops(self->language, ts_subtree_symbol(list));
    for (; op && *op; op = name_role_next_op(op)) {
      if (*op != NameRoleCaptureScope) continue;
      while (ts_subtree_child_count(declarator) == 1) declarator = ts_subtree_children(declarator)[0];
      if (!name_role_is_identifier(self->language, ts_subtree_symbol(declarator))) return 0;
      return name_wrapper_argument(self, parent.tree, list, position);
    }
    position = length_add(position, ts_subtree_size(list));
  }
  return 0;
}

static uint32_t name_wrapper_argument(TSParser *self, const TSTree *owner, Subtree list, Length position) {
  const Subtree *children = ts_subtree_children(list);
  uint32_t begin = 1, end = ts_subtree_child_count(list);
  if (end < 3) return 0;
  end--;
  while (begin < end && ts_subtree_extra(children[begin])) begin++;
  while (begin < end && ts_subtree_extra(children[end - 1])) end--;
  if (end != begin + 1) return 0;
  Subtree tree = children[begin];
  while (ts_subtree_child_count(tree)) {
    if (ts_subtree_child_count(tree) > 1 && !name_is_abstract_suffix(owner, tree)) return 0;
    tree = ts_subtree_children(tree)[0];
  }
  for (uint32_t i = 0; i < begin; i++) {
    position = length_add(length_add(position, ts_subtree_size(children[i])), ts_subtree_padding(children[i + 1]));
  }
  return name_role_leaf_spelling(self, tree, 0, position, true);
}

static bool name_ends_in_delimiters(const TSLanguage *, Subtree);

static bool name_is_abstract_suffix(const TSTree *owner, Subtree tree) {
  const uint16_t *op = name_role_ops(owner->language, ts_subtree_symbol(tree));
  while (op && *op && *op != NameRoleBind) op = name_role_next_op(op);
  if (!op || !*op) return false;
  TSNode node = wb_ts_node_new(owner, &tree, length_zero(), 0);
  TSFieldId field = op[3] & NameRoleValueMask;
  do {
    node = wb_ts_node_unique_direct_field(node, field);
    if (!node.id) return name_ends_in_delimiters(owner->language, tree);
    tree = *(const Subtree *)node.id;
  } while ((op[3] & NameRoleRepeatField) && ts_subtree_child_count(tree));
  return false;
}

static bool name_ends_in_delimiters(const TSLanguage *language, Subtree tree) {
  while (ts_subtree_child_count(tree)) {
    const Subtree *children = ts_subtree_children(tree);
    uint32_t count = ts_subtree_child_count(tree);
    while (count && ts_subtree_extra(children[count - 1])) count--;
    if (!count) return false;
    Subtree last = children[count - 1];
    if (!ts_subtree_child_count(last)) {
      TSSymbol first = ts_subtree_symbol(children[0]), end = ts_subtree_symbol(last);
      return first != end && wb_ts_language_symbol_type(language, first) == TSSymbolTypeAnonymous &&
             wb_ts_language_symbol_type(language, end) == TSSymbolTypeAnonymous;
    }
    tree = last;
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
  if (workspace->spine_nodes.size >= NameSpineThreshold) name_spine_save(self, selector, result, 0, 0);
  return result;
}

#endif
