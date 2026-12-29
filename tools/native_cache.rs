//! Keeps the static libraries the native build scripts compile, once for every worktree, profile
//! with the same optimization and Cargo feature set on this machine. A module of the build scripts
//! that compile large vendored C and C++ trees, included by path.
//!
//! An entry is named by everything that decides its bytes' meaning: the content of every file the
//! caller names, the C and C++ compilers with their versions and flags, the target, the
//! optimization level and the macOS SDK. A changed input is a new entry; nothing is ever updated
//! in place. Checkout paths are left out, so an assertion message or a debug path can name the
//! worktree that compiled the library.
//!
//! `LUXFORGE_NATIVE_CACHE` names another directory, and empty turns the cache off.
use std::{
    collections::hash_map::DefaultHasher,
    env, fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

/// Entries unused for this long are removed when a new one is stored.
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub struct Entry {
    /// None when there is no cache.
    dir: Option<PathBuf>,
}

/// Two differently seeded 64-bit hashes over the same input.
struct Key([DefaultHasher; 2]);

impl Key {
    fn new() -> Self {
        let mut key = Self([DefaultHasher::new(), DefaultHasher::new()]);
        1u8.hash(&mut key.0[1]);
        key
    }

    fn add(&mut self, bytes: &[u8]) {
        for hasher in &mut self.0 {
            bytes.hash(hasher);
        }
    }

    /// The files under `path`, by their names below it and their content.
    fn add_tree(&mut self, path: &Path, name: &str) {
        self.add(name.as_bytes());
        if path.is_dir() {
            let mut children: Vec<_> = fs::read_dir(path)
                .unwrap_or_else(|error| panic!("read {path:?}: {error}"))
                .map(|entry| entry.expect("source entry"))
                .map(|entry| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        entry.path(),
                    )
                })
                .collect();
            children.sort();
            self.add(&children.len().to_le_bytes());
            for (child, path) in children {
                self.add_tree(&path, &child);
            }
        } else {
            self.add(&fs::read(path).unwrap_or_else(|error| panic!("read {path:?}: {error}")));
        }
    }
}

fn root() -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed=LUXFORGE_NATIVE_CACHE");
    match env::var_os("LUXFORGE_NATIVE_CACHE") {
        Some(chosen) if chosen.is_empty() => None,
        Some(chosen) => Some(chosen.into()),
        None => {
            let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
            Some(Path::new(&home).join(".cache/luxforge/native"))
        }
    }
}

fn output(program: &Path, arguments: &[&str]) -> Vec<u8> {
    Command::new(program)
        .args(arguments)
        .output()
        .map(|output| output.stdout)
        .unwrap_or_default()
}

impl Entry {
    /// The entry of `name` built from `inputs`, files and directories under `manifest`.
    pub fn of(name: &str, manifest: &Path, inputs: &[&str]) -> Self {
        let Some(root) = root() else {
            return Self { dir: None };
        };
        let mut key = Key::new();
        for variable in [
            "TARGET",
            "OPT_LEVEL",
            "CARGO_CFG_TARGET_FEATURE",
            "MACOSX_DEPLOYMENT_TARGET",
            "SDKROOT",
        ] {
            println!("cargo:rerun-if-env-changed={variable}");
            key.add(variable.as_bytes());
            key.add(env::var(variable).unwrap_or_default().as_bytes());
        }
        for cpp in [false, true] {
            let tool = cc::Build::new().cpp(cpp).get_compiler();
            key.add(tool.path().to_string_lossy().as_bytes());
            key.add(&output(tool.path(), &["--version"]));
            for argument in tool.args() {
                key.add(argument.to_string_lossy().as_bytes());
            }
        }
        if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
            key.add(&output(Path::new("xcrun"), &["--show-sdk-build-version"]));
        }
        key.add_tree(&manifest.join("build.rs"), "build.rs");
        for input in inputs {
            key.add_tree(&manifest.join(input), input);
        }
        let [a, b] = key.0.map(|hasher| hasher.finish());
        Self {
            dir: Some(root.join(format!("{name}-{a:016x}{b:016x}"))),
        }
    }

    /// Links `libraries` from the cache, in order, with the C++ runtime after them; false when the
    /// entry does not hold them all.
    pub fn link(&self, libraries: &[&str]) -> bool {
        let Some(dir) = &self.dir else { return false };
        let out = PathBuf::from(env::var_os("OUT_DIR").expect("output dir"));
        for library in libraries {
            let file = format!("lib{library}.a");
            if fs::copy(dir.join(&file), out.join(&file)).is_err() {
                return false;
            }
        }
        // The time an entry was last used, for the pruning below.
        let _ = fs::write(dir.join("used"), "");
        println!("cargo:rustc-link-search=native={}", out.display());
        for library in libraries {
            println!("cargo:rustc-link-lib=static={library}");
        }
        match env::var("CARGO_CFG_TARGET_OS").as_deref() {
            Ok("macos") => println!("cargo:rustc-link-lib=c++"),
            Ok("linux") => println!("cargo:rustc-link-lib=stdc++"),
            _ => {}
        }
        true
    }

    /// Stores `libraries`, just compiled into `OUT_DIR`. A failure to store costs only the next
    /// build's time.
    pub fn store(&self, libraries: &[&str]) {
        let Some(dir) = &self.dir else { return };
        let out = PathBuf::from(env::var_os("OUT_DIR").expect("output dir"));
        let root = dir.parent().expect("the cache's directory");
        let staged = dir.with_extension(format!("{}.partial", std::process::id()));
        let stored = fs::create_dir_all(&staged).and_then(|()| {
            for library in libraries {
                let file = format!("lib{library}.a");
                fs::copy(out.join(&file), staged.join(&file))?;
            }
            fs::write(staged.join("used"), "")?;
            // Another build may have stored the same entry first; either is this one.
            fs::rename(&staged, dir)
        });
        if stored.is_err() {
            let _ = fs::remove_dir_all(&staged);
        }
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            let used = entry.path().join("used");
            let age = fs::metadata(used)
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok());
            if age.is_some_and(|age| age > KEEP) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}
