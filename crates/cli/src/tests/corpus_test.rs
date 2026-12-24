use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

use anyhow::Context;
use tree_sitter::Language;
use tree_sitter_proc_macro::test_with_seed;

use crate::{
    fuzz::{
        EDIT_COUNT, EXAMPLE_EXCLUDE, EXAMPLE_INCLUDE, ITERATION_COUNT, LANGUAGE_FILTER,
        LOG_GRAPH_ENABLED, START_SEED,
        corpus_test::{check_consistent_sizes, get_parser, set_included_ranges},
        edits::{apply_edit, get_random_edit, invert_edit},
        flatten_tests, new_seed,
        random::Rand,
    },
    test::{DiffKey, TestDiff, parse_tests, render_test_output},
    tests::{
        allocations, generate_parser,
        helpers::fixtures::{SCRATCH_BASE_DIR, fixtures_dir, get_language, get_test_language},
    },
};

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_bash_language(seed: usize) {
    test_language_corpus("bash", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_c_language(seed: usize) {
    test_language_corpus("c", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_cpp_language(seed: usize) {
    test_language_corpus("cpp", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_embedded_template_language(seed: usize) {
    test_language_corpus("embedded-template", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_go_language(seed: usize) {
    test_language_corpus("go", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_html_language(seed: usize) {
    test_language_corpus("html", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_java_language(seed: usize) {
    test_language_corpus("java", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_javascript_language(seed: usize) {
    test_language_corpus("javascript", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_json_language(seed: usize) {
    test_language_corpus("json", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_php_language(seed: usize) {
    test_language_corpus("php", seed, None, Some("php"));
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_python_language(seed: usize) {
    test_language_corpus("python", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_ruby_language(seed: usize) {
    test_language_corpus("ruby", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_rust_language(seed: usize) {
    test_language_corpus("rust", seed, None, None);
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_typescript_language(seed: usize) {
    test_language_corpus("typescript", seed, None, Some("typescript"));
}

#[test_with_seed(retry=10, seed=*START_SEED, seed_fn=new_seed)]
fn test_corpus_for_tsx_language(seed: usize) {
    test_language_corpus("typescript", seed, None, Some("tsx"));
}

pub fn test_language_corpus(
    language_name: &str,
    start_seed: usize,
    skipped: Option<&[&str]>,
    language_dir: Option<&str>,
) {
    if let Some(filter) = LANGUAGE_FILTER.as_ref()
        && language_name != filter
    {
        return;
    }

    let language_dir = language_dir.unwrap_or_default();

    let grammars_dir = fixtures_dir().join("grammars");
    let error_corpus_dir = fixtures_dir().join("error_corpus");
    let template_corpus_dir = fixtures_dir().join("template_corpus");
    let corpus_dir = grammars_dir.join(language_name).join("test").join("corpus");

    println!("Testing {language_name} corpus @ {}", corpus_dir.display());

    let error_corpus_file = error_corpus_dir.join(format!("{language_name}_errors.txt"));
    let template_corpus_file = template_corpus_dir.join(format!("{language_name}_templates.txt"));
    let main_tests = parse_tests(&corpus_dir).unwrap();
    let error_tests = parse_tests(&error_corpus_file).unwrap_or_default();
    let template_tests = parse_tests(&template_corpus_file).unwrap_or_default();
    let mut tests = flatten_tests(
        main_tests,
        EXAMPLE_INCLUDE.as_ref(),
        EXAMPLE_EXCLUDE.as_ref(),
    );
    tests.extend(flatten_tests(
        error_tests,
        EXAMPLE_INCLUDE.as_ref(),
        EXAMPLE_EXCLUDE.as_ref(),
    ));
    tests.extend(
        flatten_tests(
            template_tests,
            EXAMPLE_INCLUDE.as_ref(),
            EXAMPLE_EXCLUDE.as_ref(),
        )
        .into_iter()
        .map(|mut t| {
            t.template_delimiters = Some(("<%", "%>"));
            t
        }),
    );

    tests.retain(|t| t.languages[0].is_empty() || t.languages.contains(&Box::from(language_dir)));

    let mut skipped = skipped.map(|x| x.iter().map(|x| (*x, 0)).collect::<HashMap<&str, usize>>());

    let language_path = if language_dir.is_empty() {
        language_name.to_string()
    } else {
        format!("{language_name}/{language_dir}")
    };
    let language = get_language(&language_path);
    let mut failure_count = 0;

    let log_seed = env::var("TREE_SITTER_LOG_SEED").is_ok();
    let dump_edits = env::var("TREE_SITTER_DUMP_EDITS").is_ok();

    if log_seed {
        println!("  start seed: {start_seed}");
    }

    println!();
    for (test_index, test) in tests.iter().enumerate() {
        let test_name = format!("{language_name} - {}", test.name);
        if let Some(skipped) = skipped.as_mut()
            && let Some(counter) = skipped.get_mut(test_name.as_str())
        {
            println!("  {test_index}. {test_name} - SKIPPED");
            *counter += 1;
            continue;
        }

        println!("  {test_index}. {test_name}");

        let passed = allocations::record(|| test.check_initial_parse(&language, &test_name, true));

        if !passed {
            failure_count += 1;
            continue;
        }

        for trial in 0..*ITERATION_COUNT {
            let seed = start_seed + trial;
            let passed = allocations::record(|| {
                let mut rand = Rand::new(seed);
                let mut log_session = None;
                let mut parser = get_parser(&mut log_session, "log.html");
                parser.set_language(&language).unwrap();
                let mut input = test.input.clone();

                if *LOG_GRAPH_ENABLED {
                    eprintln!("{}\n", String::from_utf8_lossy(&input));
                }

                // Perform a random series of edits and parse the mutated input.
                let edit_count = rand.unsigned(*EDIT_COUNT);
                let mut undo_stack = Vec::with_capacity(edit_count);
                for _ in 0..=edit_count {
                    let edit = get_random_edit(&mut rand, &input);
                    undo_stack.push(invert_edit(&input, &edit));
                    apply_edit(&mut input, &edit);
                }

                if log_seed {
                    println!("   {test_index}.{trial:<2} seed: {seed}");
                }

                if dump_edits {
                    fs::write(
                        SCRATCH_BASE_DIR
                            .join(format!("edit.{seed}.{test_index}.{trial} {test_name}")),
                        &input,
                    )
                    .unwrap();
                }

                if *LOG_GRAPH_ENABLED {
                    eprintln!("{}\n", String::from_utf8_lossy(&input));
                }

                set_included_ranges(&mut parser, &input, test.template_delimiters);
                let tree2 = parser.parse(&input).unwrap();
                check_consistent_sizes(&tree2, &input);

                // Undo all of the edits and re-parse on the same parser instance.
                while let Some(edit) = undo_stack.pop() {
                    apply_edit(&mut input, &edit);
                }
                if *LOG_GRAPH_ENABLED {
                    eprintln!("{}\n", String::from_utf8_lossy(&input));
                }

                set_included_ranges(&mut parser, &test.input, test.template_delimiters);
                let tree3 = parser.parse(&input).unwrap();

                // Verify that the final tree matches the expectation from the corpus.
                let actual_output =
                    render_test_output(&input, &tree3, test.cst, test.has_fields).unwrap();

                if actual_output != test.output {
                    println!("Incorrect parse for {test_name} - seed {seed}");
                    DiffKey::print();
                    println!("{}", TestDiff::new(&actual_output, &test.output));
                    println!();
                    return false;
                }

                check_consistent_sizes(&tree3, &input);

                true
            });

            if !passed {
                failure_count += 1;
                break;
            }
        }
    }

    assert!(
        failure_count == 0,
        "{failure_count} {language_name} corpus tests failed"
    );

    if let Some(skipped) = skipped.as_mut() {
        skipped.retain(|_, v| *v == 0);

        if !skipped.is_empty() {
            println!("Non matchable skip definitions:");
            for k in skipped.keys() {
                println!("  {k}");
            }
            panic!("Non matchable skip definitions needs to be removed");
        }
    }
}

#[test]
fn test_feature_corpus_files() {
    let test_grammars_dir = fixtures_dir().join("test_grammars");
    let mut test_paths = fs::read_dir(test_grammars_dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.metadata().unwrap().is_dir())
        .map(|entry| entry.path())
        .filter(|path| {
            LANGUAGE_FILTER
                .as_ref()
                .is_none_or(|filter| path.file_name().unwrap() == filter.as_str())
        })
        .collect::<Vec<_>>();
    test_paths.sort();

    // Building the parsers takes most of the time, so they are built in parallel. The checks run in
    // order afterwards, so that their output is not interleaved.
    let next_index = AtomicUsize::new(0);
    let worker_count = thread::available_parallelism().map_or(1, usize::from);
    let mut grammars = thread::scope(|scope| {
        let workers = (0..worker_count)
            .map(|_| {
                scope.spawn(|| {
                    let mut grammars = Vec::new();
                    loop {
                        let index = next_index.fetch_add(1, Ordering::Relaxed);
                        let Some(test_path) = test_paths.get(index) else {
                            break grammars;
                        };
                        grammars.push((index, prepare_feature_grammar(test_path)));
                    }
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    grammars.sort_by_key(|(index, _)| *index);

    let mut failure_count = 0;
    for (index, grammar) in grammars {
        let test_path = &test_paths[index];
        let language_name = test_path.file_name().unwrap().to_str().unwrap();
        match grammar {
            FeatureGrammar::ExpectedError {
                error_message_path,
                actual,
            } => {
                if EXAMPLE_INCLUDE.is_some() || EXAMPLE_EXCLUDE.is_some() {
                    continue;
                }
                let expected = fs::read_to_string(&error_message_path)
                    .unwrap()
                    .replace("\r\n", "\n");
                eprintln!("test language: {language_name:?}");
                match actual {
                    Some(actual) if actual == expected => {}
                    Some(actual) => {
                        eprintln!(
                            "Unexpected error message.\n\nExpected:\n\n`{expected}`\nActual:\n\n`{actual}`\n",
                        );
                        failure_count += 1;
                    }
                    None => {
                        eprintln!(
                            "Expected error message but got none for test grammar '{language_name}'"
                        );
                        failure_count += 1;
                    }
                }
            }
            FeatureGrammar::GenerationFailed(message) => {
                eprintln!("Unexpected error for test grammar '{language_name}':\n{message}");
                failure_count += 1;
            }
            FeatureGrammar::Built(language) => {
                let test = parse_tests(&test_path.join("corpus.txt")).unwrap();
                let tests = flatten_tests(test, EXAMPLE_INCLUDE.as_ref(), EXAMPLE_EXCLUDE.as_ref());
                if !tests.is_empty() {
                    eprintln!("test language: {language_name:?}");
                }
                for test in tests {
                    eprintln!("  example: {:?}", test.name);
                    let passed = allocations::record(|| {
                        test.check_initial_parse(&language, &test.name, true)
                    });
                    if !passed {
                        failure_count += 1;
                    }
                }
            }
        }
    }

    assert!(failure_count == 0, "{failure_count} corpus tests failed");
}

// A fixture with `expected_error.txt` must fail to generate with that message; any other is built.
enum FeatureGrammar {
    ExpectedError {
        error_message_path: PathBuf,
        actual: Option<String>,
    },
    GenerationFailed(String),
    Built(Language),
}

fn prepare_feature_grammar(test_path: &Path) -> FeatureGrammar {
    let language_name = test_path.file_name().unwrap().to_str().unwrap();
    let mut grammar_path = test_path.join("grammar.js");
    if !grammar_path.exists() {
        grammar_path = test_path.join("grammar.json");
    }
    let grammar_json = tree_sitter_generate::load_grammar_file(&grammar_path, None)
        .with_context(|| {
            format!(
                "Could not load grammar file for test language '{language_name}' at {}",
                grammar_path.display()
            )
        })
        .unwrap();
    let generate_result =
        generate_parser(&grammar_json).map_err(|error| error.to_string().replace("\r\n", "\n"));
    let error_message_path = test_path.join("expected_error.txt");
    if error_message_path.exists() {
        return FeatureGrammar::ExpectedError {
            error_message_path,
            actual: generate_result.err(),
        };
    }
    match generate_result {
        Err(message) => FeatureGrammar::GenerationFailed(message),
        Ok((_, c_code)) => {
            FeatureGrammar::Built(get_test_language(language_name, &c_code, Some(test_path)))
        }
    }
}
