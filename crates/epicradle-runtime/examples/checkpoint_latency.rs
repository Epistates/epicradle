#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
//! Measure checkpoint capture on a disposable 32 MiB project, with and without Git.
mod bench;
use epicradle_runtime::checkpoint_store::capture_workspace_checkpoint;
use epicradle_storage::CasStore;
use epicradle_types::CheckpointKind;
use std::{fs, process::Command, time::Instant};

const WAVES: usize = 10;

fn main() {
    let files = bench::setting("FILES").unwrap_or(2048);
    let size = bench::setting("BYTES").unwrap_or(16 * 1024);
    assert!(size <= 8 * 1024 * 1024, "CAS excludes files above 8 MiB");
    for git in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("project");
        let scratch = dir.path().join("scratch");
        let cas = CasStore::open(dir.path().join("blobs")).unwrap();
        fs::create_dir(&workspace).unwrap();
        if git {
            assert!(
                Command::new("git")
                    .env_clear()
                    .envs(epicradle_sandbox::env::child_env())
                    .current_dir(&workspace)
                    .args(["init", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut data = vec![0; size];
        for i in 0..files {
            let subdir = workspace.join(format!("module-{}", i / 64));
            if i % 64 == 0 {
                fs::create_dir(&subdir).unwrap();
            }
            blake3::Hasher::new()
                .update(&i.to_le_bytes())
                .finalize_xof()
                .fill(&mut data);
            fs::write(subdir.join(format!("{i}.bin")), &data).unwrap();
        }

        let capture = || {
            let started = Instant::now();
            let checkpoint =
                capture_workspace_checkpoint(&workspace, &cas, &scratch, "bench").unwrap();
            let elapsed = started.elapsed().as_micros();
            let digest = match checkpoint {
                CheckpointKind::GitTree { tree_oid, .. } if git => tree_oid,
                CheckpointKind::CasManifest {
                    manifest_hash,
                    file_count,
                    skipped,
                } if !git && file_count == files && skipped.is_empty() => manifest_hash.to_string(),
                _ => panic!("unexpected backend or incomplete capture"),
            };
            (digest, elapsed)
        };
        let (mut previous, first) = capture();
        let mut unchanged = Vec::new();
        let mut changed = Vec::new();
        for i in 0..WAVES {
            let (digest, elapsed) = capture();
            assert_eq!(digest, previous);
            unchanged.push(elapsed);
            data[i % size] ^= 1;
            fs::write(workspace.join("module-0/0.bin"), &data).unwrap();
            let (digest, elapsed) = capture();
            assert_ne!(digest, previous);
            previous = digest;
            changed.push(elapsed);
        }
        unchanged.sort_unstable();
        changed.sort_unstable();
        let median = WAVES.div_ceil(2) - 1;
        let backend = if git { "git" } else { "cas" };
        println!(
            "backend={backend} files={files} bytes_per_file={size} n={WAVES} first_us={first} unchanged_p50_us={} one_edit_p50_us={}",
            unchanged[median], changed[median]
        );
        let prefix = format!("MAX_{}", backend.to_uppercase());
        bench::check(&format!("{prefix}_FIRST_US"), first);
        bench::check(&format!("{prefix}_UNCHANGED_P50_US"), unchanged[median]);
        bench::check(&format!("{prefix}_EDIT_P50_US"), changed[median]);
    }
}
