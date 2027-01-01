//! Machine-readable command line entry points for the brain.
mod adapter;
mod addon;
pub(crate) mod archive;
mod auth;
mod config_cmd;
mod doctor;
mod import;
mod init;
mod library;
mod plugin;
pub(crate) mod qr;
mod service;
mod setup_cmd;
mod stdin_secret;
mod tv;
mod uninstall;
mod update;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::{Client, RequestBuilder, Response, StatusCode, header::HeaderValue};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::Url;
use velvet_mcp::is_loopback;

use crate::config::{BrainConfig, CliOptions};

const HELP: &str = "Usage: velvet-brain [COMMAND] [OPTIONS]

Commands:
  serve                     Run the brain (default)
  setup                     Guided first run: init, service, ffmpeg check, setup link + QR
  init                      Create local config and secrets files
  doctor                    Inspect setup, providers, and devices
  config get|set            Read effective config or edit velvet.toml
  addon list|add|import|remove  Manage custom Stremio addons or import from AIOManager (secrets via stdin)
  library list|test|add|update|remove|rescan  Manage [[local_libraries]] folders
  adapter list|add|remove|test|sync  Manage Jellyfin, Plex, and WebDAV media-server adapters
  plugin list|install|remove  Manage Wasm components in brain.plugins_dir
  auth realdebrid|trakt      Authorize a provider using a device code
  setup-url                 Mint a short-lived browser setup link
  pair-url                  Mint a short-lived single-use browser pairing link
  service install|status|restart|uninstall  Manage the per-user background service
  update                    Check for or install a verified release
  uninstall                 Stop/remove service & binary (keeps data unless --purge-data)
  tv discover|sideload|profile  Find TVs, install the Velvet APK, or update a TV profile
  import redlight|json      Import watch history
  mcp                       Run the MCP server for AI agents (stdio or --http ADDR)

Options:
  --config PATH             Config file (credentialed clients default to the user config or Docker's /config)
  --json                    Write one JSON result to stdout
  -h, --help                Show help (also available on each command)
  -V, --version             Print version

For remote Brain commands, set VELVET_BRAIN_URL to the Brain origin alongside
your token. An explicit --brain at another origin does not receive those tokens.";

pub enum Command {
    Serve(CliOptions),
    Setup {
        no_service: bool,
        no_open: bool,
        non_interactive: bool,
    },
    Init,
    Doctor {
        brain: Option<Url>,
        probe: bool,
    },
    ConfigGet(Option<config_cmd::Key>),
    ConfigSet(config_cmd::Key, toml_edit::Value),
    AddonList {
        probe: bool,
    },
    AddonAdd(addon::AddOptions),
    AddonImport(addon::ImportOptions),
    AddonRemove(String),
    Library {
        brain: Option<Url>,
        action: library::LibraryAction,
    },
    AdapterList {
        probe: bool,
    },
    AdapterAdd(adapter::AddOptions),
    AdapterRemove(String),
    AdapterTest(String),
    AdapterSync {
        id: String,
        brain: Option<Url>,
    },
    PluginList,
    PluginInstall {
        source: String,
        sha256: Option<[u8; 32]>,
    },
    PluginRemove(String),
    Auth {
        brain: Option<Url>,
        provider: String,
        request: velvet_proto::DeviceAuthStartRequest,
        no_wait: bool,
    },
    AuthPoll {
        brain: Option<Url>,
        provider: String,
        session_id: String,
    },
    SetupUrl(Option<Url>),
    PairUrl(Option<Url>),
    Service {
        action: service::ServiceAction,
        kind: Option<service::Kind>,
    },
    Update(update::UpdateOptions),
    Uninstall {
        purge_data: bool,
        dry_run: bool,
        yes: bool,
        keep_binary: bool,
        service_kind: Option<service::Kind>,
    },
    TvDiscover,
    TvSideload {
        host: String,
        apk: Option<PathBuf>,
        brain_url: Option<Url>,
    },
    TvProfile {
        device_id: String,
        patch: velvet_proto::DeviceProfilePatchRequest,
        brain: Option<Url>,
    },
    Import(import::Options),
    Mcp {
        brain: Option<Url>,
        http: Option<String>,
        allow_non_loopback: bool,
    },
    Help(&'static str),
    Version,
}

pub struct Invocation {
    pub command: Command,
    pub json: bool,
    config_path: Option<PathBuf>,
}

#[derive(Clone, Copy)]
struct Spec {
    name: &'static str,
    usage: &'static str,
    options: &'static [&'static str],
    flags: &'static [&'static str],
}

