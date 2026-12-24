//! `cargo ci`: the project's checks, run on this machine and offline. There is no hosted CI.
//!
//! ```text
//! cargo ci [STEP...] [--fetch] [--ref JAR] [--linux]
//! ```
//!
//! The steps, in their order, are `lines`, `fmt`, `clippy`, `doc`, `test`, `readers`, `fuzz` and `deny`. Name some to
//! run only those; name none to run them all. Every step runs even after one fails, and the run
//! ends with a summary. It fails if any step failed. One more step runs only when named, `zip64`.
//!
//! - `lines`: no CR in a tracked file outside `testdata/` (`.gitattributes` keeps LF).
//! - `fmt`: `cargo fmt --check`.
//! - `clippy`: `-D warnings` for every target, with each feature set of the library on its own (a
//!   `cfg` mistake shows in one only) and then the workspace.
//! - `doc`: rustdoc with `-D warnings`, private items included.
//! - `test`: the workspace's tests, and the library's own without features. With `--ref` (or
//!   `BEAKGRAPH_REF_JAR` set) the tests also run the reference jar, with `java` from the path.
//! - `readers`: libhdf5 (through h5py) and zarr-python read our stores of the reference's fixtures as
//!   they read the reference's stores (`xtask/readers.py`); skipped where Python has not both
//!   (`$PYTHON`, or `python`).
//! - `fuzz`: the fuzzer (`crates/beakgraph/examples/fuzz.rs`) over every target, a few hundred
//!   inputs each from a fixed seed, the same each run: a reader that panics fails it. A longer run,
//!   or another seed, is `cargo run -p beakgraph --features endpoint --example fuzz -- --help`.
//! - `deny`: `cargo deny` for bans (no native code: see `deny.toml`), licenses and sources. The
//!   advisories are checked against the local copy of their database, and left out, with a
//!   warning, when that copy is older than `deny.toml` allows.
//! - `zip64` (only when named): a store read from past 4 GiB of a ZIP archive, by our reader and by
//!   Python's `zipfile` where Python is at hand. It writes 4.5 GiB to the temporary drive, and
//!   removes it.
//!
//! Cargo runs with `--locked --offline`. `--fetch` needs the network: it fetches the crates in
//! `Cargo.lock` and the advisory database first. `--linux` then runs the same steps in WSL's
//! Linux, in `target/linux`. That needs Rust installed there, and the crates fetched there once.
#![forbid(unsafe_code)]

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime};

const STEPS: [&str; 8] = ["lines", "fmt", "clippy", "doc", "test", "readers", "fuzz", "deny"];

/// Steps run only when named: each costs what a run of every step should not.
const NAMED_ONLY: [&str; 1] = ["zip64"];

/// The library's feature sets, each checked on its own.
const FEATURES: [&str; 5] = ["", "oxrdf", "sparql", "endpoint", "https"];

/// How many inputs `fuzz` gives each target, and from which seed.
const FUZZ_INPUTS: &str = "400";
const FUZZ_SEED: &str = "1";

/// How long the advisory database may go unfetched: `maximum-db-staleness` in `deny.toml`.
const STALE_DAYS: u64 = 90;

const USAGE: &str = "usage: cargo ci [STEP...] [--fetch] [--ref JAR] [--linux]
steps: lines fmt clippy doc test readers fuzz deny (default: all), and zip64 when named
  --fetch     fetch the locked crates and the advisory database first (needs the network)
  --ref JAR   run the tests against the reference jar too (default: $BEAKGRAPH_REF_JAR)
  --linux     then run the same steps in WSL's Linux, in target/linux";

enum Outcome {
    Passed,
    Failed,
    Skipped(String),
    Warned(String),
}

struct Ci {
    root: PathBuf,
    cargo: OsString,
    reference: Option<PathBuf>,
}

