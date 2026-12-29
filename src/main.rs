mod cli;
mod completions;
mod config;
mod engine;
mod runner;
mod scaffold;
mod scaffold_repo;
mod secrets;

fn main() {
    if let Err(err) = runner::run() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}