const SPECS: &[Spec] = &[
    Spec {
        name: "serve",
        usage: "serve [--bind ADDR] [--data-dir PATH] [--plugins-dir PATH] [--log-file PATH] [--no-web-remote]",
        options: &["--bind", "--data-dir", "--plugins-dir", "--log-file"],
        flags: &["--no-web-remote"],
    },
    Spec {
        name: "setup",
        usage: "setup [--no-service] [--no-open] [--non-interactive]",
        options: &[],
        flags: &["--no-service", "--no-open", "--non-interactive"],
    },
    Spec {
        name: "init",
        usage: "init",
        options: &[],
        flags: &[],
    },
    Spec {
        name: "doctor",
        usage: "doctor [--brain URL] [--probe]\n       --probe checks providers and samples addon streams without starting playback.",
        options: &["--brain"],
        flags: &["--probe"],
    },
    Spec {
        name: "config",
        usage: "config get [KEY]\n       velvet-brain config set KEY VALUE",
        options: &[],
        flags: &[],
    },
    Spec {
        name: "addon",
        usage: "addon list [--probe]\n       velvet-brain addon add ID [--name NAME] [--allow-private-network] [--allow-p2p-engine] [--timeout-ms N] [--no-validate] < url.txt\n       velvet-brain addon import aiomanager [--url URL] [--allow-private-network] [--dry-run] [--include-disabled] [--timeout-ms N] [--no-validate] < apikey.txt\n       velvet-brain addon remove ID\n       Secrets (addon URL or AIOManager API key) are read from stdin (hidden prompt on a terminal), never from arguments.\n       --allow-p2p-engine lets an addon's own engine stream torrents, which download on the connection the addon runs on. Velvet refuses those streams without it.",
        options: &["--name", "--timeout-ms", "--url"],
        flags: &[
            "--probe",
            "--allow-private-network",
            "--allow-p2p-engine",
            "--no-validate",
            "--dry-run",
            "--include-disabled",
        ],
    },
    Spec {
        name: "library",
        usage: "library list [--brain URL]\n       velvet-brain library test PATH [--id ID] [--removable] [--sentinel NAME] [--brain URL]\n       velvet-brain library add PATH --name NAME --kind <movies|series|anime|mixed|videos> [--id ID] [--disabled] [--removable] [--sentinel NAME] [--nfo-precedence <fallback|prefer-nfo>] [--own-tab] [--brain URL]\n       velvet-brain library update ID [--path PATH] [--name NAME] [--kind KIND] [--enable|--disable] [--removable|--fixed] [--sentinel NAME|--clear-sentinel] [--nfo-precedence <fallback|prefer-nfo>] [--own-tab|--no-own-tab] [--brain URL]\n       velvet-brain library remove ID [--brain URL]\n       velvet-brain library rescan [ID] [--brain URL]",
        options: &[
            "--brain",
            "--id",
            "--name",
            "--kind",
            "--path",
            "--sentinel",
            "--nfo-precedence",
        ],
        flags: &[
            "--disabled",
            "--enable",
            "--disable",
            "--removable",
            "--fixed",
            "--clear-sentinel",
            "--own-tab",
            "--no-own-tab",
        ],
    },
    Spec {
        name: "adapter",
        usage: "adapter list [--probe]\n       velvet-brain adapter add ID --kind jellyfin|plex|webdav --url URL [--name NAME] [--username USER] [--user-id UID] [--allow-private-network] [--sync-watch-state] [--import-watch-state] [--tab-libraries NAME,...] [--timeout-ms N] [--no-validate] < token.txt\n       velvet-brain adapter test ID\n       velvet-brain adapter sync ID [--brain URL]\n       velvet-brain adapter remove ID\n       Credentials (token/password) are read from stdin (hidden prompt on a terminal), never from arguments.",
        options: &[
            "--kind",
            "--url",
            "--name",
            "--username",
            "--user-id",
            "--tab-libraries",
            "--timeout-ms",
            "--brain",
        ],
        flags: &[
            "--probe",
            "--allow-private-network",
            "--sync-watch-state",
            "--import-watch-state",
            "--no-validate",
        ],
    },
    Spec {
        name: "plugin",
        usage: "plugin list\n       velvet-brain plugin install SOURCE [--sha256 HEX]\n       velvet-brain plugin remove ID\n       SOURCE can be a local component/directory/archive, or a public HTTPS URL (verified via --sha256 or sibling SHA256SUMS.txt).",
        options: &["--sha256"],
        flags: &[],
    },
    Spec {
        name: "auth",
        usage: "auth <realdebrid|trakt> [--brain URL] [--client-id ID] [--no-wait]\n       velvet-brain auth poll <realdebrid|trakt> SESSION_ID [--brain URL]\n       Use VELVET_TRAKT_CLIENT_SECRET with a loopback Brain. Configure it on the Brain host for remote use.",
        options: &["--brain", "--client-id"],
        flags: &["--no-wait"],
    },
    Spec {
        name: "setup-url",
        usage: "setup-url [--brain URL]",
        options: &["--brain"],
        flags: &[],
    },
    Spec {
        name: "pair-url",
        usage: "pair-url [--brain URL]",
        options: &["--brain"],
        flags: &[],
    },
    Spec {
        name: "service",
        usage: "service install [--systemd|--launchd|--schtasks] [--print-only]\n       velvet-brain service status|restart|uninstall [--systemd|--launchd|--schtasks]",
        options: &[],
        flags: &["--systemd", "--launchd", "--schtasks", "--print-only"],
    },
    Spec {
        name: "update",
        usage: "update [--check] [--version TAG] [--allow-downgrade] [--no-restart]",
        options: &["--version", "--to"],
        flags: &["--check", "--allow-downgrade", "--no-restart"],
    },
    Spec {
        name: "uninstall",
        usage: "uninstall [--purge-data] [--dry-run] [--yes] [--keep-binary] [--systemd|--launchd|--schtasks]",
        options: &[],
        flags: &[
            "--purge-data",
            "--dry-run",
            "--yes",
            "--keep-binary",
            "--systemd",
            "--launchd",
            "--schtasks",
        ],
    },
    Spec {
        name: "tv",
        usage: "tv discover\n       velvet-brain tv sideload HOST [--apk PATH] [--brain-url URL]\n       velvet-brain tv profile DEVICE_ID --audio-output <optical_spdif|hdmi_earc|stereo_pcm> [--max-bitrate-mbps N] [--name NAME] [--brain URL]",
        options: &[
            "--apk",
            "--brain-url",
            "--audio-output",
            "--max-bitrate-mbps",
            "--name",
            "--brain",
        ],
        flags: &[],
    },
    Spec {
        name: "import",
        usage: "import <redlight|json> PATH [--brain URL] [--dry-run] [--batch-size N] [--dump-json PATH]\n       Use - for JSON input on stdin. VELVET_BEARER_TOKEN or VELVET_TOKEN can supply a bearer token.",
        options: &["--brain", "--batch-size", "--dump-json"],
        flags: &["--dry-run"],
    },
    Spec {
        name: "mcp",
        usage: "mcp [--brain URL] [--http ADDR] [--allow-non-loopback]\n       Default transport is stdio. Pass --http 127.0.0.1:<port> for opt-in Streamable HTTP on /mcp.\n       Inbound HTTP auth (required with --http): VELVET_MCP_TOKEN or <data_dir>/mcp.token (0600 / private ACL).\n       Outbound credentials can come from VELVET_BEARER_TOKEN, VELVET_TOKEN, VELVET_SETUP_TOKEN, or VELVET_ADMIN_TOKEN.\n       For a remote Brain, set VELVET_BRAIN_URL to its origin alongside your token.",
        options: &["--brain", "--http"],
        flags: &["--allow-non-loopback"],
    },
];

