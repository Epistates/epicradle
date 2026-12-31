//! Explicit, direct `OpenAI` operations. No workspace loading or agent tool dispatch.
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::Cli;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use clap::{Subcommand, ValueEnum};
use color_eyre::eyre::{Result, WrapErr, bail, ensure, eyre};
use connectllm::openai::{OpenAi, SocketApi};
use epicradle_types::{EpiCradleCredentials, EpiCradleSettings, ProviderEndpointsConfig};
use reqwest::{Method, Response};
use serde_json::{Value, json};

#[derive(Debug, Subcommand)]
pub(super) enum Action {
    /// Save or replace the `OpenAI` key in the OS keyring via a hidden prompt. No API call.
    Login,
    /// Generate one image from a native JSON request file. Save decoded image bytes.
    Image {
        /// Local JSON file containing the request object.
        request: PathBuf,
        /// New local destination file.
        output: PathBuf,
    },
    /// Generate audio from a native JSON speech request file.
    Speech {
        /// Local JSON file containing the request object.
        request: PathBuf,
        /// New local destination file.
        output: PathBuf,
    },
    /// Transcribe an audio file with --model. Optional multipart fields are key=value.
    Transcribe {
        /// Local recording to send.
        audio: PathBuf,
        /// Multipart text field as key=value. Repeat for more fields.
        #[arg(long)]
        field: Vec<String>,
    },
    /// Upload a file explicitly, e.g. with purpose batch or assistants.
    Upload {
        /// Provider purpose such as batch or assistants.
        purpose: String,
        /// Local file to upload.
        file: PathBuf,
    },
    /// Download a file, including batch output or errors. Never overwrite a local file.
    Download {
        /// Resource ID returned by the provider.
        id: String,
        /// New local destination file.
        output: PathBuf,
    },
    /// Create a vector store from uploaded file IDs.
    Store {
        /// Display name of the hosted store.
        name: String,
        /// One or more uploaded file IDs.
        #[arg(required = true)]
        files: Vec<String>,
    },
    /// Search an indexed vector store with a native JSON query file.
    Search {
        /// Resource ID returned by the provider.
        id: String,
        /// Local JSON file containing the request object.
        request: PathBuf,
    },
    /// Submit a stored background Responses request from a JSON file.
    Background {
        /// Local JSON file containing the request object.
        request: PathBuf,
    },
    /// Submit an uploaded batch JSONL file for processing.
    Batch {
        /// ID returned by uploading a JSONL file with purpose batch.
        file_id: String,
        /// Batch endpoint matching the URL in every input row.
        #[arg(long, default_value = "/v1/responses")]
        endpoint: String,
    },
    /// Retrieve a job or resource. For example, `status batches batch_123`.
    Status {
        /// Kind of resource to act on.
        resource: Resource,
        /// Resource ID returned by the provider.
        id: String,
    },
    /// Cancel a background response or batch.
    Cancel {
        /// Kind of resource to act on.
        resource: Job,
        /// Resource ID returned by the provider.
        id: String,
    },
    /// Delete an explicitly named stored response, file or vector store.
    Delete {
        /// Kind of resource to act on.
        resource: Deletable,
        /// Resource ID returned by the provider.
        id: String,
    },
    /// Exchange JSON Lines over a `WebSocket`. Specify --model for Realtime.
    Realtime {
        /// Event protocol for the session.
        #[arg(long, value_enum, default_value = "realtime")]
        protocol: Protocol,
        /// Optional pseudonymous end-user identifier.
        #[arg(long)]
        safety_id: Option<String>,
    },
    /// Native API operation relative to /v1. JSON or multipart, with optional streamed output.
    Request {
        /// HTTP operation to perform.
        #[arg(value_parser=["GET","POST","DELETE","PATCH"])]
        method: String,

        /// Relative API path without a leading slash or query.
        path: String,
        /// Local JSON request file.
        #[arg(long,conflicts_with_all=["field","file"])]
        body: Option<PathBuf>,
        /// Query parameter as key=value. Repeat for more parameters.
        #[arg(long)]
        query: Vec<String>,
        /// Multipart text field as key=value. Repeat for more fields.
        #[arg(long)]
        field: Vec<String>,
        /// Multipart file as field=path. Repeat to attach more files.
        #[arg(long)]
        file: Vec<String>,
        /// New local destination file.
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, ValueEnum, Clone, Copy)]
pub(super) enum Protocol {
    Realtime,
    Responses,
    Live,
}

