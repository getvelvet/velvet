use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde::Serialize;
use serde_json::json;
use url::Url;
use velvet_proto::{AudioOutputProfile, DeviceProfile, DeviceProfilePatchRequest};

use super::{BrainClient, Output, brain_target, response_json};
use crate::config::CliOptions;

const ACTIVITY: &str = "tv.getvelvet/.MainActivity";
const PROVISION_RECEIVER: &str = "tv.getvelvet/.ProvisioningReceiver";
const PROVISION_ACTION: &str = "tv.getvelvet.ACTION_PROVISION";
const INCLUDE_STOPPED_PACKAGES: &str = "0x20";
const APK_DIR: &str = "client-tv/android/app/build/outputs/apk";
const FALLBACK: &str = "On a Fire TV, allow Downloader to install unknown apps, then enter code 354 5682 or open https://getvelvet.tv/apk in Downloader.";

pub(super) fn profile_device_id(id: &str) -> Result<String> {
    if !crate::remote::valid_device_field(id) || id.contains(['/', '\\', '%', '.']) {
        bail!("invalid device ID for tv profile");
    }
    Ok(id.to_owned())
}

pub(super) fn profile_patch(
    options: &mut HashMap<&str, String>,
) -> Result<DeviceProfilePatchRequest> {
    let audio_output = match options.remove("--audio-output").as_deref() {
        Some("optical_spdif") => AudioOutputProfile::OpticalSpdif,
        Some("hdmi_earc") => AudioOutputProfile::HdmiEarc,
        Some("stereo_pcm") => AudioOutputProfile::StereoPcm,
        _ => bail!("--audio-output must be optical_spdif, hdmi_earc, or stereo_pcm"),
    };
    let max_bitrate_mbps = options
        .remove("--max-bitrate-mbps")
        .map(|raw| {
            raw.parse::<u16>()
                .ok()
                .filter(|&n| n > 0)
                .context("--max-bitrate-mbps must be an integer between 1 and 65535")
        })
        .transpose()?;
    Ok(DeviceProfilePatchRequest {
        audio_output: Some(audio_output),
        max_bitrate_mbps,
        name: options.remove("--name"),
        ..Default::default()
    })
}

pub(super) async fn profile(
    cli: &CliOptions,
    device_id: String,
    patch: DeviceProfilePatchRequest,
    brain: Option<Url>,
) -> Result<Output> {
    let (base, config) = brain_target(cli, brain)?;
    let mut target = base.clone();
    target
        .path_segments_mut()
        .expect("HTTP URL")
        .pop_if_empty()
        .extend(["api", "v1", "devices", &device_id, "profile"]);
    let client = BrainClient::new(base, config.as_ref())?;
    let response = client
        .request_url(reqwest::Method::POST, target)
        .json(&patch)
        .send()
        .await
        .map_err(|_| {
            super::CliError::runtime(
                "brain_unreachable",
                "could not reach the Brain to update the TV profile",
                Some("Start velvet-brain serve or verify --brain URL."),
            )
        })?;
    let profile: DeviceProfile = response_json(response, "TV profile update").await?;
    Ok(Output::new(&profile)?.human(format!("Updated the audio profile for {}.", profile.name)))
}

pub(super) fn serial(input: &str) -> Result<String> {
    if let Ok(addr) = input.parse::<SocketAddr>()
        && addr.port() != 0
    {
        return Ok(addr.to_string());
    }
    if let Ok(addr) = input
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<Ipv6Addr>()
        && (!input.contains(['[', ']']) || (input.starts_with('[') && input.ends_with(']')))
    {
        return Ok(format!("[{addr}]:5555"));
    }
    let (host, port) = input.rsplit_once(':').unwrap_or((input, "5555"));
    if host.is_empty()
        || host.starts_with('-')
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
        || !port.parse::<u16>().is_ok_and(|port| port != 0)
    {
        bail!("TV host must be a hostname or IP address with an optional port");
    }
    Ok(format!("{host}:{port}"))
}

#[derive(Serialize)]
struct Device {
    source: &'static str,
    serial: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    model: Option<String>,
    status: Option<String>,
    adb_reachable: bool,
    service: Option<String>,
    name: Option<String>,
}

