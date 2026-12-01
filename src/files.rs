//! The three files jaf-rice edits, and how each is read and written.
//!
//! * `rice.json` and `shell.json` are plain JSON. The shell writes shell.json
//!   as `JSON.stringify(x, null, 2) + "\n"`; serde_json's pretty printer with
//!   insertion order kept produces the same bytes, so an untouched file
//!   round-trips unchanged and an edit shows up as a minimal diff.
//! * `jaf-palette.json` is JSONC full of explanatory comments, so it is edited
//!   through jsonc-parser's CST, which keeps every comment and blank line.
//!
//! Every write goes to a temporary file in the same directory and is renamed
//! over the original: the shell watches these files, and a file that vanished
//! for a moment once made it write its defaults over ours.

use anyhow::{Context, Result, anyhow};
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstArray, CstInputValue, CstNode, CstObject, CstObjectProp, CstRootNode};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// Where everything lives. Tests point this at a temporary directory.
#[derive(Clone, Debug)]
pub struct Paths {
    pub config: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        Paths { config }
    }
    pub fn rice(&self) -> PathBuf {
        self.config.join("omarchy/rice.json")
    }
    pub fn shell(&self) -> PathBuf {
        self.config.join("omarchy/shell.json")
    }
    pub fn palette(&self) -> PathBuf {
        self.config.join("omarchy/extensions/jaf-palette.json")
    }
    pub fn palette_builtin_providers(&self) -> PathBuf {
        self.config.join("omarchy/plugins/jaf.palette/providers")
    }
    pub fn palette_user_providers(&self) -> PathBuf {
        self.config.join("omarchy/extensions/palette")
    }
}

/// This machine's name, as install.sh and looknfeel.lua read it.
pub fn hostname() -> String {
    if let Ok(s) = fs::read_to_string("/etc/hostname") {
        let s = s.trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    std::process::Command::new("uname")
        .arg("-n")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".into())
}

pub fn atomic_write(path: &Path, text: &str) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("no parent for {}", path.display()))?;
    fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{name}.jaf-rice.{}", std::process::id()));
    fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// The shell's JSON style: two-space indent, insertion order, trailing newline.
pub fn to_pretty(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".into());
    s.push('\n');
    s
}

/// A plain JSON file held as a value, with the text it was read from.
#[derive(Clone, Debug)]
pub struct JsonFile {
    pub path: PathBuf,
    pub value: Value,
    pub text: String,
}

impl JsonFile {
    pub fn load(path: PathBuf) -> Result<Self> {
        let text = fs::read_to_string(&path).unwrap_or_default();
        let value = if text.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?
        };
        let value = if value.is_object() {
            value
        } else {
            Value::Object(Map::new())
        };
        Ok(JsonFile { path, value, text })
    }

    /// Serialise and write, but only if something changed.
    pub fn save(&mut self) -> Result<bool> {
        let text = to_pretty(&self.value);
        if text == self.text {
            return Ok(false);
        }
        atomic_write(&self.path, &text)?;
        self.text = text;
        Ok(true)
    }

    /// Put back an earlier text (undo).
    pub fn restore(&mut self, text: &str) -> Result<()> {
        atomic_write(&self.path, text)?;
        self.text = text.to_string();
        self.value = serde_json::from_str(text).unwrap_or(Value::Object(Map::new()));
        Ok(())
    }
}

/// Walk `path` from `v`.
pub fn get_path<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for k in path {
        cur = cur.as_object()?.get(*k)?;
    }
    Some(cur)
}

/// Set `path` in `v`, creating objects on the way (and replacing anything in
/// the way that isn't one).
pub fn set_path(v: &mut Value, path: &[&str], new: Value) {
    if path.is_empty() {
        *v = new;
        return;
    }
    if !v.is_object() {
        *v = Value::Object(Map::new());
    }
    let obj = v.as_object_mut().unwrap();
    if !obj.contains_key(path[0]) {
        let fresh = if path.len() == 1 {
            Value::Null
        } else {
            Value::Object(Map::new())
        };
        insert_key(obj, path[0], fresh);
    }
    if path.len() == 1 {
        obj.insert(path[0].to_string(), new);
    } else {
        set_path(obj.get_mut(path[0]).unwrap(), &path[1..], new);
    }
}

