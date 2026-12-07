//! The layers of the configuration: files, drop-ins and the runtime state,
//! and the TOML operations on them.

use super::*;

// ---------------------------------------------------------------------------
// Layering

#[derive(Debug, Clone)]
pub struct Paths {
    pub config: PathBuf,
    pub state: PathBuf,
    /// Drop-ins of other packages.
    pub vendor: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths { config: DEFAULT_CONFIG_PATH.into(), state: DEFAULT_STATE_PATH.into(), vendor: DEFAULT_VENDOR_DIR.into() }
    }
}

impl Paths {
    /// The administrator's drop-ins: `casebmc.d/` beside the config file.
    pub fn dropin_dir(&self) -> PathBuf {
        match self.config.parent() {
            Some(p) => p.join("casebmc.d"),
            None => PathBuf::from("casebmc.d"),
        }
    }
}

/// One file of the configuration, as read.
#[derive(Debug, Clone)]
pub struct Source {
    /// The file's path.
    pub name: String,
    pub value: Value,
}

/// The raw layers, kept so that runtime changes can be applied and saved.
#[derive(Debug, Clone)]
pub struct Layers {
    /// Every file below the runtime state, merged in order.
    pub file: Value,
    pub state: Value,
    /// The files of `file`, lowest first.
    pub sources: Vec<Source>,
}

/// At most this many drop-ins are read from each directory.
pub const MAX_DROPINS: usize = 64;

/// The `*.toml` files of a drop-in directory, by name (none if it is missing).
pub fn dropins(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {}", dir.display(), e)),
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            !n.starts_with('.') && n.ends_with(".toml")
        })
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    if files.len() > MAX_DROPINS {
        return Err(format!("{}: more than {} drop-ins", dir.display(), MAX_DROPINS));
    }
    Ok(files)
}

/// The configuration files in the order they apply: vendor drop-ins (less
/// those a site drop-in of the same name masks), the main file, site
/// drop-ins. The runtime state comes after them.
fn layer_files(paths: &Paths) -> Result<Vec<PathBuf>, String> {
    let site = dropins(&paths.dropin_dir())?;
    let mut files: Vec<PathBuf> =
        dropins(&paths.vendor)?.into_iter().filter(|v| !site.iter().any(|s| s.file_name() == v.file_name())).collect();
    files.push(paths.config.clone());
    files.extend(site);
    Ok(files)
}

/// Every leaf key set in a table (`oled.pages`, `rgb.color`), sorted.
pub fn leaf_keys(v: &Value) -> Vec<String> {
    fn walk(v: &Value, prefix: &str, out: &mut Vec<String>) {
        match v {
            Value::Table(t) => {
                for (k, v) in t {
                    let key = if prefix.is_empty() { k.clone() } else { format!("{}.{}", prefix, k) };
                    walk(v, &key, out);
                }
            }
            _ => out.push(prefix.to_string()),
        }
    }
    let mut out = Vec::new();
    walk(v, "", &mut out);
    out.retain(|k| !k.is_empty());
    out.sort();
    out
}

impl Layers {
    pub fn empty() -> Self {
        Layers { file: Value::Table(Default::default()), state: Value::Table(Default::default()), sources: Vec::new() }
    }

    /// Layers made of one file (tests, migration).
    pub fn from_file(file: Value) -> Self {
        Layers { file, ..Layers::empty() }
    }

    pub fn load(paths: &Paths) -> Result<Layers, String> {
        let mut sources = Vec::new();
        let mut file = Value::Table(Default::default());
        for f in layer_files(paths)? {
            let value = load_toml(&f)?;
            if !value.is_table() {
                return Err(format!("{}: not a table", f.display()));
            }
            merge(&mut file, &value);
            sources.push(Source { name: f.display().to_string(), value });
        }
        Ok(Layers { file, state: Layers::load_state(&paths.state)?, sources })
    }

    /// Reads only the runtime state (`state.toml`).
    pub fn load_state(path: &Path) -> Result<Value, String> {
        let mut state = load_toml(path)?;
        if !state.is_table() {
            return Err(format!("{}: not a table", path.display()));
        }
        // The daemon writes this file: what only the config files may set
        // (secret files, where secrets go) is not taken from it.
        let dropped = drop_file_only(&mut state, "");
        if !dropped.is_empty() {
            log::warn!("{}: ignored (only the config files set these): {}", path.display(), dropped.join(", "));
        }
        Ok(state)
    }

    /// The drop-ins in effect (every source but the main config file).
    pub fn dropin_names(&self, paths: &Paths) -> Vec<String> {
        let main = paths.config.display().to_string();
        self.sources.iter().filter(|s| s.name != main).map(|s| s.name.clone()).collect()
    }

    /// Where `key` is set, lowest first: the model defaults, each file and
    /// the runtime state. Empty: only the built-in default.
    pub fn origins(&self, key: &str, model: &str, model_defaults: &str, state_name: &str) -> Vec<String> {
        let mut out = Vec::new();
        if toml::from_str::<Value>(model_defaults).is_ok_and(|v| get_path(&v, key).is_some()) {
            out.push(format!("defaults of model {}", model));
        }
        for s in &self.sources {
            if get_path(&s.value, key).is_some() {
                out.push(s.name.clone());
            }
        }
        if get_path(&self.state, key).is_some() {
            out.push(state_name.to_string());
        }
        out
    }