fn adb_devices(stdout: &str) -> Vec<Device> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?;
            let status = fields.next()?;
            if line.starts_with(['*', ' ']) || serial == "List" {
                return None;
            }
            let model = fields
                .find_map(|field| field.strip_prefix("model:"))
                .map(str::to_owned);
            let (host, port) = serial
                .rsplit_once(':')
                .and_then(|(host, port)| {
                    Some((
                        Some(host.trim_matches(['[', ']']).to_owned()),
                        Some(port.parse().ok()?),
                    ))
                })
                .unwrap_or((None, None));
            Some(Device {
                source: "adb",
                serial: Some(serial.into()),
                status: Some(status.into()),
                host,
                port,
                model,
                adb_reachable: status == "device",
                service: None,
                name: None,
            })
        })
        .collect()
}

pub(super) async fn discover() -> Result<Output> {
    let (adb, mdns) = tokio::join!(adb(&["devices", "-l"], 4), discover_mdns());
    let (available, error, mut devices) = match adb {
        Ok(output) if output.status.success() => (
            true,
            None,
            adb_devices(&String::from_utf8_lossy(&output.stdout)),
        ),
        Ok(_) => (true, Some("adb devices failed"), Vec::new()),
        Err(err) if err.kind() == ErrorKind::NotFound => (false, None, Vec::new()),
        Err(_) => (true, Some("could not list ADB devices"), Vec::new()),
    };
    for mut tv in mdns {
        if let Some(adb) = devices
            .iter_mut()
            .find(|adb| adb.source == "adb" && adb.host == tv.host && adb.port == tv.port)
        {
            adb.service = tv.service.take();
            adb.name = tv.name.take();
            if adb.model.is_none() {
                adb.model = tv.model.take();
            }
        } else {
            devices.push(tv);
        }
    }
    Output::new(json!({ "adb_available": available, "adb_error": error, "devices": devices }))
}

async fn discover_mdns() -> Vec<Device> {
    if std::env::var("VELVET_NO_MDNS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return Vec::new();
    }
    let Ok(daemon) = ServiceDaemon::new() else {
        return Vec::new();
    };
    let names = [
        "_androidtvremote2._tcp.local.",
        "_adb-tls-connect._tcp.local.",
    ];
    let mut found = BTreeMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let scans = names.into_iter().filter_map(|name| {
        daemon.browse(name).ok().map(|rx| async move {
            let mut devices = Vec::new();
            while let Ok(Ok(event)) = tokio::time::timeout_at(deadline, rx.recv_async()).await {
                if let ServiceEvent::ServiceResolved(info) = event {
                    let host = info
                        .get_addresses()
                        .iter()
                        .map(|ip| ip.to_ip_addr())
                        .filter(|ip| !ip.is_unspecified())
                        .min()
                        .map(|ip| ip.to_string())
                        .unwrap_or_else(|| info.get_hostname().trim_end_matches('.').into());
                    devices.push(Device {
                        source: "mdns",
                        serial: None,
                        status: None,
                        host: Some(host),
                        port: Some(info.get_port()),
                        model: info
                            .get_property_val_str("model")
                            .or_else(|| info.get_property_val_str("md"))
                            .map(str::to_owned),
                        adb_reachable: false,
                        service: Some(name.into()),
                        name: Some(info.get_fullname().into()),
                    });
                    if devices.len() >= 128 {
                        break;
                    }
                }
            }
            devices
        })
    });
    for tv in futures::future::join_all(scans).await.into_iter().flatten() {
        found.insert((tv.host.clone(), tv.port), tv);
    }
    let _ = daemon.shutdown();
    found.into_values().collect()
}

