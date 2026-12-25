use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const ENABLE: &str = "TREE_SITTER_NATIVE_PGO";
const PROFDATA: &str = "LLVM_PROFDATA";
// Clang optimizes the code that makes up the cutoff's share of all profile counts for speed. Both values were chosen by
// measurement: together they keep the runtime smaller than the standard release build.
const INLINING: [&str; 2] = ["-profile-summary-cutoff-hot=850000", "-inline-threshold=0"];

pub fn compile(config: &mut cc::Build, source: &Path, out_dir: &Path) -> bool {
    println!("cargo:rerun-if-env-changed={ENABLE}");
    println!("cargo:rerun-if-env-changed={PROFDATA}");
    let enabled = env::var(ENABLE).ok();
    if enabled.as_deref() == Some("0") {
        return false;
    }

    let target = env::var("TARGET").unwrap();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    if env::var("HOST").unwrap() != target
        || !matches!(os.as_str(), "macos" | "linux")
        || !matches!(env::var("OPT_LEVEL").as_deref(), Ok("2" | "3"))
        || env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some()
    {
        return false;
    }

    if has_target_env("CFLAGS", &target) {
        assert!(
            enabled.as_deref() != Some("1"),
            "{ENABLE}=1 cannot be combined with custom CFLAGS"
        );
        return false;
    }

    let Some((pgo_config, compiler)) = clang_config(config, &target) else {
        assert!(enabled.as_deref() != Some("1"), "{ENABLE}=1 requires Clang");
        return false;
    };

    let profile = Path::new("binding_rust/native-pgo.proftext");
    println!("cargo:rerun-if-changed={}", profile.display());
    match build_object(&pgo_config, &compiler, source, profile, out_dir, &os) {
        Ok(object) => {
            config.object(object).compile("willbooster-tree-sitter");
            true
        }
        Err(error) => {
            assert!(enabled.as_deref() != Some("1"), "Native PGO: {error}");
            println!("cargo:warning=Native PGO unavailable; using the standard C build: {error}");
            false
        }
    }
}

fn clang_config(config: &cc::Build, target: &str) -> Option<(cc::Build, cc::Tool)> {
    let mut config = config.clone();
    let mut compiler = config.get_compiler();
    if !compiler.is_like_clang() && !has_target_env("CC", target) {
        config.compiler("clang");
        compiler = config.try_get_compiler().ok()?;
    }
    compiler.is_like_clang().then_some((config, compiler))
}

fn has_target_env(name: &str, target: &str) -> bool {
    let names = [
        name.to_owned(),
        format!("HOST_{name}"),
        format!("TARGET_{name}"),
        format!("{name}_{target}"),
        format!("{name}_{}", target.replace('-', "_")),
    ];
    for name in &names {
        println!("cargo:rerun-if-env-changed={name}");
    }
    names
        .iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn build_object(
    config: &cc::Build,
    compiler: &cc::Tool,
    source: &Path,
    profile: &Path,
    out_dir: &Path,
    os: &str,
) -> Result<PathBuf, String> {
    let indexed = out_dir.join("native-pgo.profdata");
    let mut profdata = profdata_command(compiler, os);
    run(profdata.args(["merge", "-o"]).arg(&indexed).arg(profile))?;

    let bitcode = out_dir.join("native-pgo.bc");
    let object = out_dir.join("native-pgo.o");
    let profile_flag = format!("-fprofile-instr-use={}", indexed.display());
    let optimized = config
        .clone()
        .opt_level_str("s")
        .flag(&profile_flag)
        .flag("-flto")
        .flags(INLINING.iter().flat_map(|option| ["-mllvm", option]))
        .get_compiler();
    run(optimized
        .to_command()
        .arg("-c")
        .arg(source)
        .arg("-o")
        .arg(&bitcode))?;

    let mut link = optimized.to_command();
    // The linker optimizes again and does not inherit the options of the compiler.
    link.args(INLINING.map(|option| format!("-Wl,-mllvm,{option}")));
    if os == "macos" {
        // Darwin's relocatable link preserves bitcode; capture the machine object
        // from a dylib link instead. Keep the Rust-only FFI symbols outside api.h.
        let dylib = out_dir.join("native-pgo.dylib");
        run(link
            .args([
                "-shared",
                "-Wl,-undefined,dynamic_lookup",
                "-Wl,-u,_wb_ts_dup",
                "-Wl,-u,_wb_ts_node_string_pretty",
            ])
            .args(["-Xlinker", "-object_path_lto", "-Xlinker"])
            .arg(&object)
            .arg(&bitcode)
            .arg("-o")
            .arg(&dylib))?;
        fs::remove_file(dylib).map_err(|error| error.to_string())?;
    } else {
        run(link
            .args(["-fuse-ld=lld", "-r", "-nostdlib"])
            .arg(&bitcode)
            .arg("-o")
            .arg(&object))?;
    }
    fs::remove_file(bitcode).map_err(|error| error.to_string())?;
    Ok(object)
}

fn profdata_command(compiler: &cc::Tool, os: &str) -> Command {
    if let Some(path) = env::var_os(PROFDATA) {
        return Command::new(path);
    }

    let compiler_path = compiler.path();
    let resolved = if compiler_path.is_absolute() {
        compiler_path.to_path_buf()
    } else {
        env::var_os("PATH")
            .and_then(|paths| {
                env::split_paths(&paths)
                    .map(|dir| dir.join(compiler_path))
                    .find(|path| path.is_file())
            })
            .unwrap_or_else(|| compiler_path.to_path_buf())
    };
    let path = resolved.canonicalize().unwrap_or(resolved);
    let suffix = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("clang"))
        .unwrap_or_default();
    for name in ["llvm-profdata".to_owned(), format!("llvm-profdata{suffix}")] {
        let sibling = path.with_file_name(name);
        if sibling.is_file() {
            return Command::new(sibling);
        }
    }
    if os == "macos" {
        let mut command = Command::new("xcrun");
        command.arg("llvm-profdata");
        return command;
    }
    Command::new(format!("llvm-profdata{suffix}"))
}

fn run(command: &mut Command) -> Result<(), String> {
    let Output { status, stderr, .. } = command
        .output()
        .map_err(|error| format!("{command:?}: {error}"))?;
    if status.success() {
        if !stderr.is_empty() {
            eprintln!("{}", String::from_utf8_lossy(&stderr));
        }
        Ok(())
    } else {
        Err(format!(
            "{command:?} exited with {status}: {}",
            String::from_utf8_lossy(&stderr).replace('\n', " ")
        ))
    }
}
