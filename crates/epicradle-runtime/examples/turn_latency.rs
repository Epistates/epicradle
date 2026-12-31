//! Local file-backed concurrency measurement. No provider credentials required.
mod bench;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, ProviderDelta,
    ProviderRequest, ToolRegistry, provider::ProviderFuture,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{BudgetLimits, FinishReason, UsageMetrics};
use futures::StreamExt as _;
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

struct Timer {
    calls: Mutex<Vec<u128>>,
    epoch: Instant,
    pending: std::sync::atomic::AtomicBool,
    ready: tokio::sync::Semaphore,
}
impl LlmProvider for Timer {
    fn name(&self) -> &'static str {
        "mock"
    }
    fn model(&self) -> &'static str {
        "local-bench"
    }
    fn estimate_cost_usd(&self, _: UsageMetrics) -> f64 {
        0.0
    }
    fn stream_turn(&self, _: ProviderRequest) -> ProviderFuture<'_> {
        if self.pending.load(std::sync::atomic::Ordering::Acquire) {
            self.ready.add_permits(1);
            return Box::pin(async { Ok(futures::stream::pending().boxed()) });
        }
        self.calls
            .lock()
            .unwrap()
            .push(self.epoch.elapsed().as_micros());
        Box::pin(async {
            Ok(futures::stream::iter([Ok(ProviderDelta::Done(FinishReason::Stop))]).boxed())
        })
    }
}
#[tokio::main]
async fn main() {
    let widths = bench::setting("SESSIONS").map_or_else(|| vec![1, 10, 50], |n| vec![n]);
    for width in widths {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("workspace");
        std::fs::create_dir(&ws).unwrap();
        std::fs::write(ws.join("fixture"), vec![0u8; 65536]).unwrap();
        let timer = Arc::new(Timer {
            calls: Mutex::default(),
            epoch: Instant::now(),
            pending: false.into(),
            ready: tokio::sync::Semaphore::new(0),
        });
        let cas = CasStore::open(dir.path().join("cas")).unwrap();
        let mut captures = Vec::new();
        for _ in 0..10 {
            let start = Instant::now();
            epicradle_runtime::checkpoint_store::capture_workspace_checkpoint(
                &ws,
                &cas,
                dir.path(),
                "bench",
            )
            .unwrap();
            captures.push(start.elapsed().as_micros());
        }
        report(width, "checkpoint", &mut captures);
        let kernel = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: ws.clone(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::ReadOnlyPlan,
                max_tokens: 256,
            },
            EventStore::open(&dir.path().join("events.db")).unwrap(),
            cas,
            timer.clone(),
            ToolRegistry::with_builtins(),
            epicradle_harness::load_workspace_harness(&ws).unwrap(),
        ));
        let mut ids = Vec::new();
        for _ in 0..width {
            ids.push(kernel.create_session("latency".into()).await.unwrap().id);
        }
        let (tx, waits) = std::sync::mpsc::sync_channel(65536);
        assert!(kernel.observe_store_waits(tx));
        let mut samples = Vec::new();
        for _ in 0..10 {
            let mut tasks = tokio::task::JoinSet::new();
            let start = timer.epoch.elapsed().as_micros();
            for &id in &ids {
                let k = kernel.clone();
                tasks.spawn(async move {
                    k.submit_turn(id, "Measure startup".into(), CancellationToken::new(), None)
                        .await
                        .unwrap()
                });
            }
            while let Some(result) = tasks.join_next().await {
                assert_eq!(result.unwrap(), FinishReason::Stop);
            }
            samples.extend(timer.calls.lock().unwrap().drain(..).map(|t| t - start));
        }
        assert_eq!(samples.len(), width * 10);
        report(width, "dispatch", &mut samples);
        timer
            .pending
            .store(true, std::sync::atomic::Ordering::Release);
        let mut cancellations = Vec::new();
        for _ in 0..10 {
            let cancel = CancellationToken::new();
            let mut tasks = tokio::task::JoinSet::new();
            for &id in &ids {
                let k = kernel.clone();
                let token = cancel.child_token();
                tasks.spawn(async move {
                    let reason = k
                        .submit_turn(id, "Measure cancellation".into(), token, None)
                        .await
                        .unwrap();
                    assert_eq!(reason, FinishReason::Cancelled);
                    Instant::now()
                });
            }
            tokio::time::timeout(
                std::time::Duration::from_secs(30),
                timer.ready.acquire_many(u32::try_from(width).unwrap()),
            )
            .await
            .unwrap()
            .unwrap()
            .forget();
            let start = Instant::now();
            cancel.cancel();
            while let Some(result) = tasks.join_next().await {
                cancellations.push(result.unwrap().duration_since(start).as_micros());
            }
        }
        report(width, "cancel", &mut cancellations);
        let mut waits: Vec<_> = waits.try_iter().map(|d| d.as_micros()).collect();
        assert!(
            waits.len() < 65536,
            "store wait samples may have been dropped"
        );
        report(width, "store_wait", &mut waits);
        #[cfg(unix)]
        {
            use nix::sys::resource::{UsageWho, getrusage};
            let peak = getrusage(UsageWho::RUSAGE_SELF).unwrap().max_rss();
            let kib = if cfg!(target_vendor = "apple") {
                peak / 1024
            } else {
                peak
            };
            println!("sessions={width} process_peak_rss_kib={kib}");
            bench::check("MAX_RSS_KIB", u128::try_from(kib).unwrap());
        }
    }
}

fn report(width: usize, metric: &str, samples: &mut [u128]) {
    samples.sort_unstable();
    let p = |pct: usize| samples[(samples.len() * pct).div_ceil(100) - 1];
    println!(
        "sessions={width} n={} {metric}_us p50={} p95={} p99={}",
        samples.len(),
        p(50),
        p(95),
        p(99)
    );
    bench::check(&format!("MAX_{}_P95_US", metric.to_uppercase()), p(95));
}
