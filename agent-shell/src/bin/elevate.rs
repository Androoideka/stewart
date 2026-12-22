//! The `native` / `sudo` / `sandbox` shim binary. Installed beside
//! `agent-shell`; the supervisor bind-mounts it into the pen under all
//! three names, and the tier is argv[0]'s basename. See `shim` in the
//! library.
fn main() -> std::process::ExitCode {
    agent_shell::shim::run()
}
