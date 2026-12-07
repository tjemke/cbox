//! What cbox on the host and the box have to agree on, defined once: the
//! paths and names one side runs or reads in the other, and the entries a
//! session hands the box at boot.
//!
//! Two kinds of contract, with different rules:
//!
//! - What crosses while a box runs (the paths cbox runs over ssh, the
//!   readiness file) has to work between a newer host and an older box: a
//!   running box keeps its image across a host upgrade. Add rather than
//!   change; something whose meaning changes gets a new name.
//! - What crosses at boot (`cred/`) is read by an image from the same build
//!   as the host binary, since the runner cbox boots is pinned in its
//!   wrapper. Its format can change freely, both sides in one commit.
//!
//! The guest's side is cbox-guest, apart from what guest.nix still does in
//! shell; where that reads something defined here, the item says so.

use std::fmt;

use serde::{Deserialize, Serialize};

// ------------------------------------------------------------------ getting in

/// Where cbox logs in: the guest's agent user. The host part is only matched
/// against ssh's `HostKeyAlias`, which pins the session's host key.
pub const SSH_DEST: &str = "agent@cbox";

/// The agent's home in the box (guest.nix's `users.users.agent`).
pub const GUEST_HOME: &str = "/home/agent";

/// Every way into a box runs this over ssh: it applies the session's
/// environment, cds to /work, and execs the command or a login shell.
pub const GUEST_ENTER: &str = "/run/current-system/sw/bin/cbox-enter";

/// Touched by `cbox-guest setup` once it has applied the session's
/// settings. That unit fails closed, so this file being there means the
/// settings took, not merely that the box booted.
pub const READY: &str = "/run/cbox/ready";

/// The guest's VNC server, on its loopback (guest.nix's `x0vncserver`).
pub const VNC_PORT: u16 = 5900;

// ----------------------------------------------------------------------- boot

/// The host writes each entry as a file in the session's `cred/`, and
/// QEMU hands each to the box as the fw_cfg entry `opt/cbox/<name>`. The
/// guest reads it from `/sys/firmware/qemu_fw_cfg/by_name/opt/cbox/<name>/raw`.
/// Files rather than arguments, so nothing secret lands in the host's argv.
pub const FW_CFG_PREFIX: &str = "opt/cbox/";

/// The names of the entries in `cred/`.
pub mod cred {
    /// The box's ssh host key, private half. Opaque: ssh-keygen's format.
    pub const HOSTKEY: &str = "hostkey";
    /// The session's client key, public half, for the agent to log in with.
    pub const AUTHORIZED_KEYS: &str = "authorized_keys";
    /// The session's [`Settings`](crate::Settings).
    pub const SETTINGS: &str = "settings";
    /// Variables passed in from the host: [`env_file`](crate::env_file).
    pub const ENV: &str = "env";
    /// Settings kept from earlier boxes, keyed by the paths in
    /// [`persist_global`](crate::persist_global). JSON; the host's
    /// cbox-persist-global writes it.
    pub const PERSIST_GLOBAL: &str = "persist-global";

    /// Whether `name` can be an entry: it goes into QEMU's arguments
    /// unquoted (see cbox's `runtime-args`), so no separators, no globbing,
    /// and nothing QEMU's option parser splits on.
    pub fn is_valid_name(name: &str) -> bool {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    }
}

/// What the host asks of the box for one session, in the [`cred::SETTINGS`]
/// entry as JSON. A field the entry leaves out is its default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub git: GitMode,
    /// Allow private and LAN destinations.
    pub lan: bool,
    pub devshell: Devshell,
    /// Another box had the project, or a directory in or around it, open
    /// when this one started.
    pub shared: bool,
    /// The box's id, as `cbox ls` lists it and `cbox attach` takes it.
    pub id: String,
}

impl Settings {
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("settings serialize")
    }

    pub fn decode(raw: &[u8]) -> serde_json::Result<Settings> {
        serde_json::from_slice(raw)
    }
}

/// How the box may treat /work/.git.
// No doc comments on the variants: clap would show them in `--help`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum GitMode {
    // A read-only bind mount: the box can't change what the host's git runs.
    #[default]
    Ro,
    Rw,
}

