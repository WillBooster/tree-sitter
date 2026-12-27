#ifndef TREE_SITTER_NAME_MAP_H_
#define TREE_SITTER_NAME_MAP_H_

#include "./array.h"

typedef struct {
  uint32_t prefix;
  uint32_t bit;
  // Leaves use the first slot for the value. A packed local binding stores
  // the inherited role above its ordinary role, with its capture in slot two.
  uint32_t child[2];
} NameMapNode;
typedef struct {
  uint32_t a, b, mode, result;
} NameMapMergeMemo;
// Handles survive array growth. A binding copies only the path from its spelling to the root.
typedef struct {
  Array(NameMapNode) nodes;
  // Nested scopes merge the same persistent maps at each level, so recomputation would be quadratic.
  Array(NameMapMergeMemo) memo;
  uint32_t memo_count;
} NameMapPool;

// An optional subtree records writes made on only some paths without copying its leaves.
#define NAME_MAP_OPTIONAL ((uint32_t)1 << 31)
#define NAME_CAPTURE_NAMED ((uint32_t)1 << 31)
#define NAME_MAP_BOUND_WITHOUT_ROLE ((uint32_t)1 << 15)

static NameMapNode name_map_node(const NameMapPool *pool, uint32_t id) {
  NameMapNode node = *array_get(&pool->nodes, (id & ~NAME_MAP_OPTIONAL) - 1);
  if (id & NAME_MAP_OPTIONAL) {
    node.child[0] |= NAME_MAP_OPTIONAL;
    if (node.bit) node.child[1] |= NAME_MAP_OPTIONAL;
  }
  return node;
}

static uint32_t name_map_save(NameMapPool *pool, NameMapNode node) {
  array_push(&pool->nodes, node);
  return pool->nodes.size;
}

static bool name_map_contains(const NameMapNode *node, uint32_t key) {
  return (key & ~(node->bit | (node->bit - 1))) == node->prefix;
}

static uint32_t name_map_fork(NameMapPool *pool, uint32_t prefix, uint32_t bit, uint32_t left,
                              uint32_t right) {
  if (!left || !right) {
    return left | right;
  }
  NameMapNode node = {prefix, bit, {left, right}};
  return name_map_save(pool, node);
}

static uint32_t name_map_leaf(NameMapPool *pool, uint32_t key, uint32_t role) {
  NameMapNode node = {key, 0, {role, 0}};
  return name_map_save(pool, node);
}

static NameMapNode name_map_lookup(NameMapPool *pool, uint32_t map, uint32_t key) {
  while (map && !(map & NAME_MAP_OPTIONAL)) {
    NameMapNode node = *array_get(&pool->nodes, map - 1);
    if (!node.bit) {
      if (key == node.prefix) return node;
      break;
    }
    if (!name_map_contains(&node, key)) {
      break;
    }
    map = node.child[(key & node.bit) != 0];
  }
  return (NameMapNode){0};
}

static uint32_t name_map_get(NameMapPool *pool, uint32_t map, uint32_t key) {
  return name_map_lookup(pool, map, key).child[0];
}

static uint32_t name_map_split(NameMapPool *pool, uint32_t a, uint32_t b, uint32_t ka, uint32_t kb) {
  uint32_t bit = ka ^ kb;
  bit |= bit >> 1;
  bit |= bit >> 2;
  bit |= bit >> 4;
  bit |= bit >> 8;
  bit |= bit >> 16;
  bit -= bit >> 1;
  uint32_t prefix = ka & ~(bit | (bit - 1));
  return ka & bit ? name_map_fork(pool, prefix, bit, b, a) : name_map_fork(pool, prefix, bit, a, b);
}

static uint32_t name_map_bind(NameMapPool *pool, uint32_t map, uint32_t key, uint32_t role, uint32_t capture) {
  NameMapNode leaf = {key, 0, {role, capture}};
  if (!map) {
    return name_map_save(pool, leaf);
  }
  NameMapNode node = name_map_node(pool, map);
  if (!node.bit && node.prefix == key) {
    return node.child[0] == role && node.child[1] == capture ? map : name_map_save(pool, leaf);
  }
  if (!node.bit || !name_map_contains(&node, key)) {
    return name_map_split(pool, map, name_map_save(pool, leaf), node.prefix, key);
  }
  unsigned side = (key & node.bit) != 0;
  uint32_t child = name_map_bind(pool, node.child[side], key, role, capture);
  if (child == node.child[side]) {
    return map;
  }
  node.child[side] = child;
  return name_map_save(pool, node);
}

