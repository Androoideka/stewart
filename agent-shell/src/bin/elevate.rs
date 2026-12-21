//! The `host` / `sudo` / `sandbox` shim binary. Installed beside
//! `agent-shell` as three hardlinks (host, sudo, sandbox); the tier is
//! argv[0]'s basename. See `shim` in the library.
fn main() -> std::process::ExitCode {
    agent_shell::shim::run()
}