impl Invocation {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut spec = None;
        let mut positionals = Vec::new();
        let mut options = HashMap::new();
        let mut json = false;
        let mut positional_only = false;
        let mut help = false;
        let mut version = false;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if !positional_only {
                match arg.as_str() {
                    "--" => {
                        positional_only = true;
                        continue;
                    }
                    "--help" | "-h" => {
                        help = true;
                        continue;
                    }
                    "-V" => {
                        version = true;
                        continue;
                    }
                    "--version"
                        if !spec.is_some_and(|s: &Spec| s.options.contains(&"--version")) =>
                    {
                        version = true;
                        continue;
                    }
                    "--json" => {
                        json = true;
                        continue;
                    }
                    _ => {}
                }
                let signed_number = arg.strip_prefix('-').is_some_and(|tail| {
                    !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
                });
                if arg.starts_with('-') && arg != "-" && !signed_number {
                    let (name, attached) = arg
                        .split_once('=')
                        .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
                    let candidate: &Spec = spec.unwrap_or(&SPECS[0]);
                    let option = std::iter::once(&"--config")
                        .chain(candidate.options)
                        .find(|key| **key == name);
                    if let Some(&key) = option {
                        let value = attached
                            .or_else(|| {
                                args.next()
                                    .map(String::as_str)
                                    .filter(|value| !value.starts_with("--"))
                            })
                            .filter(|value| !value.is_empty())
                            .with_context(|| format!("{key} requires a value"))?;
                        options.insert(key, value.to_owned());
                    } else if let Some(&key) = candidate
                        .flags
                        .iter()
                        .find(|key| **key == name && attached.is_none())
                    {
                        options.insert(key, String::new());
                    } else {
                        bail!("unknown option or option is out of place");
                    }
                    continue;
                }
            }
            if spec.is_none() {
                spec = Some(
                    SPECS
                        .iter()
                        .find(|entry| entry.name == arg)
                        .context("unknown command")?,
                );
            } else {
                positionals.push(arg.as_str());
            }
        }

        let config_path = options.remove("--config").map(PathBuf::from);
        let command = if help {
            Command::Help(spec.map_or(HELP, |entry| entry.usage))
        } else if version {
            Command::Version
        } else {
            let spec = spec.unwrap_or(&SPECS[0]);
            if options
                .keys()
                .any(|k| !spec.options.contains(k) && !spec.flags.contains(k))
            {
                bail!("serve options are only available with serve");
            }
            match (spec.name, positionals.as_slice()) {
                ("serve", []) => Command::Serve(CliOptions {
                    config_path: config_path.clone(),
                    bind_addr: options.remove("--bind"),
                    data_dir: options.remove("--data-dir").map(PathBuf::from),
                    plugins_dir: options.remove("--plugins-dir").map(PathBuf::from),
                    log_file: options.remove("--log-file").map(PathBuf::from),
                    no_web_remote: options.contains_key("--no-web-remote"),
                }),
                ("setup", []) => Command::Setup {
                    no_service: options.contains_key("--no-service"),
                    no_open: options.contains_key("--no-open"),
                    non_interactive: options.contains_key("--non-interactive"),
                },
                ("init", []) => Command::Init,
                ("doctor", []) => Command::Doctor {
                    brain: take_url(&mut options, "--brain")?,
                    probe: options.contains_key("--probe"),
                },
                ("config", ["get"]) => Command::ConfigGet(None),
                ("config", ["get", key]) => Command::ConfigGet(Some(key.parse()?)),
                ("config", ["set", key, value]) => {
                    let key: config_cmd::Key = key.parse()?;
                    Command::ConfigSet(key, key.parse_value(value)?)
                }
                ("addon", ["list"]) if !options.keys().any(|k| *k != "--probe") => {
                    Command::AddonList {
                        probe: options.contains_key("--probe"),
                    }
                }
                ("addon", ["add", id])
                    if !options.keys().any(|k| {
                        matches!(*k, "--probe" | "--url" | "--dry-run" | "--include-disabled")
                    }) =>
                {
                    Command::AddonAdd(addon::AddOptions {
                        id: addon::checked_id(id)?,
                        name: options.remove("--name"),
                        allow_private_network: options.contains_key("--allow-private-network"),
                        allow_p2p_engine: options.contains_key("--allow-p2p-engine"),
                        timeout_ms: options
                            .remove("--timeout-ms")
                            .map(|raw| addon::checked_timeout(&raw))
                            .transpose()?,
                        validate: !options.contains_key("--no-validate"),
                    })
                }
                ("addon", ["import", "aiomanager"])
                    if !options
                        .keys()
                        .any(|k| matches!(*k, "--probe" | "--name" | "--allow-p2p-engine")) =>
                {
                    Command::AddonImport(addon::ImportOptions {
                        url: options.remove("--url"),
                        allow_private_network: options.contains_key("--allow-private-network"),
                        dry_run: options.contains_key("--dry-run"),
                        include_disabled: options.contains_key("--include-disabled"),
                        timeout_ms: options
                            .remove("--timeout-ms")
                            .map(|raw| addon::checked_timeout(&raw))
                            .transpose()?,
                        validate: !options.contains_key("--no-validate"),
                    })
                }
                ("addon", ["remove", id]) if options.is_empty() => {
                    Command::AddonRemove(addon::checked_id(id)?)
                }
                ("library", ["list"]) => {
                    let brain = take_url(&mut options, "--brain")?;
                    if !options.is_empty() {
                        bail!("library list accepts only --brain");
                    }
                    Command::Library {
                        brain,
                        action: library::LibraryAction::List,
                    }
                }
                ("library", ["test", path]) => {
                    let brain = take_url(&mut options, "--brain")?;
                    let id = options.remove("--id");
                    let sentinel = options.remove("--sentinel");
                    let removable = options.remove("--removable").is_some();
                    if !options.is_empty() {
                        bail!("unexpected option for library test");
                    }
                    Command::Library {
                        brain,
                        action: library::LibraryAction::Test {
                            path: (*path).into(),
                            id,
                            removable,
                            sentinel,
                        },
                    }
                }
                ("library", ["add", path]) => {
                    let brain = take_url(&mut options, "--brain")?;
                    let name = options
                        .remove("--name")
                        .context("library add requires --name NAME")?;
                    let kind_raw = options.remove("--kind").context(
                        "library add requires --kind <movies|series|anime|mixed|videos>",
                    )?;
                    let kind = crate::local::LocalLibraryKind::parse(&kind_raw)
                        .context("--kind must be movies, series, anime, mixed, or videos")?;
                    let id = options.remove("--id");
                    let sentinel = options.remove("--sentinel");
                    let enabled = options.remove("--disabled").is_none();
                    let removable = options.remove("--removable").is_some();
                    let nfo_precedence = take_nfo_precedence(&mut options)?.unwrap_or_default();
                    let own_tab = options.remove("--own-tab").is_some();
                    if !options.is_empty() {
                        bail!("unexpected option for library add");
                    }
                    Command::Library {
                        brain,
                        action: library::LibraryAction::Add {
                            path: (*path).into(),
                            name,
                            kind,
                            id,
                            enabled,
                            removable,
                            sentinel,
                            nfo_precedence,
                            own_tab,
                        },
                    }
                }
                ("library", ["update", id]) => {
                    let brain = take_url(&mut options, "--brain")?;
                    let name = options.remove("--name");
                    let path = options.remove("--path");
                    let kind = options
                        .remove("--kind")
                        .map(|raw| {
                            crate::local::LocalLibraryKind::parse(&raw)
                                .context("--kind must be movies, series, anime, mixed, or videos")
                        })
                        .transpose()?;
                    let enable_flag = options.remove("--enable").is_some();
                    let disable_flag = options.remove("--disable").is_some();
                    if enable_flag && disable_flag {
                        bail!("choose only one of --enable or --disable");
                    }
                    let enabled = if enable_flag {
                        Some(true)
                    } else if disable_flag {
                        Some(false)
                    } else {
                        None
                    };
                    let rem_flag = options.remove("--removable").is_some();
                    let fixed_flag = options.remove("--fixed").is_some();
                    if rem_flag && fixed_flag {
                        bail!("choose only one of --removable or --fixed");
                    }
                    let removable = if rem_flag {
                        Some(true)
                    } else if fixed_flag {
                        Some(false)
                    } else {
                        None
                    };
                    let set_sentinel = options.remove("--sentinel");
                    let clear_sentinel = options.remove("--clear-sentinel").is_some();
                    if set_sentinel.is_some() && clear_sentinel {
                        bail!("choose only one of --sentinel or --clear-sentinel");
                    }
                    let sentinel = if clear_sentinel {
                        Some(None)
                    } else {
                        set_sentinel.map(Some)
                    };
                    let nfo_precedence = take_nfo_precedence(&mut options)?;
                    let own_tab = options.remove("--own-tab").is_some();
                    let shared_tabs = options.remove("--no-own-tab").is_some();
                    if own_tab && shared_tabs {
                        bail!("choose only one of --own-tab or --no-own-tab");
                    }
                    let own_tab = (own_tab || shared_tabs).then_some(own_tab);
                    if !options.is_empty() {
                        bail!("unexpected option for library update");
                    }
                    Command::Library {
                        brain,
                        action: library::LibraryAction::Update {
                            id: (*id).into(),
                            name,
                            path,
                            kind,
                            enabled,
                            removable,
                            sentinel,
                            nfo_precedence,
                            own_tab,
                        },
                    }
                }
                ("library", ["remove", id]) => {
                    let brain = take_url(&mut options, "--brain")?;
                    if !options.is_empty() {
                        bail!("library remove accepts only --brain");
                    }
                    Command::Library {
                        brain,
                        action: library::LibraryAction::Remove { id: (*id).into() },
                    }
                }
                ("library", ["rescan"]) => {
                    let brain = take_url(&mut options, "--brain")?;
                    if !options.is_empty() {
                        bail!("library rescan accepts only --brain");
                    }
                    Command::Library {
                        brain,
                        action: library::LibraryAction::Rescan { id: None },
                    }
                }
                ("library", ["rescan", id]) => {
                    let brain = take_url(&mut options, "--brain")?;
                    if !options.is_empty() {
                        bail!("library rescan accepts only --brain");
                    }
                    Command::Library {
                        brain,
                        action: library::LibraryAction::Rescan {
                            id: Some((*id).into()),
                        },
                    }
                }
                ("adapter", ["list"]) if !options.keys().any(|k| *k != "--probe") => {
                    Command::AdapterList {
                        probe: options.contains_key("--probe"),
                    }
                }
                ("adapter", ["add", id])
                    if !options.contains_key("--probe") && !options.contains_key("--brain") =>
                {
                    let kind_raw = options.remove("--kind").ok_or_else(|| {
                        anyhow!("adapter add requires --kind jellyfin|plex|webdav")
                    })?;
                    let url = options
                        .remove("--url")
                        .ok_or_else(|| anyhow!("adapter add requires --url URL"))?;
                    Command::AdapterAdd(adapter::AddOptions {
                        id: adapter::checked_id(id)?,
                        kind: adapter::checked_kind(&kind_raw)?,
                        url,
                        name: options.remove("--name"),
                        username: options.remove("--username"),
                        user_id: options.remove("--user-id"),
                        allow_private_network: options.contains_key("--allow-private-network"),
                        sync_watch_state: options.contains_key("--sync-watch-state"),
                        import_watch_state: options.contains_key("--import-watch-state"),
                        tab_libraries: options
                            .remove("--tab-libraries")
                            .iter()
                            .flat_map(|raw| raw.split(','))
                            .filter_map(velvet_plugins::sanitize_label)
                            .collect(),
                        timeout_ms: options
                            .remove("--timeout-ms")
                            .map(|raw| adapter::checked_timeout(&raw))
                            .transpose()?,
                        validate: !options.contains_key("--no-validate"),
                    })
                }
                ("adapter", ["remove", id]) if options.is_empty() => {
                    Command::AdapterRemove(adapter::checked_id(id)?)
                }
                ("adapter", ["test", id]) if options.is_empty() => {
                    Command::AdapterTest(adapter::checked_id(id)?)
                }
                ("adapter", ["sync", id]) if !options.keys().any(|k| *k != "--brain") => {
                    Command::AdapterSync {
                        id: adapter::checked_id(id)?,
                        brain: take_url(&mut options, "--brain")?,
                    }
                }
                ("plugin", ["list"]) if options.is_empty() => Command::PluginList,
                ("plugin", ["install", source]) => Command::PluginInstall {
                    source: (*source).into(),
                    sha256: options
                        .remove("--sha256")
                        .map(|raw| {
                            let mut hash = [0; 32];
                            hex::decode_to_slice(raw, &mut hash)
                                .context("--sha256 requires exactly 64 hexadecimal digits")?;
                            Ok::<_, anyhow::Error>(hash)
                        })
                        .transpose()?,
                },
                ("plugin", ["remove", id]) if options.is_empty() => {
                    Command::PluginRemove(plugin::checked_id(id)?.into())
                }
                ("auth", [provider @ ("realdebrid" | "trakt")]) => Command::Auth {
                    brain: take_url(&mut options, "--brain")?,
                    provider: (*provider).into(),
                    request: velvet_proto::DeviceAuthStartRequest {
                        client_id: options.remove("--client-id"),
                        client_secret: None,
                    },
                    no_wait: options.contains_key("--no-wait"),
                },
                ("auth", ["poll", provider @ ("realdebrid" | "trakt"), session_id]) => {
                    Command::AuthPoll {
                        brain: take_url(&mut options, "--brain")?,
                        provider: (*provider).into(),
                        session_id: (*session_id).into(),
                    }
                }
                ("setup-url", []) => Command::SetupUrl(take_url(&mut options, "--brain")?),
                ("pair-url", []) => Command::PairUrl(take_url(&mut options, "--brain")?),
                ("service", [sub @ ("install" | "status" | "restart" | "uninstall")]) => {
                    let chosen: Vec<service::Kind> = [
                        ("--systemd", service::Kind::Systemd),
                        ("--launchd", service::Kind::Launchd),
                        ("--schtasks", service::Kind::Schtasks),
                    ]
                    .into_iter()
                    .filter(|(flag, _)| options.contains_key(flag))
                    .map(|(_, kind)| kind)
                    .collect();
                    if chosen.len() > 1 {
                        bail!("choose only one of --systemd, --launchd, or --schtasks");
                    }
                    let print_only = options.contains_key("--print-only");
                    if print_only && *sub != "install" {
                        bail!("--print-only is only valid with `service install`");
                    }
                    let action = match *sub {
                        "install" => service::ServiceAction::Install { print_only },
                        "status" => service::ServiceAction::Status,
                        "restart" => service::ServiceAction::Restart,
                        "uninstall" => service::ServiceAction::Uninstall,
                        _ => unreachable!(),
                    };
                    Command::Service {
                        action,
                        kind: chosen.first().copied(),
                    }
                }
                ("update", []) => {
                    let v1 = options.remove("--version");
                    let v2 = options.remove("--to");
                    if v1.is_some() && v2.is_some() {
                        bail!("specify only one of --version or --to");
                    }
                    Command::Update(update::UpdateOptions {
                        check_only: options.contains_key("--check"),
                        version: v1.or(v2),
                        allow_downgrade: options.contains_key("--allow-downgrade"),
                        no_restart: options.contains_key("--no-restart"),
                    })
                }
                ("uninstall", []) => {
                    let chosen: Vec<service::Kind> = [
                        ("--systemd", service::Kind::Systemd),
                        ("--launchd", service::Kind::Launchd),
                        ("--schtasks", service::Kind::Schtasks),
                    ]
                    .into_iter()
                    .filter(|(flag, _)| options.contains_key(flag))
                    .map(|(_, kind)| kind)
                    .collect();
                    if chosen.len() > 1 {
                        bail!("choose only one of --systemd, --launchd, or --schtasks");
                    }
                    Command::Uninstall {
                        purge_data: options.contains_key("--purge-data"),
                        dry_run: options.contains_key("--dry-run"),
                        yes: options.contains_key("--yes"),
                        keep_binary: options.contains_key("--keep-binary"),
                        service_kind: chosen.first().copied(),
                    }
                }
                ("tv", ["discover"]) if options.is_empty() => Command::TvDiscover,
                ("tv", ["sideload", host])
                    if options
                        .keys()
                        .all(|k| matches!(*k, "--apk" | "--brain-url")) =>
                {
                    Command::TvSideload {
                        host: tv::serial(host)?,
                        apk: options.remove("--apk").map(PathBuf::from),
                        brain_url: take_url(&mut options, "--brain-url")?,
                    }
                }
                ("tv", ["profile", device_id]) => {
                    let brain = take_url(&mut options, "--brain")?;
                    let patch = tv::profile_patch(&mut options)?;
                    if !options.is_empty() {
                        bail!("unexpected option for tv profile");
                    }
                    Command::TvProfile {
                        device_id: tv::profile_device_id(device_id)?,
                        patch,
                        brain,
                    }
                }
                ("import", [format @ ("redlight" | "json"), path]) => {
                    let batch_size = options
                        .get("--batch-size")
                        .map_or(Some(500), |raw| raw.parse::<usize>().ok())
                        .filter(|n| (1..=5_000).contains(n))
                        .context("--batch-size must be an integer between 1 and 5000")?;
                    let dump_json = options.remove("--dump-json").map(PathBuf::from);
                    if json && dump_json.as_deref() == Some(Path::new("-")) {
                        bail!("use --dump-json PATH with --json to keep stdout as one result");
                    }
                    Command::Import(import::Options {
                        format: if *format == "redlight" {
                            import::Format::Redlight
                        } else {
                            import::Format::Json
                        },
                        path: PathBuf::from(path),
                        brain: take_url(&mut options, "--brain")?,
                        dry_run: options.contains_key("--dry-run"),
                        batch_size,
                        dump_json,
                    })
                }
                ("mcp", []) => {
                    let http = options.remove("--http");
                    let allow_non_loopback = options.contains_key("--allow-non-loopback");
                    if allow_non_loopback && http.is_none() {
                        bail!("--allow-non-loopback can only be used with --http");
                    }
                    Command::Mcp {
                        brain: take_url(&mut options, "--brain")?,
                        http,
                        allow_non_loopback,
                    }
                }
                _ => bail!(
                    "usage: velvet-brain {} [--config PATH] [--json]",
                    spec.usage
                ),
            }
        };
        Ok(Self {
            command,
            json,
            config_path,
        })
    }

    pub async fn run(self) -> Result<u8> {
        let Self {
            command,
            json,
            config_path,
        } = self;
        let cli = CliOptions {
            config_path,
            ..Default::default()
        };
        let result = match command {
            Command::Serve(_) => bail!("serve must be dispatched by the binary"),
            Command::Setup {
                no_service,
                no_open,
                non_interactive,
            } => {
                setup_cmd::run(
                    &cli,
                    setup_cmd::SetupOptions {
                        no_service,
                        no_open,
                        non_interactive,
                        json,
                    },
                )
                .await?
            }
            Command::Init => init::run(&cli)?,
            Command::Doctor { brain, probe } => doctor::run(&cli, brain, probe).await?,
            Command::ConfigGet(key) => config_cmd::get(&cli, key)?,
            Command::ConfigSet(key, value) => config_cmd::set(&cli, key, value)?,
            Command::AddonList { probe } => addon::list(&cli, probe).await?,
            Command::AddonAdd(options) => addon::add(&cli, options).await?,
            Command::AddonImport(options) => addon::import_aiomanager(&cli, options).await?,
            Command::AddonRemove(id) => addon::remove(&cli, id).await?,
            Command::Library { brain, action } => library::run(&cli, brain, action).await?,
            Command::AdapterList { probe } => adapter::list(&cli, probe).await?,
            Command::AdapterAdd(options) => adapter::add(&cli, options).await?,
            Command::AdapterRemove(id) => adapter::remove(&cli, id).await?,
            Command::AdapterTest(id) => adapter::test(&cli, id).await?,
            Command::AdapterSync { id, brain } => adapter::sync_cmd(&cli, id, brain).await?,
            Command::PluginList => plugin::list(&cli).await?,
            Command::PluginInstall { source, sha256 } => {
                plugin::install(&cli, &source, sha256).await?
            }
            Command::PluginRemove(id) => plugin::remove(&cli, &id).await?,
            Command::Auth {
                brain,
                provider,
                request,
                no_wait,
            } => auth::run(&cli, brain, provider, request, no_wait).await?,
            Command::AuthPoll {
                brain,
                provider,
                session_id,
            } => auth::poll(&cli, brain, provider, session_id).await?,
            Command::SetupUrl(brain) => auth::setup_url(&cli, brain).await?,
            Command::PairUrl(brain) => auth::pair_url(&cli, brain).await?,
            Command::Service { action, kind } => service::run(&cli, action, kind).await?,
            Command::Update(options) => update::run(&cli, options).await?,
            Command::Uninstall {
                purge_data,
                dry_run,
                yes,
                keep_binary,
                service_kind,
            } => {
                uninstall::run(
                    &cli,
                    uninstall::UninstallOptions {
                        purge_data,
                        dry_run,
                        yes,
                        keep_binary,
                        service_kind,
                        json,
                    },
                )
                .await?
            }
            Command::TvDiscover => tv::discover().await?,
            Command::TvSideload {
                host,
                apk,
                brain_url,
            } => tv::sideload(host, apk, brain_url).await?,
            Command::TvProfile {
                device_id,
                patch,
                brain,
            } => tv::profile(&cli, device_id, patch, brain).await?,
            Command::Import(options) => import::run(&cli, options).await?,
            Command::Mcp {
                brain,
                http,
                allow_non_loopback,
            } => {
                let (base, loaded) = brain_target(&cli, brain)?;
                let mut config = velvet_mcp::McpConfig::from_env_for_brain(Some(base.as_str()));
                if config.admin_token.is_none() {
                    config.admin_token_path = local_admin_token_path(&base, loaded.as_ref());
                }
                if let Some(bind_raw) = http {
                    let bind_addr =
                        velvet_mcp::parse_http_bind_addr(&bind_raw, allow_non_loopback)?;
                    let token_path = loaded
                        .as_ref()
                        .map(|cfg| cfg.data_dir.join(crate::config::MCP_TOKEN_FILE));
                    let token = velvet_mcp::resolve_mcp_http_token(
                        std::env::var_os("VELVET_MCP_TOKEN"),
                        token_path.as_deref(),
                        read_local_mcp_token_file,
                    )?;
                    let outbound_snapshot =
                        velvet_mcp::McpConfig::from_env_for_brain(Some(base.as_str()));
                    let server = velvet_mcp::McpServer::new_http_with_admin_token_reader(
                        config,
                        read_local_admin_token,
                    )?;
                    server.ensure_distinct_from_inbound(&token, &outbound_snapshot)?;
                    let listener = tokio::net::TcpListener::bind(bind_addr)
                        .await
                        .with_context(|| {
                            format!("could not bind MCP HTTP listener on {bind_addr}")
                        })?;
                    let local_addr = listener.local_addr()?;
                    if !allow_non_loopback && !velvet_mcp::is_socket_loopback(local_addr) {
                        bail!(
                            "refusing non-loopback MCP HTTP listener on {local_addr} without --allow-non-loopback"
                        );
                    }
                    if !velvet_mcp::is_socket_loopback(local_addr) {
                        eprintln!(
                            "WARNING: velvet-brain mcp HTTP listener bound to non-loopback address {local_addr} without TLS; place a TLS-terminating proxy or encrypted tunnel in front so bearer tokens and setup/pair links never travel in plaintext"
                        );
                    }
                    eprintln!(
                        "velvet-brain mcp listening on http://{local_addr}{}",
                        velvet_mcp::MCP_ENDPOINT_PATH
                    );
                    velvet_mcp::serve_http_with_shutdown(
                        listener,
                        std::sync::Arc::new(server),
                        token,
                        crate::http::shutdown_signal(),
                    )
                    .await?;
                } else {
                    velvet_mcp::run_stdio_with_admin_token_reader(config, read_local_admin_token)
                        .await?;
                }
                return Ok(0);
            }
            Command::Help(usage) => {
                return print(
                    json,
                    json!({"help": help_text(usage)}),
                    Some(help_text(usage)),
                )
                .map(|_| 0);
            }
            Command::Version => {
                let version = env!("VELVET_VERSION");
                return print(
                    json,
                    json!({"version": version}),
                    Some(format!("velvet-brain {version}")),
                )
                .map(|_| 0);
            }
        };
        if !json && result.summary_to_stderr {
            eprintln!("{}", serde_json::to_string_pretty(&result.value)?);
        } else {
            print(json, result.value, result.human)?;
        }
        Ok(result.code)
    }
}

