//! Copies a store from one container to another: `copy_store <source> <destination>`.
//! The destination's name says which container it is written in.

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: copy_store <source store> <destination: *.h5 | *.zarr | *.zarr.zip>");
        std::process::exit(1);
    }
    let source = beakgraph::container::Store::open(Path::new(&args[1])).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2)
    });
    if let Err(e) = beakgraph::container::copy_store(&source, Path::new(&args[2]), None) {
        eprintln!("{e}");
        std::process::exit(2);
    }
}
