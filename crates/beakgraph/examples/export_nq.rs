//! Writes a store as N-Quads on standard output: `export_nq <store> [base]`.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: export_nq <store> [base IRI]");
        std::process::exit(1);
    }
    let run = || -> beakgraph::Result<()> {
        let bg = beakgraph::BeakGraph::open(&args[1])?;
        let out = std::io::BufWriter::new(std::io::stdout().lock());
        beakgraph::export::write_lines(&bg, out, true, args.get(2).map(String::as_str))?;
        Ok(())
    };
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(2);
    }
}
