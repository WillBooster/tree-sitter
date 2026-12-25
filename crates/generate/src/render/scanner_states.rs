use std::cmp::Reverse;

use crate::rules::TokenSet;

/// The valid external tokens of each external lex state, as rows of `bool` that share bytes.
#[derive(Default)]
pub(super) struct ScannerStates {
    pub(super) values: Vec<u8>,
    /// The position in `values` of each state's row, in units of `stride`.
    pub(super) positions: Vec<usize>,
    pub(super) stride: usize,
}

impl ScannerStates {
    /// The first state accepts no token. Its position is 0, which stands for the absence of
    /// external tokens and which no other state shares.
    pub(super) fn new(states: &[TokenSet], token_count: usize) -> Self {
        let rows = states
            .iter()
            .map(|state| {
                let mut row = vec![0; token_count];
                for token in state.iter() {
                    row[token.index as usize] = 1;
                }
                row
            })
            .collect::<Vec<Vec<u8>>>();
        let (values, positions) = overlap(&rows);
        // Lexer modes store positions in 16 bits.
        if positions.iter().all(|&p| u16::try_from(p).is_ok()) {
            return Self {
                values,
                positions,
                stride: 1,
            };
        }
        Self {
            values: rows.concat(),
            positions: (0..rows.len()).collect(),
            stride: token_count,
        }
    }
}

/// Append the row that shares the most bytes with the end, until every row occurs.
fn overlap(rows: &[Vec<u8>]) -> (Vec<u8>, Vec<usize>) {
    let mut values = rows.first().cloned().unwrap_or_default();
    let mut positions = vec![0; rows.len()];
    let mut remaining = (1..rows.len()).collect::<Vec<_>>();
    while let Some((shared, Reverse(index))) = remaining
        .iter()
        .enumerate()
        .map(|(index, &id)| (shared_len(&values, &rows[id]), Reverse(index)))
        .max()
    {
        let id = remaining.remove(index);
        positions[id] = values.len() - shared;
        let searched_from = values.len().saturating_sub(rows[id].len()) + 1;
        values.extend(&rows[id][shared..]);
        // The row may complete others across its seam.
        remaining.retain(|&other| {
            let row = &rows[other];
            let found = values[searched_from..]
                .windows(row.len())
                .position(|window| window == row);
            if let Some(position) = found {
                positions[other] = searched_from + position;
            }
            found.is_none()
        });
    }
    (values, positions)
}

/// The length of the longest start of `row` that `values` ends with.
fn shared_len(values: &[u8], row: &[u8]) -> usize {
    (0..row.len())
        .rev()
        .find(|&len| values.ends_with(&row[..len]))
        .unwrap_or(0)
}