fn help_text(usage: &str) -> String {
    if usage == HELP {
        HELP.into()
    } else {
        format!("Usage: velvet-brain {usage}\n\nOptions: --config PATH, --json, --help, --version")
    }
}

struct Output {
    value: Value,
    code: u8,
    human: Option<String>,
    summary_to_stderr: bool,
}

impl Output {
    fn new(value: impl Serialize) -> Result<Self> {
        Ok(Self {
            value: serde_json::to_value(value)?,
            code: 0,
            human: None,
            summary_to_stderr: false,
        })
    }

    fn failed(mut self, failed: bool) -> Self {
        self.code = u8::from(failed);
        self
    }

    fn human(mut self, text: String) -> Self {
        self.human = Some(text);
        self
    }
}

pub fn print(json: bool, value: Value, human: Option<String>) -> Result<()> {
    let out = io::stdout();
    let mut out = out.lock();
    if json {
        serde_json::to_writer(&mut out, &value)?;
    } else if let Some(text) = human {
        out.write_all(text.trim_end().as_bytes())?;
    } else {
        serde_json::to_writer_pretty(&mut out, &value)?;
    }
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

/// Typed CLI error carrying a machine code, optional hint, and exit code.
#[derive(Debug)]
pub(crate) struct CliError {
    pub code: Cow<'static, str>,
    pub message: String,
    pub hint: Option<Cow<'static, str>>,
    pub exit_code: u8,
}

impl CliError {
    pub(crate) fn runtime(
        code: &'static str,
        message: impl Into<String>,
        hint: Option<&'static str>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: hint.map(Cow::Borrowed),
            exit_code: 1,
        }
    }

    pub(crate) fn usage(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: Some("Run velvet-brain --help for usage.".into()),
            exit_code: 2,
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

pub fn error_exit_code(error: &anyhow::Error) -> u8 {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<CliError>())
        .map_or(1, |err| err.exit_code)
}

pub fn print_error(json: bool, usage: bool, error: &anyhow::Error) {
    let (code, hint) = if let Some(typed) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<CliError>())
    {
        (
            typed.code.as_ref(),
            typed.hint.as_deref().unwrap_or(if typed.exit_code == 2 {
                "Run velvet-brain --help for usage."
            } else {
                "Run velvet-brain doctor --json to inspect local setup."
            }),
        )
    } else if usage {
        ("usage_error", "Run velvet-brain --help for usage.")
    } else {
        (
            "command_failed",
            "Run velvet-brain doctor --json to inspect local setup.",
        )
    };
    if json {
        let _ = print(
            true,
            json!({"code": code, "error": format!("{error:#}"), "hint": hint}),
            None,
        );
    } else {
        let message = sanitize_terminal_text(&format!("{error:#}"), 1024);
        let hint = sanitize_terminal_text(hint, 512);
        eprintln!("Error: {message}\n{hint}");
    }
}