/// Add a key to an object. Omarchy's own tools write shell.json with
/// `jq -S` (keys sorted), so in an object whose keys are already in order the
/// new key goes where jq would put it; anywhere else it goes last.
pub fn insert_key(obj: &mut Map<String, Value>, key: &str, v: Value) {
    let keys: Vec<&String> = obj.keys().collect();
    let sorted = keys.windows(2).all(|w| w[0] <= w[1]);
    if sorted {
        let at = keys
            .iter()
            .position(|k| k.as_str() > key)
            .unwrap_or(keys.len());
        obj.shift_insert(at, key.to_string(), v);
    } else {
        obj.insert(key.to_string(), v);
    }
}

/// Remove the key at `path`; empty parent objects are left alone.
pub fn remove_path(v: &mut Value, path: &[&str]) -> bool {
    match path {
        [] => false,
        [last] => v
            .as_object_mut()
            .map(|o| o.shift_remove(*last).is_some())
            .unwrap_or(false),
        [first, rest @ ..] => v
            .as_object_mut()
            .and_then(|o| o.get_mut(*first))
            .map(|c| remove_path(c, rest))
            .unwrap_or(false),
    }
}

/// `b` merged over `a`, objects deep, everything else replaced (as
/// looknfeel.lua's jq merge of machines.<host> over the top level).
#[cfg(test)]
pub fn deep_merge(a: &Value, b: &Value) -> Value {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut out = x.clone();
            for (k, bv) in y {
                let merged = match out.get(k) {
                    Some(av) => deep_merge(av, bv),
                    None => bv.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        (_, b) => b.clone(),
    }
}

/// A JSONC file edited through its concrete syntax tree.
#[derive(Clone, Debug)]
pub struct JsoncFile {
    pub path: PathBuf,
    pub text: String,
}

fn opts() -> ParseOptions {
    ParseOptions::default()
}

pub fn to_cst(v: &Value) -> CstInputValue {
    match v {
        Value::Null => CstInputValue::Null,
        Value::Bool(b) => CstInputValue::Bool(*b),
        Value::Number(n) => CstInputValue::Number(n.to_string()),
        Value::String(s) => CstInputValue::String(s.clone()),
        Value::Array(a) => CstInputValue::Array(a.iter().map(to_cst).collect()),
        Value::Object(o) => {
            CstInputValue::Object(o.iter().map(|(k, v)| (k.clone(), to_cst(v))).collect())
        }
    }
}

// Changing an object or array in place, key by key and element by
// element, so comments inside it (the palette's command list has some) stay
// where they were. Only what differs is touched.
fn merge_prop(prop: &CstObjectProp, old: Option<&Value>, new: &Value) {
    if old == Some(new) {
        return;
    }
    match (old, new) {
        (Some(Value::Object(o)), Value::Object(n)) => {
            if let Some(obj) = prop.object_value() {
                return merge_obj(&obj, o, n);
            }
        }
        (Some(Value::Array(o)), Value::Array(n)) => {
            if let Some(arr) = prop.array_value() {
                return merge_arr(&arr, o, n);
            }
        }
        _ => {}
    }
    prop.set_value(to_cst(new));
}

fn merge_obj(obj: &CstObject, old: &Map<String, Value>, new: &Map<String, Value>) {
    for (k, nv) in new {
        match obj.get(k) {
            Some(prop) => merge_prop(&prop, old.get(k), nv),
            None => {
                obj.append(k, to_cst(nv));
            }
        }
    }
    for k in old.keys().filter(|k| !new.contains_key(*k)) {
        if let Some(p) = obj.get(k) {
            p.remove();
        }
    }
}

fn merge_arr(arr: &CstArray, old: &[Value], new: &[Value]) {
    let els = arr.elements();
    if els.len() != old.len() {
        arr.clone()
            .replace_with(to_cst(&Value::Array(new.to_vec())));
        return;
    }
    // The changed stretch, between the common head and tail.
    let mut head = 0;
    while head < old.len() && head < new.len() && old[head] == new[head] {
        head += 1;
    }
    let mut tail = 0;
    while tail < old.len() - head
        && tail < new.len() - head
        && old[old.len() - 1 - tail] == new[new.len() - 1 - tail]
    {
        tail += 1;
    }
    let (om, nm) = (old.len() - head - tail, new.len() - head - tail);
    for i in 0..om.min(nm) {
        merge_node(els[head + i].clone(), &old[head + i], &new[head + i]);
    }
    if om > nm {
        for i in (head + nm..head + om).rev() {
            els[i].clone().remove();
        }
    } else {
        for (j, v) in new[head + om..head + nm].iter().enumerate() {
            arr.insert(head + om + j, to_cst(v));
        }
    }
}

fn merge_node(node: CstNode, old: &Value, new: &Value) {
    match (old, new) {
        (Value::Object(o), Value::Object(n)) => {
            if let Some(obj) = node.as_object() {
                return merge_obj(&obj, o, n);
            }
        }
        (Value::Array(o), Value::Array(n)) => {
            if let Some(arr) = node.as_array() {
                return merge_arr(&arr, o, n);
            }
        }
        _ => {}
    }
    let v = to_cst(new);
    if let Some(x) = node.as_object() {
        x.replace_with(v);
    } else if let Some(x) = node.as_array() {
        x.replace_with(v);
    } else if let Some(x) = node.as_string_lit() {
        x.replace_with(v);
    } else if let Some(x) = node.as_number_lit() {
        x.replace_with(v);
    } else if let Some(x) = node.as_boolean_lit() {
        x.replace_with(v);
    } else if let Some(x) = node.as_null_keyword() {
        x.replace_with(v);
    } else if let Some(x) = node.as_word_lit() {
        x.replace_with(v);
    }
}

impl JsoncFile {
    pub fn load(path: PathBuf) -> Self {
        let text = fs::read_to_string(&path).unwrap_or_else(|_| "{\n}\n".into());
        JsoncFile { path, text }
    }

    pub fn value(&self) -> Value {
        self.root()
            .ok()
            .and_then(|r| r.to_serde_value())
            .filter(|v| v.is_object())
            .unwrap_or(Value::Object(Map::new()))
    }

    fn root(&self) -> Result<CstRootNode> {
        CstRootNode::parse(&self.text, &opts()).map_err(|e| anyhow!("{}: {e}", self.path.display()))
    }

    /// Edit the document; returns whether the text changed. Comments and
    /// formatting outside the touched value are kept as they are.
    pub fn edit(&mut self, f: impl FnOnce(&CstObject)) -> Result<bool> {
        let root = self.root()?;
        let obj = root.object_value_or_set();
        f(&obj);
        let text = root.to_string();
        if text == self.text {
            return Ok(false);
        }
        atomic_write(&self.path, &text)?;
        self.text = text;
        Ok(true)
    }

    /// Set `path` (objects created as needed) to `v`.
    pub fn set(&mut self, path: &[&str], v: &Value) -> Result<bool> {
        let v = v.clone();
        self.edit(|obj| {
            let mut cur = obj.clone();
            for k in &path[..path.len() - 1] {
                cur = cur.object_value_or_set(k);
            }
            let last = path[path.len() - 1];
            match cur.get(last) {
                Some(prop) => {
                    let old = prop.value().and_then(|n| n.to_serde_value());
                    merge_prop(&prop, old.as_ref(), &v);
                }
                None => {
                    cur.append(last, to_cst(&v));
                }
            }
        })
    }

    /// Remove the key at `path`, if it is there.
    pub fn remove(&mut self, path: &[&str]) -> Result<bool> {
        self.edit(|obj| {
            let mut cur = obj.clone();
            for k in &path[..path.len() - 1] {
                match cur.object_value(k) {
                    Some(o) => cur = o,
                    None => return,
                }
            }
            if let Some(p) = cur.get(path[path.len() - 1]) {
                p.remove();
            }
        })
    }

    pub fn restore(&mut self, text: &str) -> Result<()> {
        atomic_write(&self.path, text)?;
        self.text = text.to_string();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pretty_matches_js_stringify() {
        let text = "{\n  \"a\": [\n    1,\n    \"x\"\n  ],\n  \"b\": {},\n  \"c\": [],\n  \"d\": 2.6,\n  \"e\": \"HH\\nmm\"\n}\n";
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(to_pretty(&v), text);
    }

    #[test]
    fn merge_and_paths() {
        let a = json!({"windows": {"glow": true, "dim": 0.1}, "bar": {"position": "top"}});
        let b = json!({"windows": {"dim": 0.3}});
        let m = deep_merge(&a, &b);
        assert_eq!(
            m,
            json!({"windows": {"glow": true, "dim": 0.3}, "bar": {"position": "top"}})
        );
        let mut sorted = json!({"autoHide": true, "fused": false, "transparent": false});
        set_path(&mut sorted, &["glassOpacity"], json!(0.5));
        let keys: Vec<&String> = sorted.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["autoHide", "fused", "glassOpacity", "transparent"]);
        let mut unsorted = json!({"version": 1, "bar": {}});
        set_path(&mut unsorted, &["alpha"], json!(1));
        assert_eq!(
            unsorted.as_object().unwrap().keys().next_back().unwrap(),
            "alpha"
        );
        let mut v = json!({});
        set_path(
            &mut v,
            &["machines", "laptop", "windows", "dim"],
            json!(0.2),
        );
        assert_eq!(
            get_path(&v, &["machines", "laptop", "windows", "dim"]),
            Some(&json!(0.2))
        );
        assert!(remove_path(
            &mut v,
            &["machines", "laptop", "windows", "dim"]
        ));
        assert_eq!(v, json!({"machines": {"laptop": {"windows": {}}}}));
    }

    #[test]
    fn jsonc_edit_keeps_comments() {
        let dir = std::env::temp_dir().join(format!("jaf-rice-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.json");
        let src = "{\n  // Rows shown.\n  \"maxVisibleRows\": 8,\n\n  // Providers.\n  \"providers\": {\n    // wallpapers\n    \"wallpapers\": { \"folders\": [\"~/Walls\"] }\n  }\n}\n";
        fs::write(&path, src).unwrap();
        let mut f = JsoncFile::load(path.clone());
        f.set(&["maxVisibleRows"], &json!(12)).unwrap();
        f.set(&["providers", "emoji", "enabled"], &json!(false))
            .unwrap();
        for c in ["// Rows shown.", "// Providers.", "// wallpapers"] {
            assert!(f.text.contains(c), "lost {c}: {}", f.text);
        }
        assert_eq!(f.value()["maxVisibleRows"], json!(12));
        assert_eq!(f.value()["providers"]["emoji"]["enabled"], json!(false));
        f.remove(&["providers", "emoji"]).unwrap();
        // Lists: one element changed, added, removed; comments between stay.
        let src2 = "{\n  \"commands\": [\n    // first\n    { \"label\": \"a\", \"command\": \"x\" },\n    // second\n    { \"label\": \"b\", \"command\": \"y\" }\n  ]\n}\n";
        fs::write(&path, src2).unwrap();
        let mut g = JsoncFile::load(path.clone());
        let mut cmds = g.value()["commands"].clone();
        cmds[1]["label"] = json!("B");
        g.set(&["commands"], &cmds).unwrap();
        cmds.as_array_mut()
            .unwrap()
            .push(json!({"label": "c", "command": "z"}));
        g.set(&["commands"], &cmds).unwrap();
        cmds.as_array_mut().unwrap().remove(0);
        g.set(&["commands"], &cmds).unwrap();
        assert_eq!(
            g.value()["commands"],
            json!([{"label": "B", "command": "y"}, {"label": "c", "command": "z"}])
        );
        assert!(g.text.contains("// second"), "{}", g.text);
        assert!(f.value()["providers"].get("emoji").is_none());
        assert!(f.text.contains("// wallpapers"));
        let _ = fs::remove_dir_all(&dir);
    }
}