static uint32_t name_map_put(NameMapPool *pool, uint32_t map, uint32_t key, uint32_t role) {
  return name_map_bind(pool, map, key, role, 0);
}

static uint32_t name_map_remove(NameMapPool *pool, uint32_t map, uint32_t key) {
  if (!map) return 0;
  NameMapNode node = name_map_node(pool, map);
  if (!node.bit) return node.prefix == key ? 0 : map;
  if (!name_map_contains(&node, key)) return map;
  unsigned side = (key & node.bit) != 0;
  uint32_t child = name_map_remove(pool, node.child[side], key);
  if (child == node.child[side]) return map;
  node.child[side] = child;
  return name_map_fork(pool, node.prefix, node.bit, node.child[0], node.child[1]);
}

typedef enum {
  NameMapAgreement,
  NameMapFileAgreement,
  NameMapOverlay,
  NameMapLocalAlternatives,
  NameMapEquality,
  NameMapVisible,
  NameMapRestrict,
} NameMapMerge;

static bool name_map_disjoint(const NameMapNode *a, const NameMapNode *b) {
  if (a->bit == b->bit) return a->prefix != b->prefix;
  return a->bit > b->bit ? !name_map_contains(a, b->prefix) : !name_map_contains(b, a->prefix);
}

static bool name_map_intersects_keys(NameMapMerge mode) {
  return mode == NameMapAgreement || mode == NameMapFileAgreement || mode == NameMapRestrict;
}

static uint32_t name_map_unmatched(uint32_t id, NameMapMerge mode) {
  if (name_map_intersects_keys(mode)) return 0;
  return mode == NameMapLocalAlternatives && id ? id | NAME_MAP_OPTIONAL : id;
}

static uint32_t name_map_join_binding(NameMapPool *pool, NameMapNode x, NameMapNode y, NameMapMerge mode) {
  if (x.child[1] && y.child[1] && x.child[1] != y.child[1]) {
    return name_map_leaf(pool, x.prefix, NAME_MAP_BOUND_WITHOUT_ROLE);
  }
  uint32_t a = x.child[0], b = y.child[0];
  if (mode == NameMapOverlay) b &= ~NAME_MAP_OPTIONAL;
  uint32_t preferred = (uint16_t)a == (uint16_t)b ? (uint16_t)a : NAME_MAP_BOUND_WITHOUT_ROLE;
  uint32_t left = x.child[1] ? a >> 16 : a;
  uint32_t right = y.child[1] ? b >> 16 : b;
  uint32_t fallback = left == right ? left : NAME_MAP_BOUND_WITHOUT_ROLE;
  if (preferred == fallback) return name_map_leaf(pool, x.prefix, preferred);
  return name_map_save(pool, (NameMapNode){x.prefix, 0, {preferred | (fallback << 16), x.child[1] | y.child[1]}});
}

static uint32_t name_map_merge_leaf(NameMapPool *pool, uint32_t a, uint32_t b, NameMapMerge mode) {
  if (mode == NameMapRestrict) return a;
  NameMapNode x = name_map_node(pool, a), y = name_map_node(pool, b);
  uint32_t left = x.child[0], right = y.child[0];
  if (mode == NameMapOverlay && (y.child[1] || !(right & NAME_MAP_OPTIONAL))) return b;
  if (x.child[1] || y.child[1]) return name_map_join_binding(pool, x, y, mode);
  uint32_t optional = (mode == NameMapOverlay ? left : left | right) & NAME_MAP_OPTIONAL;
  if (name_map_intersects_keys(mode) && optional) return 0;
  uint32_t role = left & ~NAME_MAP_OPTIONAL;
  if (role != (right & ~NAME_MAP_OPTIONAL)) {
    uint32_t group = role >> 16;
    role = mode == NameMapFileAgreement && group && group == (right >> 16)
      ? (group << 16) | group : NAME_MAP_BOUND_WITHOUT_ROLE;
  }
  if ((role | optional) == left) return a;
  if ((role | optional) == right) return b;
  return name_map_leaf(pool, x.prefix, role) | optional;
}

static uint32_t name_map_merge(NameMapPool *pool, uint32_t a, uint32_t b, NameMapMerge mode);