fn main() -> ExitCode {
    let mut steps = Vec::new();
    let mut fetch = false;
    let mut linux = false;
    let mut reference = env::var_os("BEAKGRAPH_REF_JAR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fetch" => fetch = true,
            "--linux" => linux = true,
            "--ref" => match args.next() {
                Some(jar) => reference = Some(PathBuf::from(jar)),
                None => return usage("--ref needs the jar's path"),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            step if STEPS.contains(&step) || NAMED_ONLY.contains(&step) => steps.push(step.to_string()),
            other => return usage(&format!("unknown argument {other:?}")),
        }
    }
    if steps.is_empty() {
        steps = STEPS.iter().map(|s| s.to_string()).collect();
    }
    steps.sort_by_key(|s| STEPS.iter().chain(&NAMED_ONLY).position(|t| t == s));
    steps.dedup();

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask sits in the workspace").to_path_buf();
    if let Some(jar) = &reference {
        match std::fs::canonicalize(jar) {
            Ok(jar) => reference = Some(jar),
            Err(e) => return usage(&format!("the reference jar {}: {e}", jar.display())),
        }
    }
    let ci = Ci { root, cargo: env::var_os("CARGO").unwrap_or_else(|| "cargo".into()), reference };

    let mut results: Vec<(String, Outcome, Duration)> = Vec::new();
    if fetch {
        let start = Instant::now();
        let outcome = ci.fetch();
        results.push(("fetch".into(), outcome, start.elapsed()));
    }
    for step in &steps {
        banner(step);
        let start = Instant::now();
        let outcome = match step.as_str() {
            "lines" => ci.lines(),
            "fmt" => ci.fmt(),
            "clippy" => ci.clippy(),
            "doc" => ci.doc(),
            "test" => ci.test(),
            "readers" => ci.readers(),
            "fuzz" => ci.fuzz(),
            "deny" => ci.deny(),
            "zip64" => ci.zip64(),
            _ => unreachable!("steps are checked when read"),
        };
        results.push((step.clone(), outcome, start.elapsed()));
    }
    if linux {
        banner("linux");
        let start = Instant::now();
        let outcome = ci.linux(&steps);
        results.push(("linux".into(), outcome, start.elapsed()));
    }

    println!();
    let mut failed = false;
    for (step, outcome, took) in &results {
        let (word, note) = match outcome {
            Outcome::Passed => ("ok", String::new()),
            Outcome::Failed => {
                failed = true;
                ("FAILED", String::new())
            }
            Outcome::Skipped(why) => ("skipped", format!(": {why}")),
            Outcome::Warned(why) => ("ok", format!(", but {why}")),
        };
        println!("ci: {step:<7} {word:<7} {:>7.1} s{note}", took.as_secs_f64());
    }
    match &ci.reference {
        Some(jar) if steps.iter().any(|s| s == "test") => println!("ci: the tests ran the reference at {}", jar.display()),
        None if steps.iter().any(|s| s == "test") => println!("ci: the reference was not run (--ref JAR or BEAKGRAPH_REF_JAR)"),
        _ => {}
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn usage(problem: &str) -> ExitCode {
    eprintln!("cargo ci: {problem}\n{USAGE}");
    ExitCode::from(2)
}

fn banner(step: &str) {
    println!("\n=== {step}");
}

impl Ci {
    fn command(&self, program: impl Into<OsString>, args: &[&str]) -> Command {
        let mut command = Command::new(program.into());
        command.args(args).current_dir(&self.root);
        command
    }

    fn cargo(&self, args: &[&str]) -> Command {
        self.command(&self.cargo, args)
    }

    /// Runs a command, its output passed through; `true` if it succeeded.
    fn run(&self, mut command: Command) -> bool {
        // The program by its name alone: cargo comes as the toolchain's full path.
        let program = Path::new(command.get_program()).file_stem().unwrap_or(command.get_program()).to_owned();
        let shown: Vec<String> =
            std::iter::once(program.as_os_str()).chain(command.get_args()).map(|a| a.to_string_lossy().into_owned()).collect();
        println!("> {}", shown.join(" "));
        match command.status() {
            Ok(status) => status.success(),
            Err(e) => {
                println!("cargo ci: {} did not start: {e}", shown[0]);
                false
            }
        }
    }

    fn all(&self, commands: Vec<Command>) -> Outcome {
        // Every command runs, so one failure does not hide the next.
        let passed = commands.into_iter().map(|c| self.run(c)).fold(true, |a, b| a & b);
        if passed { Outcome::Passed } else { Outcome::Failed }
    }

    fn fetch(&self) -> Outcome {
        banner("fetch");
        let mut commands = vec![self.cargo(&["fetch", "--locked"])];
        if self.has_deny() {
            commands.push(self.cargo(&["deny", "fetch"]));
        }
        self.all(commands)
    }

    fn lines(&self) -> Outcome {
        let output = match self.command("git", &["ls-files", "--eol"]).output() {
            Ok(output) if output.status.success() => output,
            _ => return Outcome::Skipped("git did not list the files".into()),
        };
        let listing = String::from_utf8_lossy(&output.stdout);
        let mut bad = 0;
        for line in listing.lines() {
            // "i/lf    w/crlf  attr/text=auto eol=lf \tpath"
            let Some((info, path)) = line.split_once('\t') else { continue };
            // Kept byte for byte: test data, and the query page's files, which are the reference's.
            if path.starts_with("testdata/") || path.starts_with("crates/beakgraph/assets/sparql/") {
                continue;
            }
            let mut fields = info.split_whitespace();
            let (index, tree) = (fields.next().unwrap_or(""), fields.next().unwrap_or(""));
            if ["i/crlf", "i/mixed", "w/crlf", "w/mixed"].iter().any(|f| index == *f || tree == *f) {
                println!("CR line ends: {path} ({index} {tree})");
                bad += 1;
            }
        }
        if bad == 0 { Outcome::Passed } else { Outcome::Failed }
    }

    fn fmt(&self) -> Outcome {
        self.all(vec![self.cargo(&["fmt", "--all", "--check"])])
    }

    fn clippy(&self) -> Outcome {
        let mut commands = Vec::new();
        for features in FEATURES {
            let mut args = vec!["clippy", "--locked", "--offline", "-p", "beakgraph", "--all-targets", "--no-default-features"];
            if !features.is_empty() {
                args.extend(["--features", features]);
            }
            args.extend(["--", "-D", "warnings"]);
            commands.push(self.cargo(&args));
        }
        commands.push(self.cargo(&["clippy", "--locked", "--offline", "--workspace", "--all-targets", "--", "-D", "warnings"]));
        self.all(commands)
    }

    fn doc(&self) -> Outcome {
        // The library with every feature; the command-line tool is named as the library is.
        let mut command = self.cargo(&[
            "doc",
            "--locked",
            "--offline",
            "-p",
            "beakgraph",
            "--features",
            "endpoint",
            "--no-deps",
            "--document-private-items",
        ]);
        command.env("RUSTDOCFLAGS", "-D warnings");
        self.all(vec![command])
    }

    fn test(&self) -> Outcome {
        let mut workspace = self.cargo(&["test", "--locked", "--offline", "--workspace", "--no-fail-fast"]);
        match &self.reference {
            Some(jar) => {
                if !self.run(self.command("java", &["-version"])) {
                    return Outcome::Failed;
                }
                workspace.env("BEAKGRAPH_REF_JAR", jar);
            }
            None => {
                workspace.env_remove("BEAKGRAPH_REF_JAR");
            }
        }
        let library = self.cargo(&["test", "--locked", "--offline", "-p", "beakgraph", "--no-default-features", "--lib"]);
        self.all(vec![workspace, library])
    }

    fn zip64(&self) -> Outcome {
        let test = self.cargo(&["test", "--locked", "--offline", "-p", "beakgraph", "--lib", "container::zarr::tests", "--", "--ignored"]);
        if self.run(test) { Outcome::Passed } else { Outcome::Failed }
    }

    fn readers(&self) -> Outcome {
        let python = env::var_os("PYTHON").unwrap_or_else(|| "python".into());
        let has = self.command(&python, &["-I", "-c", "import h5py, zarr"]).output().is_ok_and(|o| o.status.success());
        if !has {
            return Outcome::Skipped("Python with h5py and zarr is not installed".into());
        }
        let mut build =
            self.cargo(&["build", "--locked", "--offline", "-q", "-p", "beakgraph-cli", "--message-format", "json-render-diagnostics"]);
        // Where it went is cargo's to say: `CARGO_TARGET_DIR` and its configuration may name another place.
        let built = build.stderr(std::process::Stdio::inherit()).output();
        let Some(binary) = built.ok().filter(|b| b.status.success()).and_then(|b| executable(&String::from_utf8_lossy(&b.stdout))) else {
            println!("cargo ci: the command line was not built");
            return Outcome::Failed;
        };
        let (testdata, work) = (self.root.join("testdata"), binary.with_file_name("readers"));
        let mut command = self.command(&python, &["-I", "xtask/readers.py"]);
        command.arg(binary).arg(testdata).arg(work);
        if self.run(command) { Outcome::Passed } else { Outcome::Failed }
    }

    fn fuzz(&self) -> Outcome {
        let fuzz = self.cargo(&[
            "run",
            "--locked",
            "--offline",
            "-q",
            "-p",
            "beakgraph",
            "--features",
            "endpoint",
            "--example",
            "fuzz",
            "--",
            "--iterations",
            FUZZ_INPUTS,
            "--seed",
            FUZZ_SEED,
        ]);
        self.all(vec![fuzz])
    }

    fn has_deny(&self) -> bool {
        self.cargo(&["deny", "--version"]).output().is_ok_and(|o| o.status.success())
    }

    fn deny(&self) -> Outcome {
        if !self.has_deny() {
            return Outcome::Skipped("cargo-deny is not installed".into());
        }
        if !self.run(self.cargo(&["deny", "--offline", "check", "bans", "licenses", "sources"])) {
            return Outcome::Failed;
        }
        match advisory_age() {
            Some(age) if age <= Duration::from_secs(STALE_DAYS * 86_400) => {
                if self.run(self.cargo(&["deny", "--offline", "check", "advisories"])) { Outcome::Passed } else { Outcome::Failed }
            }
            Some(age) => Outcome::Warned(format!(
                "the advisories were left out: their database was fetched {} days ago (cargo ci --fetch)",
                age.as_secs() / 86_400
            )),
            None => Outcome::Warned("the advisories were left out: there is no copy of their database (cargo ci --fetch)".into()),
        }
    }

    /// The same steps in WSL's Linux, with a target directory of its own.
    fn linux(&self, steps: &[String]) -> Outcome {
        if !cfg!(windows) {
            return Outcome::Skipped("--linux is for a Windows host; this one is not".into());
        }
        let probe = Command::new("wsl.exe").args(["-e", "bash", "-lc", "command -v cargo"]).output();
        if !probe.is_ok_and(|o| o.status.success()) {
            return Outcome::Skipped("WSL has no cargo (rustup.rs, then `cargo fetch --locked` there once)".into());
        }
        let Ok(path) = Command::new("wsl.exe").arg("-e").arg("wslpath").arg("-a").arg(&self.root).output() else {
            return Outcome::Failed;
        };
        let path = String::from_utf8_lossy(&path.stdout).trim().to_string();
        let script =
            format!("cd '{path}' && CARGO_TARGET_DIR=target/linux cargo run --quiet --locked --offline -p xtask -- {}", steps.join(" "));
        let mut command = Command::new("wsl.exe");
        command.args(["-e", "bash", "-lc", &script]);
        if self.run(command) { Outcome::Passed } else { Outcome::Failed }
    }
}

/// The program cargo says it built, in the messages `--message-format json` gives.
fn executable(messages: &str) -> Option<PathBuf> {
    let mut path = String::new();
    let mut chars = messages.lines().rev().find_map(|l| l.split_once("\"executable\":\""))?.1.chars();
    loop {
        match chars.next()? {
            '"' => return Some(path.into()),
            // A path holds no character that JSON escapes otherwise, but for control characters.
            '\\' => path.push(chars.next()?),
            c => path.push(c),
        }
    }
}

/// How long ago `cargo deny fetch` last fetched the advisory database: the time of its
/// `FETCH_HEAD`, which is what cargo-deny itself goes by.
fn advisory_age() -> Option<Duration> {
    let home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| PathBuf::from(h).join(".cargo")))?;
    let newest = std::fs::read_dir(home.join("advisory-dbs"))
        .ok()?
        .filter_map(|entry| std::fs::metadata(entry.ok()?.path().join(".git").join("FETCH_HEAD")).ok()?.modified().ok())
        .max()?;
    SystemTime::now().duration_since(newest).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cargo_built_is_where_it_says() {
        let messages = r#"{"reason":"compiler-artifact","target":{"kind":["lib"]},"executable":null,"fresh":true}
{"reason":"compiler-artifact","target":{"kind":["bin"]},"executable":"C:\\to \"x\"\\debug\\beakgraph.exe","fresh":true}
{"reason":"build-finished","success":true}"#;
        assert_eq!(executable(messages), Some(PathBuf::from(r#"C:\to "x"\debug\beakgraph.exe"#)));
        assert_eq!(executable(messages.lines().next().unwrap()), None);
    }
}
