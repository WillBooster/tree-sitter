use std::cmp;

use rustc_hash::{FxHashMap, FxHashSet};

use super::Generator;
use crate::tables::ActionListId;

impl Generator {
    pub(super) fn block_table(
        &self,
        offsets: &mut FxHashMap<ActionListId, u32>,
        next_offset: &mut u32,
        sparse_words: usize,
    ) -> Option<Vec<u16>> {
        let states = &self.parse_table.states;
        let symbols = self.parse_table.symbols.len();
        let gotos = symbols - self.token_count;
        // Bound the dense scratch space and column-order search even for very sparse grammars.
        if states.len() < 256
            || self.token_count.max(gotos) > 512
            || states.len().checked_mul(symbols)? > 64 * 1024 * 1024
            || gotos == 0
            || self.large_state_count == states.len()
        {
            return None;
        }
        let mut terminals = vec![0; (states.len() - self.large_state_count) * self.token_count];
        for (state, row) in states[self.large_state_count..]
            .iter()
            .zip(terminals.chunks_mut(self.token_count))
        {
            for (&symbol, &action) in state.terminal_entries.iter() {
                row[self.symbol_order[&symbol]] = self
                    .get_parse_action_list_id(action, offsets, next_offset)
                    .try_into()
                    .ok()?;
            }
        }
        let lookaheads = lookahead_sets(&terminals, self.token_count);
        let mut words = vec![0; 4];
        words.extend(encode(&terminals, self.token_count, 2));
        drop(terminals);
        if words.len() + lookaheads.len() >= sparse_words {
            return None;
        }
        let goto_start = words.len() as u32;
        words[..2].copy_from_slice(&[goto_start as u16, (goto_start >> 16) as u16]);
        let mut successors = vec![0; states.len() * gotos];
        for (id, (state, row)) in states.iter().zip(successors.chunks_mut(gotos)).enumerate() {
            for (&symbol, &action) in state.nonterminal_entries.iter() {
                row[self.symbol_order[&symbol] - self.token_count] =
                    self.small_goto_value(action, id) as u16;
            }
        }
        words.extend(encode(&successors, gotos, 1));
        let set_start = words.len() as u32;
        words[2..4].copy_from_slice(&[set_start as u16, (set_start >> 16) as u16]);
        words.extend(lookaheads);
        (words.len() < sparse_words).then_some(words)
    }
}

fn lookahead_sets(terminals: &[u16], columns: usize) -> Vec<u16> {
    let width = columns.div_ceil(16);
    let mut bitmap = vec![0u16; width];
    let mut sets = Vec::new();
    let mut ids = Vec::with_capacity(terminals.len() / columns);
    let mut by_bitmap = FxHashMap::default();
    for row in terminals.chunks_exact(columns) {
        bitmap.fill(0);
        for (column, &cell) in row.iter().enumerate() {
            if cell != 0 {
                bitmap[column / 16] |= 1 << (column % 16);
            }
        }
        let id = if let Some(&id) = by_bitmap.get(&bitmap) {
            id
        } else {
            let id = u16::try_from(by_bitmap.len()).unwrap();
            by_bitmap.insert(bitmap.clone(), id);
            sets.extend_from_slice(&bitmap);
            id
        };
        ids.push(id);
    }
    ids.extend(sets);
    ids
}

fn encode(cells: &[u16], width: usize, leaf_bits: u16) -> Vec<u16> {
    let order = column_order(cells, width);
    let mut inverse = vec![0; width];
    for (index, &col) in order.iter().enumerate() {
        inverse[col] = index as u16;
    }
    let mut layer = Vec::with_capacity(cells.len());
    for row in cells.chunks_exact(width) {
        layer.extend(order.iter().map(|&col| u32::from(row[col])));
    }
    let mut levels = Vec::new();
    let mut stride = width;
    let mut shift = 0;
    let mut bits = leaf_bits;
    loop {
        let block_width = 1usize << bits;
        let (ids, values) = intern_blocks(&layer, stride, block_width);
        levels.push((shift, block_width, values));
        stride = stride.div_ceil(block_width);
        layer = ids;
        if stride == 1 {
            break;
        }
        shift += bits;
        bits = 2;
    }
    serialize(inverse, layer, levels)
}

fn intern_blocks(layer: &[u32], stride: usize, block_width: usize) -> (Vec<u32>, Vec<u32>) {
    let states = layer.len() / stride;
    let mut dictionary = FxHashMap::default();
    let mut values = Vec::new();
    let mut ids = Vec::with_capacity(states * stride.div_ceil(block_width));
    for row in layer.chunks_exact(stride) {
        for chunk in row.chunks(block_width) {
            let mut block = [0u32; 4];
            block[..chunk.len()].copy_from_slice(chunk);
            let next = dictionary.len() as u32;
            ids.push(*dictionary.entry(block).or_insert_with(|| {
                values.extend_from_slice(&block[..block_width]);
                next
            }));
        }
    }
    (ids, values)
}

fn serialize(
    mut words: Vec<u16>,
    roots: Vec<u32>,
    levels: Vec<(u16, usize, Vec<u32>)>,
) -> Vec<u16> {
    words.push(levels.len() as u16);
    let descriptors = words.len();
    words.resize(descriptors + levels.len() * 5, 0);
    words.extend(roots.into_iter().map(|id| u16::try_from(id).unwrap()));
    for (level, (shift, width, values)) in levels.into_iter().rev().enumerate() {
        let offset = words.len() as u32;
        let wide = values.iter().any(|&v| v > u32::from(u16::MAX));
        let pos = descriptors + level * 5;
        words[pos..pos + 5].copy_from_slice(&[
            offset as u16,
            (offset >> 16) as u16,
            shift,
            width as u16,
            u16::from(wide),
        ]);
        for value in values {
            words.push(value as u16);
            if wide {
                words.push((value >> 16) as u16);
            }
        }
    }
    words
}

