use rustc_hash::FxHashMap;

use super::{
    BASED_DESCRIPTOR_WORDS, Generator, RowBases, SmallStateGroups, SmallTables,
    UNBASED_DESCRIPTOR_WORDS,
};

const MAX_ROWS_PER_ENTRY: usize = 256;
const MAX_CANDIDATES: usize = 32;
const MAX_ROUNDS: usize = 50;
/// A full row saves words in the rows based on it, but not in itself. The encoder may find a better base for a row that few
/// others are based on, or a difference that another row stores already, which the search does not know.
const MIN_DEPENDENTS: [usize; 3] = [0, 2, 4];

type Entries = Vec<(usize, u32)>;

#[derive(Clone, Copy)]
pub(super) enum RowRole {
    /// The encoder decides.
    Any,
    Base,
    /// The row should be based on the row of this state.
    BasedOn(usize),
}

struct Row {
    /// One of the states that have the row.
    state_id: usize,
    /// The words of the row when it is stored in full.
    words: i64,
    is_open: bool,
    is_never_based: bool,
    /// The words of the row when it is based on another one, smallest first, if they are fewer than `words`.
    based_words: Vec<(i64, usize)>,
    /// The rows that could be based on this one, and their words.
    dependents: Vec<(usize, i64)>,
}

impl Generator {
    /// Decides which states should store their row in full, and on which of them the other rows should be based. This is a facility
    /// location problem, where a full row costs words and saves some in each row based on it. A local search opens and
    /// closes full rows while that saves words. `tables` tell which symbol sets rows can share. Each returned choice leaves
    /// full rows with fewer dependents than one of `MIN_DEPENDENTS` to the encoder.
    // code-gauge-allow functionNcss -- a flat sequence that builds the rows, connects them, and maps the result back
    pub(super) fn choose_bases(
        &self,
        groups: &[[SmallStateGroups; 2]],
        hot: Option<&[bool]>,
        half: usize,
        tables: &SmallTables,
    ) -> [Vec<RowRole>; MIN_DEPENDENTS.len()] {
        let default_value = |order: usize| {
            if half == 0 {
                0
            } else {
                self.goto_defaults[order - self.token_count]
            }
        };
        let mut ids = FxHashMap::<Entries, usize>::default();
        let mut state_rows = vec![None; groups.len()];
        let mut rows = Vec::new();
        let mut exceptions = RowBases::default();
        for (state_id, groups) in groups.iter().enumerate() {
            let groups = &groups[half];
            if half == 0 && state_id < self.large_state_count {
                continue;
            }
            let entries = self.row_entries(groups);
            let own_exceptions = Self::difference(&entries, &[], default_value);
            if own_exceptions.is_empty() {
                continue;
            }
            let is_cold = self.is_cold(hot, state_id);
            let id = *ids.entry(entries).or_insert_with_key(|entries| {
                let mut words =
                    self.plain_row_words(groups, entries, hot.is_some() && is_cold, tables);
                if half == 1 {
                    words =
                        words.min(UNBASED_DESCRIPTOR_WORDS + Self::delta_words(&own_exceptions));
                }
                exceptions.add(rows.len(), own_exceptions);
                rows.push(Row {
                    state_id,
                    words: words as i64,
                    is_open: true,
                    is_never_based: false,
                    based_words: Vec::new(),
                    dependents: Vec::new(),
                });
                rows.len() - 1
            });
            rows[id].is_never_based |= !is_cold;
            state_rows[state_id] = Some(id);
        }
        for (entries, &id) in &ids {
            connect_close_rows(&mut rows, &exceptions, id, |base| {
                Self::difference(entries, base, default_value)
            });
        }
        open_and_close(&mut rows);
        let mut dependent_counts = vec![0; rows.len()];
        for base in (0..rows.len()).filter_map(|id| base_of(&rows, id)) {
            dependent_counts[base] += 1;
        }
        MIN_DEPENDENTS.map(|min_dependents| {
            let role = |id: usize| match base_of(&rows, id) {
                Some(base) => RowRole::BasedOn(rows[base].state_id),
                None if rows[id].is_open && dependent_counts[id] >= min_dependents => RowRole::Base,
                None => RowRole::Any,
            };
            let roles = state_rows.iter().map(|id| id.map_or(RowRole::Any, role));
            roles.collect()
        })
    }
}