static uint32_t name_map_merge_contained(NameMapPool *pool, uint32_t a, uint32_t b, NameMapMerge mode) {
  NameMapNode x = name_map_node(pool, a), y = name_map_node(pool, b);
  bool left_is_wider = x.bit > y.bit;
  NameMapNode wider = left_is_wider ? x : y;
  uint32_t key = left_is_wider ? y.prefix : x.prefix;
  uint32_t side = (key & wider.bit) != 0;
  uint32_t child = wider.child[side];
  uint32_t merged = left_is_wider ? name_map_merge(pool, child, b, mode)
                                  : name_map_merge(pool, a, child, mode);
  if (name_map_intersects_keys(mode)) return merged;
  uint32_t other = name_map_unmatched(wider.child[!side], mode);
  if (child == merged && other == wider.child[!side]) return left_is_wider ? a : b;
  wider.child[side] = merged;
  wider.child[!side] = other;
  return name_map_save(pool, wider);
}

static uint32_t name_map_merge_branches(NameMapPool *pool, uint32_t a, uint32_t b, NameMapMerge mode) {
  NameMapNode x = name_map_node(pool, a), y = name_map_node(pool, b);
  if (x.bit != y.bit) return name_map_merge_contained(pool, a, b, mode);
  uint32_t left = name_map_merge(pool, x.child[0], y.child[0], mode);
  uint32_t right = name_map_merge(pool, x.child[1], y.child[1], mode);
  if (left == x.child[0] && right == x.child[1]) return a;
  if (left == y.child[0] && right == y.child[1]) return b;
  return name_map_fork(pool, x.prefix, x.bit, left, right);
}

static NameMapMergeMemo *name_map_memo_slot(NameMapPool *pool, uint32_t a, uint32_t b, NameMapMerge mode) {
  uint32_t mask = pool->memo.size - 1;
  uint32_t index = (a * 0x9E3779B1u ^ b * 0x85EBCA77u ^ (uint32_t)mode) & mask;
  for (;;) {
    NameMapMergeMemo *entry = array_get(&pool->memo, index);
    if (!entry->a || (entry->a == a && entry->b == b && entry->mode == mode)) return entry;
    index = (index + 1) & mask;
  }
}

static void name_map_memo_reserve(NameMapPool *pool) {
  if (2 * (pool->memo_count + 1) <= pool->memo.size) return;
  Array(NameMapMergeMemo) old = {.contents = pool->memo.contents, .size = pool->memo.size};
  uint32_t capacity = old.size ? 2 * old.size : 256;
  pool->memo.contents = NULL;
  pool->memo.size = pool->memo.capacity = 0;
  array_grow_by(&pool->memo, capacity);
  for (uint32_t i = 0; i < old.size; i++) {
    NameMapMergeMemo *entry = array_get(&old, i);
    if (entry->a) *name_map_memo_slot(pool, entry->a, entry->b, entry->mode) = *entry;
  }
  array_delete(&old);
}

static uint16_t name_map_role(NameMapNode entry, uint32_t decision) {
  return entry.child[1] && entry.child[1] == decision ? (uint16_t)(entry.child[0] >> 16) : (uint16_t)entry.child[0];
}

static void name_map_split_decisions(NameMapPool *pool, NameMapNode names, uint32_t decisions, uint32_t parts[2]) {
  while (decisions) {
    NameMapNode other = name_map_node(pool, decisions);
    if (name_map_disjoint(&names, &other)) return;
    if (other.bit > names.bit) {
      decisions = other.child[(names.prefix & other.bit) != 0];
    } else if (other.bit == names.bit) {
      parts[0] = other.child[0];
      parts[1] = other.child[1];
      return;
    } else {
      parts[(other.prefix & names.bit) != 0] = decisions;
      return;
    }
  }
}

// Project roles only for diversity ranking. Match branches by spelling so a
// new decision costs one trie path even with many active captures.
static uint32_t name_map_visible(NameMapPool *pool, uint32_t names, uint32_t decisions) {
  if (!names) return 0;
  NameMapNode node = name_map_node(pool, names);
  if (!node.bit && !node.child[1]) return names;
  name_map_memo_reserve(pool);
  NameMapMergeMemo *entry = name_map_memo_slot(pool, names, decisions, NameMapVisible);
  if (entry->a) return entry->result;
  uint32_t result = names;
  if (node.bit) {
    uint32_t parts[2] = {0};
    name_map_split_decisions(pool, node, decisions, parts);
    uint32_t left = name_map_visible(pool, node.child[0], parts[0]);
    uint32_t right = name_map_visible(pool, node.child[1], parts[1]);
    if (left != node.child[0] || right != node.child[1]) result = name_map_fork(pool, node.prefix, node.bit, left, right);
  } else {
    uint32_t decision = name_map_get(pool, decisions, node.prefix);
    if ((decision & ~NAME_CAPTURE_NAMED) == node.child[1]) {
      result = name_map_leaf(pool, node.prefix, name_map_role(node, decision));
    }
  }
  name_map_memo_reserve(pool);
  *name_map_memo_slot(pool, names, decisions, NameMapVisible) = (NameMapMergeMemo){names, decisions, NameMapVisible, result};
  pool->memo_count++;
  return result;
}