fn sanitize_terminal_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut chars = raw.chars().peekable();
    let mut prev_space = true;
    while let Some(ch) = chars.next() {
        // Strip ANSI CSI (`ESC [ ... final`) and OSC (`ESC ] ... BEL/ST`) escape sequences.
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if matches!(
            ch,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        ) {
            continue;
        }
        if ch.is_control() || ch == '\u{007F}' {
            if matches!(ch, '\n' | '\r' | '\t') && !prev_space && out.chars().count() < max_chars {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if out.chars().count() >= max_chars {
            break;
        }
        prev_space = ch.is_whitespace();
        out.push(ch);
    }
    out.trim_end().to_owned()
}

fn config_path(cli: &CliOptions) -> PathBuf {
    crate::config::client_config_path(cli).unwrap_or_else(|_| crate::config::default_config_path())
}

fn absolute(path: &Path) -> Result<PathBuf> {
    Ok(strip_verbatim_prefix(std::path::absolute(path)?))
}

/// Strip Windows `\\?\` / `\\?\UNC\` verbatim prefixes added by `fs::canonicalize()`
/// so paths compare cleanly against normal drive-letter paths (Task Scheduler XML,
/// User `PATH` registry values, and human output).
pub(super) fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{unc}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

fn http_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow!("expected an HTTP(S) URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("expected an HTTP(S) URL without credentials, query, or fragment");
    }
    Ok(url)
}

