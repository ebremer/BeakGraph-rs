//! `beakgraph`: convert RDF to BeakGraph stores, export them back, query, serve and verify them.
//!
//! The options are the reference tool's (`java -jar BeakGraph.jar -help`), so
//! that a script written for one runs with the other. Exit codes: 0 success,
//! 1 bad arguments or missing paths, 2 at least one conversion, export,
//! query or store failed.
#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use beakgraph::BeakGraph;
use beakgraph::Container;
use beakgraph::convert::{ArrayOptions, TimeUnit};
use beakgraph::convert::{BuildOptions, Converted, convert_with};
use beakgraph::export::{Exported, has_named_graphs, write_jsonld, write_lines, write_turtle};
use beakgraph::rdf::Syntax;
use beakgraph::sparql::QueryResultsFormat;
use beakgraph::verify::{find_stores, is_zarr_store, verify};
use beakgraph::void::VoidMode;
use beakgraph::writer::DiskOptions;

/// Counts what each query holds, for `-memoryMB`.
#[global_allocator]
static ALLOCATOR: beakgraph::memory::Metered<std::alloc::System> = beakgraph::memory::Metered(std::alloc::System);

/// The megabytes of memory a query to an endpoint may hold, unless `-memoryMB` says.
const MEMORY_MB: u64 = 4096;

