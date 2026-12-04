//! `cbox-guest persist-global`: settings kept from earlier boxes, merged over
//! the ones the image seeded. cbox-setup pipes the `persist-global` entry in
//! and runs this as the agent, since the files are in the agent's home, where
//! the agent can plant symlinks; root following one would write wherever it
//! pointed.
//!
//! The host only hands over listed keys with scalar values, so a shallow
//! merge is all this needs, and the box applies only the files cbox-protocol
//! names, whatever else the hand-over does.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{bail, Context, Result};
use cbox_protocol::persist_global::{self, Handover};
use cbox_protocol::GUEST_HOME;
use serde_json::{Map, Value};

pub fn run() -> Result<()> {
    // From stdin, not by path: the pipe is root's, and reopening it as
    // /dev/stdin is refused once runuser has dropped to the agent.
    let mut raw = Vec::new();
    io::stdin()
        .read_to_end(&mut raw)
        .context("reading the hand-over")?;
    let handover = persist_global::decode(&raw).context("reading the hand-over")?;
    apply(Path::new(GUEST_HOME), &handover)
}

fn apply(home: &Path, handover: &Handover) -> Result<()> {
    for file in persist_global::FILES {
        let Some(keys) = handover.get(file) else {
            continue;
        };
        let path = home.join(file);
        merge_into(&path, keys).with_context(|| format!("updating {}", path.display()))?;
    }
    Ok(())
}

/// Set `keys` in the JSON object at `path`, which is `{}` while missing.
/// Write-and-rename, so Claude Code never sees half a file, and the new file
/// is the agent's alone: these hold account state as well as settings.
fn merge_into(path: &Path, keys: &Map<String, Value>) -> Result<()> {
    let mut obj = match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes)? {
            Value::Object(m) => m,
            _ => bail!("not a JSON object"),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(e.into()),
    };
    for (k, v) in keys {
        obj.insert(k.clone(), v.clone());
    }

    let mut json = serde_json::to_vec_pretty(&obj).expect("a Map serializes");
    json.push(b'\n');
    let tmp = path.with_extension("cbox-new");
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(&json)?;
    drop(f);
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn object(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn merges_listed_files_only_one_level_deep() {
        let home = std::env::temp_dir().join(format!("cbox-guest-test-{}", std::process::id()));
        fs::create_dir_all(home.join(".claude")).unwrap();
        let settings = home.join(persist_global::SETTINGS);
        fs::write(
            &settings,
            br#"{"model": "haiku", "hooks": {"Stop": []}, "theme": "dark"}"#,
        )
        .unwrap();

        let mut h = Handover::new();
        h.insert(
            persist_global::SETTINGS.into(),
            object(json!({"model": "opus", "verbose": true})),
        );
        h.insert(
            persist_global::CLAUDE_JSON.into(),
            object(json!({"autoUpdates": false})),
        );
        h.insert("elsewhere.json".into(), object(json!({"x": 1})));
        apply(&home, &h).unwrap();

        let read = |p: &Path| -> Value { serde_json::from_slice(&fs::read(p).unwrap()).unwrap() };
        assert_eq!(
            read(&settings),
            json!({"model": "opus", "hooks": {"Stop": []}, "theme": "dark", "verbose": true})
        );
        // Missing before: made from {}.
        let claude_json = home.join(persist_global::CLAUDE_JSON);
        assert_eq!(read(&claude_json), json!({"autoUpdates": false}));
        assert_eq!(
            fs::metadata(&claude_json).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Not a file cbox-protocol names.
        assert!(!home.join("elsewhere.json").exists());

        // A file that isn't an object is left alone, and the run fails.
        fs::write(&settings, b"[1]").unwrap();
        assert!(apply(&home, &h).is_err());
        assert_eq!(fs::read(&settings).unwrap(), b"[1]");

        fs::remove_dir_all(&home).unwrap();
    }
}