fn take_url(options: &mut HashMap<&str, String>, key: &str) -> Result<Option<Url>> {
    options
        .remove(key)
        .map(|raw| http_url(&raw).with_context(|| format!("invalid {key}")))
        .transpose()
}

fn take_nfo_precedence(
    options: &mut HashMap<&str, String>,
) -> Result<Option<crate::local::NfoPrecedence>> {
    options
        .remove("--nfo-precedence")
        .map(|raw| {
            crate::local::NfoPrecedence::parse(&raw)
                .context("--nfo-precedence must be fallback or prefer-nfo")
        })
        .transpose()
}

fn local_url(config: &BrainConfig) -> Url {
    if let Ok(addr) = config.bind_addr.parse::<std::net::SocketAddr>() {
        let host = if addr.ip().is_unspecified() {
            if addr.is_ipv6() {
                "[::1]".into()
            } else {
                "127.0.0.1".into()
            }
        } else if addr.is_ipv6() {
            format!("[{}]", addr.ip())
        } else {
            addr.ip().to_string()
        };
        return Url::parse(&format!("http://{host}:{}", addr.port()))
            .expect("valid numeric address and port");
    }
    let port = config
        .bind_addr
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .unwrap_or(7420);
    let loopback = if config.bind_addr.starts_with('[') {
        "[::1]"
    } else {
        "127.0.0.1"
    };
    Url::parse(&format!("http://{loopback}:{port}")).expect("valid numeric loopback and port")
}

fn brain_target(cli: &CliOptions, brain: Option<Url>) -> Result<(Url, Option<BrainConfig>)> {
    let config = crate::config::load_client_brain(cli);
    match configured_brain(brain)? {
        Some(url) => Ok((url, config.ok())),
        None => {
            let config = config?;
            Ok((local_url(&config), Some(config)))
        }
    }
}

fn configured_brain(brain: Option<Url>) -> Result<Option<Url>> {
    match brain {
        Some(brain) => Ok(Some(brain)),
        None => std::env::var("VELVET_BRAIN_URL")
            .ok()
            .filter(|raw| !raw.trim().is_empty())
            .map(|raw| http_url(raw.trim()).context("invalid VELVET_BRAIN_URL"))
            .transpose(),
    }
}

fn local_admin_token(base: &Url, config: Option<&BrainConfig>) -> Option<String> {
    read_local_admin_token(&local_admin_token_path(base, config)?)
}

fn local_admin_token_path(base: &Url, config: Option<&BrainConfig>) -> Option<PathBuf> {
    let config = config?;
    // Another address on the same loopback port can belong to a different service.
    if !is_loopback(base) || base != &local_url(config) {
        return None;
    }
    Some(config.data_dir.join(crate::config::ADMIN_TOKEN_FILE))
}

#[cfg(unix)]
fn read_local_admin_token(path: &Path) -> Option<String> {
    velvet_mcp::read_admin_token(path)
}

#[cfg(windows)]
fn read_local_admin_token(path: &Path) -> Option<String> {
    use std::io::Read;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.len() != 64
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return None;
    }
    if !crate::fs_acl::is_private_handle(&file).ok()? {
        return None;
    }
    let mut token = String::new();
    file.take(65).read_to_string(&mut token).ok()?;
    (token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(token)
}

#[cfg(unix)]
fn read_local_mcp_token_file(path: &Path) -> Result<Option<String>> {
    velvet_mcp::read_mcp_token_file(path)
}

#[cfg(windows)]
fn read_local_mcp_token_file(path: &Path) -> Result<Option<String>> {
    use std::io::{ErrorKind, Read};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("could not open MCP token file {}", path.display()));
        }
    };
    let meta = file
        .metadata()
        .with_context(|| format!("could not inspect MCP token file {}", path.display()))?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        bail!(
            "MCP token file {} must be a regular file, not a symlink or reparse point",
            path.display()
        );
    }
    if !crate::fs_acl::is_private_handle(&file)
        .with_context(|| format!("could not verify private ACL on {}", path.display()))?
    {
        bail!(
            "MCP token file {} must have a private NTFS ACL (current user, SYSTEM, and Administrators only; fix with: icacls \"{}\" /inheritance:r /grant:r \"%USERNAME%:F\" \"*S-1-5-18:F\" \"*S-1-5-32-544:F\" or set VELVET_MCP_TOKEN)",
            path.display(),
            path.display()
        );
    }
    let max_bytes = velvet_mcp::MAX_MCP_TOKEN_FILE_BYTES;
    if meta.len() > max_bytes {
        bail!(
            "MCP token file {} exceeds {} bytes",
            path.display(),
            max_bytes
        );
    }
    let mut raw = String::new();
    file.take(max_bytes + 1)
        .read_to_string(&mut raw)
        .map_err(|_| anyhow!("MCP token file {} must contain valid UTF-8", path.display()))?;
    if raw.len() as u64 > max_bytes {
        bail!(
            "MCP token file {} exceeds {} bytes",
            path.display(),
            max_bytes
        );
    }
    Ok(Some(raw))
}

