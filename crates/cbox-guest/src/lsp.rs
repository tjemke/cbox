//! `cbox --lsp`: Claude Code's LSP plugins for the language servers a session
//! has on PATH, installed before it starts.
//!
//! Claude Code starts the servers its plugins name when a session starts, and
//! doesn't pick up a plugin installed after that, so this runs in cbox-enter,
//! before the session's command. In two halves, so that the network doesn't
//! hold up the session for longer than it has to:
//!
//! - [`start`], first thing in cbox-enter: a child (`cbox-guest
//!   lsp-prepare`) adds the marketplaces the image names that Claude Code
//!   doesn't have yet, all at once, the only step that downloads anything,
//!   then reads every plugin they hold and reports the ones that start a
//!   language server, and with which commands. It runs while the devshell is
//!   set up.
//! - [`Prepared::finish`], once the session's PATH is final: it waits for the
//!   child until [`Config::wait_seconds`] after it started, or not at all if
//!   the devshell took longer than that, then installs the plugins whose server
//!   is on PATH. Without the report in time, the session starts without them,
//!   and the child carries on: the marketplaces are there for the next
//!   session instead of every session starting the same download over.
//!
//! Everything goes through the `claude plugin` commands, not Claude Code's
//! files, and fails open: no plugins is a slower agent, not a broken session.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, io};

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// What the image was built with (guest.nix's `cbox.lsp`), in cbox-enter's
/// config.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    /// Claude Code, for its `plugin` commands.
    pub claude: PathBuf,
    /// The marketplaces to add, as `claude plugin marketplace add` takes them
    /// (`owner/repo` for GitHub).
    pub marketplaces: Vec<String>,
    /// How long the first session waits for them at least.
    pub wait_seconds: u64,
}

/// A plugin that starts a language server, as [`prepare`] reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    /// `name@marketplace`, as `claude plugin install` takes it.
    pub id: String,
    pub installed: bool,
    /// Each server's command and arguments.
    pub servers: Vec<Vec<String>>,
}

/// The child started by [`start`].
pub struct Prepared {
    handle: duct::Handle,
    deadline: Instant,
    config: Config,
}

/// Start [`prepare`] in a child.
pub fn start(config: &Config) -> Option<Prepared> {
    let exe = env::current_exe()
        .map_err(|e| eprintln!("cbox-enter: no LSP plugins ({e})"))
        .ok()?;
    let mut args: Vec<OsString> = vec![
        "lsp-prepare".into(),
        "--claude".into(),
        config.claude.clone().into(),
        "--".into(),
    ];
    args.extend(config.marketplaces.iter().map(OsString::from));
    let deadline = Instant::now() + Duration::from_secs(config.wait_seconds);
    Prepared::spawn(duct::cmd(exe, args), deadline, config.clone())
        .map_err(|e| eprintln!("cbox-enter: no LSP plugins ({e})"))
        .ok()
}

impl Prepared {
    /// Start `helper`. It is never killed: past the deadline, or if the
    /// session doesn't start at all, it finishes the download for later
    /// sessions. Its own process group keeps it out of the terminal's reach
    /// (a ^C meant for the session). Its output, warnings included, is read
    /// by duct's threads as it comes, so it never blocks on a full pipe; once
    /// cbox-enter has become the session, those threads are gone, and a
    /// helper still running finds its writes failing instead of printing into
    /// the session's terminal.
    fn spawn(helper: duct::Expression, deadline: Instant, config: Config) -> io::Result<Prepared> {
        let handle = helper
            .stdin_null()
            .stdout_capture()
            .stderr_capture()
            .unchecked()
            .before_spawn(|cmd| {
                cmd.process_group(0);
                Ok(())
            })
            .start()?;
        Ok(Prepared {
            handle,
            deadline,
            config,
        })
    }