pub(super) async fn sideload(
    host: String,
    apk: Option<PathBuf>,
    brain_url: Option<Url>,
) -> Result<Output> {
    match adb(&["version"], 4).await {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            #[cfg(target_os = "macos")]
            let msg = "Install Android platform-tools (`brew install --cask android-platform-tools`) to use ADB.";
            #[cfg(not(target_os = "macos"))]
            let msg = "Install Android platform-tools to use ADB.";
            return failure(&host, "adb_missing", msg, false);
        }
        Ok(output) if output.status.success() => {}
        _ => {
            return failure(
                &host,
                "adb_unavailable",
                "Check that adb can run from PATH.",
                false,
            );
        }
    }
    let apk = match apk {
        Some(path) if path.is_file() => path,
        None => [
            PathBuf::from("velvet-tv.apk"),
            PathBuf::from(format!("{APK_DIR}/release/app-release.apk")),
            PathBuf::from(format!("{APK_DIR}/debug/app-debug.apk")),
        ]
        .into_iter()
        .find(|path| path.is_file())
        .context("APK not found. Download velvet-tv.apk or specify --apk PATH")?,
        _ => bail!("APK not found. Verify --apk PATH"),
    };
    let apk = super::absolute(&apk)?;
    let apk_arg = apk.to_str().context("APK path must be UTF-8")?;
    let connected = adb(&["connect", &host], 15).await;
    let listed = adb(&["devices", "-l"], 5).await;
    let devices = listed
        .ok()
        .filter(|output| output.status.success())
        .map(|output| adb_devices(&String::from_utf8_lossy(&output.stdout)))
        .unwrap_or_default();
    let connected_serial = connected.as_ref().ok().and_then(|output| {
        std::str::from_utf8(&output.stdout)
            .ok()?
            .lines()
            .find_map(|line| {
                line.strip_prefix("connected to ")
                    .or_else(|| line.strip_prefix("already connected to "))
                    .and_then(|serial| self::serial(serial.trim()).ok())
            })
    });
    let target = devices.iter().find(|device| {
        device
            .serial
            .as_ref()
            .is_some_and(|serial| serial == &host || Some(serial) == connected_serial.as_ref())
    });
    if target.and_then(|device| device.status.as_deref()) == Some("unauthorized")
        || connected.as_ref().is_ok_and(|output| {
            contains(output, "authenticate") || contains(output, "unauthorized")
        })
    {
        return failure(
            &host,
            "adb_unauthorized",
            "Accept the Allow debugging prompt on the TV, or pair wireless ADB first.",
            false,
        );
    }
    let Some(target) = target
        .filter(|device| device.adb_reachable)
        .and_then(|device| device.serial.as_deref())
    else {
        return failure(
            &host,
            "adb_unreachable",
            "Enable debugging on the TV and check the host and ADB port.",
            false,
        );
    };

    let installed = adb(&["-s", target, "install", "-r", "-d", apk_arg], 180).await;
    if !installed.is_ok_and(|output| output.status.success() && !contains(&output, "failure")) {
        return failure(
            target,
            "install_failed",
            "ADB could not install the APK. Check the device connection and APK compatibility.",
            false,
        );
    }
    if let Some(url) = brain_url {
        // adb shell runs a command string on the device. Quote the URL for that shell.
        let url = format!("'{}'", url.as_str().replace('\'', "'\\''"));
        let provisioned = adb(
            &[
                "-s",
                target,
                "shell",
                "am",
                "broadcast",
                "-n",
                PROVISION_RECEIVER,
                "-a",
                PROVISION_ACTION,
                // Provision fresh installs before their first activity launch.
                "-f",
                INCLUDE_STOPPED_PACKAGES,
                "--es",
                "brain_url",
                &url,
            ],
            15,
        )
        .await;
        if !provisioned.is_ok_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).lines().any(|line| {
                    line.trim()
                        .strip_prefix("Broadcast completed: result=")
                        .and_then(|rest| rest.split(',').next())
                        == Some("-1")
                })
        }) {
            return failure(
                target,
                "provision_failed",
                "The APK is installed, but the TV did not accept the brain URL.",
                true,
            );
        }
    }
    let launched = adb(&["-s", target, "shell", "am", "start", "-n", ACTIVITY], 15).await;
    if !launched.is_ok_and(|output| output.status.success() && !contains(&output, "error")) {
        return failure(
            target,
            "launch_failed",
            "The APK is installed. Open Velvet from the TV home screen.",
            true,
        );
    }
    Output::new(
        json!({ "host": host, "serial": target, "apk": apk, "installed": true, "launched": true }),
    )
}

fn failure(serial: &str, code: &str, error: &str, installed: bool) -> Result<Output> {
    Ok(Output::new(json!({
        "serial": serial, "installed": installed, "launched": false, "code": code,
        "error": error, "hint": if installed { error } else { FALLBACK },
    }))?
    .failed(true))
}

fn contains(output: &std::process::Output, needle: &str) -> bool {
    [&output.stdout, &output.stderr].iter().any(|bytes| {
        String::from_utf8_lossy(bytes)
            .to_ascii_lowercase()
            .contains(needle)
    })
}

async fn adb(args: &[&str], seconds: u64) -> std::io::Result<std::process::Output> {
    let bin = crate::tools::find_adb()
        .ok_or_else(|| std::io::Error::new(ErrorKind::NotFound, "adb not found"))?;
    let mut cmd = crate::process::tokio_command(bin);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(seconds), cmd.output())
        .await
        .unwrap_or_else(|_| Err(std::io::Error::new(ErrorKind::TimedOut, "adb timed out")))
}