const MAX_SAMPLED_ROWS: usize = 8192;

struct ColumnBlock {
    columns: Vec<usize>,
    /// The value of the block in each sampled row, as a number that identifies it.
    values: Vec<u32>,
    distinct: usize,
}

/// Orders the columns so that `intern_blocks` finds few distinct blocks at every level: starting from single columns, it
/// repeatedly joins those pairs of blocks whose values depend most on each other.
fn column_order(cells: &[u16], width: usize) -> Vec<usize> {
    let mut seen = FxHashSet::default();
    let rows = cells
        .chunks_exact(width)
        .filter(|&row| seen.insert(row))
        .collect::<Vec<_>>();
    let sample = rows
        .iter()
        .step_by(rows.len().div_ceil(MAX_SAMPLED_ROWS))
        .collect::<Vec<_>>();
    let mut blocks = (0..width)
        .map(|column| {
            let values = sample.iter().map(|row| u64::from(row[column]));
            ColumnBlock::new(vec![column], values)
        })
        .collect::<Vec<_>>();
    let mut size = 1;
    while blocks
        .iter()
        .filter(|block| block.columns.len() == size)
        .count()
        > 1
    {
        blocks = join_blocks(blocks, size);
        size *= 2;
    }
    // Every block starts at a multiple of its size if larger ones come first.
    blocks.sort_by_key(|block| cmp::Reverse(block.columns.len()));
    blocks.into_iter().flat_map(|block| block.columns).collect()
}

/// Joins the blocks of `size` columns in pairs, at most leaving one over.
fn join_blocks(blocks: Vec<ColumnBlock>, size: usize) -> Vec<ColumnBlock> {
    let mut pairs = Vec::new();
    let mut counter = PairCounter::default();
    for (a, left) in blocks.iter().enumerate() {
        for (b, right) in blocks.iter().enumerate().skip(a + 1) {
            if left.columns.len() == size && right.columns.len() == size {
                let saved = left.distinct + right.distinct;
                pairs.push((
                    counter.count(left, right).cast_signed() - saved.cast_signed(),
                    a,
                    b,
                ));
            }
        }
    }
    pairs.sort_unstable();
    let mut blocks = blocks.into_iter().map(Some).collect::<Vec<_>>();
    let mut joined = Vec::with_capacity(blocks.len().div_ceil(2));
    for (_, a, b) in pairs {
        if blocks[a].is_none() || blocks[b].is_none() {
            continue;
        }
        let (left, right) = (blocks[a].take().unwrap(), blocks[b].take().unwrap());
        let values = left.values.iter().zip(&right.values);
        let values = values.map(|(&left, &right)| u64::from(left) << 32 | u64::from(right));
        joined.push(ColumnBlock::new(
            [left.columns, right.columns].concat(),
            values,
        ));
    }
    joined.extend(blocks.into_iter().flatten());
    joined
}

impl ColumnBlock {
    fn new(columns: Vec<usize>, values: impl Iterator<Item = u64>) -> Self {
        let mut ids = FxHashMap::default();
        let values = values
            .map(|value| {
                let next = ids.len() as u32;
                *ids.entry(value).or_insert(next)
            })
            .collect();
        Self {
            columns,
            values,
            distinct: ids.len(),
        }
    }
}

/// Counts distinct pairs of values without clearing its memory for each pair of blocks.
#[derive(Default)]
struct PairCounter {
    /// For each value of the left block, the rows that have it.
    ends: Vec<u32>,
    rows: Vec<u32>,
    /// For each value of the right block, the last group in which it was found.
    found_in: Vec<u64>,
    group: u64,
    left: Option<usize>,
}

impl PairCounter {
    fn count(&mut self, left: &ColumnBlock, right: &ColumnBlock) -> usize {
        if self.left != Some(left.columns[0]) {
            self.group_rows(left);
            self.left = Some(left.columns[0]);
        }
        if self.found_in.len() < right.distinct {
            self.found_in.resize(right.distinct, 0);
        }
        let mut count = 0;
        let mut start = 0;
        for &end in &self.ends {
            self.group += 1;
            for &row in &self.rows[start as usize..end as usize] {
                let found_in = &mut self.found_in[right.values[row as usize] as usize];
                count += usize::from(*found_in != self.group);
                *found_in = self.group;
            }
            start = end;
        }
        count
    }

    fn group_rows(&mut self, block: &ColumnBlock) {
        self.rows = (0..block.values.len() as u32).collect();
        self.rows.sort_by_key(|&row| block.values[row as usize]);
        self.ends = vec![0; block.distinct];
        for (index, &row) in self.rows.iter().enumerate() {
            self.ends[block.values[row as usize] as usize] = index as u32 + 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_column_order_joins_dependent_columns() {
        // Columns 0 and 3, 1 and 4, and 2 and 5 depend on each other. Column 6 is left over.
        let cells = (0..512u16)
            .flat_map(|row| {
                let digits = [row % 8, row / 8 % 8, row / 64];
                [
                    digits[0],
                    digits[1],
                    digits[2],
                    digits[0] + 9,
                    digits[1] + 9,
                    digits[2] + 9,
                    0,
                ]
            })
            .collect::<Vec<_>>();
        let order = column_order(&cells, 7);

        for pair in order[..6].chunks(2) {
            assert_eq!(pair[0].abs_diff(pair[1]), 3, "{order:?}");
        }
        assert_eq!(order[6], 6);
    }
}