macro_rules! resource {
    ($name:ident { $($variant:ident => $path:literal),+ }) => {
        #[derive(Debug, ValueEnum, Clone, Copy)]
        pub(super) enum $name { $($variant),+ }
        impl $name {
            fn path(self, id: &str) -> Result<String> {
                let root = match self { $(Self::$variant => $path),+ };
                Ok(format!("{root}/{}", OpenAi::id(id)?))
            }
        }
    };
}
resource!(Resource {
    Responses => "responses", Batches => "batches", Files => "files", VectorStores => "vector_stores"
});
resource!(Job { Responses => "responses", Batches => "batches" });
resource!(Deletable { Responses => "responses", Files => "files", VectorStores => "vector_stores" });

fn request_body(path: &Path) -> Result<Value> {
    let reader = std::fs::File::open(path).wrap_err_with(|| format!("read {}", path.display()))?;
    ensure!(reader.metadata()?.is_file(), "expected a JSON file");
    let mut bytes = Vec::new();
    reader.take((64 << 20) + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 64 << 20, "JSON request exceeds 64 MiB");
    let body: Value = serde_json::from_slice(&bytes)?;
    ensure!(body.is_object(), "expected a JSON object");
    Ok(body)
}

fn pairs(values: &[String]) -> Result<Vec<(&str, &str)>> {
    values
        .iter()
        .map(|v| {
            let (key, value) = v
                .split_once('=')
                .ok_or_else(|| eyre!("expected key=value"))?;
            ensure!(
                !key.is_empty()
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-[]".contains(&b)),
                "invalid field name"
            );
            Ok((key, value))
        })
        .collect()
}

fn client(cli: &Cli) -> Result<OpenAi> {
    let home = super::resolve_data_dir(cli.data_dir.as_deref());
    let cfg = EpiCradleSettings::load_file(&EpiCradleSettings::global_path(&home))
        .map_err(|e| eyre!(e))?;
    ensure!(
        cli.attach.is_none()
            && cli.provider.is_none()
            && cli.effort.is_none()
            && cli.settings.is_empty(),
        "direct OpenAI commands do not accept daemon or agent provider settings"
    );
    ensure!(
        cli.budget_usd.is_none()
            && cfg.budget_usd.is_none()
            && cli.policy_bundle.is_none()
            && cfg.policy_bundle.is_none(),
        "direct OpenAI operations cannot enforce a session budget or agent policy bundle"
    );
    let env = |key| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let base = cfg
        .providers
        .openai_base_url
        .or_else(|| env("OPENAI_BASE_URL"))
        .unwrap_or_else(|| "https://api.openai.com/v1".into());
    epicradle_runtime::connectllm_provider::validate_provider_endpoints(&ProviderEndpointsConfig {
        openai_base_url: Some(base.clone()),
        ..Default::default()
    })
    .map_err(|_| eyre!("invalid OpenAI API base URL"))?;
    let key = if let Some(key) = env("OPENAI_API_KEY") {
        key
    } else {
        EpiCradleCredentials::load_provider(&EpiCradleCredentials::path(&home), "openai")
            .map_err(|e| eyre!(e))?
            .as_deref()
            .map_or_else(
                || super::secrets::prompt_api_key("OPENAI_API_KEY", Some(&base)),
                |key| Ok(key.to_owned()),
            )?
    };
    Ok(OpenAi::new(&base, key)?)
}

fn model(cli: &Cli) -> Result<&str> {
    let name = cli
        .model
        .as_deref()
        .ok_or_else(|| eyre!("supply --model with the OpenAI model ID"))?;
    Ok(OpenAi::id(name.strip_prefix("openai/").unwrap_or(name))?)
}

fn destination(path: &Path) -> Result<tempfile::NamedTempFile> {
    ensure!(
        !path.try_exists()?,
        "output already exists: {}",
        path.display()
    );
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(tempfile::NamedTempFile::new_in(parent)?)
}

async fn save(
    mut response: Response,
    path: &Path,
    mut tmp: tempfile::NamedTempFile,
    image: bool,
) -> Result<()> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if image {
            ensure!(
                data.len() + chunk.len() <= 128 << 20,
                "image response exceeds 128 MiB"
            );
            data.extend_from_slice(&chunk);
        } else {
            tmp.write_all(&chunk)?;
        }
    }
    if image {
        let body: Value = serde_json::from_slice(&data)?;
        let encoded = body
            .pointer("/data/0/b64_json")
            .and_then(Value::as_str)
            .ok_or_else(|| eyre!("expected a base64 image, URL downloads are disabled"))?;
        tmp.write_all(&STANDARD.decode(encoded)?)?;
    }
    ensure!(tmp.as_file().metadata()?.len() > 0, "empty output");
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path)?;
    Ok(())
}