    /// Wait for the report as long as the deadline allows, then install what
    /// the session's PATH has a server for. Never fails the session.
    pub fn finish(self) {
        let Some(candidates) = self.wait() else {
            return;
        };
        let path = env::var_os("PATH").unwrap_or_default();
        let wanted = select(&candidates, &path);
        if let Err(e) = install(&self.config.claude, &wanted) {
            eprintln!("cbox-enter: LSP plugins not installed ({e:#})");
        }
        warm(&wanted, &path);
    }

    /// The report, if it comes by the deadline; a deadline already past
    /// takes it only if it is there.
    fn wait(&self) -> Option<Vec<Candidate>> {
        match self.handle.wait_deadline(self.deadline) {
            Ok(Some(out)) => {
                let _ = io::stderr().write_all(&out.stderr);
                if !out.status.success() {
                    return None; // it said why
                }
                serde_json::from_slice(&out.stdout)
                    .map_err(|e| eprintln!("cbox-enter: no LSP plugins ({e})"))
                    .ok()
            }
            Ok(None) => {
                eprintln!(
                    "cbox-enter: the plugin marketplaces didn't arrive in time; starting without LSP \
                     plugins (they go on downloading, for the box's next session)"
                );
                None
            }
            Err(e) => {
                eprintln!("cbox-enter: no LSP plugins ({e})");
                None
            }
        }
    }
}

/// `cbox-guest lsp-prepare`: add the marketplaces Claude Code doesn't have,
/// then print every plugin they hold that starts a language server, as JSON
/// [`Candidate`]s. Its output is only for [`Prepared::finish`].
pub fn prepare(claude: &Path, marketplaces: &[String]) -> Result<()> {
    let _lock = lock(&lock_path()?)?;
    // Each `claude` takes about half a second to start, which a later
    // session, with nothing to add, would wait for: so both listings are
    // started before either is waited for, and the marketplaces are listed
    // again only if one was added.
    let listing = Claude::start(claude, LIST_MARKETPLACES)?;
    let plugins = Claude::start(claude, LIST_PLUGINS)?;
    let known = parse_marketplaces(&listing.output()?)?;
    let installed = parse_installed(&plugins.output()?)?;
    // All at once: the downloads take as long as the slowest, not the sum.
    // Claude Code locks known_marketplaces.json while it writes it.
    let adding: Vec<(&String, Result<Claude>)> = marketplaces
        .iter()
        .filter(|source| !known.iter().any(|m| m.is(source)))
        .map(|source| {
            let add = Claude::start(claude, &["plugin", "marketplace", "add", source]);
            (source, add)
        })
        .collect();
    let mut added = false;
    for (source, add) in adding {
        match add.and_then(Claude::output) {
            Ok(_) => added = true,
            Err(e) => warn(format_args!("marketplace {source} not added ({e:#})")),
        }
    }
    let known = if added {
        parse_marketplaces(&run(claude, LIST_MARKETPLACES)?)?
    } else {
        known
    };
    let mut candidates = Vec::new();
    for m in known {
        match read_marketplace(&m.install_location) {
            Ok(found) => candidates.extend(found.into_iter().map(|(id, servers)| Candidate {
                installed: installed.contains(&id),
                id,
                servers,
            })),
            Err(e) => warn(format_args!("marketplace {} not read ({e:#})", m.name)),
        }
    }
    let _ = io::stdout().write_all(serde_json::to_string(&candidates)?.as_bytes());
    Ok(())
}

/// For [`prepare`]: to cbox-enter, which prints it, or nowhere if the session
/// has started without waiting; unlike `eprintln!`, it doesn't panic then.
fn warn(msg: std::fmt::Arguments) {
    let _ = writeln!(io::stderr(), "cbox-enter: {msg}");
}

/// The candidates with a server on `path`, each once.
fn select<'a>(candidates: &'a [Candidate], path: &OsStr) -> Vec<&'a Candidate> {
    candidates
        .iter()
        .filter(|c| {
            c.servers
                .iter()
                .any(|s| s.first().is_some_and(|cmd| on_path(cmd, path)))
        })
        .collect()
}

