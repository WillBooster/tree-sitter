#ifndef TREE_SITTER_NAME_MAP_H_
#define TREE_SITTER_NAME_MAP_H_

#include "./array.h"

typedef struct {
  uint32_t prefix;
  uint32_t bit;
  uint32_t child[2];
} NameMapNode;
// Handles survive array growth. A binding copies only the path from its spelling to the root.
typedef Array(NameMapNode) NameMapPool;

static NameMapNode name_map_node(const NameMapPool *pool, uint32_t id) {
  return *array_get(pool, id - 1);
}

static uint32_t name_map_save(NameMapPool *pool, NameMapNode node) {
  array_push(pool, node);
  return pool->size;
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

static uint32_t name_map_get(NameMapPool *pool, uint32_t map, uint32_t key) {
  while (map) {
    NameMapNode node = name_map_node(pool, map);
    if (!node.bit) {
      return key == node.prefix ? node.child[0] : 0;
    }
    if (!name_map_contains(&node, key)) {
      return 0;
    }
    map = node.child[(key & node.bit) != 0];
  }
  return 0;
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

static uint32_t name_map_put(NameMapPool *pool, uint32_t map, uint32_t key, uint16_t role) {
  if (!map) {
    return name_map_leaf(pool, key, role);
  }
  NameMapNode node = name_map_node(pool, map);
  if (!node.bit && node.prefix == key) {
    return node.child[0] == role ? map : name_map_leaf(pool, key, role);
  }
  if (!node.bit || !name_map_contains(&node, key)) {
    return name_map_split(pool, map, name_map_leaf(pool, key, role), node.prefix, key);
  }
  unsigned side = (key & node.bit) != 0;
  uint32_t child = name_map_put(pool, node.child[side], key, role);
  if (child == node.child[side]) {
    return map;
  }
  node.child[side] = child;
  return name_map_save(pool, node);
}

static uint32_t name_map_overlay(NameMapPool *pool, uint32_t base, uint32_t bindings) {
  if (!bindings || base == bindings) return base;
  if (!base) return bindings;
  NameMapNode node = name_map_node(pool, bindings);
  if (!node.bit) return name_map_put(pool, base, node.prefix, (uint16_t)node.child[0]);
  uint32_t left = name_map_overlay(pool, base, node.child[0]);
  return name_map_overlay(pool, left, node.child[1]);
}

// A merged binding must be present on both paths with the same role. Either path may invalidate a spelling.
// code-gauge-allow functionCognitiveComplexity -- matching trie prefixes and leaf roles determines which unchanged branches can be shared
static uint32_t name_map_merge(NameMapPool *pool, uint32_t a, uint32_t b, bool unite) {
  if (a == b) {
    return a;
  }
  if (!a || !b) {
    return unite ? a | b : 0;
  }
  NameMapNode x = name_map_node(pool, a), y = name_map_node(pool, b);
  if (!x.bit) {
    if (unite) {
      return name_map_put(pool, b, x.prefix, 1);
    }
    return name_map_get(pool, b, x.prefix) == x.child[0] ? a : 0;
  }
  if (!y.bit || y.bit > x.bit) {
    return name_map_merge(pool, b, a, unite);
  }
  if (x.bit != y.bit && name_map_contains(&x, y.prefix)) {
    unsigned side = (y.prefix & x.bit) != 0;
    uint32_t child = name_map_merge(pool, x.child[side], b, unite);
    if (!unite) {
      return child;
    }
    if (x.child[side] == child) {
      return a;
    }
    x.child[side] = child;
    return name_map_save(pool, x);
  }
  if (x.bit != y.bit || x.prefix != y.prefix) {
    return unite ? name_map_split(pool, a, b, x.prefix, y.prefix) : 0;
  }
  uint32_t left = name_map_merge(pool, x.child[0], y.child[0], unite);
  uint32_t right = name_map_merge(pool, x.child[1], y.child[1], unite);
  if (left == x.child[0] && right == x.child[1]) {
    return a;
  }
  if (left == y.child[0] && right == y.child[1]) {
    return b;
  }
  return name_map_fork(pool, x.prefix, x.bit, left, right);
}

#endif