const USAGE: &str = "\
Usage: beakgraph [options]

  RDF-array sequences, whatever else is done:
    -rdfarray true|false
                       On or off (the default). On, a Turtle, TriG or SPARQL collection ( ... )
                       is one sequence term, N-Triples and N-Quads read sequences, SPARQL has
                       SPARQL-array, and stores are format v7 (v8 with -arrays-only). Off, a
                       collection is an rdf:first/rdf:rest list and () is rdf:nil, N-Triples and
                       N-Quads refuse sequences, SPARQL refuses the rest of SPARQL-array (UNNEST,
                       SEQ, gaps, s[i] ...), and stores are format v6, which older builds read.
                       The sequences a store holds are read and exported either way. On or
                       off, a store of dates or times of several timezones that those versions
                       cannot order is format v9, which older builds refuse; it is said so

  Convert RDF to stores:
    -src <path>        Source file, or a directory tree walked recursively
                       (.ttl, .trig, .nt, .nq, .rdf, .jsonld, each also .gz or .zip)
    -dest <path>       Destination: the store for one file or with -merge, else the
                       directory that mirrors the -src tree
    -merge             Merge all sources under -src into ONE store at -dest
    -force             Rebuild destination stores that already exist: without it one is
                       passed over, whether -src is a file or a directory (-merge always
                       writes its store)
    -zarr              Write Zarr v3 directory stores (<name>.zarr) instead of HDF5 files
    -zip               Write Zarr stores in one ZIP archive each (<name>.zarr.zip)
    -seqindex          With -rdfarray true: also write the element index of the RDF-array
                       sequences: which sequences hold each element
    -arrays            With -rdfarray true: also write the RDF-array sequences as native
                       typed arrays under /.BG/arrays (format v7), which h5py, zarr-python,
                       numpy, pandas and xarray read directly: numeric tensors and ragged
                       arrays, and record tables for sequences that mix strings, numbers and
                       dates by position; a second copy, the canonical store stays complete
    -arrays-only       As -arrays, and as that with -rdfarray true, but the numeric sequences
                       the arrays hold are stored only there (format v8): their numbers get no
                       dictionary rows of their own. Record classes keep their canonical rows
    -arrays-min-rows <n>  With -arrays: the sequences of one type, inner shape and length it
                       takes for a tensor class of their own (default 16; the rest of a type
                       and inner shape share a ragged class)
    -arrays-min <n>    With -arrays: the fewest leaves a sequence packs with (default 2)
    -arrays-time-unit <u>  With -arrays: what the xsd:dateTime columns of record classes count
                       since 1970: s, ms, us (the default) or ns
    -arrays-compress   With -arrays: compress the arrays (HDF5: chunked, shuffle and
                       deflate; Zarr: sharded, zstd)
    -zstd-level <n>    How hard zstd compresses the dictionaries' long strings and, with
                       -arrays-compress, the Zarr arrays: 1 (fastest) to 22 (smallest),
                       default 3. Any level reads the same, here and in the reference
    -void              Also write the VoID/SD statistics graph (urn:x-beakgraph:void),
                       counted exactly
    -voidsketch        The same, exact up to 65536 distinct nodes a counter and estimated
                       past that (HyperLogLog, as the reference estimates)
    -voidbase <iri>    The sd:Dataset the statistics describe (default urn:x-beakgraph:dataset)
    -spatial           Also write the spatial index of the geo:wktLiteral objects: each
                       geometry's Hilbert cells and the viewer's pyramid, in
                       urn:x-beakgraph:Spatial, and the pyramid's grid tiles
    -features          With -spatial: also each polygon's 2-D shape features (area,
                       perimeter, axes, ...) in the default graph; the ones measured on
                       pixels are informational, as the reference's are
    -jsonLdRemote      Fetch a JSON-LD document's http(s) @context references (each once);
                       without it a context is read from the source tree only
    -cores <n>         Threads each conversion builds with (default: every processor);
                       the store is the same, byte for byte, whatever the number
    -threads <n>       Per-file mode: conversions run at once (default 1)
    -method <0-5>      The engine: 0, 2, 3 in memory (the default); 1, 4, 5 sorting on
                       disk with bounded memory, for sources too large to hold. Every
                       engine writes the same store, byte for byte
    -huge              The same as -method 1
    -workdir <dir>     Where the disk engine keeps its sorted runs (default: the
                       destination's directory); it needs room for a few times the source
    -spillMB <n>       Disk engine: megabytes of terms each term sorter holds before it
                       writes a sorted run (default 256)
    -termSpillBatch <n>  Disk engine: terms a term sorter holds before it writes a run
                       (default 262144 with -method 1, else 524288)
    -idSpillBatch <n>  Disk engine: records a sorter of ids holds before it writes a run
                       (default 2097152 with -method 1, else 4194304)
    -mergeFanIn <n>    Disk engine: runs merged at once, at least 2 (default 64 with
                       -method 1, else 128)
    -status            Number each conversion as it ends (per-file mode), and print the
                       reference's counters at the end of a run

  Export stores back to RDF:
    -src <store|dir|url> -export NT|NQ|TTL|TRIG|JSON-LD
                       To a file beside the store, in its name: data.h5 to data.nt. A file
                       of that name is replaced, with a warning. NT and TTL become NQ and
                       TRIG for a store with named graphs; JSON-LD refuses a store with
                       triple terms or sequences
    -base <url>        Resolve the store's document-relative IRIs against this URL
                       (NT and NQ need it for a store that holds any)
    -compress          gzip the output (adds .gz)

  Query a store with SPARQL 1.1 / 1.2:
    -src <store|url> -query <file|text>
                       The query, read from the file if one has that name; an http:// or
                       https:// store is read in place by range requests (https: trusts
                       Mozilla's roots and those of the PEM file SSL_CERT_FILE names)
    -results JSON|XML|CSV|TSV
                       The results format (default TSV); CONSTRUCT and DESCRIBE
                       give N-Triples
    -dest <file>       Write the results there instead of to standard output: a file that
                       is there is replaced once they are whole, and is not if the query fails
    -explain           Run the query and print its plan, each step with its rows and time,
                       instead of the results
    -timeout <s>       Stop the query after this many seconds (default: none); with
                       -explain, the plan is printed as far as it got
    -memoryMB <n>      Stop the query once it holds more than this many megabytes of memory,
                       on all its threads together (default: no limit)
    -plain             Plan as spareval alone does: no count or DISTINCT off the index,
                       no range filter read as a range, no join order from the counts
    -base <url>        Resolve the store's relative IRIs, and the query's, against this URL

  Serve stores over HTTP:
    -endpoint <store|dir>
                       A store as a SPARQL endpoint at /rdf, or a directory as W3C Linked
                       Web Storage: every store in it answering SPARQL at its own URL, the
                       metadata at /rdf (cached in the directory as beakgraph.ttl.gz)
    -port <n>          HTTP port (default 8888; 0 picks a free port)
    -timeout <s>       Seconds a query may take (default 30; 0 = unlimited); a query over the
                       limit is answered with HTTP 503
    -memoryMB <n>      Megabytes of memory each query may hold, what the store keeps for all
                       of them aside (default 4096; 0 = unlimited); a query over the limit is
                       answered with HTTP 503
    -base <url>        The public base URL clients reach the endpoint on, behind a proxy that
                       sends no Forwarded/X-Forwarded-* headers

  Verify stores:
    -verify <store|dir>  One OK/FAIL line a store; exit code 2 if any is damaged
    -deep                Also check the whole dictionary and read every quad through both indexes

  -version, -v         Print the version
  -help                Print this text
";

/// The options given on the command line.
#[derive(Default)]
struct Options {
    src: Option<PathBuf>,
    dest: Option<PathBuf>,
    export: Option<String>,
    query: Option<OsString>,
    results: Option<String>,
    explain: bool,
    plain: bool,
    verify: Option<PathBuf>,
    endpoint: Option<PathBuf>,
    port: Option<String>,
    timeout: Option<String>,
    memory_mb: Option<String>,
    base: Option<String>,
    merge: bool,
    force: bool,
    zarr: bool,
    zip: bool,
    /// `-rdfarray`: RDF-array sequences on; off unless the option says so.
    rdf_array: bool,
    seqindex: bool,
    arrays: bool,
    arrays_only: bool,
    arrays_compress: bool,
    arrays_min_rows: Option<String>,
    arrays_min: Option<String>,
    arrays_time_unit: Option<String>,
    /// `-zstd-level`: zstd's default (3) unless given.
    zstd_level: Option<i32>,
    json_ld_remote: bool,
    void: bool,
    voidsketch: bool,
    voidbase: Option<String>,
    deep: bool,
    spatial: bool,
    features: bool,
    status: bool,
    compress: bool,
    version: bool,
    help: bool,
    /// `-cores`: threads a conversion builds with; 0 for every processor.
    cores: usize,
    /// `-threads`: per-file conversions at once.
    threads: usize,
    /// `-method`, and `-huge` (method 1 unless a method is named).
    method: Option<u8>,
    huge: bool,
    workdir: Option<PathBuf>,
    spill_mb: Option<usize>,
    term_batch: Option<usize>,
    id_batch: Option<usize>,
    fan_in: Option<usize>,
}

/// A count of at least 1, as the reference takes `-cores` and `-threads` (its `AtLeastOne`).
fn at_least_one(name: &str, value: &str) -> Result<usize, String> {
    match value.trim().parse::<i64>() {
        Err(_) => Err(format!("Parameter {name} must be a whole number of at least 1; found \"{value}\"")),
        Ok(n) if n < 1 => Err(format!("Parameter {name} must be at least 1; found {n}")),
        Ok(n) => Ok(n as usize),
    }
}

/// A level of zstd's, 1 to 22 (`-zstd-level`).
fn zstd_level(name: &str, value: &str) -> Result<i32, String> {
    let levels = beakgraph::bits::zstd::LEVELS;
    match value.trim().parse::<i32>() {
        Ok(n) if levels.contains(&n) => Ok(n),
        _ => Err(format!("Parameter {name} must be a whole number from {} to {}; found \"{value}\"", levels.start(), levels.end())),
    }
}

/// `true` or `false`, in any case, as the reference takes a value that is one.
fn true_or_false(name: &str, value: &str) -> Result<bool, String> {
    if value.eq_ignore_ascii_case("true") {
        Ok(true)
    } else if value.eq_ignore_ascii_case("false") {
        Ok(false)
    } else {
        Err(format!("Parameter {name} must be true or false; found \"{value}\""))
    }
}

fn parse(args: &[OsString]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut i = 0;
    // A path is taken as it is; any other value is text.
    let raw = |i: &mut usize, name: &str| -> Result<OsString, String> {
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| format!("{name} needs a value"))
    };
    let value = |i: &mut usize, name: &str| -> Result<String, String> {
        raw(i, name)?.into_string().map_err(|v| format!("the value of {name} is not Unicode text: {}", v.to_string_lossy()))
    };
    while i < args.len() {
        let Some(arg) = args[i].to_str() else {
            return Err(format!("unknown option {}", args[i].to_string_lossy()));
        };
        match arg {
            "-src" => o.src = Some(raw(&mut i, arg)?.into()),
            "-dest" => o.dest = Some(raw(&mut i, arg)?.into()),
            "-export" => o.export = Some(value(&mut i, arg)?.to_ascii_uppercase()),
            "-query" => o.query = Some(raw(&mut i, arg)?),
            "-results" => o.results = Some(value(&mut i, arg)?.to_ascii_uppercase()),
            "-verify" => o.verify = Some(raw(&mut i, arg)?.into()),
            "-endpoint" => o.endpoint = Some(raw(&mut i, arg)?.into()),
            "-port" => o.port = Some(value(&mut i, arg)?),
            "-timeout" => o.timeout = Some(value(&mut i, arg)?),
            "-memoryMB" => o.memory_mb = Some(value(&mut i, arg)?),
            "-base" => o.base = Some(value(&mut i, arg)?),
            "-merge" => o.merge = true,
            "-explain" => o.explain = true,
            "-plain" => o.plain = true,
            "-force" => o.force = true,
            "-zarr" => o.zarr = true,
            "-zip" => o.zip = true,
            "-rdfarray" => o.rdf_array = true_or_false(arg, &value(&mut i, arg)?)?,
            "-seqindex" => o.seqindex = true,
            "-jsonLdRemote" => o.json_ld_remote = true,
            "-void" => o.void = true,
            "-voidsketch" => o.voidsketch = true,
            "-voidbase" => o.voidbase = Some(value(&mut i, arg)?),
            "-deep" => o.deep = true,
            "-compress" => o.compress = true,
            "-version" | "-v" => o.version = true,
            "-help" => o.help = true,
            "-status" => o.status = true,
            "-huge" => o.huge = true,
            "-cores" => o.cores = at_least_one(arg, &value(&mut i, arg)?)?,
            "-threads" => o.threads = at_least_one(arg, &value(&mut i, arg)?)?,
            "-method" => {
                let v = value(&mut i, arg)?;
                // As the reference's `MethodValidator` takes it.
                match v.parse::<u8>() {
                    Ok(m) if m <= 5 => o.method = Some(m),
                    _ => {
                        return Err(format!(
                            "Parameter {arg} must be 0 (in-memory), 1 (disk), 2 (parallel), 3 (ultra), 4 (hugeUltra disk), or 5 (plaid disk); found \"{v}\""
                        ));
                    }
                }
            }
            "-workdir" => o.workdir = Some(raw(&mut i, arg)?.into()),
            "-spillMB" => o.spill_mb = Some(at_least_one(arg, &value(&mut i, arg)?)?),
            "-termSpillBatch" => o.term_batch = Some(at_least_one(arg, &value(&mut i, arg)?)?),
            "-idSpillBatch" => o.id_batch = Some(at_least_one(arg, &value(&mut i, arg)?)?),
            "-mergeFanIn" => o.fan_in = Some(at_least_one(arg, &value(&mut i, arg)?)?),
            "-spatial" => o.spatial = true,
            "-features" => o.features = true,
            "-arrays" => o.arrays = true,
            "-arrays-only" => o.arrays_only = true,
            "-arrays-compress" => o.arrays_compress = true,
            "-arrays-min-rows" => o.arrays_min_rows = Some(value(&mut i, arg)?),
            "-arrays-min" => o.arrays_min = Some(value(&mut i, arg)?),
            "-arrays-time-unit" => o.arrays_time_unit = Some(value(&mut i, arg)?),
            "-zstd-level" => o.zstd_level = Some(zstd_level(arg, &value(&mut i, arg)?)?),
            other => return Err(format!("unknown option {other}")),
        }
        i += 1;
    }
    if o.void && o.voidsketch {
        return Err("-void and -voidsketch are mutually exclusive. Use -void for exact in-memory statistics or \
             -voidsketch for the bounded-memory HyperLogLog version."
            .into());
    }
    Ok(o)
}

