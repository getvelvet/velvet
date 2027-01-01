//! CLI management for `[[local_libraries]]`:
//! `velvet-brain library list|test|add|update|remove|rescan`

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use url::Url;

use super::{BrainClient, CliError, Output, configured_brain, local_url, response_json};
use crate::config::{self, CliOptions};
use crate::local::config_edit::{
    LibraryPatch, TomlOp, apply_offline_edit, slugify_library_id, validate_existing_library_id,
    validate_library_id, validate_library_name, validate_library_path_raw, validate_sentinel_raw,
};
use crate::local::preflight::{LocalLibraryDiagnostic, TestCandidate, current_os, test_candidate};
use crate::local::{LocalLibraryConfig, LocalLibraryKind, NfoPrecedence};

#[derive(Debug, Clone)]
pub enum LibraryAction {
    List,
    Test {
        path: String,
        id: Option<String>,
        removable: bool,
        sentinel: Option<String>,
    },
    Add {
        path: String,
        name: String,
        kind: LocalLibraryKind,
        id: Option<String>,
        enabled: bool,
        removable: bool,
        sentinel: Option<String>,
        nfo_precedence: NfoPrecedence,
        own_tab: bool,
    },
    Update {
        id: String,
        name: Option<String>,
        path: Option<String>,
        kind: Option<LocalLibraryKind>,
        enabled: Option<bool>,
        removable: Option<bool>,
        sentinel: Option<Option<String>>,
        nfo_precedence: Option<NfoPrecedence>,
        own_tab: Option<bool>,
    },
    Remove {
        id: String,
    },
    Rescan {
        id: Option<String>,
    },
}

pub(super) async fn run(
    cli: &CliOptions,
    brain: Option<Url>,
    action: LibraryAction,
) -> Result<Output> {
    let brain = configured_brain(brain)?;
    let external_brain = brain.is_some();
    let cfg = config::load_client_brain(cli)?;
    let base = brain.unwrap_or_else(|| local_url(&cfg));
    let client = BrainClient::new(base, Some(&cfg))?;

    match action {
        LibraryAction::List => list(&client, &cfg, external_brain).await,
        LibraryAction::Test {
            path,
            id,
            removable,
            sentinel,
        } => test(&client, &cfg, external_brain, path, id, removable, sentinel).await,
        LibraryAction::Add {
            path,
            name,
            kind,
            id,
            enabled,
            removable,
            sentinel,
            nfo_precedence,
            own_tab,
        } => {
            add(
                &client,
                cli,
                &cfg,
                external_brain,
                path,
                name,
                kind,
                id,
                enabled,
                removable,
                sentinel,
                nfo_precedence,
                own_tab,
            )
            .await
        }
        LibraryAction::Update {
            id,
            name,
            path,
            kind,
            enabled,
            removable,
            sentinel,
            nfo_precedence,
            own_tab,
        } => {
            update(
                &client,
                cli,
                &cfg,
                external_brain,
                id,
                name,
                path,
                kind,
                enabled,
                removable,
                sentinel,
                nfo_precedence,
                own_tab,
            )
            .await
        }
        LibraryAction::Remove { id } => remove(&client, cli, &cfg, external_brain, id).await,
        LibraryAction::Rescan { id } => rescan(&client, id).await,
    }
}

async fn try_send(req: reqwest::RequestBuilder) -> Result<Option<reqwest::Response>> {
    match req.timeout(Duration::from_secs(15)).send().await {
        Ok(resp) => Ok(Some(resp)),
        Err(err) if err.is_connect() => Ok(None),
        Err(err) => Err(err.into()),
    }
}

async fn list(
    client: &BrainClient,
    cfg: &config::BrainConfig,
    external_brain: bool,
) -> Result<Output> {
    if let Some(resp) =
        try_send(client.request(Method::GET, "/api/v1/setup/local-libraries")).await?
    {
        let body: Value = response_json(resp, "local libraries").await?;
        let human = format_library_list(&body);
        return Ok(Output::new(body)?.human(human));
    }
    if external_brain {
        return Err(CliError::runtime(
            "brain_unreachable",
            "could not connect to the remote Velvet Brain",
            Some("Verify the --brain URL and ensure the Brain is running."),
        )
        .into());
    }
    let libraries: Vec<Value> = cfg
        .local_libraries
        .iter()
        .map(|l| {
            json!({
                "id": l.id,
                "name": l.name,
                "path": l.path,
                "kind": l.kind.as_str(),
                "enabled": l.enabled,
                "removable": l.removable,
                "sentinel": l.sentinel,
                "nfo_precedence": l.nfo_precedence.as_str(),
                "own_tab": l.own_tab,
                "status": if l.enabled { "offline" } else { "disabled" },
            })
        })
        .collect();
    let payload = json!({
        "libraries": libraries,
        "config_writable": true,
        "os": current_os(),
        "brain_reachable": false,
    });
    let human = format_library_list(&payload);
    Ok(Output::new(payload)?.human(human))
}