fn login(cli: &Cli) -> Result<()> {
    ensure!(
        cli.attach.is_none() && cli.provider.is_none() && cli.model.is_none(),
        "Run `epicradle openai login` locally without --attach, --provider or --model"
    );
    let home = super::resolve_data_dir(cli.data_dir.as_deref());
    let path = EpiCradleCredentials::path(&home);
    ensure!(
        epicradle_types::should_use_os_keyring(&path),
        "OS keyring disabled. Check EPICRADLE_DISABLE_KEYRING and use a non-temporary epiCradle home."
    );
    let key = super::secrets::prompt_openai_login()?;
    EpiCradleCredentials::save_openai_keyring(&path, &key).map_err(|_| eyre!(
        "Could not save and verify the OpenAI key. Check OS keyring access. No plaintext file was written."
    ))?;
    println!("Saved the OpenAI key and verified it in the OS keyring.");
    if std::env::var("OPENAI_API_KEY").is_ok_and(|v| !v.trim().is_empty()) {
        eprintln!(
            "OPENAI_API_KEY overrides the saved key. Run `unset OPENAI_API_KEY` to use the OS keyring."
        );
    }
    println!("Run `epicradle models openai` to check API access.");
    Ok(())
}

pub(super) async fn run(cli: &Cli, action: &Action) -> Result<()> {
    if matches!(action, Action::Login) {
        return login(cli);
    }
    let api = client(cli)?;
    if cli.model.is_some()
        && !matches!(
            action,
            Action::Transcribe { .. }
                | Action::Realtime {
                    protocol: Protocol::Realtime,
                    ..
                }
        )
    {
        bail!("specify the model in the request body for this operation");
    }
    let mut response = match action {
        Action::Login => unreachable!("handled before creating the API client"),
        Action::Image { request, output } | Action::Speech { request, output } => {
            let tmp = destination(output)?;
            let body = request_body(request)?;
            ensure!(
                body.get("stream").is_none_or(|v| v == false) && body["stream_format"] != "sse",
                "use request for streaming"
            );
            let image = matches!(action, Action::Image { .. });
            let res = if image {
                ensure!(
                    body.get("n").is_none_or(|v| v == 1) && body["response_format"] != "url",
                    "use request for multiple images or URL output"
                );
                api.images(&body).await?
            } else {
                api.speech(&body).await?
            };
            return save(res, output, tmp, image).await;
        }
        Action::Transcribe { audio, field } => {
            let fields = pairs(field)?;
            ensure!(
                !fields.iter().any(|(k, _)| matches!(*k, "file" | "model")),
                "use the audio argument and --model"
            );
            api.transcribe(model(cli)?, audio, &fields).await?
        }
        Action::Upload { purpose, file } => api.file(purpose, file).await?,
        Action::Download { id, output } => {
            let tmp = destination(output)?;
            let res = api
                .request(
                    Method::GET,
                    &format!("files/{}/content", OpenAi::id(id)?),
                    &[],
                    None,
                )
                .await?;
            return save(res, output, tmp, false).await;
        }
        Action::Store { name, files } => api.vector_store(name, files).await?,
        Action::Search { id, request } => api.search(id, &request_body(request)?).await?,
        Action::Background { request } => api.background(request_body(request)?).await?,
        Action::Batch { file_id, endpoint } => api.batch(file_id, endpoint).await?,
        Action::Status { resource, id } => {
            api.request(Method::GET, &resource.path(id)?, &[], None)
                .await?
        }
        Action::Cancel { resource, id } => {
            api.request(
                Method::POST,
                &format!("{}/cancel", resource.path(id)?),
                &[],
                None,
            )
            .await?
        }
        Action::Delete { resource, id } => {
            api.request(Method::DELETE, &resource.path(id)?, &[], None)
                .await?
        }
        Action::Realtime {
            protocol,
            safety_id,
        } => return events(cli, &api, *protocol, safety_id.as_deref()).await,
        Action::Request {
            method,
            path,
            body,
            query,
            field,
            file,
            output,
        } => {
            let tmp = output.as_deref().map(destination).transpose()?;
            let res = if file.is_empty() && field.is_empty() {
                let value = body.as_deref().map(request_body).transpose()?;
                api.request(method.parse()?, path, &pairs(query)?, value.as_ref())
                    .await?
            } else {
                ensure!(
                    method == "POST" && query.is_empty(),
                    "multipart requires POST without query parameters"
                );
                let files = pairs(file)?
                    .into_iter()
                    .map(|(k, v)| (k, Path::new(v)))
                    .collect::<Vec<_>>();
                api.upload(path, &pairs(field)?, &files).await?
            };
            if let (Some(path), Some(tmp)) = (output, tmp) {
                return save(res, path, tmp, false).await;
            }
            res
        }
    };
    let mut out = std::io::stdout().lock();
    while let Some(chunk) = response.chunk().await? {
        out.write_all(&chunk)?;
        out.flush()?;
    }
    Ok(())
}