/// The stack everything runs on: a query from a program may be deep, and the
/// first thread has what the system gives it - 1 MiB on Windows.
const STACK: usize = 64 << 20;

fn main() -> ExitCode {
    match std::thread::Builder::new().name("main".into()).stack_size(STACK).spawn(run) {
        // A panic, told already: the exit code it has.
        Ok(running) => running.join().unwrap_or(ExitCode::from(101)),
        Err(e) => {
            eprintln!("Error: no thread to run on: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let options = match parse(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("Error: {e}\n\n{USAGE}");
            return ExitCode::from(1);
        }
    };
    if options.version {
        println!("beakgraph - Version : {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if options.help || args.is_empty() {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if !options.rdf_array && (options.arrays || options.arrays_only || options.seqindex) {
        eprintln!(
            "Error: -arrays, -arrays-only and -seqindex need RDF-array sequences, and rdf-array is off (the default): add -rdfarray true."
        );
        return ExitCode::from(1);
    }
    beakgraph::rdf::allow_remote_contexts(options.json_ld_remote);
    let code = if let Some(path) = &options.endpoint {
        run_endpoint(&options, path)
    } else if let Some(path) = &options.verify {
        run_verify(path, options.deep)
    } else if let Some(format) = &options.export {
        run_export(&options, format)
    } else if let Some(query) = &options.query {
        run_query(&options, query)
    } else {
        run_convert(&options)
    };
    ExitCode::from(code)
}

/// What `-memoryMB` allows a query, in bytes; 0 for no limit.
fn memory_bytes(options: &Options, unless_given: u64) -> Result<u64, String> {
    let megabytes = match &options.memory_mb {
        None => unless_given,
        Some(given) => given.trim().parse().map_err(|_| format!("-memoryMB must be a number of megabytes (got {given})"))?,
    };
    megabytes.checked_mul(1 << 20).ok_or_else(|| format!("-memoryMB is too large (got {megabytes})"))
}

fn run_endpoint(options: &Options, path: &Path) -> u8 {
    if !path.exists() {
        eprintln!("Error: -endpoint does not exist: {}", path.display());
        return 1;
    }
    let mut config = beakgraph::endpoint::Config::new(path);
    config.rdf_array = options.rdf_array;
    if let Some(port) = &options.port {
        match port.trim().parse::<u16>() {
            Ok(p) => config.port = p,
            Err(_) => {
                eprintln!("Error: -port must be between 0 and 65535 (got {port})");
                return 1;
            }
        }
    }
    if let Some(timeout) = &options.timeout {
        match timeout.trim().parse::<u64>() {
            Ok(t) => config.timeout = std::time::Duration::from_secs(t),
            Err(_) => {
                eprintln!("Error: -timeout must be a number of seconds (got {timeout})");
                return 1;
            }
        }
    }
    match memory_bytes(options, MEMORY_MB) {
        Ok(bytes) => config.memory_bytes = bytes,
        Err(e) => {
            eprintln!("Error: {e}");
            return 1;
        }
    }
    match beakgraph::endpoint::public_base(options.base.as_deref()) {
        Ok(base) => config.base = base,
        Err(e) => {
            eprintln!("Error: {e}");
            return 1;
        }
    }
    let directory = path.is_dir() && !is_zarr_store(path);
    let endpoint = match beakgraph::endpoint::Endpoint::start(config.clone()) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Error: cannot serve {}: {e}", path.display());
            return 2;
        }
    };
    let port = endpoint.addr().port();
    if directory {
        eprintln!("Directory mode (LWS): {}", path.display());
    } else {
        eprintln!("Single-store mode: {}", path.display());
    }
    eprintln!("SPARQL: http://localhost:{port}/rdf/query");
    eprintln!("LWS: http://localhost:{port}/");
    match &config.base {
        Some(b) => eprintln!("Public base URL (from -base): {b}"),
        None => eprintln!("Public base URL: derived from each request (Forwarded/X-Forwarded-* honoured; -base overrides)"),
    }
    println!("Press Ctrl+C to stop the server...");
    endpoint.wait();
    0
}

