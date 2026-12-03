use rustc_hash::FxHashMap;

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

fn column_order(cells: &[u16], width: usize) -> Vec<usize> {
    let rows = cells.len() / width;
    let mut samples = vec![Vec::new(); width];
    for row in cells.chunks_exact(width).step_by(rows.div_ceil(1024)) {
        for (col, &value) in samples.iter_mut().zip(row) {
            col.push(value);
        }
    }
    let mut remaining: Vec<_> = (0..width).collect();
    let mut index = remaining
        .iter()
        .enumerate()
        .max_by_key(|&(_, &col)| samples[col].iter().filter(|&&v| v != 0).count())
        .unwrap()
        .0;
    let mut order = Vec::with_capacity(width);
    loop {
        let col = remaining.swap_remove(index);
        order.push(col);
        let Some((next, _)) = remaining.iter().enumerate().min_by_key(|&(_, &other)| {
            samples[col]
                .iter()
                .zip(&samples[other])
                .map(|(&a, &b)| usize::from(a != b) + usize::from((a == 0) != (b == 0)))
                .sum::<usize>()
        }) else {
            break;
        };
        index = next;
    }
    order
}
