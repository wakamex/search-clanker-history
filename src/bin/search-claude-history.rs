fn main() -> std::process::ExitCode {
    search_clanker_history::main(env!("CARGO_BIN_NAME"), Some("claude"))
}