fn run_verify(root: &Path, deep: bool) -> u8 {
    if !root.exists() {
        println!("Error: -verify path does not exist: {}", root.display());
        return 1;
    }
    let stores = match find_stores(root) {
        Ok(s) => s,
        Err(e) => {
            println!("Error scanning {}: {e}", root.display());
            return 1;
        }
    };
    if stores.is_empty() {
        println!("No BeakGraph (.h5/.hdf5/.zarr/.zarr.zip) stores found under {}", root.display());
        return 1;
    }
    let mut failed = 0;
    for store in &stores {
        let verdict = verify(store, deep);
        let version = verdict.format_version.map(|v| format!("  (format v{v})")).unwrap_or_default();
        if verdict.ok() {
            println!("OK    {}{version}", store.display());
        } else {
            failed += 1;
            println!("FAIL  {}{version}", store.display());
            for problem in &verdict.problems {
                println!("      - {problem}");
            }
        }
    }
    println!("Verified {} file(s){}: {} OK, {failed} FAILED", stores.len(), if deep { " (deep)" } else { "" }, stores.len() - failed);
    if failed > 0 { 2 } else { 0 }
}

fn run_query(options: &Options, query: &OsStr) -> u8 {
    let Some(src) = &options.src else {
        eprintln!("Error: -query needs -src <store>");
        return 1;
    };
    let format = match options.results.as_deref().unwrap_or("TSV") {
        "JSON" => QueryResultsFormat::Json,
        "XML" => QueryResultsFormat::Xml,
        "CSV" => QueryResultsFormat::Csv,
        "TSV" => QueryResultsFormat::Tsv,
        other => {
            eprintln!("Error: -results {other}: JSON, XML, CSV or TSV");
            return 1;
        }
    };
    let limit = match options.timeout.as_deref().map(|t| t.trim().parse::<u64>()) {
        None | Some(Ok(0)) => None,
        Some(Ok(t)) => Some(std::time::Duration::from_secs(t)),
        Some(Err(_)) => {
            eprintln!("Error: -timeout must be a number of seconds (got {})", options.timeout.as_deref().unwrap_or(""));
            return 1;
        }
    };
    let memory = match memory_bytes(options, 0) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("Error: {e}");
            return 1;
        }
    };
    if let Some(dest) = &options.dest
        && remote_url(src).is_none()
        && is_within(dest, src)
    {
        eprintln!("Error: -dest {} is the store the query reads", dest.display());
        return 1;
    }
    // A value that names a file is the file's text.
    let text = match std::fs::read_to_string(query) {
        Ok(text) => text,
        Err(e) => match query.to_str() {
            Some(text) if !Path::new(query).is_file() => text.to_owned(),
            _ => {
                eprintln!("Error reading the query {}: {e}", query.to_string_lossy());
                return 1;
            }
        },
    };
    let mut switch = beakgraph::sparql::Cancellation::new();
    if memory > 0 {
        switch = switch.with_memory(memory);
    }
    let result = (|| -> beakgraph::Result<u64> {
        let mut bg = BeakGraph::open(src)?;
        if options.base.is_some() {
            bg.set_base(options.base.as_deref())?;
        }
        bg.set_rdf_array(options.rdf_array);
        bg.set_query_stack(STACK);
        let mut query_options = {
            let mut o = beakgraph::sparql::QueryOptions::default();
            o.plain = options.plain;
            o
        };
        if limit.is_some() || memory > 0 {
            query_options.cancellation = Some(switch.clone());
        }
        if let Some(limit) = limit {
            let switch = switch.clone();
            std::thread::spawn(move || {
                std::thread::sleep(limit);
                switch.cancel();
            });
        }
        if options.explain {
            let started = std::time::Instant::now();
            let plan = bg.explain(&bg.parse_query(&text)?, &query_options)?;
            eprintln!("{plan}\n{:?} in all", started.elapsed());
            return Ok(0);
        }
        // Written within the call, so that an answer split among workers is written as their rows come.
        let query = bg.parse_query(&text)?;
        bg.evaluate_then(&query, &query_options, Some(format), |answer| {
            let answer = answer?;
            match &options.dest {
                Some(dest) => write_whole(dest, |file| answer.write(format, file)),
                None => answer.write(format, std::io::BufWriter::new(std::io::stdout().lock())),
            }
        })
    })();
    match result {
        Ok(_) => 0,
        Err(e) => {
            if switch.is_over_memory() {
                eprintln!("Query failed on {}: it held more than {} MB of memory (-memoryMB)", shown(src), memory >> 20);
            } else {
                eprintln!("Query failed on {}: {e}", shown(src));
            }
            2
        }
    }
}