async fn test(
    client: &BrainClient,
    cfg: &config::BrainConfig,
    external_brain: bool,
    path: String,
    id: Option<String>,
    removable: bool,
    sentinel: Option<String>,
) -> Result<Output> {
    let body = json!({
        "path": path,
        "id": id,
        "removable": removable,
        "sentinel": sentinel,
    });
    if let Some(resp) = try_send(
        client
            .request(Method::POST, "/api/v1/setup/local-libraries/test")
            .json(&body),
    )
    .await?
    {
        let diag: LocalLibraryDiagnostic = response_json(resp, "library test").await?;
        let human = format_diagnostic(&diag);
        return Ok(Output::new(&diag)?.failed(!diag.ok).human(human));
    }
    if external_brain {
        return Err(CliError::runtime(
            "brain_unreachable",
            "could not connect to the remote Velvet Brain",
            Some("Verify the --brain URL and ensure the Brain is running."),
        )
        .into());
    }
    let validated_path = validate_library_path_raw(&path).map_err(|e| anyhow::anyhow!("{e}"))?;
    let validated_sentinel = validate_sentinel_raw(sentinel).map_err(|e| anyhow::anyhow!("{e}"))?;
    let exclude_id = id
        .as_deref()
        .map(validate_existing_library_id)
        .transpose()
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .map(str::to_owned);
    let diag = test_candidate(
        cfg,
        &cfg.local_libraries,
        exclude_id.as_deref(),
        TestCandidate {
            id: exclude_id
                .clone()
                .unwrap_or_else(|| "preflight-probe".into()),
            path: validated_path,
            removable,
            sentinel: validated_sentinel,
        },
        Arc::new(Semaphore::new(1)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("pre-flight inspector busy"))?;
    let human = format_diagnostic(&diag);
    Ok(Output::new(&diag)?.failed(!diag.ok).human(human))
}

#[allow(clippy::too_many_arguments)]
async fn add(
    client: &BrainClient,
    cli: &CliOptions,
    cfg: &config::BrainConfig,
    external_brain: bool,
    path: String,
    name: String,
    kind: LocalLibraryKind,
    id: Option<String>,
    enabled: bool,
    removable: bool,
    sentinel: Option<String>,
    nfo_precedence: NfoPrecedence,
    own_tab: bool,
) -> Result<Output> {
    let mut body = json!({
        "id": id,
        "name": name,
        "path": path,
        "kind": kind.as_str(),
        "enabled": enabled,
        "removable": removable,
        "sentinel": sentinel,
    });
    // Older Brains refuse unknown keys, so the default is not sent.
    if !nfo_precedence.is_default() {
        body["nfo_precedence"] = json!(nfo_precedence);
    }
    if own_tab {
        body["own_tab"] = json!(true);
    }
    if let Some(resp) = try_send(
        client
            .request(Method::POST, "/api/v1/setup/local-libraries")
            .json(&body),
    )
    .await?
    {
        let out: Value = response_json(resp, "add local library").await?;
        let lib_id = out["library"]["id"].as_str().unwrap_or("");
        return Ok(Output::new(&out)?.human(format!(
            "Added local library '{lib_id}' and hot-reloaded the running Brain."
        )));
    }
    if external_brain {
        return Err(CliError::runtime(
            "brain_unreachable",
            "could not connect to the remote Velvet Brain",
            Some("Verify the --brain URL and ensure the Brain is running."),
        )
        .into());
    }
    let name = validate_library_name(&name).map_err(|e| anyhow::anyhow!("{e}"))?;
    let path = validate_library_path_raw(&path).map_err(|e| anyhow::anyhow!("{e}"))?;
    let sentinel = validate_sentinel_raw(sentinel).map_err(|e| anyhow::anyhow!("{e}"))?;
    let id = match id.as_deref() {
        Some(raw) => validate_library_id(raw)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .to_owned(),
        None => slugify_library_id(&name, &cfg.local_libraries),
    };
    let target = config::client_config_path(cli)?;
    let protected = cfg.protected_paths(target.parent())?;
    let entry = LocalLibraryConfig {
        id: id.clone(),
        name,
        path,
        kind,
        enabled,
        removable,
        sentinel,
        nfo_precedence,
        own_tab,
    };
    let snap = apply_offline_edit(&target, &protected, TomlOp::Add(entry))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let created = snap.affected.context("missing created library")?;
    let payload = json!({
        "library": library_json(&created)?,
        "config_path": target,
        "reloaded": false,
    });
    Ok(Output::new(payload)?.human(format!(
        "Added local library '{id}' to {}. The local Brain will pick this up on its next start.",
        target.display()
    )))
}

#[allow(clippy::too_many_arguments)]
async fn update(
    client: &BrainClient,
    cli: &CliOptions,
    cfg: &config::BrainConfig,
    external_brain: bool,
    id: String,
    name: Option<String>,
    path: Option<String>,
    kind: Option<LocalLibraryKind>,
    enabled: Option<bool>,
    removable: Option<bool>,
    sentinel: Option<Option<String>>,
    nfo_precedence: Option<NfoPrecedence>,
    own_tab: Option<bool>,
) -> Result<Output> {
    let id = validate_existing_library_id(&id)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_owned();
    let mut body = serde_json::Map::new();
    if let Some(v) = &name {
        body.insert("name".into(), json!(v));
    }
    if let Some(v) = &path {
        body.insert("path".into(), json!(v));
    }
    if let Some(v) = kind {
        body.insert("kind".into(), json!(v.as_str()));
    }
    if let Some(v) = enabled {
        body.insert("enabled".into(), json!(v));
    }
    if let Some(v) = removable {
        body.insert("removable".into(), json!(v));
    }
    if let Some(v) = &sentinel {
        body.insert("sentinel".into(), json!(v));
    }
    if let Some(v) = nfo_precedence {
        body.insert("nfo_precedence".into(), json!(v));
    }
    if let Some(v) = own_tab {
        body.insert("own_tab".into(), json!(v));
    }
    if body.is_empty() {
        bail!("library update requires at least one change flag");
    }

    let route = format!("/api/v1/setup/local-libraries/{id}");
    if let Some(resp) = try_send(client.request(Method::PATCH, &route).json(&body)).await? {
        let out: Value = response_json(resp, "update local library").await?;
        return Ok(Output::new(&out)?.human(format!(
            "Updated local library '{id}' and hot-reloaded the running Brain."
        )));
    }
    if external_brain {
        return Err(CliError::runtime(
            "brain_unreachable",
            "could not connect to the remote Velvet Brain",
            Some("Verify the --brain URL and ensure the Brain is running."),
        )
        .into());
    }
    let patch = LibraryPatch {
        name: name
            .as_deref()
            .map(validate_library_name)
            .transpose()
            .map_err(|e| anyhow::anyhow!("{e}"))?,
        path: path
            .as_deref()
            .map(validate_library_path_raw)
            .transpose()
            .map_err(|e| anyhow::anyhow!("{e}"))?,
        kind,
        enabled,
        removable,
        sentinel: match sentinel {
            None => None,
            Some(None) => Some(None),
            Some(Some(raw)) => {
                Some(validate_sentinel_raw(Some(raw)).map_err(|e| anyhow::anyhow!("{e}"))?)
            }
        },
        nfo_precedence,
        own_tab,
    };
    let target = config::client_config_path(cli)?;
    let protected = cfg.protected_paths(target.parent())?;
    let snap = apply_offline_edit(
        &target,
        &protected,
        TomlOp::Patch {
            id: id.clone(),
            patch,
        },
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    let updated = snap.affected.context("missing updated library")?;
    let payload = json!({
        "library": library_json(&updated)?,
        "config_path": target,
        "reloaded": false,
    });
    Ok(Output::new(payload)?.human(format!(
        "Updated local library '{id}' in {}. The local Brain will pick this up on its next start.",
        target.display()
    )))
}

async fn remove(
    client: &BrainClient,
    cli: &CliOptions,
    cfg: &config::BrainConfig,
    external_brain: bool,
    id: String,
) -> Result<Output> {
    let id = validate_existing_library_id(&id)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_owned();
    let route = format!("/api/v1/setup/local-libraries/{id}");
    if let Some(resp) = try_send(client.request(Method::DELETE, &route)).await? {
        let out: Value = response_json(resp, "remove local library").await?;
        return Ok(Output::new(&out)?.human(format!(
            "Removed local library '{id}' and hot-reloaded the running Brain."
        )));
    }
    if external_brain {
        return Err(CliError::runtime(
            "brain_unreachable",
            "could not connect to the remote Velvet Brain",
            Some("Verify the --brain URL and ensure the Brain is running."),
        )
        .into());
    }
    let target = config::client_config_path(cli)?;
    let protected = cfg.protected_paths(target.parent())?;
    apply_offline_edit(&target, &protected, TomlOp::Remove { id: id.clone() })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let payload = json!({
        "id": id,
        "removed": true,
        "config_path": target,
        "reloaded": false,
    });
    Ok(Output::new(payload)?.human(format!(
        "Removed local library '{id}' from {}. The local Brain will pick this up on its next start.",
        target.display()
    )))
}

async fn rescan(client: &BrainClient, id: Option<String>) -> Result<Output> {
    let (route, label) = match id {
        Some(raw) => {
            let id = validate_existing_library_id(&raw)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .to_owned();
            (
                format!("/api/v1/setup/local-libraries/{id}/rescan"),
                format!("rescan local library {id}"),
            )
        }
        None => (
            "/api/v1/local/rescan".to_owned(),
            "rescan local libraries".to_owned(),
        ),
    };
    let Some(resp) = try_send(client.request(Method::POST, &route)).await? else {
        return Err(CliError::runtime(
            "brain_unreachable",
            "could not connect to the Velvet Brain to trigger a rescan",
            Some("Start velvet-brain serve first, or pass --brain URL."),
        )
        .into());
    };
    let out: Value = response_json(resp, &label).await?;
    let human = if let Some(job_id) = out["job_id"].as_str() {
        let state = out["state"].as_str().unwrap_or("queued");
        let coalesced = out["coalesced"].as_bool().unwrap_or(false);
        format!(
            "Rescan {state} (job {job_id}{}).",
            if coalesced {
                ", coalesced with active scan"
            } else {
                ""
            }
        )
    } else {
        "Local library rescan completed.".into()
    };
    Ok(Output::new(out)?.human(human))
}

/// A library as the setup API shows it. `velvet.toml` leaves out
/// defaults of `nfo_precedence` and `own_tab`; output always names them.
fn library_json(library: &LocalLibraryConfig) -> Result<Value> {
    let mut value = serde_json::to_value(library)?;
    value["nfo_precedence"] = json!(library.nfo_precedence);
    value["own_tab"] = json!(library.own_tab);
    Ok(value)
}

fn format_library_list(body: &Value) -> String {
    let Some(list) = body["libraries"].as_array() else {
        return "No local libraries configured.".into();
    };
    if list.is_empty() {
        return "No local libraries configured.".into();
    }
    let mut lines = Vec::new();
    for item in list {
        let id = item["id"].as_str().unwrap_or("?");
        let name = item["name"].as_str().unwrap_or("");
        let kind = item["kind"].as_str().unwrap_or("?");
        let status = item["status"].as_str().unwrap_or("?");
        let path = item["path"].as_str().unwrap_or("");
        let count = item["counts"]["indexed_files"].as_i64().unwrap_or(0);
        // Absent when an older Brain answers.
        let nfo = item["nfo_precedence"]
            .as_str()
            .map(|value| format!("  [nfo: {value}]"))
            .unwrap_or_default();
        let tab = if item["own_tab"] == true {
            "  [own tab]"
        } else {
            ""
        };
        lines.push(format!(
            "{id}  [{kind}]{nfo}{tab}  {status}  ({count} files)  {name} -> {path}"
        ));
        if let Some(issue) = item["diagnostic"]["issue"].as_object() {
            let code = issue.get("code").and_then(Value::as_str).unwrap_or("issue");
            let msg = issue.get("message").and_then(Value::as_str).unwrap_or("");
            lines.push(format!("  ! {code}: {msg}"));
            if let Some(rem) = issue.get("remediation").and_then(Value::as_str) {
                lines.push(format!("    Hint: {rem}"));
            }
        }
    }
    lines.join("\n")
}

fn format_diagnostic(diag: &LocalLibraryDiagnostic) -> String {
    let mut lines = vec![format!(
        "Pre-flight status: {:?} (os={}, ok={})",
        diag.status, diag.os, diag.ok
    )];
    for check in &diag.checks {
        lines.push(format!("  - {}: {:?}", check.id, check.status));
    }
    if let Some(issue) = &diag.issue {
        lines.push(format!("Issue [{}]: {}", issue.code, issue.message));
        if let Some(rem) = &issue.remediation {
            lines.push(format!("Remediation: {rem}"));
        }
    }
    lines.join("\n")
}