static bool name_map_equal(NameMapPool *pool, uint32_t a, uint32_t b) {
  if (a == b) return true;
  if (!a || !b) return false;
  NameMapNode x = name_map_node(pool, a), y = name_map_node(pool, b);
  if (x.prefix != y.prefix || x.bit != y.bit) return false;
  if (!x.bit) return x.child[0] == y.child[0] && x.child[1] == y.child[1];
  name_map_memo_reserve(pool);
  NameMapMergeMemo *entry = name_map_memo_slot(pool, a, b, NameMapEquality);
  if (entry->a) return entry->result;
  bool equal = name_map_equal(pool, x.child[0], y.child[0]) && name_map_equal(pool, x.child[1], y.child[1]);
  name_map_memo_reserve(pool);
  *name_map_memo_slot(pool, a, b, NameMapEquality) = (NameMapMergeMemo){a, b, NameMapEquality, equal};
  pool->memo_count++;
  return equal;
}

static uint32_t name_map_binding_count(NameMapPool *pool, uint32_t names, uint32_t limit) {
  if (!names || (names & NAME_MAP_OPTIONAL)) return 0;
  NameMapNode node = name_map_node(pool, names);
  if (!node.bit) return node.child[0] != NAME_MAP_BOUND_WITHOUT_ROLE;
  uint32_t left = name_map_binding_count(pool, node.child[0], limit);
  return left == limit ? limit : left + name_map_binding_count(pool, node.child[1], limit - left);
}

// Find the one additional definite binding, following the differing branch of the persistent trie.
static uint32_t name_map_added_key(NameMapPool *pool, uint32_t more, uint32_t less) {
  while (more && !(more & NAME_MAP_OPTIONAL)) {
    NameMapNode larger = name_map_node(pool, more);
    if (!larger.bit) {
      return !less && larger.child[0] != NAME_MAP_BOUND_WITHOUT_ROLE ? larger.prefix : 0;
    }
    if (!less) return 0;
    NameMapNode smaller = name_map_node(pool, less);
    if (larger.bit != smaller.bit || larger.prefix != smaller.prefix) {
      unsigned shared = (smaller.prefix & larger.bit) != 0;
      if (!name_map_equal(pool, larger.child[shared], less)) return 0;
      more = larger.child[!shared];
      less = 0;
    } else {
      unsigned changed = name_map_equal(pool, larger.child[0], smaller.child[0]);
      if (!changed && !name_map_equal(pool, larger.child[1], smaller.child[1])) return 0;
      more = larger.child[changed];
      less = smaller.child[changed];
    }
  }
  return 0;
}

static uint32_t name_map_merge(NameMapPool *pool, uint32_t a, uint32_t b, NameMapMerge mode) {
  if (a == b) return a;
  if ((a ^ b) == NAME_MAP_OPTIONAL) return mode == NameMapRestrict ? a : name_map_unmatched(a & b, mode);
  if (!a || !b) return name_map_unmatched(a | b, mode);

  NameMapNode x = name_map_node(pool, a), y = name_map_node(pool, b);
  if (name_map_disjoint(&x, &y)) {
    if (name_map_intersects_keys(mode)) return 0;
    return name_map_split(pool, name_map_unmatched(a, mode), name_map_unmatched(b, mode), x.prefix, y.prefix);
  }
  if (!x.bit && !y.bit) return name_map_merge_leaf(pool, a, b, mode);
  name_map_memo_reserve(pool);
  NameMapMergeMemo *entry = name_map_memo_slot(pool, a, b, mode);
  if (entry->a) return entry->result;
  uint32_t result = name_map_merge_branches(pool, a, b, mode);
  // The recursion may have grown the memo, so the slot is located again.
  name_map_memo_reserve(pool);
  *name_map_memo_slot(pool, a, b, mode) = (NameMapMergeMemo){a, b, mode, result};
  pool->memo_count++;
  return result;
}

#endif
