use std::process::ExitCode;

fn main() -> ExitCode {
    sluice_engine::main(std::env::args().skip(1))
}