/// Whether sessions start in the project's devshell.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum Devshell {
    #[default]
    Never,
    Auto,
    Always,
}

impl fmt::Display for GitMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            GitMode::Ro => "ro",
            GitMode::Rw => "rw",
        })
    }
}

/// The word `cbox-guest setup` leaves in /run/cbox/devshell-mode for
/// `cbox-guest enter`.
impl fmt::Display for Devshell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Devshell::Never => "never",
            Devshell::Auto => "auto",
            Devshell::Always => "always",
        })
    }
}

// ------------------------------------------------------------------- env

/// The [`cred::ENV`] entry: one `NAME=value` per variable, each ending in a
/// NUL byte, as /proc/PID/environ has them. `cbox-enter` sets them as they
/// are, so nothing parses a value: a token is opaque bytes and may hold
/// anything but NUL, which no variable can. Names must pass [`is_var_name`],
/// so the first `=` is where the name ends.
pub fn env_file(vars: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in vars {
        assert!(is_var_name(name), "not a variable name: {name:?}");
        assert!(!value.contains(&0), "a variable can't hold NUL");
        out.extend_from_slice(name.as_bytes());
        out.push(b'=');
        out.extend_from_slice(value);
        out.push(0);
    }
    out
}

/// What [`env_file`] wrote, leaving out anything it couldn't have.
pub fn read_env_file(raw: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    raw.split(|&b| b == 0)
        .filter_map(|entry| {
            let eq = entry.iter().position(|&b| b == b'=')?;
            let (name, value) = (&entry[..eq], &entry[eq + 1..]);
            let name_ok = std::str::from_utf8(name).is_ok_and(is_var_name);
            name_ok.then(|| (name.to_vec(), value.to_vec()))
        })
        .collect()
}