fn base_of(rows: &[Row], id: usize) -> Option<usize> {
    if rows[id].is_open {
        return None;
    }
    let mut bases = rows[id].based_words.iter().map(|&(_, base)| base);
    bases.find(|&base| rows[base].is_open)
}

fn connect_close_rows(
    rows: &mut [Row],
    exceptions: &RowBases,
    id: usize,
    difference: impl Fn(&Entries) -> Entries,
) {
    if rows[id].is_never_based {
        return;
    }
    for base in close_rows(exceptions, id) {
        let words =
            BASED_DESCRIPTOR_WORDS + Generator::delta_words(&difference(&exceptions.rows[base].1));
        let words = words as i64;
        if words < rows[id].words {
            rows[id].based_words.push((words, base));
            rows[base].dependents.push((id, words));
        }
    }
    rows[id].based_words.sort_unstable();
}

/// The rows that differ least from row `id`, judging by the entries they share.
fn close_rows(rows: &RowBases, id: usize) -> Vec<usize> {
    let mut shared = FxHashMap::<u32, usize>::default();
    for entry in &rows.rows[id].1 {
        let sharing = &rows.rows_by_entry[entry];
        // Neighboring states tend to have similar rows.
        let first = sharing
            .partition_point(|&other| (other as usize) < id)
            .saturating_sub(MAX_ROWS_PER_ENTRY / 2);
        for &other in sharing[first..].iter().take(MAX_ROWS_PER_ENTRY) {
            if other as usize != id {
                *shared.entry(other).or_default() += 1;
            }
        }
    }
    let mut close = shared
        .into_iter()
        .map(|(other, shared)| {
            let other = other as usize;
            (rows.rows[other].1.len() as i64 - 2 * shared as i64, other)
        })
        .collect::<Vec<_>>();
    if close.len() > MAX_CANDIDATES {
        close.select_nth_unstable(MAX_CANDIDATES);
        close.truncate(MAX_CANDIDATES);
    }
    close.sort_unstable();
    close.into_iter().map(|(_, other)| other).collect()
}

fn open_and_close(rows: &mut [Row]) {
    let words_without = |rows: &[Row], id: usize, base: usize| {
        let row = &rows[id];
        row.based_words
            .iter()
            .find(|&&(_, other)| other != base && rows[other].is_open)
            .map_or(row.words, |&(words, _)| words)
    };
    for _ in 0..MAX_ROUNDS {
        let mut changed = false;
        for id in 0..rows.len() {
            let row = &rows[id];
            if row.is_never_based {
                continue;
            }
            let saved = words_without(rows, id, id) - row.words
                + row
                    .dependents
                    .iter()
                    .filter(|&&(other, _)| !rows[other].is_open)
                    .map(|&(other, words)| (words_without(rows, other, id) - words).max(0))
                    .sum::<i64>();
            if saved != 0 && row.is_open != (saved > 0) {
                rows[id].is_open = saved > 0;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_open_and_close_keeps_the_row_that_others_need() {
        // Row 1 differs little from rows 0 and 2, which differ much from each other, and row 3 is close to none.
        let mut rows = [40, 40, 40, 40].map(|words| Row {
            state_id: 0,
            words,
            is_open: true,
            is_never_based: false,
            based_words: Vec::new(),
            dependents: Vec::new(),
        });
        for (id, base, words) in [(0, 1, 10), (1, 0, 10), (1, 2, 10), (2, 1, 10)] {
            rows[id].based_words.push((words, base));
            rows[base].dependents.push((id, words));
        }
        open_and_close(&mut rows);
        assert_eq!(
            rows.map(|row| row.is_open),
            [false, true, false, true],
            "only rows 1 and 3 have to be stored in full"
        );
    }
}