    /// The model requested by the file or state layer (`auto` if none).
    pub fn requested_model(&self) -> String {
        for layer in [&self.state, &self.file] {
            if let Some(Value::String(m)) = layer.get("model") {
                return m.clone();
            }
        }
        "auto".into()
    }

    /// Builds the effective config for `model_defaults` (TOML text).
    pub fn build(&self, model_defaults: &str) -> Result<Config, String> {
        let defaults: Value = toml::from_str(model_defaults).map_err(|e| format!("model defaults: {}", e))?;
        let check = |layers: &[&Value]| -> Result<Config, String> {
            let mut v = defaults.clone();
            for l in layers {
                merge(&mut v, l);
            }
            let cfg: Config = v.try_into().map_err(|e: toml::de::Error| e.to_string())?;
            let errors = validate(&cfg);
            if errors.is_empty() {
                Ok(cfg)
            } else {
                Err(errors.join("; "))
            }
        };
        check(&[&self.file, &self.state]).map_err(|e| {
            // Name the files that are wrong on their own.
            let mut bad: Vec<&str> = self.sources.iter().filter(|s| check(&[&s.value]).is_err()).map(|s| s.name.as_str()).collect();
            if check(&[&self.state]).is_err() {
                bad.push("the runtime state");
            }
            if bad.is_empty() {
                e
            } else {
                format!("{} (in {})", e, bad.join(", "))
            }
        })
    }

    pub fn save_state(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(&self.state).map_err(std::io::Error::other)?;
        let body = format!(
            "# Runtime changes made with `casebmc config set` or the HTTP API.\n\
             # They override {}. Remove a key with `casebmc config unset KEY`.\n{}",
            DEFAULT_CONFIG_PATH, text
        );
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::util::atomic_write(path, body.as_bytes(), 0o640)
    }
}

fn load_toml(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {}", path.display(), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Table(Default::default())),
        Err(e) => Err(format!("{}: {}", path.display(), e)),
    }
}

/// Removes the values only the config files may set; returns their keys.
fn drop_file_only(v: &mut Value, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Value::Table(t) = v {
        t.retain(|k, v| {
            let key = if prefix.is_empty() { k.to_string() } else { format!("{}.{}", prefix, k) };
            if v.is_table() {
                out.extend(drop_file_only(v, &key));
                true
            } else if file_only_key(&key) {
                out.push(key);
                false
            } else {
                true
            }
        });
    }
    out
}

/// Deep merge: tables merge key by key, everything else replaces.
pub fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Table(b), Value::Table(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(bv @ Value::Table(_)) if v.is_table() => merge(bv, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// Parses a command-line value as TOML (numbers, booleans, arrays, quoted
/// strings); anything else is taken as a bare string.
pub fn parse_value(s: &str) -> Value {
    let wrapped = format!("v = {}", s);
    match toml::from_str::<toml::Table>(&wrapped) {
        Ok(mut t) => t.remove("v").unwrap_or(Value::String(s.into())),
        Err(_) => Value::String(s.into()),
    }
}

/// Sets `a.b.c = value` in a table value, creating intermediate tables.
pub fn set_path(root: &mut Value, key: &str, value: Value) -> Result<(), String> {
    let parts = key_parts(key)?;
    let mut cur = root;
    for p in &parts[..parts.len() - 1] {
        let t = cur.as_table_mut().ok_or_else(|| format!("`{}` is not a table", p))?;
        cur = t.entry(p.to_string()).or_insert_with(|| Value::Table(Default::default()));
    }
    let t = cur.as_table_mut().ok_or_else(|| format!("cannot set `{}`", key))?;
    t.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

/// Removes `a.b.c` and any tables left empty. Returns whether it existed.
pub fn unset_path(root: &mut Value, key: &str) -> bool {
    fn rec(v: &mut Value, parts: &[&str]) -> bool {
        let Some(t) = v.as_table_mut() else { return false };
        if parts.len() == 1 {
            return t.remove(parts[0]).is_some();
        }
        let removed = match t.get_mut(parts[0]) {
            Some(child) => rec(child, &parts[1..]),
            None => false,
        };
        if removed && t.get(parts[0]).and_then(|c| c.as_table()).is_some_and(|c| c.is_empty()) {
            t.remove(parts[0]);
        }
        removed
    }
    match key_parts(key) {
        Ok(parts) => rec(root, &parts),
        Err(_) => false,
    }
}

pub fn get_path<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    let mut cur = root;
    for p in key.split('.') {
        cur = cur.get(p)?;
    }
    Some(cur)
}

/// Longest key and most levels a runtime setting may have.
const MAX_KEY_LEN: usize = 128;
const MAX_KEY_DEPTH: usize = 6;

fn key_parts(key: &str) -> Result<Vec<&str>, String> {
    let parts: Vec<&str> = key.split('.').collect();
    if key.len() > MAX_KEY_LEN || parts.len() > MAX_KEY_DEPTH || parts.iter().any(|p| p.is_empty()) {
        return Err(format!("bad key `{}`", key.chars().take(40).collect::<String>()));
    }
    Ok(parts)
}
