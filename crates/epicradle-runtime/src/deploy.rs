//! Cloud-agnostic, Cedar-gated pluggable `DeployPlan` adapters with BLAKE3 CAS
//! verification and TTL bundle reaping.

use std::fs;
use std::path::Path;

use epicradle_types::{BlobHash, DeployTargetKind, DeploymentRecord};
use serde_json::json;

use crate::error::RuntimeError;

/// Default estimated recurring monthly cost in USD cents for each [`DeployTargetKind`].
#[must_use]
pub const fn default_estimated_monthly_cents(target: DeployTargetKind) -> u64 {
    match target {
        DeployTargetKind::LocalSandbox
        | DeployTargetKind::CloudflarePages
        | DeployTargetKind::Vercel => 0,
        DeployTargetKind::FlyIo => 500,
        DeployTargetKind::AwsStatic => 300,
    }
}

/// Verifies `bytes` against `rec.blob_hash`, materializes a self-contained adapter bundle under
/// `<workspace>/.epicradle/deployments/<rec.id>/`, and returns `(bundle_path, preview_url)`.
/// `preview_url` is `Some` only for targets that epiCradle actually serves (the local sandbox).
pub fn materialize_deployment_bundle(
    workspace: &Path,
    rec: &DeploymentRecord,
    bytes: &[u8],
) -> Result<(String, Option<String>), RuntimeError> {
    let actual = BlobHash::digest(bytes);
    if actual != rec.blob_hash {
        return Err(RuntimeError::Tool(format!(
            "deployment CAS digest mismatch for `{}`: expected {}, got {actual}",
            rec.artifact_slug, rec.blob_hash
        )));
    }

    let deployments_root = workspace.join(".epicradle").join("deployments");
    let bundle_dir = deployments_root.join(rec.id.to_string());
    fs::create_dir_all(&bundle_dir)
        .map_err(|e| RuntimeError::Tool(format!("create deployment bundle dir: {e}")))?;

    fs::write(bundle_dir.join("artifact.bin"), bytes)
        .map_err(|e| RuntimeError::Tool(format!("write deployment artifact payload: {e}")))?;

    // Only the local sandbox target is a real deployment. Remote targets get a bundle for manual
    // deployment and no URL, because epiCradle cannot know where (or whether) it would be served.
    let preview_url = match rec.target {
        DeployTargetKind::LocalSandbox => Some(format!("file://{}", bundle_dir.display())),
        DeployTargetKind::CloudflarePages
        | DeployTargetKind::FlyIo
        | DeployTargetKind::Vercel
        | DeployTargetKind::AwsStatic => None,
    };
    let short = rec.blob_hash.short();

    match rec.target {
        DeployTargetKind::LocalSandbox => {
            let cfg = serde_json::to_vec_pretty(&json!({
                "adapter": "local_sandbox",
                "preview_url": preview_url,
                "ttl_seconds": rec.ttl_seconds,
            }))
            .map_err(|e| RuntimeError::Tool(e.to_string()))?;
            fs::write(bundle_dir.join("local-preview.json"), cfg)
                .map_err(|e| RuntimeError::Tool(e.to_string()))?;
        }
        DeployTargetKind::CloudflarePages => {
            let cfg = serde_json::to_vec_pretty(&json!({
                "name": rec.artifact_slug,
                "pages_build_output_dir": ".",
                "compatibility_date": "2026-01-01",
            }))
            .map_err(|e| RuntimeError::Tool(e.to_string()))?;
            fs::write(bundle_dir.join("wrangler.json"), cfg)
                .map_err(|e| RuntimeError::Tool(e.to_string()))?;
        }
        DeployTargetKind::FlyIo => {
            let fly_toml = format!(
                "app = \"epicradle-{}-{short}\"\nprimary_region = \"iad\"\n\n[http_service]\n  internal_port = 8080\n  force_https = true\n",
                rec.artifact_slug
            );
            fs::write(bundle_dir.join("fly.toml"), fly_toml)
                .map_err(|e| RuntimeError::Tool(e.to_string()))?;
        }
        DeployTargetKind::Vercel => {
            let cfg = serde_json::to_vec_pretty(&json!({
                "version": 2,
                "name": rec.artifact_slug,
            }))
            .map_err(|e| RuntimeError::Tool(e.to_string()))?;
            fs::write(bundle_dir.join("vercel.json"), cfg)
                .map_err(|e| RuntimeError::Tool(e.to_string()))?;
        }
        DeployTargetKind::AwsStatic => {
            let cfg = serde_json::to_vec_pretty(&json!({
                "bucket_prefix": format!("epicradle-{}", rec.artifact_slug),
                "ttl_seconds": rec.ttl_seconds,
            }))
            .map_err(|e| RuntimeError::Tool(e.to_string()))?;
            fs::write(bundle_dir.join("aws-s3-cloudfront.json"), cfg)
                .map_err(|e| RuntimeError::Tool(e.to_string()))?;
        }
    }

    let manifest = serde_json::to_vec_pretty(&json!({
        "deployment_id": rec.id,
        "artifact_id": rec.artifact_id,
        "artifact_slug": rec.artifact_slug,
        "artifact_version": rec.artifact_version,
        "blob_hash": rec.blob_hash,
        "target": rec.target.as_str(),
        "estimated_monthly_cents": rec.estimated_monthly_cents,
        "ttl_seconds": rec.ttl_seconds,
        "preview_url": preview_url,
    }))
    .map_err(|e| RuntimeError::Tool(e.to_string()))?;
    fs::write(bundle_dir.join("deploy-manifest.json"), manifest)
        .map_err(|e| RuntimeError::Tool(e.to_string()))?;

    Ok((bundle_dir.display().to_string(), preview_url))
}

/// Safely removes the materialized bundle directory for an expired or torn-down deployment.
pub fn cleanup_deployment_bundle(workspace: &Path, rec: &DeploymentRecord) {
    let base = workspace.join(".epicradle").join("deployments");
    let target = base.join(rec.id.to_string());
    if !base.is_dir() || !target.is_dir() {
        return;
    }
    if let (Ok(canon_base), Ok(canon_target)) = (fs::canonicalize(&base), fs::canonicalize(&target))
        && canon_target.starts_with(&canon_base)
        && canon_target != canon_base
    {
        let _ = fs::remove_dir_all(&canon_target);
    }
}