fn install(claude: &Path, wanted: &[&Candidate]) -> Result<()> {
    let missing: Vec<&&Candidate> = wanted.iter().filter(|c| !c.installed).collect();
    if missing.is_empty() {
        return Ok(());
    }
    // Held this long only by a download that outlived an earlier session's
    // wait, so the network is slow: rather than wait for it, this session
    // goes without, and the next one installs.
    let Some(_lock) = try_lock(&lock_path()?)? else {
        bail!("another session is still adding marketplaces; the next one installs them");
    };
    for c in missing {
        if let Err(e) = run(claude, &["plugin", "install", &c.id]) {
            eprintln!("cbox-enter: LSP plugin {} not installed ({e:#})", c.id);
        }
    }
    Ok(())
}

/// A server that uvx starts downloads its tool the first time, which delays
/// the first diagnostics by however long that takes. Fetch it now, in the
/// background: the session doesn't wait, and uvx's cache is shared.
fn warm(wanted: &[&Candidate], path: &OsStr) {
    for c in wanted {
        for server in &c.servers {
            let [cmd, tool, ..] = server.as_slice() else {
                continue;
            };
            let is_uvx = Path::new(cmd).file_name() == Some(OsStr::new("uvx"));
            if is_uvx && on_path(cmd, path) && !tool.starts_with('-') {
                let _ = Command::new(cmd)
                    .args([tool, "--version"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn();
            }
        }
    }
}

/// Whether `cmd` runs, as the shell would find it with `path` for PATH:
/// `which`'s lookup, which also asks the kernel whether we may execute it.
fn on_path(cmd: &str, path: &OsStr) -> bool {
    let cwd = env::current_dir().unwrap_or_default();
    which::which_in(cmd, Some(path), cwd).is_ok()
}

// ------------------------------------------------------- reading the plugins

/// Every plugin in the marketplace at `dir` that starts a language server:
/// its id and each server's command line. Claude Code takes a plugin's
/// servers from its marketplace entry, its `.claude-plugin/plugin.json` or
/// its `.lsp.json`; Anthropic's plugins use the first two, Astral's the
/// third. A plugin whose source is elsewhere isn't downloaded until it is
/// installed, so only its marketplace entry is read.
fn read_marketplace(dir: &Path) -> Result<Vec<(String, Vec<Vec<String>>)>> {
    let market: MarketplaceFile = read_json(&dir.join(".claude-plugin/marketplace.json"))?;
    let mut found = Vec::new();
    for plugin in market.plugins.0.into_iter().flatten().filter_map(|p| p.0) {
        let plugin_dir = plugin
            .source
            .0
            .filter(|s| s.starts_with("./"))
            .map(|s| dir.join(s));
        let mut servers = BTreeSet::new();
        servers.extend(command_lines(plugin.lsp_servers.0, plugin_dir.as_deref()));
        if let Some(p) = &plugin_dir {
            if let Ok(manifest) = read_json::<PluginManifest>(&p.join(".claude-plugin/plugin.json"))
            {
                servers.extend(command_lines(manifest.lsp_servers.0, Some(p)));
            }
            if let Ok(file) = read_json::<Servers>(&p.join(".lsp.json")) {
                servers.extend(command_lines(Some(LspServers::Inline(file)), None));
            }
        }
        if !servers.is_empty() {
            found.push((
                format!("{}@{}", plugin.name, market.name),
                servers.into_iter().collect(),
            ));
        }
    }
    Ok(found)
}

/// The command lines of the servers `lspServers` names, reading them from
/// the plugin's directory when it gives a path.
fn command_lines(servers: Option<LspServers>, plugin_dir: Option<&Path>) -> Vec<Vec<String>> {
    let servers = match servers {
        Some(LspServers::Inline(servers)) => servers,
        Some(LspServers::Path(rel)) => match plugin_dir.map(|d| read_json::<Servers>(&d.join(rel)))
        {
            Some(Ok(servers)) => servers,
            _ => return Vec::new(),
        },
        None => return Vec::new(),
    };
    servers
        .into_values()
        .filter_map(|s| s.0)
        .map(|s| std::iter::once(s.command).chain(s.args).collect())
        .collect()
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let raw = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&raw).with_context(|| format!("reading {}", path.display()))
}

/// What cbox reads of a marketplace.json. Fields it has no use for are
/// ignored, and so is any plugin entry it can't make sense of.
#[derive(Deserialize)]
struct MarketplaceFile {
    name: String,
    #[serde(default)]
    plugins: Lenient<Vec<Lenient<MarketplaceEntry>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketplaceEntry {
    name: String,
    /// A path inside the marketplace (`./plugins/x`), or an object for a
    /// plugin kept elsewhere, which reads as nothing here.
    #[serde(default)]
    source: Lenient<String>,
    #[serde(default)]
    lsp_servers: Lenient<LspServers>,
}

/// A plugin's own `.claude-plugin/plugin.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginManifest {
    #[serde(default)]
    lsp_servers: Lenient<LspServers>,
}

/// `lspServers`: the servers by name, or the path of a JSON file holding
/// them, relative to the plugin.
#[derive(Deserialize)]
#[serde(untagged)]
enum LspServers {
    Path(String),
    Inline(Servers),
}

type Servers = BTreeMap<String, Lenient<Server>>;

#[derive(Deserialize)]
struct Server {
    command: String,
    #[serde(default)]
    args: Vec<String>,
}

/// A value that reads as `None` when it doesn't have the expected shape, so
/// one broken plugin or server doesn't hide the rest of a marketplace.
struct Lenient<T>(Option<T>);

impl<T> Default for Lenient<T> {
    fn default() -> Self {
        Lenient(None)
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        Ok(Lenient(serde_json::from_value(value).ok()))
    }
}

// ---------------------------------------------------------- claude plugin

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Marketplace {
    name: String,
    repo: Option<String>,
    url: Option<String>,
    path: Option<String>,
    install_location: PathBuf,
}

impl Marketplace {
    /// Whether this is what `claude plugin marketplace add source` added.
    fn is(&self, source: &str) -> bool {
        let source = source.trim_end_matches('/');
        [&self.repo, &self.url, &self.path]
            .into_iter()
            .flatten()
            .any(|s| s.trim_end_matches('/').eq_ignore_ascii_case(source))
            || self.name == source
    }
}

const LIST_MARKETPLACES: &[&str] = &["plugin", "marketplace", "list", "--json"];
const LIST_PLUGINS: &[&str] = &["plugin", "list", "--json"];

fn parse_marketplaces(out: &[u8]) -> Result<Vec<Marketplace>> {
    serde_json::from_slice(out).context("reading `claude plugin marketplace list --json`")
}

/// The ids of the installed plugins.
fn parse_installed(out: &[u8]) -> Result<BTreeSet<String>> {
    #[derive(Deserialize)]
    struct Plugin {
        id: String,
    }
    let plugins: Vec<Plugin> =
        serde_json::from_slice(out).context("reading `claude plugin list --json`")?;
    Ok(plugins.into_iter().map(|p| p.id).collect())
}

/// Run `claude ARGS` and wait for its output.
fn run(claude: &Path, args: &[&str]) -> Result<Vec<u8>> {
    Claude::start(claude, args)?.output()
}

/// A `claude ARGS` that has been started and not yet waited for, so that
/// several can run at once.
struct Claude {
    handle: duct::Handle,
    args: String,
}

impl Claude {
    fn start(claude: &Path, args: &[&str]) -> Result<Claude> {
        let handle = duct::cmd(claude, args)
            .stdin_null()
            .stdout_capture()
            .stderr_capture()
            .unchecked()
            .start()
            .with_context(|| format!("running {}", claude.display()))?;
        Ok(Claude {
            handle,
            args: args.join(" "),
        })
    }

    /// Its output; on failure, the last line it printed is the error.
    fn output(self) -> Result<Vec<u8>> {
        let out = self.handle.into_output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let last = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            bail!("`claude {}` failed: {}", self.args, last.trim());
        }
        Ok(out.stdout)
    }
}

