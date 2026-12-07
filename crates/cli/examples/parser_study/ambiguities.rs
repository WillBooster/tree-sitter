use std::{
    collections::BTreeMap,
    fs,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use serde::Serialize;
use tree_sitter::{LogType, Parser};

#[derive(Default, Serialize)]
struct Span {
    first_state: usize,
    start_byte: usize,
    end_byte: usize,
    peak_versions: usize,
}

#[derive(Default)]
struct Counts {
    steps: usize,
    competing_steps: usize,
    version_limit_events: usize,
    current: Option<Span>,
    longest: Option<Span>,
    reductions: BTreeMap<(usize, String), usize>,
}

pub fn report(parser: &mut Parser, path: &str) -> Result<()> {
    let source = fs::read(path)?;
    let lines: Vec<_> = std::iter::once(0)
        .chain(
            source
                .iter()
                .enumerate()
                .filter_map(|(i, b)| (*b == b'\n').then_some(i + 1)),
        )
        .collect();
    let counts = Arc::new(Mutex::new(Counts::default()));
    let captured = Arc::clone(&counts);
    parser.set_logger(Some(Box::new(move |kind, message| {
        if kind == LogType::Parse {
            captured.lock().unwrap().observe(message, &lines);
        }
    })));
    let tree = parser.parse(&source);
    parser.set_logger(None);
    let tree = tree.context("parse cancelled")?;
    let mut counts = Arc::into_inner(counts)
        .expect("logger removed")
        .into_inner()
        .unwrap();
    counts.finish_span();
    let mut reductions: Vec<_> = counts.reductions.iter().collect();
    reductions.sort_by_key(|(rule, count)| (std::cmp::Reverse(**count), *rule));
    let top: Vec<_> = reductions.into_iter().take(10).map(|((state, symbol), count)| {
        serde_json::json!({"state": state, "symbol": symbol, "reductions": count})
    }).collect();
    println!(
        "{}",
        serde_json::json!({
            "path": path, "error": tree.root_node().has_error(), "steps": counts.steps,
            "competing_steps": counts.competing_steps, "version_limit_events": counts.version_limit_events, "longest_competing_span": counts.longest,
            "top_competing_reductions": top,
        })
    );
    Ok(())
}

impl Counts {
    fn observe(&mut self, message: &str, lines: &[usize]) {
        if let Some(fields) = message.strip_prefix("process version:") {
            let mut fields = fields
                .split(", ")
                .skip(1)
                .filter_map(|field| field.split_once(':')?.1.parse::<usize>().ok());
            if let (Some(versions), Some(state), Some(row), Some(column)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
                && let Some(start) = lines.get(row)
            {
                self.process(versions, state, start + column);
            }
        } else if message.starts_with("version_limit ") {
            self.version_limit_events += 1;
        } else if self.current.is_some()
            && let Some(reduction) = message.strip_prefix("reduce sym:")
            && let Some((symbol, fields)) = reduction.rsplit_once(", child_count:")
            && let Some((_, state)) = fields.rsplit_once(", state:")
            && let Ok(state) = state.parse()
        {
            *self
                .reductions
                .entry((state, symbol.to_owned()))
                .or_default() += 1;
        }
    }

    fn process(&mut self, versions: usize, state: usize, byte: usize) {
        self.steps += 1;
        if versions == 1 {
            self.finish_span();
            return;
        }
        self.competing_steps += 1;
        let span = self.current.get_or_insert(Span {
            first_state: state,
            start_byte: byte,
            end_byte: byte,
            peak_versions: versions,
        });
        span.start_byte = span.start_byte.min(byte);
        span.end_byte = span.end_byte.max(byte);
        span.peak_versions = span.peak_versions.max(versions);
    }

    fn finish_span(&mut self) {
        if let Some(span) = self.current.take()
            && self.longest.as_ref().is_none_or(|best| {
                span.end_byte - span.start_byte > best.end_byte - best.start_byte
            })
        {
            self.longest = Some(span);
        }
    }
}