struct BrainClient {
    client: Client,
    base: Url,
    token: Option<String>,
    scoped_headers: reqwest::header::HeaderMap,
}

impl BrainClient {
    fn new(base: Url, config: Option<&BrainConfig>) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .context("could not initialize HTTP client")?;
        let credentials = velvet_mcp::McpConfig::from_env_for_brain(Some(base.as_str()));
        let mut scoped_headers = reqwest::header::HeaderMap::new();
        for (name, value) in [
            (
                crate::http::ADMIN_HEADER,
                credentials
                    .admin_token
                    .or_else(|| local_admin_token(&base, config)),
            ),
            (crate::http::SETUP_HEADER, credentials.setup_token),
        ] {
            if let Some(value) = value {
                let mut header =
                    HeaderValue::from_str(&value).context("invalid credential header")?;
                header.set_sensitive(true);
                scoped_headers.insert(name, header);
            }
        }
        Ok(Self {
            client,
            base,
            token: credentials.bearer_token,
            scoped_headers,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        let mut target = self.base.clone();
        target.set_path(&format!(
            "{}{}",
            self.base.path().trim_end_matches('/'),
            path
        ));
        self.request_url(method, target)
    }

    fn request_url(&self, method: reqwest::Method, target: Url) -> RequestBuilder {
        let request = self
            .client
            .request(method, target)
            .headers(self.scoped_headers.clone());
        match &self.token {
            Some(token) => request.bearer_auth(token.trim()),
            None => request,
        }
    }
}

async fn response_json<T: DeserializeOwned>(response: Response, action: &str) -> Result<T> {
    let status = response.status();
    let url = response.url().clone();
    if !status.is_success() {
        let withheld_note = matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
            && ambient_credentials_withheld(&url);
        if let Ok(body) = response_body(response, action, 16 * 1024).await
            && let Ok(error) = serde_json::from_slice::<velvet_proto::ApiErrorBody>(&body)
        {
            let hint = match (error.hint, withheld_note) {
                (Some(hint), true) => Some(Cow::Owned(format!(
                    "{hint} Ambient env tokens were withheld for this remote --brain origin; set VELVET_BRAIN_URL to match."
                ))),
                (None, true) => Some(Cow::Borrowed(
                    "Ambient env tokens were withheld for this remote --brain origin; set VELVET_BRAIN_URL to match.",
                )),
                (hint, false) => hint.map(Cow::Owned),
            };
            return Err(CliError {
                code: error.code.into(),
                message: error.error,
                hint,
                exit_code: 1,
            }
            .into());
        }
        let (code, hint) = match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => (
                if status == StatusCode::UNAUTHORIZED {
                    "unauthorized"
                } else {
                    "forbidden"
                },
                Some(if withheld_note {
                    "Ambient env tokens were withheld for this remote --brain origin; set VELVET_BRAIN_URL to match."
                } else {
                    "Use the local admin token or set VELVET_BRAIN_URL and the appropriate token."
                }),
            ),
            StatusCode::NOT_FOUND => ("not_found", Some("Verify the brain URL and version.")),
            StatusCode::TOO_MANY_REQUESTS => ("rate_limited", Some("Wait before retrying.")),
            _ => ("brain_http_error", None),
        };
        return Err(CliError::runtime(
            code,
            format!("{action} failed (HTTP {}).", status.as_u16()),
            hint,
        )
        .into());
    }
    let body = response_body(response, action, 4 * 1024 * 1024).await?;
    serde_json::from_slice(&body).map_err(|_| anyhow!("invalid {action} response"))
}

fn ambient_credentials_withheld(target: &Url) -> bool {
    let any_token = [
        "VELVET_ADMIN_TOKEN",
        "VELVET_SETUP_TOKEN",
        "VELVET_BEARER_TOKEN",
        "VELVET_TOKEN",
    ]
    .iter()
    .any(|name| {
        std::env::var(name)
            .ok()
            .is_some_and(|val| !val.trim().is_empty())
    });
    if !any_token || is_loopback(target) {
        return false;
    }
    std::env::var("VELVET_BRAIN_URL")
        .ok()
        .and_then(|raw| Url::parse(raw.trim()).ok())
        .is_none_or(|configured| configured.origin() != target.origin())
}