/// Two sessions starting at once (`cbox attach`) would both add and install,
/// writing the same files; this keeps them one after the other. A box's
/// sessions share its kernel, so the lock holds between them.
/// std's file lock is flock(2), released when the file is dropped.
fn lock(path: &Path) -> Result<File> {
    let f = lock_file(path)?;
    f.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(f)
}

/// [`lock`] if it is free, `None` if another session holds it.
fn try_lock(path: &Path) -> Result<Option<File>> {
    let f = lock_file(path)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

fn lock_path() -> Result<PathBuf> {
    let home = env::var_os("HOME").context("HOME is not set")?;
    Ok(Path::new(&home).join(".cache/cbox/lsp.lock"))
}

fn lock_file(path: &Path) -> Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    Ok(File::create(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn servers_are_found_where_claude_code_looks() {
        let tmp = tempfile::tempdir().unwrap();
        let m = tmp.path().to_path_buf();
        write(
            &m.join(".claude-plugin/marketplace.json"),
            r#"{"name": "mk", "plugins": [
                {"name": "in-entry", "source": "./plugins/in-entry", "strict": false,
                 "lspServers": {"ra": {"command": "rust-analyzer"}}},
                {"name": "in-manifest", "source": "./plugins/in-manifest"},
                {"name": "in-lsp-json", "source": "./plugins/in-lsp-json"},
                {"name": "by-path", "source": "./plugins/by-path",
                 "lspServers": "./servers.json"},
                {"name": "elsewhere", "source": {"source": "github", "repo": "a/b"},
                 "lspServers": {"x": {"command": "x-ls", "args": ["--stdio"]}}},
                {"name": "skills-only", "source": "./plugins/skills-only"}
            ]}"#,
        );
        write(
            &m.join("plugins/in-manifest/.claude-plugin/plugin.json"),
            r#"{"name": "in-manifest", "lspServers": {"py": {"command": "pyright-langserver", "args": ["--stdio"]}}}"#,
        );
        write(
            &m.join("plugins/in-lsp-json/.lsp.json"),
            r#"{"ty": {"command": "uvx", "args": ["ty@latest", "server"]}}"#,
        );
        write(
            &m.join("plugins/by-path/servers.json"),
            r#"{"go": {"command": "gopls"}}"#,
        );
        write(
            &m.join("plugins/skills-only/.claude-plugin/plugin.json"),
            r#"{"name": "skills-only"}"#,
        );
        let s = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(
            read_marketplace(&m).unwrap(),
            vec![
                ("in-entry@mk".to_string(), vec![s(&["rust-analyzer"])]),
                (
                    "in-manifest@mk".to_string(),
                    vec![s(&["pyright-langserver", "--stdio"])]
                ),
                (
                    "in-lsp-json@mk".to_string(),
                    vec![s(&["uvx", "ty@latest", "server"])]
                ),
                ("by-path@mk".to_string(), vec![s(&["gopls"])]),
                ("elsewhere@mk".to_string(), vec![s(&["x-ls", "--stdio"])]),
            ]
        );
    }

    #[test]
    /// What Lenient is for: one entry cbox can't read skips that plugin or
    /// server, not the marketplace.
    fn broken_entries_are_skipped_not_fatal() {
        let tmp = tempfile::tempdir().unwrap();
        let m = tmp.path().to_path_buf();
        write(
            &m.join(".claude-plugin/marketplace.json"),
            r#"{"name": "mk", "owner": {"name": "someone"}, "plugins": [
                42,
                {"source": "./plugins/nameless", "lspServers": {"a": {"command": "a-ls"}}},
                {"name": "wrong-type", "lspServers": 42},
                {"name": "half", "strict": false, "lspServers": {
                    "no-command": {"args": ["--stdio"]},
                    "odd-args": {"command": "odd-ls", "args": ["--stdio", 7]},
                    "fine": {"command": "fine-ls", "args": ["--stdio"]}
                }},
                {"name": "elsewhere", "source": {"source": "url", "url": "https://x"},
                 "lspServers": {"x": {"command": "x-ls"}}}
            ]}"#,
        );
        let s = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(
            read_marketplace(&m).unwrap(),
            vec![
                ("half@mk".to_string(), vec![s(&["fine-ls", "--stdio"])]),
                ("elsewhere@mk".to_string(), vec![s(&["x-ls"])]),
            ]
        );
    }

    #[test]
    fn marketplaces_are_recognised_by_what_added_them() {
        let m = |repo: Option<&str>, path: Option<&str>| Marketplace {
            name: "astral-sh".into(),
            repo: repo.map(String::from),
            url: None,
            path: path.map(String::from),
            install_location: PathBuf::new(),
        };
        let gh = m(Some("astral-sh/claude-code-plugins"), None);
        assert!(gh.is("astral-sh/claude-code-plugins"));
        assert!(gh.is("Astral-sh/Claude-Code-Plugins/"));
        assert!(gh.is("astral-sh"));
        assert!(!gh.is("anthropics/claude-plugins-official"));
        assert!(m(None, Some("/srv/market")).is("/srv/market"));
    }

    fn helper(script: &str, deadline: Instant) -> Prepared {
        let config = Config {
            claude: PathBuf::from("/nonexistent"),
            marketplaces: Vec::new(),
            wait_seconds: 1,
        };
        Prepared::spawn(duct::cmd("sh", ["-c", script]), deadline, config).unwrap()
    }

    #[test]
    fn a_helper_past_the_deadline_carries_on() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().to_path_buf();
        let done = d.join("done");
        let script = format!("sleep 1; touch '{}'; echo '[]'", done.display());
        let started = Instant::now();
        let h = helper(&script, started + Duration::from_millis(100));
        assert_eq!(h.wait(), None);
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "waited past the deadline"
        );
        drop(h); // what cbox-enter does, before it becomes the session
        let until = Instant::now() + Duration::from_secs(10);
        while !done.exists() && Instant::now() < until {
            sleep(Duration::from_millis(50));
        }
        assert!(done.exists(), "the helper was stopped with its handle");
    }

    #[test]
    fn a_report_bigger_than_a_pipe_arrives_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().to_path_buf();
        let report: Vec<Candidate> = (0..3000)
            .map(|i| Candidate {
                id: format!("plugin-{i}@market"),
                installed: false,
                servers: vec![vec!["some-language-server".into(), "--stdio".into()]],
            })
            .collect();
        let file = d.join("report.json");
        fs::write(&file, serde_json::to_vec(&report).unwrap()).unwrap();
        assert!(fs::metadata(&file).unwrap().len() > 64 * 1024);
        let script = format!("cat '{}'", file.display());
        let h = helper(&script, Instant::now() + Duration::from_secs(10));
        assert_eq!(h.wait(), Some(report));
    }

    #[test]
    fn a_deadline_already_past_does_not_wait() {
        let started = Instant::now();
        let h = helper("sleep 5", started);
        assert_eq!(h.wait(), None);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_held_lock_is_skipped_not_waited_for() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().to_path_buf();
        let path = d.join("cache/lsp.lock");
        let held = lock(&path).unwrap();
        let started = Instant::now();
        assert!(try_lock(&path).unwrap().is_none());
        assert!(started.elapsed() < Duration::from_millis(500), "it waited");
        drop(held);
        assert!(try_lock(&path).unwrap().is_some());
    }

    #[test]
    fn the_config_is_read_strictly() {
        let c: Config =
            serde_json::from_str(r#"{"claude": "/c", "marketplaces": ["a/b"], "waitSeconds": 10}"#)
                .unwrap();
        assert_eq!((c.marketplaces.len(), c.wait_seconds), (1, 10));
        assert!(serde_json::from_str::<Config>(
            r#"{"claude": "/c", "marketplaces": [], "waitSeconds": 1, "x": 1}"#
        )
        .is_err());
    }
}
