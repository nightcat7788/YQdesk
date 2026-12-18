//! The bench binary: parse the command line, hand the command over to the
//! library, map the result onto the process exit code. All logic lives in
//! the library (`yq_bench::run_command`).

use clap::Parser;

fn main() {
    let cli = yq_bench::Cli::parse();
    match yq_bench::run_command(cli.command) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("yq-bench: {error}");
            std::process::exit(2);
        }
    }
}
