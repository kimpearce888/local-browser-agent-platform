//! LBAP v5.0 `lbap` CLI binary — a thin shell over the library so tests
//! can exercise the exact same dispatch path with captured exit codes.

fn main() {
    std::process::exit(mcp_cli::main_entry());
}