async fn response_body(mut response: Response, action: &str, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("could not read {action} response"))?
    {
        if chunk.len() > limit - body.len() {
            bail!("{action} response exceeded the size limit");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Invocation> {
        Invocation::parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn local_admin_token_requires_loopback_and_the_configured_local_url() {
        let config = BrainConfig {
            bind_addr: "192.0.2.1:7420".into(),
            ..Default::default()
        };
        assert!(local_admin_token_path(&local_url(&config), Some(&config)).is_none());
        let config = BrainConfig::default();
        let actual = local_url(&config);
        assert!(local_admin_token_path(&actual, Some(&config)).is_some());
        for other in [
            "http://localhost:7420",
            "http://127.0.0.1:7421",
            "https://127.0.0.1:7420",
        ] {
            assert!(local_admin_token_path(&http_url(other).unwrap(), Some(&config)).is_none());
        }
    }

    #[test]
    fn parses_command_specific_defaults_and_common_options() {
        let parse_command = |args: &[&str]| parse(args).unwrap().command;
        assert!(matches!(parse_command(&[]), Command::Serve(_)));
        assert!(matches!(parse_command(&["init"]), Command::Init));
        assert!(matches!(
            parse_command(&["doctor"]),
            Command::Doctor {
                brain: None,
                probe: false
            }
        ));
        assert!(matches!(
            parse_command(&["config", "get"]),
            Command::ConfigGet(None)
        ));
        assert!(matches!(
            parse_command(&["auth", "realdebrid"]),
            Command::Auth { no_wait: false, .. }
        ));
        assert!(matches!(
            parse_command(&["setup-url"]),
            Command::SetupUrl(None)
        ));
        assert!(matches!(
            parse_command(&["pair-url"]),
            Command::PairUrl(None)
        ));
        assert!(matches!(
            parse_command(&["service", "install"]),
            Command::Service {
                action: service::ServiceAction::Install { print_only: false },
                kind: None,
            }
        ));
        assert!(matches!(
            parse_command(&["service", "status", "--schtasks"]),
            Command::Service {
                action: service::ServiceAction::Status,
                kind: Some(service::Kind::Schtasks),
            }
        ));
        assert!(matches!(
            parse_command(&["service", "status", "--launchd"]),
            Command::Service {
                action: service::ServiceAction::Status,
                kind: Some(service::Kind::Launchd),
            }
        ));
        assert!(matches!(
            parse_command(&["service", "restart"]),
            Command::Service {
                action: service::ServiceAction::Restart,
                kind: None,
            }
        ));
        assert!(matches!(
            parse_command(&["service", "uninstall"]),
            Command::Service {
                action: service::ServiceAction::Uninstall,
                kind: None,
            }
        ));
        assert!(parse(&["service", "status", "--print-only"]).is_err());
        assert!(matches!(
            parse_command(&["tv", "discover"]),
            Command::TvDiscover
        ));
        assert!(
            matches!(parse_command(&["tv", "sideload", "tv"]), Command::TvSideload { host, .. } if host == "tv:5555")
        );
        assert!(matches!(
            parse_command(&["import", "json", "-"]),
            Command::Import(import::Options {
                batch_size: 500,
                ..
            })
        ));

        let invocation = parse(&["--json", "doctor", "--config=some path", "--probe"]).unwrap();
        assert!(invocation.json);
        assert_eq!(
            invocation.config_path.as_deref(),
            Some(Path::new("some path"))
        );
        assert!(matches!(
            invocation.command,
            Command::Doctor { probe: true, .. }
        ));
    }

    #[test]
    fn rejects_cross_command_options_and_invalid_config_values() {
        assert!(parse(&["--bind", "123", "doctor"]).is_err());
        assert!(parse(&["tv", "discover", "--apk", "app.apk"]).is_err());
        assert!(parse(&["auth", "tmdb"]).is_err());
        // Addon URLs are secrets: no positional or flag accepts one.
        assert!(parse(&["addon", "add", "aio", "https://aio.example.com/x"]).is_err());
        assert!(parse(&["addon", "add", "aio", "--url", "https://aio.example.com/x"]).is_err());
        assert!(parse(&["addon", "add", "Bad_Id"]).is_err());
        assert!(parse(&["addon", "add", "aio", "--timeout-ms", "99999"]).is_err());
        assert!(parse(&["addon", "list", "--allow-private-network"]).is_err());
        assert!(parse(&["addon", "remove", "aio", "--probe"]).is_err());
        assert!(matches!(
            parse(&[
                "addon",
                "add",
                "home",
                "--allow-private-network",
                "--timeout-ms",
                "8000",
                "--name",
                "Home Comet"
            ])
            .unwrap()
            .command,
            Command::AddonAdd(addon::AddOptions {
                allow_private_network: true,
                allow_p2p_engine: false,
                timeout_ms: Some(8000),
                validate: true,
                ..
            })
        ));
        // A host-side opt-in, like the private-network one: only `addon add`.
        assert!(matches!(
            parse(&["addon", "add", "aio", "--allow-p2p-engine"])
                .unwrap()
                .command,
            Command::AddonAdd(addon::AddOptions {
                allow_private_network: false,
                allow_p2p_engine: true,
                ..
            })
        ));
        assert!(parse(&["addon", "list", "--allow-p2p-engine"]).is_err());
        assert!(parse(&["addon", "remove", "aio", "--allow-p2p-engine"]).is_err());
        assert!(parse(&["addon", "import", "aiomanager", "--allow-p2p-engine"]).is_err());
        assert!(parse(&["addon", "import", "aiomanager", "--api-key", "secret"]).is_err());
        assert!(parse(&["addon", "import", "aiomanager", "--probe"]).is_err());
        assert!(parse(&["addon", "import", "other"]).is_err());
        assert!(matches!(
            parse(&[
                "addon",
                "import",
                "aiomanager",
                "--url",
                "https://aio.example.com",
                "--allow-private-network",
                "--dry-run",
                "--include-disabled",
                "--timeout-ms",
                "6000",
                "--no-validate",
            ])
            .unwrap()
            .command,
            Command::AddonImport(addon::ImportOptions {
                url: Some(ref u),
                allow_private_network: true,
                dry_run: true,
                include_disabled: true,
                timeout_ms: Some(6000),
                validate: false,
            }) if u == "https://aio.example.com"
        ));
        assert!(parse(&["adapter", "list", "--allow-p2p-engine"]).is_err());
        assert!(matches!(
            parse(&["addon", "list", "--probe"]).unwrap().command,
            Command::AddonList { probe: true }
        ));
        assert!(parse(&["import", "json", "-", "--batch-size", "5001"]).is_err());
        let error = parse(&["config", "set", "catalog.warm_interval_mins", "-1"])
            .err()
            .unwrap();
        assert!(error.to_string().contains("nonnegative integer"));
        assert!(matches!(
            parse(&["config", "set", "brain.name", "--", "--json"]).unwrap().command,
            Command::ConfigSet(_, key) if key.as_str() == Some("--json")
        ));
    }

    #[test]
    fn parses_setup_update_uninstall_and_scoped_version_flag() {
        assert!(matches!(
            parse(&["--version"]).unwrap().command,
            Command::Version
        ));
        assert!(matches!(parse(&["-V"]).unwrap().command, Command::Version));
        assert!(matches!(
            parse(&["update", "-V"]).unwrap().command,
            Command::Version
        ));
        assert!(matches!(
            parse(&["update", "--version", "v0.3.0"]).unwrap().command,
            Command::Update(update::UpdateOptions {
                check_only: false,
                version: Some(ref v),
                allow_downgrade: false,
                no_restart: false,
            }) if v == "v0.3.0"
        ));
        assert!(matches!(
            parse(&["update", "--version=v0.3.0", "--check", "--allow-downgrade", "--no-restart"])
                .unwrap()
                .command,
            Command::Update(update::UpdateOptions {
                check_only: true,
                version: Some(ref v),
                allow_downgrade: true,
                no_restart: true,
            }) if v == "v0.3.0"
        ));
        assert!(matches!(
            parse(&["update", "--to", "0.3.0"]).unwrap().command,
            Command::Update(update::UpdateOptions {
                version: Some(ref v),
                ..
            }) if v == "0.3.0"
        ));
        assert!(parse(&["update", "--version", "v0.2.0", "--to", "v0.3.0"]).is_err());

        assert!(matches!(
            parse(&["setup", "--no-service", "--no-open", "--non-interactive"])
                .unwrap()
                .command,
            Command::Setup {
                no_service: true,
                no_open: true,
                non_interactive: true,
            }
        ));
        assert!(matches!(
            parse(&[
                "uninstall",
                "--purge-data",
                "--dry-run",
                "--yes",
                "--keep-binary",
                "--launchd"
            ])
            .unwrap()
            .command,
            Command::Uninstall {
                purge_data: true,
                dry_run: true,
                yes: true,
                keep_binary: true,
                service_kind: Some(service::Kind::Launchd),
            }
        ));
        assert!(parse(&["uninstall", "--systemd", "--launchd"]).is_err());
    }

    #[test]
    fn parses_mcp_stdio_and_http_options() {
        assert!(matches!(
            parse(&["mcp"]).unwrap().command,
            Command::Mcp {
                brain: None,
                http: None,
                allow_non_loopback: false,
            }
        ));
        assert!(matches!(
            parse(&["mcp", "--http", "127.0.0.1:7421", "--brain", "http://127.0.0.1:7420"])
                .unwrap()
                .command,
            Command::Mcp {
                brain: Some(ref url),
                http: Some(ref addr),
                allow_non_loopback: false,
            } if url.as_str() == "http://127.0.0.1:7420/" && addr == "127.0.0.1:7421"
        ));
        assert!(matches!(
            parse(&["mcp", "--http=0.0.0.0:7421", "--allow-non-loopback"])
                .unwrap()
                .command,
            Command::Mcp {
                brain: None,
                http: Some(ref addr),
                allow_non_loopback: true,
            } if addr == "0.0.0.0:7421"
        ));
        assert!(parse(&["mcp", "--allow-non-loopback"]).is_err());
        assert!(parse(&["mcp", "--http"]).is_err());
        assert!(parse(&["doctor", "--http", "127.0.0.1:7421"]).is_err());
    }

    #[test]
    fn terminal_sanitization_strips_ansi_osc_bidi_and_controls() {
        let hostile = "\x1b[31mBad\x1b[0m \x1b]52;c;cHdu\x07\u{202E}txt\nline2\r\x00end";
        assert_eq!(sanitize_terminal_text(hostile, 128), "Bad txt line2 end");
    }
}