/// Whether `s` can be a box's id ([`Settings::id`]): what cbox makes them
/// from, the project directory's name with anything else replaced, then a
/// dash and random hex. The box shows it in its prompt, so nothing a
/// terminal would act on.
pub fn is_box_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// A shell variable name, as `--env` takes it: never `NAME=VALUE`.
pub fn is_var_name(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// POSIX single-quoting, for text a shell in the box parses: the command
/// line ssh hands the agent's login shell.
/// Single quotes make every byte literal, so the only case to handle is the
/// quote itself: close, emit an escaped one, reopen.
pub fn quote(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 2);
    out.push(b'\'');
    for &b in bytes {
        if b == b'\'' {
            out.extend_from_slice(br"'\''");
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
    out
}

// ------------------------------------------------------------- persist-global

/// The settings files cbox's `persist-global` keeps keys from, by their path
/// under [`GUEST_HOME`]. The host reads them out of the box when a session
/// ends, and hands them back keyed by these paths in [`cred::PERSIST_GLOBAL`].
pub mod persist_global {
    /// Claude Code's user settings.
    pub const SETTINGS: &str = ".claude/settings.json";
    /// Claude Code's state, which holds some settings too.
    pub const CLAUDE_JSON: &str = ".claude.json";
    /// All of them. A box applies only these, whatever else a hand-over
    /// names.
    pub const FILES: [&str; 2] = [SETTINGS, CLAUDE_JSON];

    pub use handover::{decode, encode, Handover};

    mod handover {
        use std::collections::BTreeMap;

        use serde_json::{Map, Value};

        /// The [`cred::PERSIST_GLOBAL`](crate::cred::PERSIST_GLOBAL) entry:
        /// per file, by its path, the keys to set in it. The host has already
        /// filtered them: listed keys with scalar values only. The box merges
        /// them over what the image seeded, one level deep.
        pub type Handover = BTreeMap<String, Map<String, Value>>;

        pub fn encode(h: &Handover) -> Vec<u8> {
            serde_json::to_vec(h).expect("a map of JSON objects serializes")
        }

        /// Fails on anything but an object of objects.
        pub fn decode(raw: &[u8]) -> serde_json::Result<Handover> {
            serde_json::from_slice(raw)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn entry_names_are_safe_unquoted() {
        for name in [
            cred::HOSTKEY,
            cred::AUTHORIZED_KEYS,
            cred::SETTINGS,
            cred::ENV,
            cred::PERSIST_GLOBAL,
        ] {
            assert!(cred::is_valid_name(name), "{name}");
        }
        for bad in ["", "a b", "a,b", "a=b", "*", "hostkey.pub", "A"] {
            assert!(!cred::is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn settings_are_json_with_defaults() {
        let s = Settings {
            git: GitMode::Rw,
            lan: true,
            devshell: Devshell::Always,
            shared: true,
            id: "proj-0a1b2c".into(),
        };
        assert_eq!(
            String::from_utf8(s.encode()).unwrap(),
            r#"{"git":"rw","lan":true,"devshell":"always","shared":true,"id":"proj-0a1b2c"}"#
        );
        assert_eq!(Settings::decode(&s.encode()).unwrap(), s);
        // Left out: the default. Unknown: ignored.
        assert_eq!(
            Settings::decode(br#"{"lan": true, "later": 1}"#).unwrap(),
            Settings {
                lan: true,
                ..Settings::default()
            }
        );
        assert_eq!(Settings::default().git, GitMode::Ro);
        assert_eq!(Settings::default().devshell, Devshell::Never);
        assert!(Settings::decode(br#"{"git": "sideways"}"#).is_err());
    }

    #[test]
    fn handover_round_trips_and_wants_objects() {
        let mut h = persist_global::Handover::new();
        let mut keys = serde_json::Map::new();
        keys.insert("model".into(), "opus".into());
        h.insert(persist_global::SETTINGS.into(), keys);
        assert_eq!(
            persist_global::decode(&persist_global::encode(&h)).unwrap(),
            h
        );
        assert!(persist_global::decode(br#"{".claude.json": "model"}"#).is_err());
        assert!(persist_global::decode(b"[]").is_err());
    }

    #[test]
    fn box_ids_are_checked() {
        for ok in ["work-0a1b2c", "my.proj_2-ffffff", "box-000000"] {
            assert!(is_box_id(ok), "{ok}");
        }
        for bad in ["", "a b", "a\x1b[31m", "a/b", "$(id)", "é"] {
            assert!(!is_box_id(bad), "{bad}");
        }
    }

    #[test]
    fn variable_names_are_checked() {
        for ok in ["PATH", "_x", "A1", "ANTHROPIC_API_KEY"] {
            assert!(is_var_name(ok), "{ok}");
        }
        for bad in ["", "1A", "a-b", "a b", "FOO=bar", "a;id", "a\nb"] {
            assert!(!is_var_name(bad), "{bad}");
        }
    }

    #[test]
    fn env_file_carries_any_value_as_it_is() {
        let weird = b"it's $(id) `id` \\ a\nb = c".to_vec();
        let vars = [("ANTHROPIC_API_KEY", weird.clone()), ("EMPTY", Vec::new())];
        let raw = env_file(&vars);
        assert_eq!(&raw[..18], b"ANTHROPIC_API_KEY=");
        assert_eq!(
            read_env_file(&raw),
            [
                (b"ANTHROPIC_API_KEY".to_vec(), weird),
                (b"EMPTY".to_vec(), Vec::new())
            ]
        );
        assert!(env_file(&[]).is_empty());
        // What env_file can't have written is left out.
        assert!(read_env_file(b"no-equals\x00=x\x001A=y\x00a b=z\x00").is_empty());
    }

    fn quoted(s: &str) -> String {
        String::from_utf8(quote(s.as_bytes())).unwrap()
    }

    #[test]
    fn quoting_survives_a_shell() {
        assert_eq!(quoted("claude"), "'claude'");
        assert_eq!(quoted("a b"), "'a b'");
        assert_eq!(quoted("it's"), r"'it'\''s'");
        assert_eq!(quoted("$(rm -rf /)"), "'$(rm -rf /)'");
        assert_eq!(quoted(""), "''");

        for case in ["claude", "a b", "it's", "$(id)", "x\ny", "`id`", "\\"] {
            let out = Command::new("sh")
                .arg("-c")
                .arg(format!("printf %s {}", quoted(case)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), case);
        }
    }
}