/// Whether `path` is there and is `root`, or in the directory that is; links followed.
fn is_within(path: &Path, root: &Path) -> bool {
    matches!((std::fs::canonicalize(path), std::fs::canonicalize(root)), (Ok(path), Ok(root)) if path.starts_with(&root))
}

/// Writes the file `dest` with `write`: beside it, and moved into its place
/// once it is whole, so that a write that fails leaves the file that was
/// there. A link is written through to its file, and what is no file - a
/// device, a pipe - is written where it is.
fn write_whole<T>(dest: &Path, write: impl FnOnce(&mut dyn Write) -> beakgraph::Result<T>) -> beakgraph::Result<T> {
    let to_file = |file: std::fs::File| -> beakgraph::Result<T> {
        let mut file = std::io::BufWriter::with_capacity(1 << 20, file);
        let written = write(&mut file)?;
        file.flush()?;
        Ok(written)
    };
    let there = std::fs::metadata(dest).ok();
    if there.as_ref().is_some_and(|m| !m.is_file()) {
        return to_file(std::fs::File::create(dest)?);
    }
    let dest = if there.is_some() { std::fs::canonicalize(dest)? } else { dest.to_owned() };
    if there.is_some() {
        // A file that may not be written is not to be replaced either.
        std::fs::OpenOptions::new().write(true).open(&dest)?;
    }
    let mut tmp = dest.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let file = std::fs::File::create(&tmp).map_err(|e| std::io::Error::new(e.kind(), format!("cannot write {}: {e}", tmp.display())))?;
    let written = to_file(file).and_then(|written| {
        if let Some(there) = &there {
            // As it could be read before.
            let _ = std::fs::set_permissions(&tmp, there.permissions());
        }
        std::fs::rename(&tmp, &dest)?;
        Ok(written)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// `path` as a run compares the names of the files it writes: Windows has
/// one file for a name in either case.
fn as_written(path: &Path) -> PathBuf {
    if cfg!(windows) { path.to_string_lossy().to_lowercase().into() } else { path.to_owned() }
}

/// A store's path without the suffix that says its container: where an export of it is written.
fn store_stem(store: &Path) -> PathBuf {
    if let Some(url) = remote_url(store) {
        // A store read over HTTP is exported here, under the last segment of its path.
        let path = url.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
        let name = path.rsplit('/').next().unwrap_or("store");
        return store_stem(Path::new(name));
    }
    let Some(name) = store.file_name().and_then(OsStr::to_str) else {
        // A name that is not Unicode text is cut as a path.
        let suffixed = |path: &Path, by: &[&str]| path.extension().is_some_and(|e| by.iter().any(|by| e.eq_ignore_ascii_case(by)));
        let zipped = suffixed(store, &["zip"]) && suffixed(&store.with_extension(""), &["zarr"]);
        return match suffixed(store, &["zarr", "hdf5", "h5"]) {
            _ if zipped => store.with_extension("").with_extension(""),
            true => store.with_extension(""),
            false => store.to_owned(),
        };
    };
    let lower = name.to_ascii_lowercase();
    let cut = [".zarr.zip", ".zarr", ".hdf5", ".h5"].iter().find(|s| lower.ends_with(**s)).map_or(name.len(), |s| name.len() - s.len());
    store.with_file_name(&name[..cut])
}

/// The URL a `-src` names, when it names one.
fn remote_url(path: &Path) -> Option<&str> {
    path.to_str().filter(|p| beakgraph::remote::is_url(p))
}

/// A store's path or URL for a message: a URL without its user and password.
fn shown(store: &Path) -> String {
    let url = remote_url(store).and_then(beakgraph::remote::http::Url::parse);
    url.map_or_else(|| store.display().to_string(), |url| url.as_string())
}

fn run_export(options: &Options, format: &str) -> u8 {
    let Some(src) = &options.src else {
        eprintln!("Error: -export needs -src <store or directory>");
        return 1;
    };
    let format = if format == "JSONLD" { "JSON-LD" } else { format };
    if !matches!(format, "NT" | "NQ" | "TTL" | "TRIG" | "JSON-LD") {
        eprintln!("Error: Parameter -export must be NT, NQ, JSON-LD, TTL, or TRIG; found \"{format}\"");
        return 1;
    }
    let stores = match if remote_url(src).is_some() { Ok(vec![src.clone()]) } else { find_stores(src) } {
        Ok(s) if !s.is_empty() => s,
        Ok(_) => {
            eprintln!("Error: no BeakGraph stores found under {}", src.display());
            return 1;
        }
        Err(e) => {
            eprintln!("Error scanning {}: {e}", src.display());
            return 1;
        }
    };
    let mut failed = 0;
    let mut tally = Tally { rdf: stores.len() as u64, ..Tally::default() };
    let mut taken: HashSet<PathBuf> = HashSet::new();
    for store in &stores {
        let result = (|| -> beakgraph::Result<PathBuf> {
            let bg = BeakGraph::open(store)?;
            // Triples become quads when the store holds named graphs of its own.
            let jsonld = format == "JSON-LD";
            let turtle = matches!(format, "TTL" | "TRIG");
            let quads = matches!(format, "NQ" | "TRIG") || (!jsonld && has_named_graphs(&bg)?);
            let mut out = store_stem(store).into_os_string();
            out.push(match (jsonld, turtle, quads) {
                (true, _, _) => ".jsonld",
                (false, false, false) => ".nt",
                (false, false, true) => ".nq",
                (false, true, false) => ".ttl",
                (false, true, true) => ".trig",
            });
            if options.compress {
                out.push(".gz");
            }
            let out = PathBuf::from(out);
            if !taken.insert(as_written(&out)) {
                // a.h5 and a.zarr name one file: the first in path order is exported.
                return Err(beakgraph::Error::invalid(format!("{} is already written from another store", out.display())));
            }
            if out.is_file() {
                // A dump of before, or the source the store was made of: said while it is still there.
                eprintln!("Warning: {} exists and is replaced by the export of {}", out.display(), shown(store));
            }
            // A store read over HTTP resolves against its URL unless -base says otherwise.
            let base = options.base.as_deref().or(bg.base());
            let write = |w: &mut dyn Write| {
                if jsonld {
                    write_jsonld(&bg, w, base)
                } else if turtle {
                    write_turtle(&bg, w, quads, base)
                } else {
                    write_lines(&bg, w, quads, base)
                }
            };
            let exported = write_whole(&out, |file| -> beakgraph::Result<Exported> {
                if options.compress {
                    let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
                    let exported = write(&mut gz)?;
                    gz.finish()?;
                    Ok(exported)
                } else {
                    write(file)
                }
            })?;
            if exported.relative_iris {
                eprintln!(
                    "Warning: {} holds document-relative IRIs; without -base they are written as stored and will resolve against the exported file's own location",
                    shown(store)
                );
            }
            Ok(out)
        })();
        match result {
            Ok(out) => eprintln!("Exported {} -> {}", shown(store), out.display()),
            Err(e) => {
                failed += 1;
                eprintln!("Failed to export {}: {e}", shown(store));
            }
        }
    }
    if options.status {
        tally.failed = failed;
        tally.print();
    }
    if failed > 0 { 2 } else { 0 }
}

/// Which container the stores this run names itself are written in.
fn named_container(options: &Options) -> Container {
    if options.zip {
        Container::ZarrZip
    } else if options.zarr {
        Container::Zarr
    } else {
        Container::Hdf5
    }
}

/// The container a destination's own name asks for, if it asks for one.
fn container_of_name(dest: &Path) -> Option<Container> {
    let name = dest.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".zip") {
        Some(Container::ZarrZip)
    } else if name.ends_with(".zarr") {
        Some(Container::Zarr)
    } else if name.ends_with(".h5") || name.ends_with(".hdf5") {
        Some(Container::Hdf5)
    } else {
        None
    }
}

/// The reference's end-of-run counters (`FileCounter`), printed with `-status`.
#[derive(Default)]
struct Tally {
    directories: u64,
    rdf: u64,
    other: u64,
    zero: u64,
    unreadable: u64,
    skipped: u64,
    failed: u64,
}

impl Tally {
    /// What a single source counts as.
    fn of_file(path: &Path) -> Tally {
        let empty = std::fs::metadata(path).is_ok_and(|m| m.len() == 0);
        Tally { rdf: u64::from(!empty), zero: u64::from(empty), ..Tally::default() }
    }

    /// As the reference prints it, a blank line after.
    fn print(&self) {
        let successful = self.rdf as i64 - self.failed as i64 - self.skipped as i64;
        let rule = "================================";
        println!(
            "{rule}\nDirectories            : {}\nRDF files              : {}\nOther files            : {}\n{rule}\n\
             Zero Length files      : {}\nUnreadable (skipped)   : {}\nSkipped (existing)     : {}\n\
             Failed Conversions     : {}\nSuccessful Conversions : {successful}\n{rule}\n",
            self.directories, self.rdf, self.other, self.zero, self.unreadable, self.skipped, self.failed
        );
    }
}

/// The sources under `root`, in path order, counted as the reference counts
/// them: a directory that cannot be read, or that leads back to one it is
/// in, is passed over and counted unreadable.
fn find_sources(root: &Path, tally: &mut Tally) -> std::io::Result<Vec<PathBuf>> {
    fn walk(dir: &Path, ancestors: &mut Vec<PathBuf>, out: &mut Vec<PathBuf>, tally: &mut Tally) -> std::io::Result<()> {
        let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
        if ancestors.contains(&real) {
            eprintln!("Skipping {}: it links back to its ancestor {}", dir.display(), real.display());
            tally.unreadable += 1;
            return Ok(());
        }
        let read = match std::fs::read_dir(dir) {
            Ok(read) => read,
            Err(e) if !ancestors.is_empty() => {
                eprintln!("Skipping unreadable {}: {e}", dir.display());
                tally.unreadable += 1;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        tally.directories += 1;
        ancestors.push(real);
        let mut entries: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if !is_zarr_store(&path) {
                    walk(&path, ancestors, out, tally)?;
                }
                continue;
            }
            let supported = Syntax::of(&path).is_some();
            match std::fs::metadata(&path) {
                Ok(m) if m.len() == 0 => tally.zero += 1,
                Ok(_) if supported => tally.rdf += 1,
                Ok(_) => tally.other += 1,
                Err(e) => {
                    eprintln!("Skipping unreadable {}: {e}", path.display());
                    tally.unreadable += 1;
                    continue;
                }
            }
            if supported {
                out.push(path);
            }
        }
        ancestors.pop();
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, &mut Vec::new(), &mut out, tally)?;
    Ok(out)
}

/// A source's name without its last extension, as the reference names the
/// store it makes of it: `a.ttl` is `a`, and `a.ttl.gz` is `a.ttl`.
fn source_stem(source: &Path) -> &OsStr {
    match source.file_name().and_then(OsStr::to_str) {
        Some(name) => name[..name.rfind('.').unwrap_or(name.len())].as_ref(),
        // One that is not Unicode text keeps its bytes.
        None => source.file_stem().unwrap_or_default(),
    }
}

/// The name of the store in the container `named` made of `source`.
fn store_name(source: &Path, named: Container) -> OsString {
    let mut name = source_stem(source).to_owned();
    name.push(named.suffix());
    name
}

fn exists_as_store(dest: &Path) -> bool {
    is_zarr_store(dest) || std::fs::metadata(dest).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// The disk engine's budget, when the options choose it: `-method 1`, 4 or
/// 5, or `-huge` without a method; the reference's defaults for the method.
fn disk_options(options: &Options) -> Option<DiskOptions> {
    let method = options.method.unwrap_or(if options.huge { 1 } else { 0 });
    if !matches!(method, 1 | 4 | 5) {
        return None;
    }
    let first = method == 1;
    let defaults = DiskOptions::default();
    Some({
        let mut o = DiskOptions::default();
        o.workdir = options.workdir.clone();
        o.spill_bytes = options.spill_mb.map_or(defaults.spill_bytes, |mb| mb << 20);
        o.term_batch = options.term_batch.unwrap_or(if first { 262_144 } else { defaults.term_batch });
        o.id_batch = options.id_batch.unwrap_or(if first { 2 << 20 } else { defaults.id_batch });
        o.fan_in = options.fan_in.unwrap_or(if first { 64 } else { defaults.fan_in }).max(2);
        o
    })
}

/// `-arrays` (or `-arrays-only`, which implies it) and its settings, or `None` without either.
fn array_options(options: &Options) -> Result<Option<ArrayOptions>, String> {
    if !options.arrays && !options.arrays_only {
        return Ok(None);
    }
    let int = |name: &str, v: &Option<String>, default: u64| -> Result<u64, String> {
        match v {
            None => Ok(default),
            Some(v) => match v.trim().parse::<i32>() {
                Ok(n) if n >= 1 => Ok(n as u64),
                Ok(_) => Err("-arrays-min-rows and -arrays-min must be at least 1".into()),
                Err(_) => Err(format!("Parameter {name} must be a whole number; found \"{v}\"")),
            },
        }
    };
    let unit = options.arrays_time_unit.as_deref().unwrap_or("us");
    let time_unit = TimeUnit::of(unit).ok_or_else(|| format!("-arrays-time-unit is s, ms, us or ns, not '{unit}'"))?;
    Ok(Some({
        let mut o = ArrayOptions::default();
        o.min_rows = int("-arrays-min-rows", &options.arrays_min_rows, 16)?;
        o.min_leaves = int("-arrays-min", &options.arrays_min, 2)?;
        o.compress = options.arrays_compress;
        o.time_unit = time_unit;
        o.only = options.arrays_only;
        o
    }))
}

/// What to say of a store that builds before format v9 refuse.
fn newer(done: &Converted) -> &'static str {
    if done.format_version >= beakgraph::TIMELINE_FORMAT_VERSION {
        "\n  It is format v9, which older builds refuse: no version before can order its dates or times of several timezones"
    } else {
        ""
    }
}

fn run_convert(options: &Options) -> u8 {
    let arrays = match array_options(options) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Error: {e}");
            return 1;
        }
    };
    let build = {
        let mut o = BuildOptions::default();
        o.rdf_array = options.rdf_array;
        o.sequence_index = options.seqindex;
        o.void = if options.void {
            Some(VoidMode::Exact)
        } else if options.voidsketch {
            Some(VoidMode::Sketch)
        } else {
            None
        };
        o.void_base = options.voidbase.clone().filter(|b| !b.trim().is_empty());
        o.threads = options.cores;
        o.disk = disk_options(options);
        o.spatial = options.spatial;
        o.features = options.features;
        o.arrays = arrays;
        o.zstd_level = options.zstd_level;
        o
    };
    if options.features && !options.spatial {
        eprintln!("Error: -features needs -spatial\n\n{USAGE}");
        return 1;
    }
    let (Some(src), Some(dest)) = (&options.src, &options.dest) else {
        eprintln!("Error: converting needs both -src and -dest\n\n{USAGE}");
        return 1;
    };
    if !src.exists() {
        eprintln!("Error: -src path does not exist: {}", src.display());
        return 1;
    }
    let named = named_container(options);

    if options.merge {
        // One store from everything under -src. A destination without a store's
        // suffix is a directory that receives "merged".
        let mut tally = Tally::default();
        let sources = if src.is_dir() {
            match find_sources(src, &mut tally) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Error scanning {}: {e}", src.display());
                    return 1;
                }
            }
        } else {
            tally = Tally::of_file(src);
            vec![src.clone()]
        };
        let (target, container) = match container_of_name(dest).filter(|_| !dest.is_dir() || is_zarr_store(dest)) {
            Some(c) => (dest.clone(), c),
            None => (dest.join(format!("merged{}", named.suffix())), named),
        };
        if let Some(source) = sources.iter().find(|source| is_within(&target, source)) {
            eprintln!("Error: -dest {} is one of the sources, {}", target.display(), source.display());
            return 1;
        }
        let refs: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
        let root = src.is_dir().then_some(src.as_path());
        let code = match convert_with(&refs, root, &target, Some(container), &build) {
            Ok(done) => {
                eprintln!("Merged {} source(s), {} quads -> {}{}", sources.len(), done.source_quads, target.display(), newer(&done));
                0
            }
            Err(e) => {
                eprintln!("Failed to merge into {}: {e}", target.display());
                tally.failed += 1;
                2
            }
        };
        if options.status {
            tally.print();
        }
        return code;
    }

    // Per-file mode: one store a source.
    let mut tally = if src.is_file() { Tally::of_file(src) } else { Tally::default() };
    let jobs: Vec<(PathBuf, PathBuf, Container)> = if src.is_file() {
        if dest.is_dir() && !is_zarr_store(dest) {
            vec![(src.clone(), dest.join(store_name(src, named)), named)]
        } else {
            vec![(src.clone(), dest.clone(), container_of_name(dest).unwrap_or(named))]
        }
    } else {
        let sources = match find_sources(src, &mut tally) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Error scanning {}: {e}", src.display());
                return 1;
            }
        };
        sources
            .into_iter()
            .map(|source| {
                let relative = source.strip_prefix(src).unwrap_or(&source).to_owned();
                let target = dest.join(relative).with_file_name(store_name(&source, named));
                (source, target, named)
            })
            .collect()
    };
    if jobs.is_empty() {
        eprintln!("No RDF sources found under {}", src.display());
        return 1;
    }
    let (mut converted, mut skipped, mut empty, mut failed) = (0, 0, 0, 0);
    let mut taken: HashSet<PathBuf> = HashSet::new();
    let mut runnable: Vec<(PathBuf, PathBuf, Container)> = Vec::new();
    for (source, target, container) in jobs {
        if !taken.insert(as_written(&target)) {
            // a.ttl and a.nt name one store: the first in path order is converted.
            eprintln!("Failed to convert {}: {} is already written from another source", source.display(), target.display());
            failed += 1;
            continue;
        }
        // An empty file is no document: the reference passes over it without a word.
        if std::fs::metadata(&source).is_ok_and(|m| m.len() == 0) {
            eprintln!("Skipped (empty): {}", source.display());
            empty += 1;
            continue;
        }
        if is_within(&target, &source) {
            // Not with -force either: the store would take the place of what it is made of.
            eprintln!("Failed to convert {}: the destination is the source itself", source.display());
            failed += 1;
            continue;
        }
        if !options.force && exists_as_store(&target) {
            eprintln!("Skipped (existing): {} (use -force to rebuild it)", target.display());
            skipped += 1;
            continue;
        }
        runnable.push((source, target, container));
    }
    // `-threads` conversions at once, each reported as it ends (numbered, with -status).
    let total = runnable.len();
    let next = std::sync::Mutex::new(runnable.into_iter());
    let done_ok = std::sync::atomic::AtomicUsize::new(0);
    let done_failed = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..options.threads.max(1) {
            scope.spawn(|| {
                loop {
                    let job = next.lock().unwrap_or_else(|e| e.into_inner()).next();
                    let Some((source, target, container)) = job else { break };
                    let result = convert_with(&[&source], None, &target, Some(container), &build);
                    let ended = |counter: &std::sync::atomic::AtomicUsize| {
                        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let n = done_ok.load(std::sync::atomic::Ordering::Relaxed) + done_failed.load(std::sync::atomic::Ordering::Relaxed);
                        if options.status { format!("[{n}/{total}] ") } else { String::new() }
                    };
                    match result {
                        Ok(done) => {
                            let at = ended(&done_ok);
                            let (from, to) = (source.display(), target.display());
                            eprintln!("{at}Converted {from} ({} quads) -> {to}{}", done.source_quads, newer(&done));
                        }
                        Err(e) => {
                            let at = ended(&done_failed);
                            eprintln!("{at}Failed to convert {}: {e}", source.display());
                        }
                    }
                }
            });
        }
    });
    converted += done_ok.into_inner();
    failed += done_failed.into_inner();
    eprintln!("Converted: {converted}   Skipped (existing): {skipped}   Skipped (empty): {empty}   Failed: {failed}");
    if options.status {
        (tally.skipped, tally.failed) = (skipped as u64, failed as u64);
        tally.print();
    }
    if failed > 0 { 2 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &str) -> Result<Options, String> {
        parse(&args.split_whitespace().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn rdf_array_is_off_unless_it_is_turned_on() {
        for (args, on) in [
            ("-src a.ttl -dest a.h5", false),
            ("-rdfarray false -src a.ttl -dest a.h5", false),
            ("-src a.ttl -dest a.h5 -rdfarray true", true),
            ("-rdfarray TRUE", true),
            // The last one counts, as with any option given twice.
            ("-rdfarray true -rdfarray false", false),
        ] {
            assert_eq!(parsed(args).map(|o| o.rdf_array), Ok(on), "{args}");
        }
    }

    #[test]
    fn the_zstd_level_is_one_of_zstds() {
        assert_eq!(parsed("-src a.ttl -dest a.h5").map(|o| o.zstd_level), Ok(None));
        for (args, level) in [("-zstd-level 1", 1), ("-zstd-level 19", 19), ("-zstd-level 22", 22)] {
            assert_eq!(parsed(args).map(|o| o.zstd_level), Ok(Some(level)), "{args}");
        }
        assert_eq!(parsed("-zstd-level").err().as_deref(), Some("-zstd-level needs a value"));
        for args in ["-zstd-level 0", "-zstd-level 23", "-zstd-level -1", "-zstd-level fast"] {
            let e = parsed(args).err().unwrap_or_else(|| panic!("{args} was taken"));
            assert!(e.starts_with("Parameter -zstd-level must be a whole number from 1 to 22"), "{args}: {e}");
        }
    }

    #[test]
    fn rdf_array_takes_true_or_false_and_nothing_else() {
        assert_eq!(parsed("-rdfarray").err().as_deref(), Some("-rdfarray needs a value"));
        for args in ["-rdfarray yes", "-rdfarray 1", "-rdfarray -arrays"] {
            let e = parsed(args).err().unwrap_or_else(|| panic!("{args} was taken"));
            assert!(e.starts_with("Parameter -rdfarray must be true or false"), "{args}: {e}");
        }
    }
}