// Keep blocking terminal reads off Tokio's pool so a server close can end the process.
fn event_input() -> tokio::sync::mpsc::Receiver<Result<Value>> {
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        loop {
            let mut line = String::new();
            let read = (&mut input).take((16 << 20) + 1).read_line(&mut line);
            let item = match read {
                Ok(0) => break,
                Ok(n) if n > 16 << 20 => Err(eyre!("input event exceeds 16 MiB")),
                Ok(_) if line.trim().is_empty() => continue,
                Ok(_) => serde_json::from_str(&line).map_err(Into::into),
                Err(e) => Err(e.into()),
            };
            let failed = item.is_err();
            if tx.blocking_send(item).is_err() || failed {
                break;
            }
        }
    });
    rx
}

async fn events(cli: &Cli, api: &OpenAi, protocol: Protocol, safety: Option<&str>) -> Result<()> {
    let endpoint = match protocol {
        Protocol::Realtime => SocketApi::Realtime(model(cli)?),
        Protocol::Responses => SocketApi::Responses,
        Protocol::Live => SocketApi::Live,
    };
    let mut session = api.connect(endpoint, safety).await?;
    let mut input = event_input();
    let mut pending = 0usize;
    let live = matches!(protocol, Protocol::Live);
    let mut starting = false;
    let mut started = false;
    let mut eof = false;
    let mut failed = false;
    let mut deadline = tokio::time::Instant::now();
    loop {
        if eof && pending == 0 && !live {
            break;
        }
        tokio::select! {
            item = input.recv(), if !eof && !starting => {
                let event = if let Some(event) = item {
                    event?
                } else {
                    eof = true;
                    if !live {
                        deadline = tokio::time::Instant::now() + Duration::from_secs(300);
                        continue;
                    }
                    ensure!(started, "expected session.start");
                    json!({"type":"session.close"})
                };
                let kind = event["type"].as_str().unwrap_or_default();
                if live && !started {
                    ensure!(kind == "session.start", "send session.start first");
                    starting = true;
                }
                if kind == "response.create" {
                    pending += 1;
                }
                if live && kind == "session.close" {
                    eof = true;
                }
                tokio::time::timeout(Duration::from_secs(30), session.send(&event)).await??;
                if starting || eof {
                    deadline = tokio::time::Instant::now() + Duration::from_secs(20);
                }
            }
            result = session.receive() => {
                let Some(event) = result? else {
                    ensure!(!live && pending == 0 && eof, "socket closed before the session finished");
                    break;
                };
                writeln!(std::io::stdout().lock(), "{event}")?;
                match event["type"].as_str() {
                    Some("session.started") => {
                        starting = false;
                        started = true;
                    }
                    Some("session.closed") if live => break,
                    Some("error") => bail!("OpenAI returned a socket error"),
                    Some(kind @ ("response.done" | "response.completed" | "response.failed"
                        | "response.incomplete" | "response.cancelled")) => {
                        pending = pending.saturating_sub(1);
                        failed |= matches!(kind, "response.failed" | "response.incomplete" | "response.cancelled")
                            || matches!(event.pointer("/response/status").and_then(Value::as_str),
                                Some("failed" | "incomplete" | "cancelled"));
                    }
                    _ => {}
                }
            }
            () = tokio::time::sleep_until(deadline), if eof || starting => {
                bail!("timed out waiting for OpenAI to finish");
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), session.close()).await;
    ensure!(!failed, "OpenAI response did not complete");
    Ok(())
}
