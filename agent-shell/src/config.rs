//! Pen configuration: embedded defaults, a global override file, and a
//! per-project override file. All three parse through the same loader
//! and merge in that order (scalars override, binds/tmpfs merge by dest,
//! env merges by key). Missing files are empty layers; a present but
//! invalid file fails closed — the pen does not start.
//!
//! Locations:
//! * embedded defaults (this module)
//! * $XDG_CONFIG_HOME/stewart/config.toml (fallback ~/.config/...)
//! * $XDG_CONFIG_HOME/stewart/projects/<sha256 of canonical project>.toml
//!
//! Config files live outside the project on purpose: the project is
//! mounted read-write in the pen, so a config inside it would be
//! editable by the agent between invocations. These files are readable
//! in the pen (host is read-only) but only writable from the host.
//! Policy is fully overridable; the shim/socket/project injection in
//! pen.rs is not part of the merge.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const DEFAULT_CONFIG: &str = r#"root_bind = true
dev = true
fuse_masks = true
tmpfs = ["/tmp", "/run"]

[unshare]
user = true
pid = true
ipc = true
uts = true
cgroup = true
net = true
"#;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawConfig {
    #[serde(default)]
    pub unshare: UnshareRaw,
    pub root_bind: Option<bool>,
    pub dev: Option<bool>,
    pub fuse_masks: Option<bool>,
    pub hostname: Option<String>,
    #[serde(default)]
    pub tmpfs: Vec<String>,
    #[serde(default)]
    pub bind: Vec<BindRaw>,
    #[serde(default)]
    pub env: EnvRaw,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnshareRaw {
    pub user: Option<bool>,
    pub pid: Option<bool>,
    pub ipc: Option<bool>,
    pub uts: Option<bool>,
    pub cgroup: Option<bool>,
    pub net: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindRaw {
    pub source: String,
    pub dest: String,
    #[serde(default)]
    pub mode: BindMode,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BindMode {
    #[default]
    Ro,
    Rw,
    RoTry,
    RwTry,
}

impl BindMode {
    pub fn flag(self) -> &'static str {
        match self {
            BindMode::Ro => "--ro-bind",
            BindMode::Rw => "--bind",
            BindMode::RoTry => "--ro-bind-try",
            BindMode::RwTry => "--bind-try",
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvRaw {
    #[serde(default)]
    pub set: BTreeMap<String, String>,
    #[serde(default)]
    pub unset: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub unshare: Unshare,
    pub root_bind: bool,
    pub dev: bool,
    pub fuse_masks: bool,
    pub hostname: Option<String>,
    pub tmpfs: Vec<String>,
    pub binds: Vec<Bind>,
    pub env_set: BTreeMap<String, String>,
    pub env_unset: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unshare {
    pub user: bool,
    pub pid: bool,
    pub ipc: bool,
    pub uts: bool,
    pub cgroup: bool,
    pub net: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bind {
    pub source: String,
    pub dest: String,
    pub mode: BindMode,
}

/// Load and merge all layers for `project` (already canonicalized).
/// Env-driven config dir: absolute $XDG_CONFIG_HOME, else $HOME/.config.
pub fn load(project: &Path) -> Result<ResolvedConfig, String> {
    load_with_dir(project, None)
}

pub fn load_with_dir(project: &Path, config_dir_override: Option<PathBuf>) -> Result<ResolvedConfig, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let config_dir = match config_dir_override {
        Some(d) => Some(d),
        None => {
            let xdg = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_absolute());
            if let Some(x) = xdg {
                Some(x)
            } else {
                home.as_ref().map(|h| h.join(".config"))
            }
        }
    };
    let mut merged = parse_config(DEFAULT_CONFIG, "embedded default", home.as_deref())?;
    if let Some(dir) = &config_dir {
        let global = dir.join("stewart").join("config.toml");
        if let Some(raw) = read_layer(&global, home.as_deref())? {
            merged = merge_raw(merged, raw);
        }
        let project_file = dir
            .join("stewart")
            .join("projects")
            .join(format!("{}.toml", project_hash(project)));
        if let Some(raw) = read_layer(&project_file, home.as_deref())? {
            merged = merge_raw(merged, raw);
        }
    }
    resolve(merged)
}

fn read_layer(path: &Path, home: Option<&Path>) -> Result<Option<RawConfig>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(parse_config(&text, &path.display().to_string(), home)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("agent-shell: cannot read config {}: {e}", path.display())),
    }
}

fn project_hash(project: &Path) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(project.to_string_lossy().as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse_config(text: &str, label: &str, home: Option<&Path>) -> Result<RawConfig, String> {
    let mut raw: RawConfig = toml::from_str(text)
        .map_err(|e| format!("agent-shell: invalid config {label}: {e}"))?;
    for dest in &mut raw.tmpfs {
        *dest = expand_tilde(dest, home, label)?;
        if !Path::new(dest).is_absolute() {
            return Err(format!("agent-shell: invalid config {label}: tmpfs dest must be absolute: {dest}"));
        }
        validate_tmpfs_dest(dest, label)?;
    }
    for bind in &mut raw.bind {
        bind.source = expand_tilde(&bind.source, home, label)?;
        bind.dest = expand_tilde(&bind.dest, home, label)?;
        if !Path::new(&bind.source).is_absolute() {
            return Err(format!("agent-shell: invalid config {label}: bind source must be absolute: {}", bind.source));
        }
        if !Path::new(&bind.dest).is_absolute() {
            return Err(format!("agent-shell: invalid config {label}: bind dest must be absolute: {}", bind.dest));
        }
        validate_bind_dest(&bind.dest, label)?;
    }
    for key in raw.env.set.keys().chain(raw.env.unset.iter()) {
        validate_env_key(key, label)?;
    }
    Ok(raw)
}

fn expand_tilde(path: &str, home: Option<&Path>, label: &str) -> Result<String, String> {
    if path == "~" {
        return home
            .map(|h| h.to_string_lossy().into_owned())
            .ok_or_else(|| format!("agent-shell: invalid config {label}: ~ used but HOME is not set"));
    }
    if let Some(rest) = path.strip_prefix("~/") {
        let h = home.ok_or_else(|| format!("agent-shell: invalid config {label}: ~ used but HOME is not set"))?;
        return Ok(format!("{}/{}", h.to_string_lossy(), rest));
    }
    Ok(path.to_string())
}

fn under_or_equal(dest: &str, protected: &str) -> bool {
    dest == protected || dest.starts_with(&format!("{protected}/"))
}

fn validate_bind_dest(dest: &str, label: &str) -> Result<(), String> {
    // Exact: a bind over /tmp or /run would replace the fresh tmpfs.
    // Under-or-equal: a bind over the shim dir or socket path would
    // shadow the runtime injection (which lands after user binds).
    for p in ["/", "/tmp", "/run", "/dev"] {
        if dest == p {
            return Err(format!("agent-shell: invalid config {label}: bind dest {dest} is protected"));
        }
    }
    for p in ["/tmp/stewart-shims", "/run/stewart.sock"] {
        if under_or_equal(dest, p) {
            return Err(format!("agent-shell: invalid config {label}: bind dest {dest} is protected"));
        }
    }
    Ok(())
}

fn validate_tmpfs_dest(dest: &str, label: &str) -> Result<(), String> {
    // /tmp and /run are the defaults and stay allowed; a tmpfs over
    // them is replaced by the shim/socket injection afterwards.
    for p in ["/", "/dev"] {
        if dest == p {
            return Err(format!("agent-shell: invalid config {label}: tmpfs dest {dest} is protected"));
        }
    }
    for p in ["/tmp/stewart-shims", "/run/stewart.sock"] {
        if under_or_equal(dest, p) {
            return Err(format!("agent-shell: invalid config {label}: tmpfs dest {dest} is protected"));
        }
    }
    Ok(())
}

fn validate_env_key(key: &str, label: &str) -> Result<(), String> {
    if key.is_empty() || key.contains('=') || key.contains('\0') {
        return Err(format!("agent-shell: invalid config {label}: bad env key {key:?}"));
    }
    if key == "PATH" || key.starts_with("STEWART_") {
        return Err(format!("agent-shell: invalid config {label}: env key {key} is protected"));
    }
    Ok(())
}

fn merge_raw(mut base: RawConfig, over: RawConfig) -> RawConfig {
    if over.root_bind.is_some() {
        base.root_bind = over.root_bind;
    }
    if over.dev.is_some() {
        base.dev = over.dev;
    }
    if over.fuse_masks.is_some() {
        base.fuse_masks = over.fuse_masks;
    }
    if over.hostname.is_some() {
        base.hostname = over.hostname;
    }
    if over.unshare.user.is_some() {
        base.unshare.user = over.unshare.user;
    }
    if over.unshare.pid.is_some() {
        base.unshare.pid = over.unshare.pid;
    }
    if over.unshare.ipc.is_some() {
        base.unshare.ipc = over.unshare.ipc;
    }
    if over.unshare.uts.is_some() {
        base.unshare.uts = over.unshare.uts;
    }
    if over.unshare.cgroup.is_some() {
        base.unshare.cgroup = over.unshare.cgroup;
    }
    if over.unshare.net.is_some() {
        base.unshare.net = over.unshare.net;
    }
    for dest in over.tmpfs {
        if !base.tmpfs.contains(&dest) {
            base.tmpfs.push(dest);
        }
    }
    for bind in over.bind {
        if let Some(existing) = base.bind.iter_mut().find(|b| b.dest == bind.dest) {
            *existing = bind;
        } else {
            base.bind.push(bind);
        }
    }
    for (k, v) in over.env.set {
        base.env.set.insert(k, v);
    }
    for key in over.env.unset {
        if !base.env.unset.contains(&key) {
            base.env.unset.push(key);
        }
    }
    base
}

fn resolve(raw: RawConfig) -> Result<ResolvedConfig, String> {
    let unshare = Unshare {
        user: raw.unshare.user.unwrap_or(true),
        pid: raw.unshare.pid.unwrap_or(true),
        ipc: raw.unshare.ipc.unwrap_or(true),
        uts: raw.unshare.uts.unwrap_or(true),
        cgroup: raw.unshare.cgroup.unwrap_or(true),
        net: raw.unshare.net.unwrap_or(true),
    };
    if let Some(hostname) = &raw.hostname {
        if hostname.is_empty() {
            return Err("agent-shell: invalid config: hostname must not be empty".into());
        }
        if !unshare.uts {
            return Err("agent-shell: invalid config: hostname requires unshare.uts = true".into());
        }
    }
    for key in &raw.env.unset {
        if raw.env.set.contains_key(key) {
            return Err(format!("agent-shell: invalid config: env key {key} is both set and unset"));
        }
    }
    Ok(ResolvedConfig {
        unshare,
        root_bind: raw.root_bind.unwrap_or(true),
        dev: raw.dev.unwrap_or(true),
        fuse_masks: raw.fuse_masks.unwrap_or(true),
        hostname: raw.hostname,
        tmpfs: raw.tmpfs,
        binds: raw
            .bind
            .into_iter()
            .map(|b| Bind {
                source: b.source,
                dest: b.dest,
                mode: b.mode,
            })
            .collect(),
        env_set: raw.env.set,
        env_unset: raw.env.unset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn home() -> PathBuf {
        PathBuf::from("/home/testuser")
    }

    fn resolve_layers(layers: &[&str]) -> ResolvedConfig {
        let mut merged = parse_config(DEFAULT_CONFIG, "embedded", Some(&home())).unwrap();
        for text in layers {
            let raw = parse_config(text, "test", Some(&home())).unwrap();
            merged = merge_raw(merged, raw);
        }
        resolve(merged).unwrap()
    }

    #[test]
    fn defaults_are_all_unshared_with_fresh_tmp_and_run() {
        let c = resolve_layers(&[]);
        assert_eq!(
            c.unshare,
            Unshare { user: true, pid: true, ipc: true, uts: true, cgroup: true, net: true }
        );
        assert!(c.root_bind && c.dev && c.fuse_masks);
        assert_eq!(c.tmpfs, vec!["/tmp".to_string(), "/run".to_string()]);
        assert!(c.binds.is_empty());
        assert!(c.hostname.is_none());
    }

    #[test]
    fn scalar_override_and_bind_merge_by_dest() {
        let c = resolve_layers(&[
            "[unshare]\nnet = false\n[[bind]]\nsource = \"~/.cache\"\ndest = \"/home/testuser/.cache\"\nmode = \"rw\"\n[[bind]]\nsource = \"/data\"\ndest = \"/data\"\nmode = \"ro\"\n",
            "[[bind]]\nsource = \"/home/testuser/.cache\"\ndest = \"/home/testuser/.cache\"\nmode = \"ro\"\n",
        ]);
        assert!(!c.unshare.net);
        assert!(c.unshare.user);
        assert_eq!(c.binds.len(), 2);
        assert_eq!(c.binds[0].mode, BindMode::Ro);
        assert_eq!(c.binds[1].dest, "/data");
    }

    #[test]
    fn tilde_expands_and_relative_paths_rejected() {
        let raw = parse_config("tmpfs = [\"~/scratch\"]", "test", Some(&home())).unwrap();
        assert_eq!(raw.tmpfs, vec!["/home/testuser/scratch".to_string()]);
        assert!(parse_config("tmpfs = [\"relative\"]", "test", Some(&home())).is_err());
    }

    #[test]
    fn unknown_fields_and_bad_modes_rejected() {
        assert!(parse_config("bogus = true", "test", Some(&home())).is_err());
        assert!(parse_config("[[bind]]\nsource = \"/a\"\ndest = \"/b\"\nmode = \"sometimes\"\n", "test", Some(&home())).is_err());
    }

    #[test]
    fn protected_binds_and_env_rejected() {
        assert!(parse_config("[[bind]]\nsource = \"/x\"\ndest = \"/tmp\"\n", "test", Some(&home())).is_err());
        assert!(parse_config("[[bind]]\nsource = \"/x\"\ndest = \"/run/stewart.sock\"\n", "test", Some(&home())).is_err());
        assert!(parse_config("[env.set]\nPATH = \"/nope\"\n", "test", Some(&home())).is_err());
        assert!(parse_config("[env]\nunset = [\"STEWART_DEBUG_LOG\"]\n", "test", Some(&home())).is_err());
        // tmpfs /tmp stays allowed (it is the default).
        assert!(parse_config("tmpfs = [\"/tmp\"]", "test", Some(&home())).is_ok());
    }

    #[test]
    fn hostname_requires_uts_and_env_cannot_be_both_set_and_unset() {
        let merged = parse_config(DEFAULT_CONFIG, "embedded", Some(&home())).unwrap();
        let over = parse_config("hostname = \"box\"\n[unshare]\nuts = false\n", "test", Some(&home())).unwrap();
        assert!(resolve(merge_raw(merged, over)).is_err());
        let merged = parse_config(DEFAULT_CONFIG, "embedded", Some(&home())).unwrap();
        let over = parse_config("[env]\nunset = [\"FOO\"]\n[env.set]\nFOO = \"1\"\n", "test", Some(&home())).unwrap();
        assert!(resolve(merge_raw(merged, over)).is_err());
    }

    #[test]
    fn load_reads_global_and_project_layers_by_hash() {
        let base = std::env::temp_dir().join(format!(
            "stewart-config-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let project = base.join("proj");
        fs::create_dir_all(&project).unwrap();
        let stewart = base.join("stewart");
        fs::create_dir_all(stewart.join("projects")).unwrap();
        fs::write(stewart.join("config.toml"), "[unshare]\nnet = false\n").unwrap();
        fs::write(
            stewart.join("projects").join(format!("{}.toml", project_hash(&project))),
            "tmpfs = [\"/scratch\"]\n",
        )
        .unwrap();
        let c = load_with_dir(&project, Some(base.clone())).unwrap();
        assert!(!c.unshare.net);
        assert!(c.tmpfs.contains(&"/scratch".to_string()));
        assert!(c.tmpfs.contains(&"/tmp".to_string()));
        let _ = fs::remove_dir_all(&base);
    }
}
