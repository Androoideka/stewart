//! Locate sibling binaries installed next to `agent-shell`.

use std::path::{Path, PathBuf};

/// The binary `name` beside `current_exe()`, falling back to a `PATH`
/// search. None if it is not found in either place.
pub fn sibling(name: &str) -> Option<PathBuf> {
    let next_to = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(name)))
        .filter(|p| p.is_file());
    if let Some(p) = next_to {
        return Some(p);
    }
    std::env::var("PATH").ok()?.split(':').find_map(|d| {
        let p = Path::new(d).join(name);
        p.is_file().then_some(p)
    })
}
